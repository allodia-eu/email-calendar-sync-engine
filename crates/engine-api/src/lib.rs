//! `engine-api` — the stable facade hosts consume (`north-star.md`).
//!
//! Every host — mobile (UniFFI), desktop/daemon (the C ABI), the CLI, and server
//! adapters — drives the engine through this one crate instead of wiring
//! `engine-store`, `engine-sync`, the providers, and a clock together itself. The
//! facade owns that composition: an [`Engine`] holds one durable
//! [`SqliteStore`](store_sqlite::SqliteStore) (the first store; other backends are
//! host adapters) driven by the host wall clock (`SystemClock`), and exposes
//! high-level operations over it.
//!
//! # Scope of this slice
//!
//! Step 6 of the build order lands in small, tested slices. These cover **store
//! lifecycle** ([`Engine::open`], [`Engine::open_in_memory`]), **provider-driven
//! sync** ([`Engine::sync_mail`], [`Engine::sync_calendar`]), **per-account
//! search** ([`Engine::search_mail`], [`Engine::search_calendar`]),
//! **outbox-mediated mail submission** ([`Engine::submit_mail`],
//! [`Engine::pending_op_state`]), **streaming mail sync**
//! ([`Engine::sync_mail`], which streams each folder and fans them out itself, for
//! concurrent cross-folder sync), and **outbox-mediated calendar writes**
//! ([`Engine::create_calendar_event`], [`Engine::patch_calendar_event`],
//! [`Engine::delete_calendar_event`]) — which carry *intent*, so the same call drives
//! CalDAV and JMAP and the host never assembles a protocol payload, and which
//! **reconcile the store to the server's copy before they return**, so a host can
//! re-read what it just wrote (and guard its next edit on the revision the server
//! actually reported). The language bindings themselves are a deliberate follow-up slice.
//!
//! # Shape
//!
//! - The store is concrete ([`SqliteStore`](store_sqlite::SqliteStore)): SQLite is the engine's
//!   first store, and the search and other conveniences live on it, not on the
//!   `engine_store::Store` trait.
//! - Sync is **generic over [`Provider`]**, so the facade stays provider-agnostic — a host passes a
//!   `provider-jmap`, `provider-imap`, or `provider-caldav` adapter and the facade never switches
//!   on protocol.
//! - The wall clock lives here, not in `engine-store`, so the store keeps a single injected time
//!   seam and never reads the system clock itself (`north-star.md`).
//!
//! The types that appear in the facade's own signatures are re-exported, so a host
//! can depend on `engine-api` alone and still name everything it needs to call it.

mod body;
mod clock;
mod engine;
mod scheduling;

