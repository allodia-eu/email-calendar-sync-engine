//! An adapter that offers its mail as a feed, whose passes are the items a test gives it.

use std::collections::VecDeque;

use engine_core::sync::MailboxWindows;
use engine_provider::{
    Checkpoint, FeedChanges, FeedGuarantee, FeedItem, FeedPass, FeedScope, FeedTuning, MailFeed,
    PassFailure, RAW_STATE_FEED, SyncKind, refuse_mismatch,
};

use super::{before_claim::Hook, *};

/// What one pass says, how it breaks off if it does, and what happens before one of its items.
pub(super) struct Items {
    said: Vec<FeedItem>,
    failure: Option<PassFailure>,
    hook: Option<(usize, Hook)>,
}

impl Items {
    /// `hook` runs to its end before item `n` (0-based) is said.
    pub(super) fn before(self, n: usize, hook: Hook) -> Self {
        let hook = Some((n, hook));
        Self { hook, ..self }
    }
}

/// A pass whose stream ends behind `items`.
pub(super) fn said(items: Vec<FeedItem>) -> Items {
    Items {
        said: items,
        failure: None,
        hook: None,
    }
}

/// A pass whose connection breaks behind `items`.
pub(super) fn broken(items: Vec<FeedItem>) -> Items {
    let error = ProviderError::retryable("connection reset");
    Items {
        failure: Some(PassFailure::Failed(error)),
        ..said(items)
    }
}

type Asked = (Option<SyncState>, MailboxWindows);

pub(super) struct Feeding {
    inner: FakeMail,
    /// What each pass of the feed says, in turn.
    pub(super) passes: Mutex<VecDeque<Items>>,
    /// What each `stream_email` says, in turn: a widening's, or a pass's that is not the feed's.
    pub(super) streams: Mutex<VecDeque<Vec<ProviderResult<EmailChunk>>>>,
    /// The cursor and depth each pass of the feed was asked for.
    pub(super) asked: Mutex<Vec<Asked>>,
    pub(super) guarantee: FeedGuarantee,
    /// The feed version of the scope offered.
    pub(super) version: u16,
}

impl Feeding {
    pub(super) fn new(passes: impl IntoIterator<Item = Items>) -> Self {
        let inbox = mailbox("a", "Inbox", Some(MailboxRole::Inbox));
        Self {
            inner: FakeMail::new(vec![inbox], Vec::new()),
            passes: Mutex::new(passes.into_iter().collect()),
            streams: Mutex::default(),
            asked: Mutex::default(),
            guarantee: FeedGuarantee::EndsExplicitly,
            version: RAW_STATE_FEED,
        }
    }
}

struct Feed<'p>(&'p Feeding, FeedScope);

impl MailFeed for Feed<'_> {
    fn scopes(&self) -> Vec<FeedScope> {
        vec![self.1.clone()]
    }

    fn scope_for(&self, _: &MailboxId) -> Option<FeedScope> {
        Some(self.1.clone())
    }

    fn guarantee(&self) -> FeedGuarantee {
        self.0.guarantee
    }

    fn pass<'a>(
        &'a self,
        scope: &'a FeedScope,
        from: Option<&'a Checkpoint>,
        window: MailboxWindows,
        _: FeedTuning,
    ) -> FeedPass<'a> {
        if let Some(refused) = refuse_mismatch(self, scope, from) {
            return refused;
        }
        let from = from.map(|from| from.state().clone());
        self.0.asked.lock().unwrap().push((from, window));
        let next = self.0.passes.lock().unwrap().pop_front();
        let Items {
            said,
            failure,
            mut hook,
        } = next.expect("a pass");
        FeedPass::new(Box::pin(async_stream::stream! {
            for (n, item) in said.into_iter().enumerate() {
                if let Some((_, hook)) = hook.take_if(|(before, _)| *before == n) {
                    hook.await;
                }
                yield Ok(item);
            }
            if let Some(failure) = failure {
                yield Err(failure);
            }
        }))
    }
}

#[async_trait::async_trait]
impl Provider for Feeding {
    fn connection_info(&self) -> ConnectionInfo {
        self.inner.connection_info()
    }

    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        self.inner.mailbox_scope(account)
    }

    fn email_scope(&self, account: &AccountId) -> SyncScope {
        email_scope(account)
    }

    async fn sync_mailboxes(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        self.inner.sync_mailboxes(account, cursor).await
    }

    fn mail_feed(&self, account: &AccountId) -> Option<Box<dyn MailFeed + '_>> {
        let scope = FeedScope::new(self.email_scope(account), self.version);
        Some(Box::new(Feed(self, scope)))
    }

    fn stream_email<'a>(
        &'a self,
        _: &'a AccountId,
        _: Option<&'a SyncState>,
        _: MailboxWindows,
        _: usize,
        _: usize,
    ) -> EmailStream<'a> {
        let chunks = self.streams.lock().unwrap().pop_front();
        let chunks = chunks.expect("a stream the test foresaw");
        Box::pin(futures_util::stream::iter(chunks))
    }

    async fn edit_mail(&self, _: &AccountId, _: &MailEdit) -> ProviderResult<MailEditReceipt> {
        Err(ProviderError::needs_confirmation("the reply never came"))
    }
}

impl CalendarSync for Feeding {}
impl CalendarWrites for Feeding {}
impl engine_provider::MailboxWrites for Feeding {}

pub(super) fn email_scope(account: &AccountId) -> SyncScope {
    SyncScope::JmapType {
        account: account.clone(),
        data_type: JmapDataType::Email,
    }
}

/// The feed's checkpoint at `state`.
pub(super) fn at(state: &str) -> Checkpoint {
    let scope = FeedScope::new(email_scope(&account()), RAW_STATE_FEED);
    Checkpoint::new(scope, SyncState::new(state))
}

pub(super) fn checkpoint(state: &str) -> FeedItem {
    FeedItem::Checkpoint(at(state))
}

/// `ids` arriving in a delta.
pub(super) fn arrived(ids: &[&str]) -> FeedItem {
    let changes = FeedChanges {
        changed: ids.iter().map(|id| message(id, "a", "Hello")).collect(),
        ..FeedChanges::default()
    };
    FeedItem::Changes(SyncKind::Delta, changes)
}

/// A share of a snapshot of `total`: `ids`, read and present.
pub(super) fn listed(ids: &[&str], total: usize) -> FeedItem {
    let changes = FeedChanges {
        changed: ids.iter().map(|id| message(id, "a", "Hello")).collect(),
        present: ids.iter().map(|id| key(id)).collect(),
        total: Some(total),
        ..FeedChanges::default()
    };
    FeedItem::Changes(SyncKind::Snapshot, changes)
}
