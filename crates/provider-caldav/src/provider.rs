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
    dav_href::DavHref,
    ids::{AccountId, CalendarId, EventId, Uid},
    sync::{SyncScope, SyncState, SyncUpdate},
};
use engine_provider::{
    CalendarListing, CalendarSync, CalendarUserAddresses, Capabilities, ConnectObserver,
    ConnectStep, ConnectionInfo, OverrideSurvival, Provider, ProviderResult, RsvpControls,
    ScopeSync, SharedAccount, SharedAccounts, WriteGuard,
};

use crate::{
    caldav_config::CalDavConfig,
    dav_endpoint::{DavEndpoint, DavEndpointConfig, Discovered, Settled},
    dav_ids::{DavCalendarId, DavCollection, DavEventId},
    discovery,
    error::CalDavError,
    keyed::Keyed,
    multiget::Multigets,
    shared::same_principal,
    transport::DavExecutor,
};

/// What a CalDAV RSVP can and cannot control.
///
/// The answer rides the same conditional `PUT` as any other write, so it keeps the enforced
/// `If-Match` guard. Neither surrounding control is ours: an RFC 6638 auto-schedule server
/// emits the iTIP `REPLY` itself the moment the `PARTSTAT` changes, and iCalendar has no
/// per-attendee note to carry one in. Declared once, and used both to advertise and to
/// enforce, so the two can never disagree.
pub(crate) const CALDAV_RSVP: RsvpControls = RsvpControls {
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
/// scope's [`DavCollectionId`](engine_core::ids::DavCollectionId) is the same key, so the two views
/// of one href cannot drift.
pub struct CalDavProvider {
    pub(crate) executor: Box<dyn DavExecutor>,
    pub(crate) capabilities: Capabilities,
    home_href: String,
    /// The `current-user-principal` discovery found, asked for the address set on demand.
    pub(crate) principal: Option<String>,
    /// The address set, when discovery already read it off the principal.
    pub(crate) addresses: Option<CalendarUserAddresses>,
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
    /// Each calendar's import limits, once read (`import_limits`).
    #[cfg(feature = "import")]
    pub(crate) import_limits:
        crate::import_limits::Limits<engine_provider::import::CalendarImportLimits>,
    /// The `UID`s each calendar held when last listed (`uid_listing`).
    #[cfg(feature = "import")]
    pub(crate) uid_listings: crate::uid_listing::Listings,
    /// Where free/busy questions go (`free_busy.rs`).
    pub(crate) scheduling: crate::free_busy::SchedulingAccess,
}

impl core::fmt::Debug for CalDavProvider {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CalDavProvider")
            .field("home_href", &self.home_href)
            .finish_non_exhaustive()
    }
}