pub use engine::{
    AddressBookPeople, CalendarDelete, CalendarWrite, ContactDelete, ContactReconciled,
    ContactWrite, Engine, MailboxSpan, MailboxWrite, PeopleFilter, PeopleList, PeoplePage,
    PeopleQuery, RecipientSuggestions, Reconciled, queued_draft,
};
// Re-exports of the types this facade's signatures mention, so hosts depend on
// `engine-api` alone (the providers themselves still come from the adapter crates).
pub use engine_core::calendar::{
    AccessCodes, Calendar, Conference, ConferenceFeature, ConferenceKey, ConferenceOrigin,
    ConferenceService, ConferenceText, ConferenceUri, ConferenceUriError, DetectedIn, EntryKind,
    EntryPoint, Event, EventKind, EventStatus, FreeBusyStatus, Frequency, Location, NDay,
    NativeState, Participant, ParticipantKind, ParticipantRole, ParticipationStatus, Privacy,
    Recurrence, RecurrenceBound, RecurrenceOverride, RecurrenceRule, RecurrenceSkip, UriScheme,
    Weekday,
};
// When somebody is busy: the periods a `Provider::free_busy` answer is made of, and the one
// rule that shapes them.
pub use engine_core::calendar::{BusyKind, BusyPeriod, UtcRange, UtcRangeError, normalise_periods};
// The payload of a `RecurrenceOverride::Patch` — what one occurrence changed about itself.
// The variant is re-exported above, so without this a host can match on it and then not name
// what it is holding.
pub use engine_core::patch::PatchObject;
// The inbound-scheduling (iTIP/iMIP) layer. `Engine::message_scheduling` returns a
// `SchedulingMessage`, so without these a host could not name what it received — and the
// product rule that decides whether to offer an RSVP is written over `ScheduleMethod` plus
// `ParticipationStatus`, both of which therefore have to be nameable here.
//
// `addresses_match`/`normalize_address` are exported because matching an `ATTENDEE` against
// the account's own address set is the *same* comparison the trust decision makes, and a
// second implementation of it in a host would be a second set of bugs (iCalendar cases
// domains freely and writes `mailto:` inconsistently).
pub use engine_core::scheduling::{
    ImipTrust, ImipUntrusted, InstanceKey, Revision, ScheduleAction, ScheduleMethod,
    SchedulingMessage, SchedulingMode, addresses_match, apply_reply, cancel, evaluate_imip_trust,
    find_calendar_part, normalize_address, reconcile,
};
pub use engine_core::{
    // What an adapter's `affiliation` answers, which a host stores with the account.
    affiliation::Affiliation,
    contact::{
        AddressBook, ContactCard, ContactDraft, ContactField, ContactFieldSet, ContactKind,
        ContactPatch, ContactResource, ContactSourceClass, FieldPatch,
    },
    coverage::SearchCoverage,
    // The one canonical spelling of a CalDAV or CardDAV href, which a host that persists DAV ids
    // re-keys them to (`DavHref::respell`, `RekeyIds`) and builds a request's id from.
    dav_href::{DavHref, DavHrefError, HrefContext, RekeyIds},
    // Every id that appears on a type this facade returns. `Event` carries an `EventId`, a `Uid`
    // and `Memberships<CalendarId>`; without these a host holding an `Event` cannot name the
    // fields it can already read, and would have to depend on `engine-core` directly — the
    // reach-around this re-export block exists to prevent.
    ids::{
        AccountId, AddressBookId, CalendarId, ContactId, EventId, MailboxId, MessageIdHeader,
        OrganizationId, PersonId, ProviderKey, SharedAccountId, ThreadId, Uid,
    },
    // `LabelId` names a label on whichever axis its provider keeps it (`MailEdit::set_labels`
    // takes them, `MailListRow::labels` returns them), so a host builds and reads labels without
    // depending on `engine-core`.
    mail::{
        AttachmentPartId, Category, CategoryError, EmailAddress, Envelope, Importance, InlinePart,
        Keyword, Label, LabelAxis, LabelColour, LabelColours, LabelId, LabelIdError,
        LabelMailboxes, LabelRename, LabelSupport, Mailbox, MailboxAccess, MailboxKind,
        MailboxRole, Message, MessageAttachment, MessageAttachmentContent, MessageBody,
        MessageMetadata, Rgb, RgbError, SystemKeyword, ThreadProvenance, ThreadRef,
        keyword_for_label,
    },
    // The set-of-containers type an `Event`'s `calendars` and a `Message`'s mailbox memberships
    // are expressed in.
    membership::Memberships,
    // The unified-people and recipient-history types. `PeoplePage` and `RecipientSuggestions`
    // are returned by this facade and are *made of* these, so without them a host cannot name
    // what it just received — it would have to depend on `engine-core` directly, which is the
    // reach-around this re-export block exists to prevent.
    people::{CanonicalEmail, PeopleSnapshot, Person, PersonSource, PersonSourceId, SourcedValue},
    // The event's verbatim iCalendar, preserved beside the lossy projection. An RSVP is
    // applied *to the raw* by targeted patch, so a host that inspects or round-trips a
    // scheduling payload needs to be able to name it. `RawMime` is what
    // `Engine::message_source` hands over.
    raw::{RawIcal, RawMime},
    recipient::{RecipientCoverage, RecipientInteraction, RecipientSuggestion},
    // `MailboxWindows` is what `StreamTuning::within` and the local prune take when a mailbox
    // is held further back than its account; `SearchDomain` names what
    // `Engine::forget_account_domain` forgets.
    sync::{MailboxWindows, SearchDomain, SyncScope, SyncWindow},
    // `CalendarDateTime` is the type of `Event::start` and `Event::recurrence_id`, and `Duration`
    // the type of `Event::duration` — both public fields on a type this facade returns.
    time::{
        CalendarDate, CalendarDateTime, Duration, LocalDateTime, TimeZoneId, UtcDateTime,
        resolve_zone_name,
    },
    write::{PendingOpId, PendingOpKind},
};
// `FailureClass` names a public field of `PendingOpRow`, so a host reading an outbox
// row must be able to name its type without depending on `engine-core`.
pub use engine_core::{error::FailureClass, mail::MailFlags, search_index::MailRow};
// An account's mail rules and out-of-office reply, which a host's settings screen reaches
// through `Provider::mail_rules` and `Provider::vacation` and edits directly: the model it
// draws and builds, the plan that greys out what the account cannot hold, the receipts a write
// answers, and how a rule names one of the account's folders (`RuleMailbox::for_folder`,
// `RuleMailbox::folder_in`). Without these a host could reach the capability through
// `Provider` and not name what it hands in or gets back. `ProviderError` is what each call
// fails with: its class says whether asking again may help (a server that did not answer is
// `Retryable`), and `is_item_unavailable` that the account cannot do what was asked as it
// stands (a capability found missing, a script the server refused).
pub use engine_core::{
    raw::{RawRules, RawVacation},
    rules::{
        Action, AddressField, AddressPart, Condition, Expansion, FailedRule, FolderMap,
        ForwardingRules, HeaderField, Kept, Loss, LossReason, MailRule, MailboxPath, Match,
        MatchMode, MeField, NativeAction, NativeCondition, NativeKind, PlanMode, PlannedRule,
        RawRule, ReplyEffect, RuleAddress, RuleBody, RuleFeature, RuleLimit, RuleMailbox, RuleName,
        RuleOrigin, RuleOutcome, RulePart, RuleSet, RuleSyntax, RuleValueError, RuleVocabulary,
        RuleWriteFailure, RulesActivation, RulesPlan, RulesReceipt, RulesStored, SizeBound,
        Support, TextOp, TextTest, TypedRule, held_forwarding, is_phrase, plan_rules,
    },
    vacation::{
        AutoReply, ReplyAudience, ReplyBodies, RulesEffect, VacationPart, VacationReceipt,
        VacationResponse, VacationVocabulary, VacationWindow, WindowSupport,
    },
    version::{RuleSetVersion, VacationVersion},
};
/// Makes HTML inert, with no media left: for HTML a host keeps outside a message where
/// pictures are not allowed, such as an out-of-office reply's [`AutoReply::html`]. A host
/// calls `engine-html` directly for a message body; this one sanitiser is here beside the
/// reply it cleans.
pub use engine_html::sanitize_inert_without_media;
/// How every HTTP provider answers a throttled reply, how many it may have in flight, and
/// how a host hears about both.
///
/// Re-exported because all of it is the host's: it builds one [`RetryConfig`] and hands it to
/// each provider it configures — the way it hands out one TLS policy — and it implements
/// [`ThrottleObserver`], because the engine writes no logs of its own.
///
/// [`RequestGate`] is the one with a **per-account** lifetime rather than a per-process one.
/// A server that limits concurrency, or bills a rate, counts against the account, so one gate
/// is built per account and cloned to every provider connected for it; the adapter fills in
/// the ceiling and any budget, because only it knows the server. See its docs, and
/// `docs/agent-guidance/http-throttling.md`.
pub use engine_http::{
    IgnoreThrottles, RequestGate, RetryConfig, RetryPolicy, ThrottleEvent, ThrottleObserver,
};
/// The product a host names in every request's `User-Agent`, required by every HTTP provider's
/// constructor: the host's application and its version, so a provider can tell whose traffic
/// it is. The engine adds no product of its own.
pub use engine_http::{InvalidUserAgent, UserAgent};
/// Renders HTML as text, for HTML a host shows outside a message: an out-of-office reply held
/// as HTML only ([`AutoReply::html`] with no [`AutoReply::text`]) is shown, and edited, as the
/// text this gives. The same rendering a message's HTML part with no text version gets.
pub use engine_mime::html_to_text;
/// Reads a message a host holds on its own, such as a saved `.eml` file, with no account
/// behind it: [`read_message`] gives its envelope, date, body, attachments and inline parts
/// (`None` for bytes that are not a message), and [`extract_attachment`] decodes one of its
/// attachments from the same bytes. The same reads a stored message gets, so a host renders
/// both alike; the body is unsanitized, and a host sanitizes it as it does any message's.
pub use engine_mime::{StandaloneMessage, extract_attachment, read_message};
pub use engine_provider::{
    AttachedConference, BusyUnknown, CalendarAddress, CalendarSync, CalendarUserAddresses,
    CalendarWrites, Capabilities, ConferenceEdit, ContactDestination, ContactPhoto,
    ContactsProvider, ContentIdHeader, CreateRoleError, DeleteTarget, Draft, DraftAttachment,
    DraftAttachmentDisposition, DraftCalendar, DraftReceipt, DraftRecurrence, EventDeletion,
    EventDraft, EventEdit, EventPatch, EventRsvp, EventWrite, EventWriteReceipt, FreeBusy,
    FreeBusyEntry, FreeBusyQuery, FreeBusyQueryError, FreeBusyReport, FreeBusyReportBuilder,
    IdentityControls, InvitationError, Invitee, InviteePatch, InviteeRole, JitsiMeetings,
    JitsiServerError, KeywordName, LabelChange, LabelReceipt, MailEdit, MailEditReceipt,
    MailLabels, MailRules, MailboxEdit, MailboxEditReceipt, MailboxWrites, MeetingDraft,
    MeetingKey, MeetingKeyError, MeetingRequest, MeetingService, MessageReport, NewConference,
    Occurrence, OverrideSurvival, PatchTarget, PersonBusy, Provider, ProviderError, ProviderResult,
    RecurrenceEdit, ReplyDelivery, ReportControls, ReportEvidence, ReportReceipt, ReportVerdict,
    ReportVerdicts, Room, RoomCoverage, RoomList, Rooms, RsvpControls, RsvpResponse,
    SchedulingIdentity, SenderIdentity, SenderIdentityId, SentCopy, SharedAccount, SharedAccounts,
    SourceStream, StoreDomains, SubmissionReceipt, TextEdit, Vacation, VacationPrecondition,
    WriteGuard, WritePrecondition,
};
pub use engine_recurrence::{
    ExpandError, Horizon, available_zones, day_bounds_utc, is_supported_zone, primary_zone,
    resolve_instant, resolve_instant_in, series_end, to_local,
};
pub use engine_search::{
    MailQuery, ParseError, ScopedTerm, SearchHit, SearchResults, TextField, TextQuery,
};
use engine_store::StoreError;
pub use engine_store::{
    Confirmation, ContactPhotoFile, MailFilter, MailListRow, MailListScope, MailOrder, MailSortKey,
    MailboxCounts, OccurrenceRow, OpRejection, PendingOpRow, PendingOpState, PruneReport, Ranked,
    SchemaStatus, SortDirection, SourcesDropped, SweepReport, SyncApplied, TzdataVersion,
};
pub use engine_sync::{
    AccountProgress, CalendarReach, CalendarSyncReport, CalendarWriteOutcome,
    ContactReconcileReport, ContactSourceReport, ContactSyncReport, ContactWriteOutcome, DraftPut,
    DrainOutcome, DrainReport, DrainedOp, EventScopePass, EventScopeReach, EventScopeSync,
    EventSyncReport, FolderSync, HorizonExpansion, IgnoreCommits, LabelEditOutcome,
    MailEditOutcome, MailEditSent, MailSyncReport, MailboxChange, MailboxEditOutcome,
    MailboxNameError, MailboxPlace, PeopleRebuildReport, ProgressSnapshot, PutDraftOutcome,
    ReportOutcome, ScopeReach, StreamTuning, SubmitOutcome, SyncCommit, SyncError, SyncObserver,
    SyncTiming, ThreadRebuildReport, UnexpandableEvent, validate_mailbox_name,
};
pub use scheduling::InboundScheduling;

