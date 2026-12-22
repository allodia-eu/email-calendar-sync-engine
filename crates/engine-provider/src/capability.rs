//! What an adapter can do.
//!
//! The engine queries capabilities from the adapter and routes work accordingly;
//! callers must not switch on provider kind (`providers.md`). This is the minimal
//! set the step-4 mail spine and calendar-read slice need — the data domains a
//! provider exposes. It maps directly onto the JMAP session's advertised
//! capability URNs (`urn:ietf:params:jmap:mail` → [`Capabilities::mail`], etc.)
//! and grows as protocol features are added.

use crate::{
    IdentityControls, OverrideSurvival, ReportControls, RsvpControls, SharedAccounts, WriteGuard,
};

/// The data domains a provider supports.
///
/// Built with a `with_*` chain from [`Capabilities::none`] so each flag is set by
/// name, never by a positional boolean:
///
/// ```
/// use engine_provider::Capabilities;
/// let caps = Capabilities::none().with_mail().with_submission();
/// assert!(caps.mail() && caps.submission() && !caps.calendars());
/// ```
///
/// Calendar writes are the one capability that is not a plain flag: an adapter states
/// *how strong* its lost-update guard is ([`WriteGuard`]), because "can write" and
/// "can refuse a stale write" are different promises and only one of them is
/// universal.
// These are independent capability flags (a small fixed bitset), not the state of
// a state machine, so the excessive-bools heuristic's "use a state machine"
// suggestion does not apply; each flag is queried by name on its own.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent capability flags, not state-machine state"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    mail: bool,
    mail_writes: bool,
    mail_drafts: bool,
    pub(crate) mailbox_writes: bool,
    pub(crate) mailbox_create_role: bool,
    pub(crate) sent_copy_keywords: bool,
    pub(crate) sent_copy_keywords_deferred: bool,
    pub(crate) draft_keywords: bool,
    pub(crate) changes_recorded: bool,
    /// `None` when the adapter cannot report a message at all; otherwise which
    /// verdicts it can express and how much the provider tells us. One field rather
    /// than several, so "acknowledged but cannot report" is unrepresentable.
    mail_report: Option<ReportControls>,
    message_source: bool,
    /// `None` when the provider has no identity object at all, so the sender name is
    /// the host's alone (IMAP/SMTP); otherwise whether the account holder may change
    /// the server's copy. One field rather than a read flag beside a write flag, so
    /// "writable but unreadable" is unrepresentable.
    sender_identities: Option<IdentityControls>,
    submission: bool,
    scheduling_submission: bool,
    idle: bool,
    calendars: bool,
    /// `None` when the adapter cannot write calendars at all; otherwise the strength
    /// of the guard it can promise. One field rather than two, so "guarded but not
    /// writable" is unrepresentable.
    calendar_writes: Option<WriteGuard>,
    /// `None` when the adapter cannot answer an invitation at all; otherwise which of the
    /// two surrounding controls it honours. One field rather than two, so "carries a
    /// comment but cannot RSVP" is unrepresentable.
    calendar_rsvp: Option<RsvpControls>,
    /// `None` when the adapter cannot write calendars at all; otherwise what a series-level
    /// edit does to the occurrences the user changed individually. Set by the same builder
    /// step as `calendar_writes`, so "writes, but nobody said what an edit costs" is
    /// unrepresentable.
    override_survival: Option<OverrideSurvival>,
    calendar_scheduling: bool,
    conference_writes: bool,
    pub(crate) windowed_events: bool,
    pub(crate) band_widening: bool,
    pub(crate) contacts: bool,
    pub(crate) contact_writes: Option<WriteGuard>,
    pub(crate) contact_groups: bool,
    pub(crate) contact_photos: bool,
    /// How the credential can find stores besides its own. Not a flag: "the server
    /// lists them" and "the server answers only for an address you name" are different
    /// promises, and a host's onboarding differs between them (`crate::shared`).
    pub(crate) shared_accounts: SharedAccounts,
}

