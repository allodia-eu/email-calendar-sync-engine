//! End-to-end facade tests: a host opens an `Engine` and syncs an account's mail
//! and calendar through a `Provider`, exactly as a real host would.
//!
//! The fake is **cursor-aware** — a full snapshot on the first sync of a scope, a
//! delta once a cursor exists — so the tests can assert real sync semantics from
//! the returned reports (search over the synced data is exercised too):
//! a snapshot upserts, a resync from a *persisted* cursor is an empty delta, and a
//! delta that drops a key tombstones it. Failures surface as `ApiError`, and two
//! concurrent syncs of one scope resolve to `ApiError::Busy`, not corruption.
//!
//! The cases live in the `sync/` submodules declared below; this binary holds the
//! shared providers, fixtures, and helpers they reach via `super::`.

use core::num::NonZeroU32;

use engine_api::{AccountId, Horizon};
use engine_core::{
    calendar::{Calendar, Event, Frequency, Recurrence, RecurrenceBound, RecurrenceRule},
    ids::{CalendarId, EventId, MailboxId, MessageId, MessageIdHeader, ProviderKey, Uid},
    mail::{EmailAddress, Keyword, MailStateChange, Mailbox, MailboxRole, Message, SystemKeyword},
    membership::Memberships,
    sync::{JmapDataType, SyncScope, SyncState, SyncUpdate, SyncWindow},
    time::{CalendarDateTime, LocalDateTime},
};
use engine_provider::{
    CalendarListing, CalendarSync, CalendarWrites, Capabilities, ConnectionInfo, Draft, EmailChunk,
    EmailStream, MailEdit, MessageReport, Provider, ProviderError, ProviderResult, ReportControls,
    ReportEvidence, ReportVerdict, ReportVerdicts, ScopeSync, SubmissionReceipt,
};
use tokio::sync::oneshot;

#[path = "sync/fixtures.rs"]
mod fixtures;
use fixtures::*;

#[path = "sync/arrival.rs"]
mod arrival;
#[path = "sync/drafts.rs"]
mod drafts;
#[path = "sync/expansion.rs"]
mod expansion;
#[path = "sync/folder_scopes.rs"]
mod folder_scopes;
#[path = "sync/interrupted.rs"]
mod interrupted;
#[path = "sync/labels.rs"]
mod labels;
#[path = "sync/mail_list_ordered.rs"]
mod mail_list_ordered;
#[path = "sync/mailbox_counts.rs"]
mod mailbox_counts;
#[path = "sync/mailbox_window.rs"]
mod mailbox_window;
#[path = "sync/mailbox_windows.rs"]
mod mailbox_windows;
#[path = "sync/pruned_meanwhile.rs"]
mod pruned_meanwhile;
#[path = "sync/reach.rs"]
mod reach;
#[path = "sync/reads.rs"]
mod reads;
#[path = "sync/store_lifecycle.rs"]
mod store_lifecycle;
#[path = "sync/submitting.rs"]
mod submitting;
use submitting::SubmittingProvider;
#[path = "sync/sync_lifecycle.rs"]
mod sync_lifecycle;
#[path = "sync/threading.rs"]
mod threading;
#[path = "sync/writes.rs"]
mod writes;

/// A minimal in-memory JMAP-shaped provider: a full snapshot on the first sync of a
/// scope (cursor `None`) and a delta afterwards. Configurable to fail its container
/// (mailbox/calendar) fetch, and to drop mail keys on a cursored resync.
struct FakeProvider {
    caps: Capabilities,
    mailboxes: Vec<Mailbox>,
    messages: Vec<Message>,
    calendars: Vec<Calendar>,
    events: Vec<Event>,
    fail: bool,
    removed_on_resync: Vec<ProviderKey>,
    added_on_resync: Vec<Message>,
    state_on_resync: Vec<MailStateChange>,
    /// Whether a snapshot holds only what the window admits, as a server's own filter would;
    /// otherwise it holds every message, so a test can see the engine take it as it is.
    windowed: bool,
    /// The labels the account lists, where it keeps a list (`sync/labels.rs`).
    listed_labels: Option<std::sync::Mutex<Vec<engine_core::mail::Label>>>,
}

impl FakeProvider {
    fn new() -> Self {
        Self {
            caps: Capabilities::none().with_mail().with_calendars(),
            mailboxes: vec![
                mailbox("a", "Inbox", Some(MailboxRole::Inbox)),
                mailbox("h", "Archive", None),
            ],
            messages: vec![
                message("m1", "a", "Quarterly report"),
                message("m2", "a", "Lunch plans"),
            ],
            calendars: vec![calendar("work", "Work")],
            events: vec![event("evt-1", "uid-1@h", "work")],
            fail: false,
            removed_on_resync: Vec::new(),
            added_on_resync: Vec::new(),
            state_on_resync: Vec::new(),
            windowed: false,
            listed_labels: None,
        }
    }

