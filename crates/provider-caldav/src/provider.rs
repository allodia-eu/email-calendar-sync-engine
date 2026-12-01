//! The [`Provider`] implementation, wiring CalDAV discovery and `sync-collection`
//! into the engine's generic calendar sync.
//!
//! One `CalDavProvider` serves **every calendar** under the calendar home its discovery
//! found: [`sync_calendars`](CalendarSync::sync_calendars) lists them under the per-account
//! [`DavCollectionList`](engine_core::sync::SyncScope::DavCollectionList) container scope,
//! each with the collection tag the same `PROPFIND` reads, and each calendar's events sync
//! under its own [`DavCollection`](engine_core::sync::SyncScope::DavCollection) scope
//! ([`event_scope`](CalendarSync::event_scope)). The collection list is re-snapshotted each pass
//! (no list cursor), exactly as IMAP re-`LIST`s its folders. A create lands in the calendar
//! its draft names. The provider advertises
//! [`Capabilities::calendars`] **and** [`Capabilities::calendar_writes`] — it both
//! reads/syncs and writes (`PUT`/`DELETE`) over the same HTTP transport (`write`);
//! the mail methods keep their unsupported defaults.

use async_trait::async_trait;
use engine_core::{
    calendar::{CalendarProvenance, Event},
    ids::{AccountId, CalendarId, DavCollectionId, EventId, Uid},
    sync::{SyncScope, SyncState, SyncUpdate},
};
use engine_provider::{
    CalendarListing, CalendarSync, CalendarUserAddresses, CalendarWrites, Capabilities,
    ConnectObserver, ConnectStep, ConnectionInfo, EventDeletion, EventDraft, EventEdit, EventRsvp,
    EventWrite, EventWriteReceipt, IgnoreConnectSteps, OverrideSurvival, Provider, ProviderResult,
    RsvpControls, ScopeSync, SharedAccount, SharedAccounts, WriteGuard,
};

use crate::{
    caldav_config::CalDavConfig,
    discovery,
    error::CalDavError,
    href::{collection_href, resource_name},
    multiget::Multigets,
    transport::{DavClient, DavExecutor},
};

/// What a CalDAV RSVP can and cannot control.
///
/// The answer rides the same conditional `PUT` as any other write, so it keeps the enforced
/// `If-Match` guard. Neither surrounding control is ours: an RFC 6638 auto-schedule server
/// emits the iTIP `REPLY` itself the moment the `PARTSTAT` changes, and iCalendar has no
/// per-attendee note to carry one in. Declared once, and used both to advertise and to
/// enforce, so the two can never disagree.
const CALDAV_RSVP: RsvpControls = RsvpControls {
    comment: false,
    suppress_notification: false,
    guard: WriteGuard::Enforced,
};

/// What a CalDAV series edit costs the user: nothing.
///
/// The client owns the bytes, and the structural patcher rewrites only the master
/// `VEVENT`'s own lines — so a `RECURRENCE-ID` component is untouched by construction
/// rather than by server policy. Measured, and re-measured by
/// `tests/live_calendar_survival.rs` against both harness servers.
const CALDAV_OVERRIDE_SURVIVAL: OverrideSurvival = OverrideSurvival::kept();

/// The opaque cursor the per-account calendar-list scope persists. Like IMAP's
/// folder-list sentinel, it is a fixed, non-empty token: the list is re-discovered
/// as a snapshot each pass (no real delta cursor), but an *empty* state must not be
/// used — elsewhere empty means "no cursor / full resync", a meaning this scope
/// must not overload.
const CALENDAR_LIST_CURSOR: &str = "caldav-calendar-list";