impl Capabilities {
    /// No capabilities (the starting point for the builder).
    #[must_use]
    pub const fn none() -> Self {
        Self {
            mail: false,
            mail_writes: false,
            mail_drafts: false,
            mailbox_writes: false,
            mailbox_create_role: false,
            sent_copy_keywords: false,
            sent_copy_keywords_deferred: false,
            draft_keywords: false,
            changes_recorded: false,
            mail_report: None,
            message_source: false,
            sender_identities: None,
            submission: false,
            scheduling_submission: false,
            idle: false,
            calendars: false,
            calendar_writes: None,
            calendar_rsvp: None,
            override_survival: None,
            calendar_scheduling: false,
            conference_writes: false,
            windowed_events: false,
            band_widening: false,
            contacts: false,
            contact_writes: None,
            contact_groups: false,
            contact_photos: false,
            shared_accounts: SharedAccounts::Unsupported,
        }
    }

    /// Marks mail read/sync as supported.
    #[must_use]
    pub const fn with_mail(mut self) -> Self {
        self.mail = true;
        self
    }

    /// Marks mail **writes** (mark-read/flag, move, delete via
    /// [`Provider::edit_mail`](crate::Provider::edit_mail)) as supported. Distinct
    /// from [`with_mail`](Self::with_mail), the read capability — an account the
    /// transport will not let mutate anything advertises [`mail`](Self::mail) without
    /// this, exactly as a no-SMTP adapter advertises [`mail`](Self::mail) without
    /// [`submission`](Self::submission).
    ///
    /// It says the transport can *issue* an edit, not that every folder will accept one.
    /// Which folders do is a per-folder answer, on
    /// [`Mailbox::access`](engine_core::mail::Mailbox::access): a store shared read-only
    /// advertises this capability like any other, because the account-level flag that
    /// could have said otherwise does not (`providers.md`).
    #[must_use]
    pub const fn with_mail_writes(mut self) -> Self {
        self.mail_writes = true;
        self
    }

    /// Marks storing a **draft** on the server as supported
    /// ([`Provider::put_draft`](crate::Provider::put_draft) /
    /// [`delete_draft`](crate::Provider::delete_draft)).
    ///
    /// Distinct from both of its neighbours, and an adapter can have either without
    /// this one. [`with_mail_writes`](Self::with_mail_writes) changes an existing
    /// message; a draft is a message the server does not have yet.
    /// [`with_submission`](Self::with_submission) hands a message to the transport to
    /// deliver; a draft is the message the user is not ready to send. On Gmail the
    /// three are even granted separately, so an account may legitimately be able to
    /// send while unable to keep a draft.
    #[must_use]
    pub const fn with_mail_drafts(mut self) -> Self {
        self.mail_drafts = true;
        self
    }

    /// Marks **reporting** a message as junk / not junk / phishing as supported,
    /// stating which verdicts the transport can express and whether the provider
    /// acknowledges the report ([`ReportControls`]).
    ///
    /// Distinct from [`with_mail_writes`](Self::with_mail_writes): a report is a
    /// different act from an edit — it tells the *provider* something, and on Graph it
    /// leaves the account — so an adapter can write mail perfectly and still have
    /// nowhere to send one. Every adapter in this workspace advertises `mail_writes`;
    /// they do not all advertise this.
    #[must_use]
    pub const fn with_mail_report(mut self, controls: ReportControls) -> Self {
        self.mail_report = Some(controls);
        self
    }

    /// Marks fetching a message's raw RFC 5322 source on demand (Tier-3 bodies via
    /// [`Provider::fetch_message_source`](crate::Provider::fetch_message_source)) as
    /// supported. Distinct from [`with_mail`](Self::with_mail), the metadata
    /// read/sync capability — an adapter can sync envelopes without being able to
    /// download full bodies, exactly as a no-SMTP adapter advertises
    /// [`mail`](Self::mail) without [`submission`](Self::submission).
    #[must_use]
    pub const fn with_message_source(mut self) -> Self {
        self.message_source = true;
        self
    }