    fn failing() -> Self {
        Self {
            fail: true,
            ..Self::new()
        }
    }

    /// On the next cursored resync, the email scope's delta drops `keys`.
    fn removing_on_resync(mut self, keys: Vec<ProviderKey>) -> Self {
        self.removed_on_resync = keys;
        self
    }

    /// On the next cursored resync, the email scope's delta adds `messages` — new mail
    /// arriving after the first sync already stored (and threaded) the rest.
    fn adding_on_resync(mut self, messages: Vec<Message>) -> Self {
        self.added_on_resync = messages;
        self
    }

    /// On the next cursored resync, the email scope reports these keyword-only changes — the
    /// shape a mark-read arrives in, carrying no object at all.
    fn changing_state_on_resync(mut self, changes: Vec<MailStateChange>) -> Self {
        self.state_on_resync = changes;
        self
    }

    /// An IMAP-shaped provider: messages carry threading headers but no thread id, so
    /// the engine must derive one. `t2` replies to `t1` (shared id); `t3` is separate.
    fn threaded() -> Self {
        Self {
            messages: vec![
                threaded_message("t1", "a", "a@h", &[]),
                threaded_message("t2", "a", "b@h", &["a@h"]),
                threaded_message("t3", "a", "c@h", &[]),
            ],
            ..Self::new()
        }
    }
}

#[async_trait::async_trait]
impl Provider for FakeProvider {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(self.caps)
    }

    fn mail_labels(&self) -> Option<&dyn engine_provider::MailLabels> {
        self.listed_labels.as_ref().map(|_| self as _)
    }

    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::JmapType {
            account: account.clone(),
            data_type: JmapDataType::Mailbox,
        }
    }

    fn email_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::JmapType {
            account: account.clone(),
            data_type: JmapDataType::Email,
        }
    }

    async fn sync_mailboxes(
        &self,
        _account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        if self.fail {
            return Err(ProviderError::retryable("provider is offline"));
        }
        if cursor.is_some() {
            return Ok(ScopeSync::new(
                SyncUpdate::delta(Vec::new(), Vec::new()),
                SyncState::new("mbox-2"),
            ));
        }
        let present = self.mailboxes.iter().map(|m| m.id.key().clone()).collect();
        Ok(ScopeSync::new(
            SyncUpdate::snapshot(self.mailboxes.clone(), present),
            SyncState::new("mbox-1"),
        ))
    }

    fn stream_email<'a>(
        &'a self,
        _account: &'a AccountId,
        cursor: Option<&'a SyncState>,
        window: engine_core::sync::MailboxWindows,
        _fetch_batch: usize,
        _chunk_size: usize,
    ) -> EmailStream<'a> {
        // A cursored resync is an additive delta that adds and drops the configured
        // messages/keys; a first sync (no cursor) is a reconciling snapshot carrying
        // `present`, so the drain tombstones anything the server dropped.
        let chunk = if cursor.is_some() {
            EmailChunk::additive(
                self.added_on_resync.clone(),
                self.removed_on_resync.clone(),
                None,
                SyncState::new("email-2"),
            )
            .with_patched(self.state_on_resync.clone())
        } else {
            let messages: Vec<Message> = self
                .messages
                .iter()
                .filter(|m| !self.windowed || window.admits(m.mailboxes.iter(), m.received_at))
                .cloned()
                .collect();
            let present: Vec<ProviderKey> = messages.iter().map(|m| m.id.key().clone()).collect();
            let total = messages.len();
            EmailChunk::reconcile_last(messages, present, Some(total), SyncState::new("email-1"))
        };
        Box::pin(futures_util::stream::iter(vec![Ok(chunk)]))
    }
}

