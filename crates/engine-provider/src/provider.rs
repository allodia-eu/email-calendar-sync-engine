//! The [`Provider`] trait: the one seam every adapter implements.

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, ProviderKey},
    mail::{Mailbox, Message, MessageMetadata},
    raw::RawMime,
    sync::{JmapDataType, MailboxWindows, SyncScope, SyncState, SyncWindow, Widening},
};

use crate::{
    CalendarSync, CalendarWrites, ConnectionInfo, Draft, DraftReceipt, EmailStream, HandOver,
    MailEdit, MailEditReceipt, MailboxWrites, MessageReport, ProviderError, ProviderResult,
    ReportReceipt, ScopeSync, SenderIdentity, SenderIdentityId, SharedAccount, SourceStream,
    SubmissionReceipt, error::unsupported, sync::jmap_scope,
};
// Named only by intra-doc links, which rustdoc resolves against this module's scope.
#[allow(unused_imports, reason = "named by intra-doc links only")]
use crate::{
    Capabilities, EmailChunk, IdentityControls, PageToken, PassMode, ReportControls, RsvpControls,
    SharedAccounts,
};

/// A read/sync provider adapter for one account's mail, calendar and submission.
///
/// Each `sync_*` method fetches the changes for one scope since `cursor` (or a
/// first full snapshot when `cursor` is `None`) and returns them as a
/// [`ScopeSync`]. The matching `*_scope` accessor names the [`SyncScope`] the
/// orchestrator claims and applies under, so callers do not hard-code a provider's
/// scope granularity. Adapters own protocol pagination, batching, retries, and
/// quirks; the store owns atomic application.
#[async_trait]
pub trait Provider: CalendarSync + CalendarWrites + MailboxWrites + Send + Sync {
    /// Everything this adapter learned about its connection once it was established:
    /// the data domains it can serve ([`ConnectionInfo::capabilities`]) and the
    /// transport versions the server negotiated.
    ///
    /// The one post-connect seam — callers read facts from it and never switch on
    /// provider kind (`providers.md`). The returned value is a cheap `Copy`, so an
    /// adapter may either store it or compose it per call.
    fn connection_info(&self) -> ConnectionInfo;