    /// Marks the account's **sender identities** as readable, stating whether the
    /// account holder may also change the name the server holds
    /// ([`IdentityControls`]).
    ///
    /// Distinct from [`with_submission`](Self::with_submission): being able to send is
    /// not being able to say who the mail is from. Every transport here can submit;
    /// IMAP/SMTP has no identity object to read, and Graph has one nobody outside the
    /// directory may write.
    #[must_use]
    pub const fn with_sender_identities(mut self, controls: IdentityControls) -> Self {
        self.sender_identities = Some(controls);
        self
    }

    /// Marks mail submission (`EmailSubmission`) as supported.
    #[must_use]
    pub const fn with_submission(mut self) -> Self {
        self.submission = true;
        self
    }

    /// Marks this transport as able to send an **iMIP scheduling message** — a
    /// [`Draft`](crate::Draft) carrying a [`DraftCalendar`](crate::DraftCalendar)
    /// ([`Capabilities::scheduling_submission`]).
    ///
    /// Distinct from [`with_submission`](Self::with_submission): a transport can send
    /// ordinary mail perfectly and still be unable to put the `method=` parameter on a body
    /// part, which is what makes a message a scheduling message rather than a file.
    #[must_use]
    pub const fn with_scheduling_submission(mut self) -> Self {
        self.scheduling_submission = true;
        self
    }

    /// Marks **push / change notification** as supported — the adapter can hand a
    /// host a [`Watch`](crate::Watch) session that signals when a scope changes (the
    /// IMAP `IDLE` keep-alive, RFC 2177; a JMAP push channel or Graph webhook later).
    /// Distinct from [`with_mail`](Self::with_mail), the read capability — a host
    /// reads this to decide whether to offer an "as it comes in" sync strategy versus
    /// periodic polling, exactly as a no-SMTP adapter advertises [`mail`](Self::mail)
    /// without [`submission`](Self::submission). Push is a **latency optimization**:
    /// the authoritative reconciliation is always the scope's normal sync, so a
    /// provider without this is fully functional on a poll.
    #[must_use]
    pub const fn with_idle(mut self) -> Self {
        self.idle = true;
        self
    }

    /// Marks calendar read/sync as supported.
    #[must_use]
    pub const fn with_calendars(mut self) -> Self {
        self.calendars = true;
        self
    }

    /// Marks calendar **writes** (create/patch/delete events) as supported, stating
    /// how strong a lost-update [`WriteGuard`] the transport can promise and what a
    /// series-level edit does to the user's per-occurrence changes
    /// ([`OverrideSurvival`]).
    ///
    /// Distinct from [`with_calendars`](Self::with_calendars), the read capability — a
    /// calendar the account can read but not write (a shared read-only CalDAV
    /// collection, or a calendar-read-only adapter) advertises
    /// [`calendars`](Self::calendars) without this, exactly as a mail adapter with no
    /// SMTP advertises [`mail`](Self::mail) without [`submission`](Self::submission).
    ///
    /// The survival rule rides this call rather than a builder step of its own so that an
    /// adapter cannot advertise writes without saying what its series edit costs. Two of
    /// the four transports throw a user's per-occurrence work away, and a host that was
    /// never told cannot warn — which is a silence, not an error anyone would notice.
    #[must_use]
    pub const fn with_calendar_writes(
        mut self,
        guard: WriteGuard,
        overrides: OverrideSurvival,
    ) -> Self {
        self.calendar_writes = Some(guard);
        self.override_survival = Some(overrides);
        self
    }

    /// Marks **RSVP** (answering an invitation) as supported, stating which of the two
    /// surrounding controls the transport honours ([`RsvpControls`]).
    ///
    /// Distinct from [`with_calendar_writes`](Self::with_calendar_writes): an RSVP is a
    /// separate verb on every transport because it makes the server tell the organizer,
    /// which no edit does. An adapter that can create and patch events but cannot schedule
    /// advertises the writes without this.
    #[must_use]
    pub const fn with_calendar_rsvp(mut self, controls: RsvpControls) -> Self {
        self.calendar_rsvp = Some(controls);
        self
    }

