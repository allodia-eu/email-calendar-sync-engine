//! The [`Provider`] implementation: wiring the JMAP session and account ids into
//! the generic mail/calendar read/sync ([`crate::fetch`]) and submission
//! ([`crate::submit`]).
//!
//! Each `sync_*` delegates to a shared container/member fetcher that picks
//! **snapshot** (first sync, or `cannotCalculateChanges` recovery) or **delta**
//! (`Foo/changes` → `Foo/get` over a result back-reference). Method execution goes
//! through the [`Executor`](crate::executor::Executor) seam so the orchestration is unit-tested
//! offline against captured Stalwart response documents; the live
//! [`JmapClient`](crate::JmapClient) is the production executor. The adapter handle itself, and
//! the helpers every capability module shares, are in `crate::adapter`.

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::{Mailbox, Message},
    raw::RawMime,
    sync::{JmapDataType, MailboxWindows, SyncScope, SyncState, Widening},
};
use engine_provider::{
    ConnectionInfo, Draft, EmailChunk, EmailStream, HandOver, MailFeed, MessageReport, PassMode,
    Provider, ProviderResult, ReportReceipt, ScopeSync, SenderIdentity, SenderIdentityId,
    SharedAccount, SourceStream, SubmissionReceipt, SyncKind, split_page,
};
use serde_json::json;

use crate::{
    JmapProvider,
    email_window::email_filter,
    fetch,
    fetch::{MemberFetch, UpdatedAsState},
    fetch_scope,
    mail::{
        EMAIL_STATE_PROPERTIES, email_properties, mailbox_from_json, message_from_json,
        state_from_json,
    },
    request::capability,
};