/// An error from an [`Engine`] operation.
///
/// [`Store`](ApiError::Store) and [`Sync`](ApiError::Sync) wrap the underlying
/// engine error unchanged, so the original `source()` chain (provider failure
/// class, store backend detail) stays inspectable. [`Busy`](ApiError::Busy) is
/// split out from a sync failure so a host can tell a benign scope-contention race
/// — safe to retry — from a real error. A failed write answers
/// [`may_have_applied`](ApiError::may_have_applied): whether to tell the user it was not
/// saved, or that it was not confirmed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ApiError {
    /// Opening or migrating the store failed.
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    /// A sync cycle failed: a provider fetch or the store apply.
    #[error("sync error: {0}")]
    Sync(#[source] SyncError),
    /// The search query string was malformed — an unbalanced quote, an empty
    /// operator value, or a bad `before:`/`after:` date or boolean.
    #[error("query error: {0}")]
    Query(#[from] ParseError),
    /// Another sync already holds this account's scope; the call did nothing and
    /// can be retried once the in-flight sync finishes. Raised when a concurrent
    /// sync of the same `(account, scope)` makes the store return the retryable
    /// `ScopeHeld` — the sync loop surfaces it rather than waiting for the lease.
    #[error("scope is busy: another sync is in progress; retry shortly")]
    Busy,
    /// Host input or a stale/mismatched opaque cursor was rejected before I/O.
    #[error("invalid input: {0}")]
    InvalidInput(String),
}

impl ApiError {
    /// Whether this failure is a provider **conflict** — the provider's state moved
    /// underneath the operation (an IMAP `UIDVALIDITY` renumbering, a stale or
    /// expunged target), classified
    /// [`FailureClass::Conflict`]. The
    /// documented recovery is *re-sync the affected scope, then retry* (e.g. the
    /// [`Engine::message_body`] error contract); this accessor lets a host automate
    /// that recovery without parsing error text.
    #[must_use]
    pub fn is_conflict(&self) -> bool {
        matches!(
            self,
            Self::Sync(SyncError::Provider(err))
                if err.class() == engine_core::error::FailureClass::Conflict
        )
    }

    /// Whether a write that failed **may have been applied** all the same.
    ///
    /// `true` where the request may have reached the server and no answer of the server's
    /// own came back: the reply was lost or never came, a gateway answered for a server that
    /// gave none, or the answer could not be read. After a send, also `true` for any server
    /// error that does not state a refusal. Also `true` where the server applied the
    /// write and only recording that locally failed. `false` means it was not applied: the
    /// server refused it, the request never reached the server, or the call failed before
    /// sending anything.
    ///
    /// The same answer on every provider for a calendar or contact write and for a send, so a
    /// host can say "not confirmed" rather than "not saved" without asking which provider it
    /// was. Do not repeat the write to find out: a create would be made twice. The next sync
    /// shows what the server holds.
    ///
    /// **Mail and folder edits are not covered.** Their adapters do not classify a lost
    /// answer, so a failed mark-read, move, delete or folder change answers `false` whether or
    /// not the server applied it; the next sync reconciles it.
    ///
    /// The provider half of this is
    /// [`ProviderError::requires_confirmation`](engine_provider::ProviderError::requires_confirmation),
    /// reachable through [`source`](std::error::Error::source) from this error.
    #[must_use]
    pub fn may_have_applied(&self) -> bool {
        match self {
            Self::Sync(SyncError::Provider(err)) => err.requires_confirmation(),
            Self::Sync(SyncError::Unrecorded(_)) => true,
            _ => false,
        }
    }

    /// Whether the provider can never serve the one item this call asked for, however often it
    /// is asked, while the account and its other items are unaffected: a message the server
    /// stored but cannot give back. A host may stop asking for that item. Any other failure,
    /// permanent ones included, may be about the account or the request and says nothing about
    /// the item.
    ///
    /// The provider half of this is
    /// [`ProviderError::is_item_unavailable`](engine_provider::ProviderError::is_item_unavailable).
    #[must_use]
    pub fn item_unavailable(&self) -> bool {
        matches!(self, Self::Sync(SyncError::Provider(err)) if err.is_item_unavailable())
    }

    /// Whether this call **never ran** because the runtime it was queued on is shutting
    /// down.
    ///
    /// Not a failure of the account, the server or the store: nothing was attempted and
    /// nothing was written, and the next launch does the work. A host that reports failures
    /// (a status badge, a log line, a count) should report the process ending instead, or
    /// nothing at all.
    #[must_use]
    pub fn is_shutting_down(&self) -> bool {
        matches!(
            self,
            Self::Store(StoreError::ShuttingDown)
                | Self::Sync(SyncError::Store(StoreError::ShuttingDown))
        )
    }

    /// How long to wait before trying this again, where the **server named a time**.
    ///
    /// Set on a throttle the engine declined to absorb. `engine-http` waits out a hiccup
    /// itself and never tells anyone; past a few seconds the wait stops being a hiccup and
    /// becomes a scheduling decision, which the north star puts with the host — so the
    /// instant comes back here instead of a task sleeping on it. A read refused this way
    /// has done nothing and changed nothing; run the same call again once the wait has
    /// passed.
    ///
    /// **`None` is not "retry now".** It means no server named an instant — either this is
    /// not a throttle at all, or it is one that said only *that* it was refusing. Back off
    /// on the host's own schedule there; the engine's writes already do, through the
    /// outbox's own backoff.
    ///
    /// The companion of [`is_conflict`](Self::is_conflict), and for the same reason: a host
    /// should be able to automate the documented recovery without parsing error text.
    #[must_use]
    pub fn retry_after(&self) -> Option<engine_core::time::Duration> {
        match self {
            Self::Sync(SyncError::Provider(err)) => err.retry_after(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod error_tests {
    use engine_provider::ProviderError;

    use super::*;

    #[test]
    fn a_throttled_call_tells_a_host_when_to_come_back() {
        // The seam #218's follow-up exists for. A host cannot schedule around a quota
        // window it has to parse out of an error string, and it should not have to sleep
        // on one inside an engine call either.
        let throttled = ApiError::Sync(SyncError::Provider(ProviderError::rate_limited(
            "quota exceeded",
            Some(engine_core::time::Duration::from_parts(0, 0, 0, 0, 47, 0).unwrap()),
        )));
        assert_eq!(
            throttled
                .retry_after()
                .map(engine_core::time::Duration::seconds),
            Some(47),
        );
    }

    #[test]
    fn nothing_else_names_an_instant() {
        // `None` has to mean "no server said when", so every other failure answers it —
        // including a throttle that named nothing, which is the JMAP case.
        let silent = ApiError::Sync(SyncError::Provider(ProviderError::rate_limited(
            "too many at once",
            None,
        )));
        assert_eq!(silent.retry_after(), None);
        let conflict = ApiError::Sync(SyncError::Provider(ProviderError::conflict("stale")));
        assert_eq!(conflict.retry_after(), None);
        assert_eq!(ApiError::Busy.retry_after(), None);
        assert_eq!(ApiError::InvalidInput("bad".into()).retry_after(), None);
    }

    #[test]
    fn conflict_classification_is_exposed_to_hosts() {
        let conflict = ApiError::Sync(SyncError::Provider(ProviderError::conflict(
            "UIDVALIDITY changed for X: re-sync before retrying",
        )));
        assert!(conflict.is_conflict());

        let transient = ApiError::Sync(SyncError::Provider(ProviderError::retryable("blip")));
        assert!(!transient.is_conflict(), "retryable is not a conflict");
        assert!(!ApiError::Busy.is_conflict(), "Busy is not a conflict");
    }

    #[test]
    fn a_write_that_may_have_been_applied_is_told_apart_from_one_that_was_not() {
        let unconfirmed = ApiError::Sync(SyncError::Provider(ProviderError::needs_confirmation(
            "the reply never came",
        )));
        assert!(unconfirmed.may_have_applied());
        let unrecorded = ApiError::Sync(SyncError::Unrecorded(StoreError::StaleLease));
        assert!(unrecorded.may_have_applied());
        // Something written is not "nothing was attempted".
        let shutdown = ApiError::Sync(SyncError::Unrecorded(StoreError::ShuttingDown));
        assert!(!shutdown.is_shutting_down());

        for not_applied in [
            ApiError::Sync(SyncError::Provider(ProviderError::retryable(
                "connect refused",
            ))),
            ApiError::Sync(SyncError::Provider(ProviderError::permanent("403"))),
            ApiError::Sync(SyncError::Provider(ProviderError::conflict("412"))),
            ApiError::Sync(SyncError::Store(StoreError::Backend("disk full".into()))),
            ApiError::Sync(SyncError::Outbox("not claimable".into())),
            ApiError::Busy,
            ApiError::InvalidInput("bad".into()),
        ] {
            assert!(!not_applied.may_have_applied(), "{not_applied}");
        }
    }

    #[test]
    fn an_item_the_provider_can_never_serve_is_told_apart_from_other_permanent_failures() {
        let unavailable = ApiError::Sync(SyncError::Provider(ProviderError::item_unavailable(
            "cannot give this message back",
        )));
        assert!(unavailable.item_unavailable());
        for other in [
            ApiError::Sync(SyncError::Provider(ProviderError::permanent("403"))),
            ApiError::Sync(SyncError::Provider(ProviderError::retryable("blip"))),
            ApiError::Busy,
        ] {
            assert!(!other.item_unavailable(), "{other}");
        }
    }

    #[test]
    fn a_call_the_shutdown_cancelled_is_told_apart_from_a_failure() {
        // Both shapes a store call cancelled at shutdown reaches a host in: a direct store
        // read, and a sync whose apply never ran.
        assert!(ApiError::Store(StoreError::ShuttingDown).is_shutting_down());
        assert!(ApiError::Sync(SyncError::Store(StoreError::ShuttingDown)).is_shutting_down());

        assert!(!ApiError::Store(StoreError::Backend("disk full".into())).is_shutting_down());
        assert!(
            !ApiError::Sync(SyncError::Provider(ProviderError::retryable("blip")))
                .is_shutting_down()
        );
        assert!(!ApiError::Busy.is_shutting_down());
    }
}