    /// Marks the server as performing **scheduling itself** — it delivers the iTIP
    /// messages a calendar write implies, so the caller never has to
    /// ([`Capabilities::calendar_scheduling`]).
    ///
    /// Distinct from [`with_calendar_rsvp`](Self::with_calendar_rsvp), which says only that
    /// the transport can *express* an answer. On CalDAV those come apart, which is why this
    /// is a flag rather than an implication — see the getter.
    #[must_use]
    pub const fn with_calendar_scheduling(mut self) -> Self {
        self.calendar_scheduling = true;
        self
    }

    /// Marks video-meeting writes as supported: a create's
    /// [`EventDraft::conference`](crate::EventDraft::conference) and a patch's
    /// [`EventPatch::conference`](crate::EventPatch::conference).
    #[must_use]
    pub const fn with_conference_writes(mut self) -> Self {
        self.conference_writes = true;
        self
    }

    /// Whether mail read/sync is supported.
    #[must_use]
    pub const fn mail(self) -> bool {
        self.mail
    }

    /// Whether mail writes (mark-read/flag, move, delete) are supported.
    #[must_use]
    pub const fn mail_writes(self) -> bool {
        self.mail_writes
    }

    /// Whether a draft can be stored on the server.
    #[must_use]
    pub const fn mail_drafts(self) -> bool {
        self.mail_drafts
    }

    /// Which report verdicts this transport can express and how much the provider says
    /// about them, or `None` if it cannot report a message at all.
    ///
    /// Read this **before** offering the action. The verdict set is not universal —
    /// Gmail has no phishing verdict — and an adapter refuses a verdict it lacks rather
    /// than filing it as something else ([`ReportControls::accept`]).
    #[must_use]
    pub const fn mail_report(self) -> Option<ReportControls> {
        self.mail_report
    }

    /// Whether on-demand raw-message-source fetch (Tier-3 bodies) is supported.
    #[must_use]
    pub const fn message_source(self) -> bool {
        self.message_source
    }

    /// What this provider lets a host do with the account's sender identities, or
    /// `None` if it has no identity object at all and the name is the host's alone.
    ///
    /// Read this **before** offering a "your name" editor: on a read-only directory an
    /// editor offers an edit that cannot land.
    #[must_use]
    pub const fn sender_identities(self) -> Option<IdentityControls> {
        self.sender_identities
    }

    /// Whether mail submission is supported.
    #[must_use]
    pub const fn submission(self) -> bool {
        self.submission
    }

    /// Whether this transport can send an **iMIP scheduling message** — a
    /// [`Draft`](crate::Draft) carrying a [`DraftCalendar`](crate::DraftCalendar).
    ///
    /// Read this together with
    /// [`calendar_scheduling`](Self::calendar_scheduling): between them they answer the
    /// only question that matters to a host holding an invitation — *can this account
    /// answer it at all?* If the calendar server schedules, the answer travels by itself;
    /// if not, it travels only if the mail transport can send one. **Neither means the
    /// invitation cannot be answered**, and a host is better off saying so than storing a
    /// `PARTSTAT` nobody will ever see.
    ///
    /// `false` on **JMAP**, and this is a server-verified fact rather than a spec reading.
    /// The `method=` parameter that makes a part a scheduling message (RFC 6047 §2.4)
    /// cannot go in an `EmailBodyPart`'s `type`, which is a media type without parameters.
    /// RFC 8621 §4.1.3 appears to offer a way round — a raw `header:Content-Type` on the
    /// part — but driven against Stalwart all three shapes fail: with the raw header alone
    /// the server emits **two** `Content-Type` fields (ours, then a generated
    /// `text/plain`), with `type` *and* the raw header it emits two again, and with `type`
    /// alone the parameter is simply absent. Every one of those sends successfully and
    /// arrives as something the organizer's client will not process. So the adapter
    /// **refuses** the draft instead (`jmap.md`).
    ///
    /// `true` on **IMAP/SMTP**, **Graph** and **Google**, which submit assembled RFC 5322
    /// bytes through `engine-rfc5322` and therefore own the parameter outright.
    #[must_use]
    pub const fn scheduling_submission(self) -> bool {
        self.scheduling_submission
    }

