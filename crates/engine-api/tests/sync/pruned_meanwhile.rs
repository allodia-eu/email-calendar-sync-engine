//! A prune while a sync of the same mail runs.

use std::sync::{Arc, Mutex};

use engine_api::{CalendarDate, Engine, MailboxWindows, Rest, SourceCoverage};
use futures_util::StreamExt;

use super::{mailbox_windows::keys, *};

/// Prunes `engine` once, when a pass has read a chunk and not yet stored it.
struct PrunedMeanwhile {
    inner: FakeProvider,
    engine: Arc<Engine>,
    /// After how many more chunks, and to what.
    prune: Mutex<Option<(usize, MailboxWindows)>>,
    /// The floor of each pass's window, by day; `None` for the whole history.
    asked: Mutex<Vec<Option<String>>>,
}

impl engine_provider::MailboxWrites for PrunedMeanwhile {}

#[async_trait::async_trait]
impl Provider for PrunedMeanwhile {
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
        account: &'a AccountId,
        cursor: Option<&'a SyncState>,
        window: MailboxWindows,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        let floor = window.account().floor().map(|floor| floor.to_string());
        self.asked.lock().unwrap().push(floor);
        let read = if cursor.is_none() {
            // The first pass gives its older mail in a page of its own, with no cursor yet.
            let mut mail = self.inner.messages.clone();
            mail.retain(|m| window.admits(m.mailboxes.iter(), m.received_at));
            let keys = |mail: &[Message]| mail.iter().map(|m| m.id.key().clone()).collect();
            let (total, last) = (Some(mail.len()), mail.split_off(mail.len() - 1));
            let page = EmailChunk::reconcile_page(mail.clone(), keys(&mail), total);
            let cursor = SyncState::new("email-1");
            let last = EmailChunk::reconcile_last(last.clone(), keys(&last), total, cursor);
            futures_util::stream::iter([Ok(page), Ok(last)]).boxed()
        } else {
            self.inner
                .stream_email(account, cursor, window, fetch_batch, chunk_size)
        };
        Box::pin(read.then(async |chunk| {
            let due = {
                let mut prune = self.prune.lock().unwrap();
                match prune.take() {
                    Some((0, to)) => Some(to),
                    later => {
                        *prune = later.map(|(chunks, to)| (chunks - 1, to));
                        None
                    }
                }
            };
            if let Some(to) = due {
                let pruned = self.engine.prune_account_mail_outside_window(account, to);
                pruned.await.unwrap();
            }
            chunk
        }))
    }
}

impl CalendarSync for PrunedMeanwhile {}

impl CalendarWrites for PrunedMeanwhile {}

fn since(year: i32, month: u8) -> MailboxWindows {
    MailboxWindows::new(SyncWindow::since(
        CalendarDate::new(year, month, 1).unwrap(),
    ))
}

/// Three messages, one of each year, and no prune planned yet.
fn provider(engine: &Arc<Engine>) -> PrunedMeanwhile {
    let dated = |id: &str, received: &str| {
        let mut message = message(id, "a", id);
        message.received_at = Some(received.parse().unwrap());
        message
    };
    PrunedMeanwhile {
        inner: FakeProvider {
            messages: vec![
                dated("m2024", "2024-05-01T09:00:00Z"),
                dated("m2025", "2025-05-01T09:00:00Z"),
                dated("m2026", "2026-05-01T09:00:00Z"),
            ],
            windowed: true,
            ..FakeProvider::new()
        },
        engine: Arc::clone(engine),
        prune: Mutex::new(None),
        asked: Mutex::new(Vec::new()),
    }
}

async fn sync(provider: &PrunedMeanwhile, windows: MailboxWindows) {
    let tuning = plain().within(windows);
    let providers = core::slice::from_ref(provider);
    provider
        .engine
        .sync_mail(providers, &account(), tuning, &quiet())
        .await;
}

/// How many messages are listed, and how far back the store says it holds them.
async fn held(engine: &Engine) -> (usize, SourceCoverage) {
    let inbox = MailboxId::try_from("a").unwrap();
    let (rows, coverage, _) = super::mailbox_windows::listed(engine, inbox).await;
    (rows, coverage)
}

/// The store ends at the first of January of `year`.
fn from(year: i32) -> SourceCoverage {
    SourceCoverage::EndsAt {
        since: format!("{year}-01-01T00:00:00Z").parse().unwrap(),
        reached: true,
        rest: Rest::Elsewhere,
    }
}

/// The floors of the passes that ran since this was last asked.
fn asked(provider: &PrunedMeanwhile) -> Vec<Option<String>> {
    core::mem::take(&mut provider.asked.lock().unwrap())
}

/// The host lowers the depth while a pass under a deeper one has read and not yet stored. That
/// pass ends, also where the record said no more than the prune leaves: mail from before the floor
/// is still held after a pass under a later one.
#[tokio::test]
async fn a_sync_running_over_a_prune_ends_and_brings_nothing_back() {
    for recorded in [2025, 2026] {
        let engine = Arc::new(Engine::open_in_memory().unwrap());
        let provider = provider(&engine);
        sync(&provider, since(2025, 1)).await;
        sync(&provider, since(recorded, 1)).await;
        assert_eq!(
            keys(&engine).await,
            ["m2025", "m2026"],
            "none dropped before the prune"
        );
        asked(&provider);

        *provider.prune.lock().unwrap() = Some((0, since(2026, 1)));
        sync(&provider, MailboxWindows::default()).await;
        assert_eq!(held(&engine).await, (1, from(2026)), "{recorded}");
        assert_eq!(
            asked(&provider),
            [None],
            "{recorded}: it did not begin again"
        );
        // The next pass takes it up from there.
        sync(&provider, since(2026, 1)).await;
        assert_eq!(held(&engine).await, (1, from(2026)));
    }
}

/// Nothing to drop and nothing to lower: the sync goes on to the depth it was asked for.
#[tokio::test]
async fn a_sync_running_over_a_prune_with_nothing_to_do_goes_on() {
    let engine = Arc::new(Engine::open_in_memory().unwrap());
    let provider = provider(&engine);
    sync(&provider, since(2026, 1)).await;
    *provider.prune.lock().unwrap() = Some((0, since(2026, 1)));
    sync(&provider, MailboxWindows::default()).await;
    assert_eq!(held(&engine).await, (3, SourceCoverage::Whole));
}

/// A first sync has no cursor yet, so nothing tells it that the host lowered the depth meanwhile:
/// it begins again under the depth it was asked for. What it then claims is true.
#[tokio::test]
async fn a_first_sync_running_over_a_prune_begins_again_at_its_own_depth() {
    let engine = Arc::new(Engine::open_in_memory().unwrap());
    let provider = provider(&engine);
    *provider.prune.lock().unwrap() = Some((1, since(2026, 1)));
    sync(&provider, MailboxWindows::default()).await;
    assert_eq!(asked(&provider), [None, None]);
    assert_eq!(held(&engine).await, (3, SourceCoverage::Whole));
}