/// The CalDAV provider adapter (calendar read/sync and writes) for every calendar under one
/// calendar home.
///
/// A calendar's [`CalendarId`] is its collection href as the listing gave it, and its event
/// scope's [`DavCollectionId`] is the same key, so the two views of one href cannot drift.
pub struct CalDavProvider {
    executor: Box<dyn DavExecutor>,
    capabilities: Capabilities,
    home_href: String,
    /// The `current-user-principal` discovery found, asked for the address set on demand.
    principal: Option<String>,
    /// The address set, when discovery already read it off the principal.
    addresses: Option<CalendarUserAddresses>,
    /// The principal the credential signs in as: where shared-store discovery starts
    /// (`crate::shared`), and whose calendars have no `Calendar::owner`. The same as
    /// `principal` unless this provider is bound to a shared store.
    user: Option<String>,
    /// Each foreign owner principal's address, once read (`crate::owners`).
    owners: crate::owners::Owners,
    /// Whether an import can be promised silent here (`calendar_importer`): the server
    /// advertises scheduling, or the principal has nothing to schedule with.
    #[cfg_attr(
        not(feature = "import"),
        expect(dead_code, reason = "read by the import accessor alone")
    )]
    silent_import: bool,
    multigets: Multigets,
}

impl core::fmt::Debug for CalDavProvider {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CalDavProvider")
            .field("home_href", &self.home_href)
            .finish_non_exhaustive()
    }
}

impl CalDavProvider {
    /// Connects to a CalDAV server, discovering the calendar home whose calendars it serves.
    ///
    /// # Errors
    ///
    /// Returns [`CalDavError`] on a bad URL, a transport/HTTP failure, or a
    /// discovery response with no calendar home.
    ///
    /// Trust comes from [`CalDavConfig::tls`] (`docs/agent-guidance/tls.md`).
    /// Discovery reports its progress to [`CalDavConfig::with_connect_observer`]'s
    /// observer, if one is configured.
    pub async fn connect(config: CalDavConfig) -> Result<Self, CalDavError> {
        let observer: &dyn ConnectObserver = config
            .connect_observer
            .as_deref()
            .unwrap_or(&IgnoreConnectSteps);
        let client = DavClient::from_source(
            &config.base_url,
            config.source,
            &config.tls,
            &config.retry,
            &config.user_agent,
        )?
        .with_credential_hosts(config.credential_hosts);
        match &config.shared_account {
            Some(store) => {
                Self::with_executor_bound(Box::new(client), store.as_str(), observer).await
            }
            None => Self::with_executor(Box::new(client), &config.discovery_path, observer).await,
        }
    }

    /// Builds a provider bound to the shared store whose principal is `principal`
    /// ([`CalDavConfig::with_shared_account`]).
    pub(crate) async fn with_executor_bound(
        executor: Box<dyn DavExecutor>,
        principal: &str,
        observer: &dyn ConnectObserver,
    ) -> Result<Self, CalDavError> {
        let home = discovery::discover_shared_home(executor.as_ref(), principal, observer).await?;
        Self::over_home(executor, home, observer).await
    }

    /// Builds a provider over an arbitrary executor (the live client, or a fake in
    /// tests), running discovery through it and reporting each step to `observer`.
    pub(crate) async fn with_executor(
        executor: Box<dyn DavExecutor>,
        discovery_path: &str,
        observer: &dyn ConnectObserver,
    ) -> Result<Self, CalDavError> {
        let home = discovery::discover_home(executor.as_ref(), discovery_path, observer).await?;
        Self::over_home(executor, home, observer).await
    }