    /// The scope the account's mail collections (mailboxes/folders/labels) sync
    /// under. Defaults to the JMAP `(account, Mailbox)` scope; mail providers with
    /// a different granularity (IMAP) override it. A calendar-only provider never
    /// has this consulted (its [`Capabilities::mail`] is false).
    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        jmap_scope(account, JmapDataType::Mailbox)
    }

    /// The scope the account's mail objects sync under. Defaults to the JMAP
    /// `(account, Email)` scope; non-JMAP mail providers override.
    fn email_scope(&self, account: &AccountId) -> SyncScope {
        jmap_scope(account, JmapDataType::Email)
    }

    /// Fetches the account's mail collections since `cursor` (a full snapshot when
    /// `cursor` is `None`).
    ///
    /// Containers are applied before the members that reference them
    /// (`store-and-sync.md` referential apply order), so the orchestrator syncs
    /// this scope before [`Provider::sync_email`]. Mail providers
    /// ([`Capabilities::mail`]) override this; the default rejects, so a
    /// capability-checking caller never relies on it.
    ///
    /// # Errors
    ///
    /// Returns a [`ProviderError`] classified per
    /// [`FailureClass`](engine_core::error::FailureClass): transport/auth/rate-limit/conflict/
    /// invalid-state/needs-resync/permanent.
    async fn sync_mailboxes(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        let _ = (account, cursor);
        Err(unsupported("mail sync"))
    }

    /// The default sync window the **whole-scope** [`Provider::sync_email`]
    /// convenience fetches under, when a caller does not stream with an explicit
    /// one. Defaults to the full history; a provider whose depth is configured at
    /// construction (IMAP `with_since`) overrides it. The streaming path takes its
    /// window explicitly (see [`Provider::stream_email`]), so a host changes depth
    /// per sync without reconnecting.
    fn default_sync_window(&self) -> SyncWindow {
        SyncWindow::full()
    }

    /// Streams one email sync pass since `cursor`, bounded by `window` (the account's window
    /// with any mailbox held further back), as incremental [`EmailChunk`]s — the paged
    /// primitive every mail adapter implements. [`EmailStream`] states the contract: what the
    /// window bounds, the `fetch_batch` and `chunk_size` knobs, and how each chunk's
    /// [`PassMode`] and [`advance_to`](EmailChunk::advance_to) are applied.
    ///
    /// Mail providers ([`Capabilities::mail`]) override this; the default yields a
    /// single classified `Err`, so a capability-checking caller never relies on it.
    fn stream_email<'a>(
        &'a self,
        account: &'a AccountId,
        cursor: Option<&'a SyncState>,
        window: MailboxWindows,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        let _ = (account, cursor, window, fetch_batch, chunk_size);
        crate::stream::unsupported_stream()
    }

    /// Streams what `widening` newly admits for this scope, keeping `cursor`: called after a
    /// delta when the depth the cursor covers ([`Widening::from`]) falls short of the depth asked
    /// ([`Widening::to`]). [`EmailStream`] states the contract ("Widening").
    ///
    /// The default **reopens**: a fresh pass over [`Widening::to`], `stream_email` with no cursor,
    /// or from `cursor` when the widening [`resumes`](Widening::resumes), the cursor then being
    /// that fresh pass's own. It is correct for every adapter; one that fetches only the
    /// [`bands`](Widening::bands) says so with
    /// [`Capabilities::with_band_widening`](crate::Capabilities::with_band_widening).
    fn widen_email<'a>(
        &'a self,
        account: &'a AccountId,
        cursor: &'a SyncState,
        widening: &'a Widening,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        crate::stream::reopen(self, account, cursor, widening, fetch_batch, chunk_size)
    }

    /// Fetches the account's mail objects since `cursor` as a single combined
    /// update (a full snapshot when `cursor` is `None`, or when the provider can
    /// no longer compute a delta — JMAP `cannotCalculateChanges`).
    ///
    /// This default **drains** [`Provider::stream_email`] into one [`ScopeSync`], so
    /// adapters implement only the streaming primitive. Callers that want a
    /// responsive, incrementally-applied sync drive [`Provider::stream_email`]
    /// directly (see `engine-sync`'s streaming loop) rather than this whole-scope
    /// convenience. It fetches under [`Provider::default_sync_window`].
    ///
    /// # Errors
    ///
    /// Returns a [`ProviderError`] classified per
    /// [`FailureClass`](engine_core::error::FailureClass).
    async fn sync_email(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Message>> {
        crate::stream::drain_whole(self, account, cursor).await
    }

    /// Sends `draft`: creates the message and submits it, filing the sent copy.
    ///
    /// Providers advertising [`Capabilities::submission`] override this; the
    /// default rejects, so a caller that checked capabilities first never relies
    /// on it. Submission is outbox-mediated by the caller (a durable pending op
    /// precedes this side effect); this method performs only the provider call.
    ///
    /// **`hand_over` is committed immediately before the first byte that could deliver the
    /// message, and that byte is written only if the commit succeeded** ([`HandOver`]). Whether
    /// an interrupted send is retried or must be confirmed turns on that record, so marking
    /// late can send a message twice, and marking early only asks the user about one that had
    /// not gone. After the commit, an error is a definitive refusal only when the server
    /// answered one; a reply that never came, or a connection lost before it, is
    /// [`ProviderError::needs_confirmation`].
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`]. The default returns
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState).
    async fn submit_email(
        &self,
        account: &AccountId,
        draft: &Draft,
        hand_over: &HandOver<'_>,
    ) -> ProviderResult<SubmissionReceipt> {
        let _ = (account, draft, hand_over);
        Err(unsupported("mail submission"))
    }

    /// Files the sender's copy of an **already-delivered** message, repairing a submission
    /// that came back [`SentCopy::Unfiled`](crate::SentCopy::Unfiled). Sends nothing.
    ///
    /// Only a transport that files the copy as a separate operation implements this
    /// (IMAP/SMTP); one that files it within the send never reports `Unfiled`, so this
    /// default is unreachable from a correct caller. **Implementations must be idempotent**:
    /// it sits behind a button on a message that has already gone out, so it will be pressed
    /// twice — check whether the copy is there before placing another.
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`] when the copy could not be filed; the caller may offer
    /// the retry again. The default returns
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState).
    async fn file_sent_copy(
        &self,
        account: &AccountId,
        draft: &Draft,
    ) -> ProviderResult<ProviderKey> {
        let _ = (account, draft);
        Err(ProviderError::invalid_state(
            "provider files the sent copy as part of the send",
        ))
    }

    /// Stores `draft` in the account's Drafts folder, carrying `metadata`, and answers with
    /// the key of the stored message and what of `metadata` it carries ([`DraftReceipt`]).
    /// `replacing` names the draft this one supersedes: the same composition, saved again.
    /// `metadata` is the whole of what the stored draft should carry, so a re-save without a
    /// keyword takes it off.
    ///
    /// **The returned key is the one to keep, and it need not be `replacing`**: why it moves on
    /// some transports and not on others, and what a replace that fails halfway leaves, is
    /// [`DraftReceipt`]'s to say.
    ///
    /// Providers advertising [`Capabilities::mail_drafts`] override this; the default
    /// rejects, so a capability-checking caller never relies on it. The write is
    /// outbox-mediated by the caller (a durable pending op precedes this side effect);
    /// this method performs only the provider call.
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`]. The default returns
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState).
    async fn put_draft(
        &self,
        account: &AccountId,
        draft: &Draft,
        replacing: Option<&ProviderKey>,
        metadata: &MessageMetadata,
    ) -> ProviderResult<DraftReceipt> {
        let _ = (account, draft, replacing, metadata);
        Err(unsupported("mail drafts"))
    }

    /// Removes a stored draft: the user discarded it, or it has been sent and the copy
    /// in Drafts would otherwise linger.
    ///
    /// **Implementations must treat an absent draft as success.** It sits behind a
    /// retryable op, so it will be called again on a draft the first call removed, and
    /// "no such message" is the state the caller asked for. An adapter that reported it
    /// as a failure would park the op and retry forever.
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`]. The default returns
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState).
    async fn delete_draft(&self, account: &AccountId, draft: &ProviderKey) -> ProviderResult<()> {
        let _ = (account, draft);
        Err(unsupported("mail drafts"))
    }

    /// Applies a [`MailEdit`] to an already-synced message: mark-read/flag (keyword
    /// change), move (folder change, incl. a Trash "delete"), or permanent delete.
    ///
    /// Providers advertising [`Capabilities::mail_writes`] override this; the default
    /// rejects, so a capability-checking caller never relies on it. The write is
    /// outbox-mediated by the caller (a durable pending op precedes this side
    /// effect); this method performs only the provider call.
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`]. A stale target — e.g. an IMAP UID
    /// whose mailbox `UIDVALIDITY` has since changed — is
    /// [`FailureClass::Conflict`](engine_core::error::FailureClass::Conflict)
    /// (re-sync, then retry); the default returns
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState).
    async fn edit_mail(
        &self,
        account: &AccountId,
        edit: &MailEdit,
    ) -> ProviderResult<MailEditReceipt> {
        let _ = (account, edit);
        Err(unsupported("mail writes"))
    }

    /// Fetches the raw RFC 5322 source of an already-synced `message` — the lossless
    /// Tier-3 blob a host fetches on demand to read the body and (later) attachments
    /// (`north-star.md`). Returns the whole message (headers + every part); the
    /// engine extracts displayable text with `engine-mime` and caches the raw in the
    /// store's content-addressed blob area, so one fetch serves the body now and
    /// HTML/attachments later without re-fetching.
    ///
    /// Providers advertising [`Capabilities::message_source`] override this; the
    /// default rejects, so a capability-checking caller never relies on it.
    /// `message` carries everything an adapter needs to address the fetch: its
    /// [`id`](engine_core::mail::Message::id) key (the IMAP `(mailbox, UIDVALIDITY,
    /// UID)`; Graph's and Gmail's message id) and its
    /// [`blob_id`](engine_core::mail::Message::blob_id) (a JMAP download handle).
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`]. A stale target — e.g. an IMAP UID
    /// whose mailbox `UIDVALIDITY` has since changed — is
    /// [`FailureClass::Conflict`](engine_core::error::FailureClass::Conflict)
    /// (re-sync, then retry); the default returns
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState).
    async fn fetch_message_source(
        &self,
        account: &AccountId,
        message: &Message,
    ) -> ProviderResult<RawMime> {
        let _ = (account, message);
        Err(unsupported("message source fetch"))
    }

    /// Fetches the raw sources of `messages`, yielding each as `(index into messages,
    /// result)` as it arrives, in whatever order the transport delivers them. Every index is
    /// yielded exactly once, and a failure is that message's alone unless the transport says
    /// otherwise in the error.
    ///
    /// A transport that can carry several sources in one request overrides this and reports
    /// how many in [`ConnectionInfo::sources_per_request`]. The default fetches them one after
    /// another through [`fetch_message_source`](Self::fetch_message_source).
    fn fetch_message_sources<'a>(
        &'a self,
        account: &'a AccountId,
        messages: &'a [Message],
    ) -> SourceStream<'a> {
        crate::sources::one_at_a_time(self, account, messages)
    }

    /// This adapter as a [`MessageRebuilder`](crate::MessageRebuilder), or `None` (the default).
    fn message_rebuilder(&self) -> Option<&dyn crate::MessageRebuilder> {
        None
    }

    /// Reports `report.target` to the provider as junk, not junk, or phishing.
    ///
    /// A report is not a move: the provider files the message itself, so a caller that
    /// reports must not also move. Providers advertising
    /// [`Capabilities::mail_report`] override this; the default rejects, so a
    /// capability-checking caller never relies on it.
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`].
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState)
    /// for a verdict the transport cannot express (via [`ReportControls::accept`]); a
    /// stale target — an IMAP UID under a changed `UIDVALIDITY` — is
    /// [`FailureClass::Conflict`](engine_core::error::FailureClass::Conflict), so the
    /// caller re-syncs and retries.
    async fn report_message(
        &self,
        account: &AccountId,
        report: &MessageReport,
    ) -> ProviderResult<ReportReceipt> {
        let _ = (account, report);
        Err(unsupported("reporting a message"))
    }

    /// The addresses this account may send as, with the name the server holds for
    /// each.
    ///
    /// A host reads this to fill in its own "your name" field rather than asking
    /// someone to type what the server already knows. Providers advertising
    /// [`Capabilities::sender_identities`] override this; the default rejects, so a
    /// capability-checking caller never relies on it.
    ///
    /// The order is the provider's own and carries no meaning: a caller finds the
    /// account's identity by matching an address, never by taking the first entry.
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`].
    async fn sender_identities(&self, account: &AccountId) -> ProviderResult<Vec<SenderIdentity>> {
        let _ = account;
        Err(unsupported("reading sender identities"))
    }

    /// Changes the display name the server holds for `identity`.
    ///
    /// Returns nothing, because the caller's own copy is what reaches the wire: this
    /// adapter assembles the `From` header (or JMAP `from` object) from the draft, not
    /// from the server's identity. Keeping the server's copy in step is a courtesy to
    /// the account's other clients, and a caller that wants the server's normalization
    /// back reads [`sender_identities`](Self::sender_identities) again.
    ///
    /// Only providers advertising [`IdentityControls::Writable`] override this. A
    /// [`ReadOnly`](IdentityControls::ReadOnly) directory is not a weaker version of
    /// the same thing: the edit belongs to an administrator, so the default rejects
    /// there too.
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`].
    /// [`FailureClass::Permanent`](engine_core::error::FailureClass::Permanent) when the
    /// server refuses the change outright — a JMAP server that does not implement
    /// `Identity/set`, or a token without the scope the settings API needs. Neither is
    /// visible in the capability, which says which door exists and never that it opens
    /// (`crate::identity`).
    async fn set_sender_name(
        &self,
        account: &AccountId,
        identity: &SenderIdentityId,
        name: &str,
    ) -> ProviderResult<()> {
        let _ = (account, identity, name);
        Err(unsupported("changing the sender name"))
    }

    /// Every store this credential can open besides its default one (`crate::shared`): a
    /// fact about the **credential**, like [`connection_info`](Self::connection_info), the same
    /// whichever store this provider is bound to. [`SharedAccounts::Enumerable`] overrides it.
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`]; the default is
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState).
    async fn list_shared_accounts(&self) -> ProviderResult<Vec<SharedAccount>> {
        Err(unsupported("listing shared accounts"))
    }

    /// The store at `address`, if this credential can open it. The default matches
    /// [`list_shared_accounts`](Self::list_shared_accounts) by [`SharedAccount::answers_to`];
    /// an adapter that can only answer by address ([`SharedAccounts::ByAddress`]) overrides it.
    ///
    /// # Errors
    ///
    /// [`FailureClass::Permanent`](engine_core::error::FailureClass::Permanent) when nothing
    /// this credential can open answers to `address` (on some transports including a mailbox
    /// never shared with it: the server will not say which), and
    /// [`FailureClass::InvalidState`](engine_core::error::FailureClass::InvalidState) on an
    /// adapter with no mechanism at all.
    async fn resolve_shared_account(&self, address: &str) -> ProviderResult<SharedAccount> {
        crate::shared::resolve_by_listing(self, address).await
    }

    /// This adapter as a [`MailImporter`](crate::import::MailImporter), or `None` where it
    /// cannot import (the default).
    ///
    /// An adapter that implements `MailImporter` answers `Some(self)`, so a host holding a
    /// `Box<dyn Provider>` reaches import without knowing the adapter. A capability is reached
    /// through an accessor that defaults to `None`, not a flag beside a method that rejects:
    /// the answer and the means to act on it are one value.
    #[cfg(feature = "import")]
    fn mail_importer(&self) -> Option<&dyn crate::import::MailImporter> {
        None
    }

    /// This adapter as a [`Vacation`](crate::Vacation), the account's out-of-office reply, or
    /// `None` where the account has none the adapter can reach (the default), as for
    /// [`mail_importer`](Self::mail_importer). `Some` says the transport has the setting, not
    /// that the credential may use it: [`Vacation`](crate::Vacation) says what a call then
    /// refuses with.
    fn vacation(&self) -> Option<&dyn crate::Vacation> {
        None
    }

    /// This adapter as a [`FreeBusy`](crate::FreeBusy), asking when other people are busy, or
    /// `None` where it cannot ask (the default), as for [`vacation`](Self::vacation).
    fn free_busy(&self) -> Option<&dyn crate::FreeBusy> {
        None
    }

    /// This adapter as [`Rooms`](crate::Rooms), the rooms an account can book, or `None`.
    fn rooms(&self) -> Option<&dyn crate::Rooms> {
        None
    }

    /// This adapter as [`MailRules`](crate::MailRules), the account's mail rules, or `None` where
    /// the account has none the adapter can reach (the default), as for
    /// [`vacation`](Self::vacation): on Graph `Some`, a missing permission showing as a
    /// `Permanent` refusal of the first read; on IMAP `Some` while its service is being probed.
    fn mail_rules(&self) -> Option<&dyn crate::MailRules> {
        None
    }

    /// This adapter as [`MailLabels`](crate::MailLabels), the account's labels, or `None` where
    /// its accounts have none (the default).
    fn mail_labels(&self) -> Option<&dyn crate::MailLabels> {
        None
    }

    /// This adapter as a [`RulesImporter`](crate::import::RulesImporter), importing mail rules and
    /// the out-of-office reply, or `None` where the account has no rules it can write (the
    /// default), as for [`mail_rules`](Self::mail_rules).
    #[cfg(feature = "import")]
    fn rules_importer(&self) -> Option<&dyn crate::import::RulesImporter> {
        None
    }

    /// This adapter as a [`CalendarImporter`](crate::import::CalendarImporter), or `None` where
    /// it cannot import events (the default), as for [`mail_importer`](Self::mail_importer).
    #[cfg(feature = "import")]
    fn calendar_importer(&self) -> Option<&dyn crate::import::CalendarImporter> {
        None
    }

    /// This adapter as a [`CalendarCollections`](crate::CalendarCollections), or `None` where it
    /// cannot create calendars (the default).
    fn calendar_collections(&self) -> Option<&dyn crate::CalendarCollections> {
        None
    }

    /// This adapter as a [`ContactImporter`](crate::import::ContactImporter), or `None`.
    #[cfg(feature = "import")]
    fn contact_importer(&self) -> Option<&dyn crate::import::ContactImporter> {
        None
    }

    /// This adapter as an [`AddressBookCollections`](crate::AddressBookCollections), or `None`.
    fn address_book_collections(&self) -> Option<&dyn crate::AddressBookCollections> {
        None
    }
}
