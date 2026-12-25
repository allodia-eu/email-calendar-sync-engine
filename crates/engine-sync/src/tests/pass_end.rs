//! When a pass may speak for the mail it did not report: at its end, and at no chunk before it.
//!
//! A change whose answer was lost stays shown until the server says what it holds, and a pass that
//! ends with nothing to report for the message says that the server never made it.

use engine_provider::EmailChunk;

use super::*;
use crate::queue_mail_edit;

/// A folder whose passes stream the chunks they are given, in turn, and whose edits are never
/// answered.
pub(super) struct Scripted {
    inner: FakeMail,
    passes: Mutex<Vec<Vec<ProviderResult<EmailChunk>>>>,
}

impl Scripted {
    pub(super) fn of(passes: Vec<Vec<ProviderResult<EmailChunk>>>) -> Self {
        let inbox = mailbox("a", "Inbox", Some(MailboxRole::Inbox));
        Self {
            inner: FakeMail::new(vec![inbox], Vec::new()),
            passes: Mutex::new(passes),
        }
    }
}

#[async_trait::async_trait]
impl Provider for Scripted {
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
        self.inner.sync_mailboxes(account, cursor).await
    }

    fn stream_email<'a>(
        &'a self,
        _account: &'a AccountId,
        _cursor: Option<&'a SyncState>,
        _window: engine_core::sync::MailboxWindows,
        _fetch_batch: usize,
        _chunk_size: usize,
    ) -> EmailStream<'a> {
        let chunks = self.passes.lock().unwrap().remove(0);
        Box::pin(futures_util::stream::iter(chunks))
    }

    async fn edit_mail(
        &self,
        _account: &AccountId,
        _edit: &MailEdit,
    ) -> ProviderResult<MailEditReceipt> {
        Err(ProviderError::needs_confirmation("the reply never came"))
    }
}

impl CalendarSync for Scripted {}
impl CalendarWrites for Scripted {}
impl engine_provider::MailboxWrites for Scripted {}

fn reported(id: &str, checkpoint: &str) -> EmailChunk {
    let changed = vec![message(id, "a", "Hello")];
    EmailChunk::additive(changed, Vec::new(), None, SyncState::new(checkpoint))
}

/// Whether `m2`, flagged with the answer lost, still shows flagged after a pass of `chunks`.
async fn flagged_after(chunks: Vec<ProviderResult<EmailChunk>>) -> bool {
    let clock = clock();
    let store = SqliteStore::open_in_memory(clock.clone()).unwrap();
    let provider = Scripted::of(vec![
        vec![Ok(reported("m1", "1")), Ok(reported("m2", "2"))],
        chunks,
    ]);
    let sync = async || {
        sync_mail(
            core::slice::from_ref(&provider),
            &store,
            &account(),
            worker(),
            Duration::from_mins(1),
            StreamTuning::new(0, 0),
            &IgnoreCommits,
        )
        .await
    };
    sync().await;
    let flag = MailEdit::set_flagged(key("m2"), true);
    queue_mail_edit(&store, &account(), "flag", &flag)
        .await
        .unwrap();
    drain_outbox(
        &provider,
        &store,
        &account(),
        worker(),
        Duration::from_mins(1),
    )
    .await
    .unwrap();
    clock.advance(Duration::from_secs(5));

    sync().await;
    let keys = [key("m2")];
    let rows = store
        .list_mail(&[account()], engine_store::MailSelector::Keys(&keys), 1)
        .await
        .unwrap();
    rows[0].mail.flags.flagged()
}

#[tokio::test]
async fn a_pass_that_breaks_off_says_nothing_about_the_mail_it_did_not_reach() {
    let broken = vec![
        Ok(reported("m1", "3")),
        Err(ProviderError::retryable("connection reset")),
    ];
    assert!(flagged_after(broken).await);
}

#[tokio::test]
async fn a_pass_cut_short_says_nothing_about_the_mail_it_did_not_reach() {
    assert!(flagged_after(vec![Ok(reported("m1", "3").with_cut_short())]).await);
}

#[tokio::test]
async fn a_pass_that_ends_speaks_for_what_it_did_not_report() {
    assert!(!flagged_after(vec![Ok(reported("m1", "3"))]).await);
    assert!(
        !flagged_after(Vec::new()).await,
        "a folder with no news at all ends its pass too"
    );
}

/// A snapshot in parts speaks for all of the mail with its last part, not with its first.
#[tokio::test]
async fn a_snapshot_speaks_at_its_last_part() {
    let page = EmailChunk::reconcile_page(vec![message("m1", "a", "Hello")], vec![key("m1")], None);
    let broken = vec![
        Ok(page.clone()),
        Err(ProviderError::retryable("connection reset")),
    ];
    assert!(flagged_after(broken).await);

    let unflagged = vec![message("m2", "a", "Hello")];
    let last = EmailChunk::reconcile_last(unflagged, vec![key("m2")], None, SyncState::new("9"));
    assert!(!flagged_after(vec![Ok(page), Ok(last)]).await);
}