#[async_trait]
impl Provider for JmapProvider {
    /// The session's advertised capabilities plus the versions the transport
    /// negotiated. The TLS version is `None` against a plaintext `http://` endpoint,
    /// which is what the harness serves (`docs/agent-guidance/tls.md`).
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo {
            http_version: self.executor.http_version(),
            tls_version: self.executor.tls_version(),
            // The server named this in its session; nothing here needs to guess it.
            ..ConnectionInfo::new(self.capabilities)
                .with_concurrent_fetches(self.executor.session().limits().max_concurrent_requests)
                .with_sources_per_request(if self.executor.session().blob_get() {
                    crate::blob_batch::SOURCES_PER_REQUEST
                } else {
                    1
                })
        }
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
        let account = self.mail_account()?;
        let fetch = MemberFetch {
            executor: self.executor.as_ref(),
            account: &account,
            using: &[capability::CORE, capability::MAIL],
            type_name: "Mailbox",
            properties: None,
        };
        Ok(fetch_scope::member_sync(&fetch, cursor, mailbox_from_json).await?)
    }

    fn stream_email<'a>(
        &'a self,
        _account: &'a AccountId,
        cursor: Option<&'a SyncState>,
        window: MailboxWindows,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        // Newest-first, so a fresh sync surfaces recent mail before it finishes.
        let sort = json!([{ "property": "receivedAt", "isAscending": false }]);
        let filter = email_filter(&window);
        // A band in progress rides beside the `Email` state; the delta runs from the state.
        let (cursor, band) = cursor.map(crate::email_band::split).unzip();
        let band = band.flatten();
        Box::pin(async_stream::try_stream! {
            let account = self.mail_account()?;
            let fetch = MemberFetch {
                executor: self.executor.as_ref(),
                account: &account,
                using: &[capability::CORE, capability::MAIL],
                type_name: "Email",
                properties: Some(email_properties(self.message_detail)),
            };
            // The JMAP round trip is atomic, so each page is fetched whole and
            // re-chunked for incremental commit; intermediate chunks hold the cursor
            // and a final marker advances it (JMAP is not cheaply resumable mid-pass).
            let mut pass =
                fetch::MemberPass::new(&fetch, sort, filter, fetch_batch, cursor.as_ref());
            let updated = UpdatedAsState {
                properties: EMAIL_STATE_PROPERTIES,
                normalize: state_from_json,
            };
            let mut mode: Option<PassMode> = None;
            let mut total: Option<usize> = None;
            let (final_cursor, cut_short) = loop {
                let page = pass.next(message_from_json, &updated).await?;
                total = page.total.or(total);
                // Decide the pass mode once, from the first page: a snapshot (first sync or
                // `cannotCalculateChanges`) reconciles, its present set tombstoning absent
                // rows; a delta is additive.
                let pass_mode = *mode.get_or_insert(match page.kind {
                    SyncKind::Snapshot => PassMode::Reconcile,
                    SyncKind::Delta => PassMode::Additive,
                });
                for chunk in split_page(
                    pass_mode,
                    page.changed,
                    page.patched,
                    page.removed,
                    page.present,
                    total,
                    chunk_size,
                ) {
                    yield chunk;
                }
                if let Some(cursor) = page.next_cursor {
                    break (cursor, page.cut_short);
                }
            };
            // The final marker carries the cursor (and, for reconcile, tombstones
            // against the accumulated present set).
            yield match mode.unwrap_or(PassMode::Additive) {
                // A delta tombstones nothing, so a band in progress continues after it; a
                // snapshot may have tombstoned what the band stored, and starts it over.
                PassMode::Additive => {
                    let final_cursor = crate::email_band::carried(final_cursor, band.as_ref());
                    let last = EmailChunk::additive(Vec::new(), Vec::new(), total, final_cursor);
                    if cut_short { last.with_cut_short() } else { last }
                }
                PassMode::Reconcile => {
                    EmailChunk::reconcile_last(Vec::new(), Vec::new(), total, final_cursor)
                }
            };
        })
    }

    /// Its mail as a feed that says how each pass ended (`crate::feed`), where the session has
    /// mail.
    fn mail_feed(&self, account: &AccountId) -> Option<Box<dyn MailFeed + '_>> {
        let feed = crate::feed::JmapFeed::of(self, account)?;
        Some(Box::new(feed))
    }

    /// Walks only the bands the widening adds, keeping the `Email` state (`crate::email_band`).
    fn widen_email<'a>(
        &'a self,
        _account: &'a AccountId,
        cursor: &'a SyncState,
        widening: &'a Widening,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        self.band_stream(cursor, widening, fetch_batch, chunk_size)
    }

    // `put_event` is deliberately **not** implemented: replacing a whole stored document is
    // the verb of a document-oriented transport, and JMAP has none — a JSCalendar object is
    // not a file the client owns the bytes of, and `/set` `update` is already a patch. It
    // stays at the trait's rejecting default even though this adapter advertises
    // `calendar_writes`, because that capability covers the neutral create/patch/delete
    // spine, not the escape hatch (`engine_provider::EventWrite`).

    async fn put_draft(
        &self,
        _account: &AccountId,
        draft: &engine_provider::Draft,
        replacing: Option<&engine_core::ids::ProviderKey>,
        metadata: &engine_core::mail::MessageMetadata,
    ) -> ProviderResult<engine_provider::DraftReceipt> {
        // One `Email/set` creates the new copy before it destroys the old (`crate::drafts`).
        let (account, executor) = (self.mail_account()?, self.executor.as_ref());
        Ok(crate::drafts::put_draft(executor, &account, draft, replacing, metadata).await?)
    }

    async fn delete_draft(
        &self,
        _account: &AccountId,
        draft: &engine_core::ids::ProviderKey,
    ) -> ProviderResult<()> {
        let account = self.mail_account()?;
        Ok(crate::drafts::delete_draft(self.executor.as_ref(), &account, draft).await?)
    }

    async fn edit_mail(
        &self,
        _account: &AccountId,
        edit: &engine_provider::MailEdit,
    ) -> ProviderResult<engine_provider::MailEditReceipt> {
        // All three edits (keyword patch / mailboxIds move / destroy) fold onto one
        // `Email/set`; the target's JMAP id is account-global, so the receipt key is
        // unchanged and the next sync reconciles membership (`crate::mutate`).
        let account = self.mail_account()?;
        Ok(crate::mutate::edit_mail(self.executor.as_ref(), &account, edit).await?)
    }

    async fn fetch_message_source(
        &self,
        _account: &AccountId,
        message: &Message,
    ) -> ProviderResult<RawMime> {
        // The message's raw RFC 5322 source is downloaded from the session's
        // `downloadUrl` blob template using the message's synced `blobId`; one
        // credential (the connected client) backs the fetch, like every other call.
        Ok(crate::blob::message_source(self.executor.as_ref(), message).await?)
    }

    /// Many messages' sources in as few `Blob/get` calls as the batch allows, where the mail
    /// account answers the blob extension (RFC 9404, `crate::blob_batch`); one download per
    /// message otherwise.
    fn fetch_message_sources<'a>(
        &'a self,
        account: &'a AccountId,
        messages: &'a [Message],
    ) -> SourceStream<'a> {
        if self.executor.session().blob_get() {
            crate::blob_batch::fetch_batch(self.executor.as_ref(), messages)
        } else {
            engine_provider::one_at_a_time(self, account, messages)
        }
    }

    /// Sends `draft` — refusing outright if it carries an iTIP scheduling object, which
    /// this transport cannot express
    /// (`crate::submit_body::reject_unsendable_calendar`). Checked here, at the capability
    /// boundary, so nothing is uploaded or created before the refusal.
    async fn submit_email(
        &self,
        _account: &AccountId,
        draft: &Draft,
        hand_over: &HandOver<'_>,
    ) -> ProviderResult<SubmissionReceipt> {
        crate::submit_body::reject_unsendable_calendar(draft)?;
        let mail_account = self.executor.session().mail_account_id()?.to_string();
        let submission_account = self.executor.session().submission_account_id()?.to_string();
        Ok(crate::submit::send(
            self.executor.as_ref(),
            &mail_account,
            &submission_account,
            draft,
            hand_over,
        )
        .await?)
    }

    async fn sender_identities(&self, _acct: &AccountId) -> ProviderResult<Vec<SenderIdentity>> {
        let account = self.executor.session().submission_account_id()?.to_string();
        Ok(crate::identity::list(self.executor.as_ref(), &account).await?)
    }

    async fn set_sender_name(
        &self,
        _acct: &AccountId,
        identity: &SenderIdentityId,
        name: &str,
    ) -> ProviderResult<()> {
        let account = self.executor.session().submission_account_id()?.to_string();
        let executor = self.executor.as_ref();
        Ok(crate::identity::set_name(executor, &account, identity, name).await?)
    }

    /// The session's shared accounts, each asked what it holds (`crate::shared`).
    async fn list_shared_accounts(&self) -> ProviderResult<Vec<SharedAccount>> {
        Ok(crate::shared::list(self.executor.as_ref()).await?)
    }

    /// JMAP imports by `Email/import` (`crate::import`) into an account that takes mail writes
    /// and blobs (an upload URL, or the blob extension), so a host holding this adapter as a
    /// `dyn Provider` reaches it without knowing the adapter. An account that takes no blob has
    /// no way to send a message's bytes, so it imports nothing.
    #[cfg(feature = "import")]
    fn mail_importer(&self) -> Option<&dyn engine_provider::import::MailImporter> {
        let session = self.executor.session();
        (self.capabilities.mail_writes() && crate::import::takes_blobs(session)).then_some(self)
    }

    /// The account's out-of-office reply (`crate::vacation`), where the session gives this
    /// client an account with `urn:ietf:params:jmap:vacationresponse`: not on a read-only share,
    /// which lists none.
    fn vacation(&self) -> Option<&dyn engine_provider::Vacation> {
        crate::vacation::reachable(self.executor.session()).then_some(self)
    }

    /// When other people are busy (`crate::free_busy`), where the session gives this client an
    /// account with `urn:ietf:params:jmap:principals:availability`.
    fn free_busy(&self) -> Option<&dyn engine_provider::FreeBusy> {
        crate::free_busy::reachable(self.executor.session()).then_some(self)
    }

    /// The rooms the account can see (`crate::principals`), where the session lists
    /// `urn:ietf:params:jmap:principals`.
    fn rooms(&self) -> Option<&dyn engine_provider::Rooms> {
        crate::principals::reachable(self.executor.session()).then_some(self)
    }

    /// The account's mail rules (`crate::rules`), where the session gives this client an account
    /// with `urn:ietf:params:jmap:sieve`.
    fn mail_rules(&self) -> Option<&dyn engine_provider::MailRules> {
        crate::rules::reachable(self.executor.session()).then_some(self)
    }

    /// The account's labels (`crate::keyword_labels`): the keywords its messages carry.
    fn mail_labels(&self) -> Option<&dyn engine_provider::MailLabels> {
        Some(self)
    }

    /// Mail rules and the reply imported (`crate::import::rules`) where the account has rules:
    /// the reply's half answers for itself where it has none.
    #[cfg(feature = "import")]
    fn rules_importer(&self) -> Option<&dyn engine_provider::import::RulesImporter> {
        crate::rules::reachable(self.executor.session()).then_some(self)
    }

    async fn report_message(
        &self,
        _account: &AccountId,
        report: &MessageReport,
    ) -> ProviderResult<ReportReceipt> {
        // Refuse a verdict this session did not advertise rather than filing it as
        // something else — the shared rule, so the adapter cannot drop what it claims.
        if let Some(controls) = self.connection_info().capabilities.mail_report() {
            controls.accept(report)?;
        }
        let account = self.mail_account()?;
        Ok(crate::report::report_message(self.executor.as_ref(), &account, report).await?)
    }
}