    /// Whether push / change notification ([`Watch`](crate::Watch), e.g. IMAP
    /// `IDLE`) is supported.
    #[must_use]
    pub const fn idle(self) -> bool {
        self.idle
    }

    /// Whether calendar read/sync is supported.
    #[must_use]
    pub const fn calendars(self) -> bool {
        self.calendars
    }

    /// Whether calendar writes (create/patch/delete events) are supported at all.
    #[must_use]
    pub const fn calendar_writes(self) -> bool {
        self.calendar_writes.is_some()
    }

    /// How strong a lost-update guard this transport can promise on a calendar write,
    /// or `None` if it cannot write calendars.
    ///
    /// Read this **before** writing. [`WriteGuard::Absent`] means a stale edit silently
    /// wins, so "the write succeeded" does not imply "nobody else's edit was lost" — a
    /// host that must not lose a concurrent edit has to detect it itself.
    #[must_use]
    pub const fn calendar_write_guard(self) -> Option<WriteGuard> {
        self.calendar_writes
    }

    /// What a **series-level** edit does to the occurrences the user changed individually,
    /// or `None` if this transport cannot write calendars.
    ///
    /// Read this **before** offering the edit, and pair it with whether the series actually
    /// has any overrides: on two of the four transports a series edit throws the user's
    /// per-occurrence work away, and only a warning at that moment can save it
    /// ([`OverrideSurvival`]). A series with no overrides needs no warning at all.
    #[must_use]
    pub const fn override_survival(self) -> Option<OverrideSurvival> {
        self.override_survival
    }

    /// Which RSVP controls this transport honours, or `None` if it cannot answer an
    /// invitation at all.
    ///
    /// Read this **before** offering a note field or an "Email organizer" toggle: an
    /// adapter refuses a write asking for a control it does not have, rather than dropping
    /// it silently ([`RsvpControls`]).
    #[must_use]
    pub const fn calendar_rsvp(self) -> Option<RsvpControls> {
        self.calendar_rsvp
    }

    /// Whether the **server** performs the scheduling a calendar write implies — sending the
    /// iTIP `REQUEST` to the invitees, the `REPLY` to the organizer, the `CANCEL` on a delete.
    ///
    /// [`calendar_rsvp`](Self::calendar_rsvp) answers *"can this transport express an
    /// answer?"*. This answers *"will anyone be told?"*, and **they are different questions**.
    /// Read this before writing, because `false` means the caller owns the delivery: it must
    /// build the iTIP object and send it as an iMIP message itself (RFC 6047 — see
    /// [`DraftCalendar`](crate::DraftCalendar)), or the organizer never learns the answer
    /// while every local copy says it was sent.
    ///
    /// Per transport:
    ///
    /// - **CalDAV** — **discovered**, not assumed. RFC 4791 is calendar *access*; RFC 6638 adds
    ///   scheduling on top and §2 makes a conforming server advertise the `calendar-auto-schedule`
    ///   token in the `DAV:` header of an `OPTIONS` response. So the adapter asks at connect. Both
    ///   are real: the Stalwart harness advertises it, the SabreDAV one does not (`caldav.md`).
    /// - **Graph** and **Google** — constant `true`; both schedule server-side, with no opt-out a
    ///   client could reach.
    /// - **JMAP** — `true`, but for a different reason: `sendSchedulingMessages` makes it the
    ///   *request's* choice, and the adapter asks on every write. This says the caller does not
    ///   send the iMIP itself, which is what a caller needs to know. Note there is nothing here to
    ///   *detect* — JMAP Calendars leaves scheduling to the implementation and offers no capability
    ///   to probe, so a server that quietly ignores the argument would look identical (`jmap.md`).
    #[must_use]
    pub const fn calendar_scheduling(self) -> bool {
        self.calendar_scheduling
    }

    /// Whether the adapter puts a video meeting on an event and takes one off. Without it, a
    /// create or patch that carries one is refused rather than written without the meeting.
    #[must_use]
    pub const fn conference_writes(self) -> bool {
        self.conference_writes
    }
}

#[cfg(test)]
#[path = "capability_tests.rs"]
mod tests;