/// Where a connect begins discovery.
#[derive(Clone, Copy)]
pub(crate) enum Start<'a> {
    /// At this path or URL: the server's, or a principal a host stored.
    Discover(&'a str),
    /// At the principal of a shared store.
    Shared(&'a str),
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
        let gate = config.retry.gate().clone();
        let mut endpoint = DavEndpointConfig::new(&config.base_url, config.user_agent.clone())
            .with_tls(config.tls.clone())
            .with_retry(config.retry.clone());
        endpoint.connect_observer = config.connect_observer.clone();
        endpoint.credential_hosts = config.credential_hosts.clone();
        DavEndpoint::new(endpoint)?
            .bind(config.source.clone())
            .with_gate(gate)
            .connect_calendars(&config.discovery_path, config.shared_account.as_ref())
            .await
    }

    /// Builds a provider bound to the shared store whose principal is `principal`
    /// ([`CalDavConfig::with_shared_account`]).
    #[cfg(test)]
    pub(crate) async fn with_executor_bound(
        executor: Box<dyn DavExecutor>,
        principal: &str,
        observer: &dyn ConnectObserver,
    ) -> Result<Self, CalDavError> {
        Ok(
            Self::establish(executor, Start::Shared(principal), None, observer)
                .await?
                .0,
        )
    }

    /// Builds a provider over an arbitrary executor (the live client, or a fake in
    /// tests), running discovery through it and reporting each step to `observer`.
    #[cfg(test)]
    pub(crate) async fn with_executor(
        executor: Box<dyn DavExecutor>,
        discovery_path: &str,
        observer: &dyn ConnectObserver,
    ) -> Result<Self, CalDavError> {
        Ok(
            Self::establish(executor, Start::Discover(discovery_path), None, observer)
                .await?
                .0,
        )
    }

    /// Connects over `executor`: discovery from `start`, unless `known` holds what this
    /// subject's earlier connection settled on. Returns the provider and what was settled.
    pub(crate) async fn establish(
        executor: Box<dyn DavExecutor>,
        start: Start<'_>,
        known: Option<&Discovered>,
        observer: &dyn ConnectObserver,
    ) -> Result<(Self, Settled), CalDavError> {
        let kept = known.and_then(|known| known.calendar_home.clone());
        let home = match (kept, start) {
            (Some(home), _) => home,
            (None, Start::Discover(path)) => {
                discovery::discover_home(executor.as_ref(), path, observer).await?
            }
            (None, Start::Shared(principal)) => {
                discovery::discover_shared_home(executor.as_ref(), principal, observer).await?
            }
        };
        let (provider, scheduling) = Self::over_home(
            executor,
            home.clone(),
            known.and_then(|known| known.scheduling),
            observer,
        )
        .await?;
        let settled = Settled {
            calendar_home: Some(home),
            contact_home: None,
            scheduling: Some(scheduling),
            classes: None,
        };
        Ok((provider, settled))
    }

    /// The rest of a connect, once discovery settled on `home`. `scheduling` is whether the
    /// server schedules for itself when an earlier connection already asked it.
    async fn over_home(
        executor: Box<dyn DavExecutor>,
        home: discovery::CalendarHome,
        scheduling: Option<bool>,
        observer: &dyn ConnectObserver,
    ) -> Result<(Self, bool), CalDavError> {
        observer.step(&ConnectStep::discovered(&home.href));
        // From here every request names an id, and a keyed write that a server answers as
        // missing is checked before it is believed (`crate::keyed`).
        let executor: Box<dyn DavExecutor> = Box::new(Keyed::new(executor));
        // The calendar home is where every collection is resolved from: the endpoint this
        // connect settles on, on whichever origin serves it.
        let home_href = executor.settle_on(&home.href);
        // Whether the server schedules for itself is a property of *this* server, not of
        // CalDAV — RFC 4791 is calendar access and RFC 6638 a separate layer on top — so it
        // is asked rather than inferred from the fact that a PARTSTAT can be written
        // (`discovery.rs`).
        let scheduling = match scheduling {
            Some(known) => known,
            None => discovery::discover_scheduling(executor.as_ref(), &home_href).await?,
        };
        // CalDAV *enforces* the lost-update guard: a stale `If-Match` is a `412` on
        // every server we have driven (proven live against both harness servers). It is
        // the transport that can actually promise it — contrast JMAP, which cannot.
        let capabilities = Capabilities::none()
            .with_changes_recorded()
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
        let outbox = crate::free_busy::SchedulingAccess::new(&home, &executor.href_context());
        let provider = Self {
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
            #[cfg(feature = "import")]
            import_limits: crate::import_limits::Limits::default(),
            #[cfg(feature = "import")]
            uid_listings: crate::uid_listing::Listings::default(),
            scheduling: outbox,
            // RFC 6638 §7.1 binds a server that schedules (and so advertises it) to honour
            // `SCHEDULE-AGENT=CLIENT`; a principal with no scheduling inbox or outbox on a server
            // that advertises nothing has nothing to send with. Anything else is unknown.
            silent_import: scheduling || home.scheduling_collections == Some(false),
        };
        Ok((provider, scheduling))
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
    pub(crate) fn is_bound(&self) -> bool {
        match (&self.principal, &self.user) {
            (Some(principal), Some(user)) => {
                !same_principal(self.executor.as_ref(), principal, user)
            }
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
    /// client choose the resource name). `calendar` is the href the listing gave it, in any
    /// spelling. The `uid` is the name when it is 251 bytes or fewer of RFC 3986 `unreserved`, `@`
    /// and `:`, and its hash names the object otherwise ([`DavHref::mint`]), so the name holds no
    /// escape and the id this returns is the id a listing reports for the object once it is
    /// stored, on every server.
    ///
    /// [`create_event`](engine_provider::CalendarWrites::create_event) mints this itself, so a host
    /// does not need it — a create states an [`EventDraft`](engine_provider::EventDraft) and
    /// learns the resulting id from the receipt. It stays public for the operations that
    /// address a resource *before* it has been synced: pre-cleaning a throwaway event, or the
    /// iMIP RSVP path ([`imip`](crate::imip)). A host holding a `dyn Provider` asks the same
    /// rule through
    /// [`CalendarWrites::new_event_id`](engine_provider::CalendarWrites::new_event_id). A patch or
    /// delete of a synced event reuses its stored
    /// [`Event::id`](engine_core::calendar::Event::id).
    ///
    /// # Errors
    ///
    /// Returns [`CalDavError`] if `calendar` is not a calendar's href.
    pub fn event_href(&self, calendar: &CalendarId, uid: &Uid) -> Result<EventId, CalDavError> {
        self.minted(calendar, uid).map(EventId::from)
    }

    /// [`event_href`](Self::event_href), as the crate holds it.
    pub(crate) fn minted(
        &self,
        calendar: &CalendarId,
        uid: &Uid,
    ) -> Result<DavEventId, CalDavError> {
        let calendar = DavCalendarId::incoming(calendar, &self.executor.href_context())?;
        Ok(DavEventId::from(DavHref::mint(
            calendar.href(),
            uid.as_str().as_bytes(),
            "ics",
        )))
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
        Ok(crate::shared::list(
            self.executor.as_ref(),
            user,
            crate::shared::Holding::Calendars,
        )
        .await?)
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

    /// Free/busy through the scheduling outbox, where the server schedules and has one.
    fn free_busy(&self) -> Option<&dyn engine_provider::FreeBusy> {
        self.can_ask_free_busy().then_some(self)
    }

    /// The rooms the server's principal search lists, asked where it can be (`crate::rooms`).
    fn rooms(&self) -> Option<&dyn engine_provider::Rooms> {
        self.can_ask_free_busy().then_some(self)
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
            collection: DavCollection::scope_of(calendar.key(), &self.executor.href_context()),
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
        self.mark_default(&mut calendars).await;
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
        let calendar = DavCalendarId::incoming(calendar, &self.executor.href_context())?;
        Ok(
            crate::sync::sync_events(self.executor.as_ref(), &self.multigets, &calendar, cursor)
                .await?,
        )
    }
}
impl engine_provider::MailboxWrites for CalDavProvider {}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "imip_flow_tests.rs"]
mod imip_flow_tests;

#[cfg(test)]
#[path = "conference_provider_tests.rs"]
mod conference_provider_tests;