#[async_trait::async_trait]
impl CalendarSync for FakeProvider {
    async fn sync_calendars(
        &self,
        _account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<CalendarListing> {
        if self.fail {
            return Err(ProviderError::retryable("provider is offline"));
        }
        if cursor.is_some() {
            return Ok(ScopeSync::new(
                SyncUpdate::delta(Vec::new(), Vec::new()),
                SyncState::new("cal-2"),
            )
            .into());
        }
        let present = self.calendars.iter().map(|c| c.id.key().clone()).collect();
        Ok(ScopeSync::new(
            SyncUpdate::snapshot(self.calendars.clone(), present),
            SyncState::new("cal-1"),
        )
        .into())
    }

    async fn sync_events(
        &self,
        _account: &AccountId,
        _calendar: &CalendarId,
        cursor: Option<&SyncState>,
        _window: engine_core::time::Horizon,
    ) -> ProviderResult<ScopeSync<Event>> {
        if cursor.is_some() {
            return Ok(ScopeSync::new(
                SyncUpdate::delta(Vec::new(), Vec::new()),
                SyncState::new("evt-cursor-2"),
            ));
        }
        let present = self.events.iter().map(|e| e.id.key().clone()).collect();
        Ok(ScopeSync::new(
            SyncUpdate::snapshot(self.events.clone(), present),
            SyncState::new("evt-cursor-1"),
        ))
    }
}

impl engine_provider::MailboxWrites for FakeProvider {}
impl CalendarWrites for FakeProvider {}

/// Wraps a [`FakeProvider`] and, inside `sync_mailboxes` (i.e. while the mailbox
/// scope's lease is held), signals `on_claim` then blocks on `until_release` — so a
/// test can deterministically hold a live lease while a second sync races for it.
struct GateProvider {
    inner: FakeProvider,
    on_claim: std::sync::Mutex<Option<oneshot::Sender<()>>>,
    until_release: std::sync::Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl Provider for GateProvider {
    fn connection_info(&self) -> ConnectionInfo {
        self.inner.connection_info()
    }

    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        self.inner.mailbox_scope(account)
    }

    fn email_scope(&self, account: &AccountId) -> SyncScope {
        self.inner.email_scope(account)
    }

    async fn sync_mailboxes(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        // The lease is claimed and held by the time the fetch runs: announce it, then
        // park here (still holding it) until the racer has had its turn. Guards are
        // dropped before the await so the future stays `Send`.
        if let Some(tx) = self.on_claim.lock().expect("gate mutex").take() {
            let _ = tx.send(());
        }
        let release = self.until_release.lock().expect("gate mutex").take();
        if let Some(rx) = release {
            let _ = rx.await;
        }
        self.inner.sync_mailboxes(account, cursor).await
    }

    fn stream_email<'a>(
        &'a self,
        account: &'a AccountId,
        cursor: Option<&'a SyncState>,
        window: engine_core::sync::MailboxWindows,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        self.inner
            .stream_email(account, cursor, window, fetch_batch, chunk_size)
    }
}

impl CalendarSync for GateProvider {}

impl engine_provider::MailboxWrites for GateProvider {}
impl CalendarWrites for GateProvider {}

/// A provider that reports every verdict but acknowledges none — the JMAP/IMAP shape.
fn report_controls() -> ReportControls {
    ReportControls {
        verdicts: ReportVerdicts::without_phishing(),
        evidence: ReportEvidence::Convention,
    }
}

/// A mail provider whose snapshot drops the second message once `dropped` is set —
/// modeling a server-side removal (a move or expunge) that an IMAP-style delta cannot
/// report, so only a re-snapshot (after the cursor is cleared) reconciles it.
struct ReconcilingProvider {
    caps: Capabilities,
    dropped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl Provider for ReconcilingProvider {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(self.caps)
    }

    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::JmapType {
            account: account.clone(),
            data_type: JmapDataType::Mailbox,
        }
    }

    fn email_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::JmapType {
            account: account.clone(),
            data_type: JmapDataType::Email,
        }
    }

    async fn sync_mailboxes(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        let inbox = mailbox("a", "Inbox", Some(MailboxRole::Inbox));
        let present = [inbox.id.key().clone()].into_iter().collect();
        Ok(ScopeSync::new(
            SyncUpdate::snapshot(vec![inbox], present),
            SyncState::new("mbox-1"),
        ))
    }

    fn stream_email<'a>(
        &'a self,
        _account: &'a AccountId,
        cursor: Option<&'a SyncState>,
        _window: engine_core::sync::MailboxWindows,
        _fetch_batch: usize,
        _chunk_size: usize,
    ) -> EmailStream<'a> {
        // A cursor present → additive delta with no removals (the IMAP-no-CONDSTORE
        // baseline), so a plain resync never reconciles — only a re-snapshot does.
        let chunk = if cursor.is_some() {
            EmailChunk::additive(Vec::new(), Vec::new(), None, SyncState::new("email-2"))
        } else {
            // A snapshot: m2 is gone once the server "removed" it.
            let mut messages = vec![message("m1", "a", "First")];
            if !self.dropped.load(std::sync::atomic::Ordering::SeqCst) {
                messages.push(message("m2", "a", "Second"));
            }
            let present: Vec<ProviderKey> = messages.iter().map(|m| m.id.key().clone()).collect();
            let total = Some(messages.len());
            EmailChunk::reconcile_last(messages, present, total, SyncState::new("email-1"))
        };
        Box::pin(futures_util::stream::iter(vec![Ok(chunk)]))
    }
}

impl CalendarSync for ReconcilingProvider {}

impl engine_provider::MailboxWrites for ReconcilingProvider {}
impl CalendarWrites for ReconcilingProvider {}