    /// The rest of a connect, once discovery settled on `home`.
    async fn over_home(
        executor: Box<dyn DavExecutor>,
        home: discovery::CalendarHome,
        observer: &dyn ConnectObserver,
    ) -> Result<Self, CalDavError> {
        observer.step(&ConnectStep::discovered(&home.href));
        // The calendar home is where every collection is resolved from: the endpoint this
        // connect settles on, on whichever origin serves it.
        let home_href = executor.settle_on(&home.href);
        // Whether the server schedules for itself is a property of *this* server, not of
        // CalDAV — RFC 4791 is calendar access and RFC 6638 a separate layer on top — so it
        // is asked rather than inferred from the fact that a PARTSTAT can be written
        // (`discovery.rs`).
        let scheduling = discovery::discover_scheduling(executor.as_ref(), &home_href).await?;
        // CalDAV *enforces* the lost-update guard: a stale `If-Match` is a `412` on
        // every server we have driven (proven live against both harness servers). It is
        // the transport that can actually promise it — contrast JMAP, which cannot.
        let capabilities = Capabilities::none()
            .with_calendars()
            .with_calendar_writes(WriteGuard::Enforced, CALDAV_OVERRIDE_SURVIVAL)
            .with_calendar_rsvp(CALDAV_RSVP)
            .with_conference_writes();
        // Other principals' homes are found from the user's own principal (`crate::shared`),
        // so there is a way to look once discovery knows it. Whether one is there is the
        // listing's answer: the routes are read off the principal, which a lenient server's
        // discovery never asks, and asking it at every connect would cost each one a request.
        let capabilities = if home.user.is_some() {
            capabilities.with_shared_accounts(SharedAccounts::Enumerable)
        } else {
            capabilities
        };
        Ok(Self {
            executor,
            capabilities: if scheduling {
                capabilities.with_calendar_scheduling()
            } else {
                capabilities
            },
            home_href,
            principal: home.principal,
            addresses: home.addresses,
            user: home.user,
            owners: crate::owners::Owners::default(),
            multigets: Multigets::default(),
            // RFC 6638 §7.1 binds a server that schedules (and so advertises it) to honour
            // `SCHEDULE-AGENT=CLIENT`; a principal with no scheduling inbox or outbox on a server
            // that advertises nothing has nothing to send with. Anything else is unknown.
            silent_import: scheduling || home.scheduling_collections == Some(false),
        })
    }

    /// The transport, for the verbs implemented beside this file (`calendar_create`,
    /// `calendar_import`).
    pub(crate) fn executor(&self) -> &dyn DavExecutor {
        self.executor.as_ref()
    }

    /// The calendar home every calendar of this provider is under.
    pub(crate) fn home(&self) -> &str {
        &self.home_href
    }

    /// Whether this provider opens a store shared with the credential rather than its own.
    fn is_bound(&self) -> bool {
        match (&self.principal, &self.user) {
            (Some(principal), Some(user)) => !crate::shared::same_resource(principal, user),
            (Some(_), None) => true,
            _ => false,
        }
    }

    /// The principal URL the server named during discovery, absolute, when it named one: what a
    /// host stores and starts the next connect from (RFC 6764 §6), rather than the calendar home,
    /// which the principal names afresh on every connect.
    #[must_use]
    pub fn principal_url(&self) -> Option<&str> {
        self.principal.as_deref()
    }

    /// Mints the resource href for a **new** event in `calendar`:
    /// `<collection>/<uid>.ics`, the universal CalDAV convention (RFC 4791 §5.3.2 lets the
    /// client choose the resource name). `calendar` is the href the listing gave it. The
    /// `uid` is percent-encoded as a single path segment, so an unusual `UID` still yields a
    /// valid href, and a `UID` too long to be a name is named by its hash
    /// (`href::resource_name`).
    ///
    /// [`create_event`](CalendarWrites::create_event) mints this itself, so a host does not need
    /// it — a create states an [`EventDraft`] and learns the resulting id from the receipt.
    /// It stays public for the operations that address a resource *before* it has been
    /// synced: pre-cleaning a throwaway event, or the iMIP RSVP path
    /// ([`imip`](crate::imip)). A host holding a `dyn Provider` asks the same rule through
    /// [`CalendarWrites::new_event_id`]. A patch or delete of a synced event reuses its stored
    /// [`Event::id`](engine_core::calendar::Event::id).
    ///
    /// # Errors
    ///
    /// Returns [`CalDavError`] if `calendar` is not a calendar's href.
    pub fn event_href(&self, calendar: &CalendarId, uid: &Uid) -> Result<EventId, CalDavError> {
        let href = format!(
            "{}{}.ics",
            collection_href(calendar.as_str())?,
            resource_name(uid.as_str())
        );
        EventId::try_from(href.as_str())
            .map_err(|e| CalDavError::protocol(format!("bad event href {href:?}: {e}")))
    }
}

