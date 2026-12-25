//! What an observer hears of a message the server gave no arrival for: the date the store keeps
//! for it, so that a host splicing the commit places it where a read of the store does.

use engine_core::time::UtcDateTime;

use super::{unrecordable::Unrecordable, *};
use crate::{
    mail_report::SyncTiming,
    stream::{FolderPass, stream_email},
};

/// The arrivals each commit reported, by message.
type Arrivals = Mutex<Vec<(String, Option<UtcDateTime>)>>;

/// `id`, which the server gave no arrival for and whose sender dated it years ahead.
fn without_arrival(id: &str) -> Message {
    let mut message = message(id, "a", id);
    message.sent_at = Some("2031-01-01T00:00:00Z".parse().unwrap());
    message
}

async fn pass(provider: &FakeMail, store: &SqliteStore<ManualClock>) -> Vec<(String, String)> {
    let seen: Arrivals = Mutex::default();
    let observer = |commit: &SyncCommit<'_>| {
        seen.lock().unwrap().extend(
            commit
                .upserted
                .iter()
                .map(|message| (message.id.as_str().to_owned(), message.received_at)),
        );
    };
    let report = sync_mail(
        core::slice::from_ref(provider),
        store,
        &account(),
        worker(),
        Duration::from_mins(1),
        StreamTuning::default(),
        &observer,
    )
    .await;
    assert!(report.is_ok(), "{report:?}");
    let seen = seen.into_inner().unwrap();
    seen.into_iter()
        .map(|(id, at)| (id, at.expect("a stored message has an arrival").to_string()))
        .collect()
}

#[tokio::test]
async fn a_commit_reports_the_arrival_the_store_keeps() {
    let mut dated = message("dated", "a", "dated");
    dated.received_at = Some("2025-06-01T09:00:00Z".parse().unwrap());
    let provider = FakeMail::new(
        vec![mailbox("a", "Inbox", Some(MailboxRole::Inbox))],
        vec![dated, without_arrival("first")],
    );
    let clock = clock();
    let store = SqliteStore::open_in_memory(clock.clone()).unwrap();

    assert_eq!(
        pass(&provider, &store).await,
        [
            ("dated".to_owned(), "2025-06-01T09:00:00Z".to_owned()),
            ("first".to_owned(), "2026-01-01T00:00:00Z".to_owned()),
        ]
    );

    // An hour on, a delta reports the same message whole beside a new one: only the new one
    // arrives now.
    clock.advance(Duration::from_hours(1));
    *provider.delta.lock().unwrap() = vec![without_arrival("first"), without_arrival("second")];
    assert_eq!(
        pass(&provider, &store).await,
        [
            ("first".to_owned(), "2026-01-01T00:00:00Z".to_owned()),
            ("second".to_owned(), "2026-01-01T01:00:00Z".to_owned()),
        ]
    );
}

/// The rows and the cursor are in the store once a commit is applied, so its observer hears of it
/// even where the store then fails to say what date it gave.
#[tokio::test]
async fn a_commit_is_reported_where_its_dates_cannot_be_read() {
    let provider = FakeMail::new(
        vec![mailbox("a", "Inbox", Some(MailboxRole::Inbox))],
        vec![without_arrival("first")],
    );
    let store = Unrecordable(SqliteStore::open_in_memory(clock()).unwrap());
    let seen: Arrivals = Mutex::default();
    let observer = |commit: &SyncCommit<'_>| {
        seen.lock().unwrap().extend(
            commit
                .upserted
                .iter()
                .map(|message| (message.id.as_str().to_owned(), message.received_at)),
        );
    };
    let pass = FolderPass {
        store: &store,
        req: &LeaseRequest::new(worker(), Duration::from_mins(1)),
        tuning: &StreamTuning::default(),
        observer: &observer,
        sent: &BTreeSet::new(),
    };
    let (mut timing, mut withheld) = (SyncTiming::default(), BTreeSet::new());
    let outcome = stream_email(&provider, &account(), &pass, &mut timing, &mut withheld).await;
    assert!(outcome.is_ok(), "the pass goes on");
    assert_eq!(seen.into_inner().unwrap(), [("first".to_owned(), None)]);
}