#[cfg(test)]
#[path = "provider_test_support.rs"]
pub(crate) mod provider_test_support;

#[cfg(test)]
#[path = "bounded_server.rs"]
pub(crate) mod bounded_server;

#[cfg(test)]
#[path = "event_fetch_tests.rs"]
mod event_fetch_tests;

#[cfg(test)]
#[path = "fetch_scope_tests.rs"]
mod fetch_scope_tests;

#[cfg(test)]
#[path = "unreadable_state_tests.rs"]
mod unreadable_state_tests;

#[cfg(test)]
#[path = "walk_tests.rs"]
mod walk_tests;

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "provider_write_tests.rs"]
mod write_tests;

#[cfg(test)]
#[path = "calendar_write_support.rs"]
mod calendar_write_support;

#[cfg(test)]
#[path = "calendar_recurrence_tests.rs"]
mod calendar_recurrence_tests;

#[cfg(test)]
#[path = "calendar_write_tests.rs"]
mod calendar_write_tests;

#[cfg(test)]
#[path = "calendar_invite_tests.rs"]
mod calendar_invite_tests;

#[cfg(test)]
#[path = "report_provider_tests.rs"]
mod report_provider_tests;

#[cfg(test)]
#[path = "shared_tests.rs"]
mod shared_tests;

#[cfg(test)]
#[path = "message_detail_tests.rs"]
mod message_detail_tests;

#[cfg(test)]
#[path = "identity_tests.rs"]
mod identity_tests;

#[cfg(test)]
#[path = "calendar_patch_tests.rs"]
mod calendar_patch_tests;

#[cfg(test)]
#[path = "calendar_series_shift_tests.rs"]
mod calendar_series_shift_tests;

#[cfg(test)]
#[path = "contact_tests.rs"]
mod contact_tests;

#[cfg(test)]
#[path = "contact_shape_tests.rs"]
mod contact_shape_tests;