#[async_trait]
impl Provider for CalDavProvider {
    /// The fixed calendar read/write capabilities plus the versions the transport
    /// negotiated. The TLS version is `None` against a plaintext `http://` origin,
    /// which is what the harness serves (`docs/agent-guidance/tls.md`).
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo {
            http_version: self.executor.http_version(),
            tls_version: self.executor.tls_version(),
            ..ConnectionInfo::new(self.capabilities)
        }
    }

    /// The other principals' calendar homes the credential may read (`crate::shared`): the
    /// same answer whichever store this provider is bound to, since it starts from the
    /// credential's own principal.
    async fn list_shared_accounts(&self) -> ProviderResult<Vec<SharedAccount>> {
        let Some(user) = &self.user else {
            return Err(engine_provider::ProviderError::invalid_state(
                "the server named no principal to look for shared calendars from",
            ));
        };
        Ok(crate::shared::list(self.executor.as_ref(), user).await?)
    }

    /// CalDAV imports events with a `PUT` that tells nobody (`crate::calendar_import`), offered
    /// where that is known: the server advertises `calendar-auto-schedule`, which RFC 6638 §7.1
    /// binds to leave a `SCHEDULE-AGENT=CLIENT` party to the client (proven live on Stalwart, and
    /// in the transfer host's spike on SabreDAV and Nextcloud with scheduling), or it advertises
    /// no scheduling and the principal has no scheduling inbox or outbox, so nothing can be sent.
    /// A principal with those collections on a server that does not advertise scheduling may
    /// schedule without saying so, and gets `None` (`docs/spec-deviations.md`).
    #[cfg(feature = "import")]
    fn calendar_importer(&self) -> Option<&dyn engine_provider::import::CalendarImporter> {
        self.silent_import.then_some(self)
    }

    /// CalDAV creates calendars with `MKCALENDAR` (`crate::calendar_create`).
    fn calendar_collections(&self) -> Option<&dyn engine_provider::CalendarCollections> {
        Some(self)
    }
}

#[async_trait]
impl CalendarSync for CalDavProvider {
    fn calendar_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::DavCollectionList {
            account: account.clone(),
        }
    }

    fn event_scope(&self, account: &AccountId, calendar: &CalendarId) -> SyncScope {
        SyncScope::DavCollection {
            account: account.clone(),
            collection: DavCollectionId::new(calendar.key().clone()),
        }
    }

    async fn sync_calendars(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<CalendarListing> {
        // The collection list is re-discovered as a snapshot each pass (no list
        // cursor), so the store tombstones any calendar that has disappeared.
        let listed = discovery::list_calendars(self.executor.as_ref(), &self.home_href).await?;
        let tags = listed
            .iter()
            .filter_map(|(calendar, tag, _)| Some((calendar.id.clone(), tag.clone()?)))
            .collect();
        let mut calendars = Vec::with_capacity(listed.len());
        for (mut calendar, _, owner) in listed {
            if calendar.provenance == CalendarProvenance::Own
                && crate::owners::Owners::is_foreign(
                    self.executor.as_ref(),
                    owner.as_deref(),
                    self.user.as_deref(),
                )
            {
                calendar.provenance = CalendarProvenance::Shared;
            }
            calendar.owner = self
                .owners
                .address_of(
                    self.executor.as_ref(),
                    owner.as_deref(),
                    self.user.as_deref(),
                )
                .await?;
            calendars.push(calendar);
        }
        let present = calendars.iter().map(|c| c.id.key().clone()).collect();
        Ok(CalendarListing {
            sync: ScopeSync::new(
                SyncUpdate::snapshot(calendars, present),
                SyncState::new(CALENDAR_LIST_CURSOR),
            ),
            tags,
        })
    }

    async fn sync_events(
        &self,
        _account: &AccountId,
        calendar: &CalendarId,
        cursor: Option<&SyncState>,
        _window: engine_core::time::Horizon,
    ) -> ProviderResult<ScopeSync<Event>> {
        // `sync-collection` reports the calendar whole, so there is no window to open over.
        Ok(crate::sync::sync_events(
            self.executor.as_ref(),
            &self.multigets,
            &collection_href(calendar.as_str())?,
            calendar,
            cursor,
        )
        .await?)
    }
}
impl engine_provider::MailboxWrites for CalDavProvider {}

#[async_trait]
impl CalendarWrites for CalDavProvider {
    /// Mints the href from the draft's `UID` inside the calendar the draft names, then `PUT`s
    /// the built document there.
    async fn create_event(
        &self,
        _account: &AccountId,
        draft: &EventDraft,
    ) -> ProviderResult<EventWriteReceipt> {
        engine_provider::refuse_native_conference(draft.conference.as_ref())?;
        let href = self.event_href(&draft.calendar, &draft.uid)?;
        crate::write::create_event(self.executor.as_ref(), href, draft)
            .await
            .map_err(CalDavError::into_write_error)
    }

    async fn patch_event(
        &self,
        _account: &AccountId,
        base: &Event,
        edit: &EventEdit,
    ) -> ProviderResult<EventWriteReceipt> {
        edit.refuse_conference_on_occurrence()?;
        engine_provider::refuse_native_conference(
            edit.patch
                .conference_edit()
                .and_then(engine_provider::ConferenceEdit::adds),
        )?;
        Ok(crate::write::patch_event(self.executor.as_ref(), base, edit).await?)
    }

    async fn put_event(
        &self,
        _account: &AccountId,
        write: &EventWrite,
    ) -> ProviderResult<EventWriteReceipt> {
        crate::write::put_event(self.executor.as_ref(), write)
            .await
            .map_err(CalDavError::into_write_error)
    }

    /// [`event_href`](CalDavProvider::event_href), the rule every create here uses.
    fn new_event_id(&self, calendar: &CalendarId, uid: &Uid) -> ProviderResult<EventId> {
        Ok(self.event_href(calendar, uid)?)
    }

    async fn rsvp_event(
        &self,
        _account: &AccountId,
        base: &Event,
        rsvp: &EventRsvp,
    ) -> ProviderResult<EventWriteReceipt> {
        CALDAV_RSVP.accept(rsvp)?;
        Ok(crate::write::rsvp_event(
            self.executor.as_ref(),
            base,
            rsvp,
            self.capabilities.calendar_scheduling(),
        )
        .await?)
    }

    async fn delete_event(
        &self,
        _account: &AccountId,
        base: Option<&Event>,
        deletion: &EventDeletion,
    ) -> ProviderResult<()> {
        Ok(crate::write::delete_event(self.executor.as_ref(), base, deletion).await?)
    }

    /// The principal's `calendar-user-address-set`: kept from discovery when it read the
    /// principal, otherwise asked of the principal now. Unknown when the server named none.
    ///
    /// In a shared store the user may only read, the answer is `NotEnabled`: they schedule as
    /// nobody there, whatever the owner's principal lists (`engine_provider::calendar_user`).
    /// Whether they may write is read off the home's calendars, one listing, asked only when
    /// the owner's set names anyone.
    async fn calendar_user_addresses(
        &self,
        _account: &AccountId,
    ) -> ProviderResult<CalendarUserAddresses> {
        if let Some(addresses) = &self.addresses {
            if self.is_bound() && !addresses.addresses().is_empty() {
                let listed =
                    discovery::list_calendars(self.executor.as_ref(), &self.home_href).await?;
                if !listed
                    .iter()
                    .any(|(calendar, ..)| calendar.access.may_write)
                {
                    return Ok(CalendarUserAddresses::NotEnabled);
                }
            }
            return Ok(addresses.clone());
        }
        let Some(principal) = &self.principal else {
            return Ok(CalendarUserAddresses::Unknown);
        };
        Ok(discovery::principal_addresses(self.executor.as_ref(), principal).await?)
    }
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "imip_flow_tests.rs"]
mod imip_flow_tests;

#[cfg(test)]
#[path = "conference_provider_tests.rs"]
mod conference_provider_tests;
