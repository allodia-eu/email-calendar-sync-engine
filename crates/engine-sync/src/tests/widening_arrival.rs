//! Widening onto mail whose arrival the server knows and writes unreadably. The server listed it
//! as older than what the store covered, so it is dated before that: as new mail it would lead
//! every list, and a host would announce it.

use engine_core::{
    sync::MailboxWindows,
    time::{CalendarDate, UtcDateTime},
};
use engine_store::MailSelector;

use super::{widening_fake::Banded, *};

fn since(month: u8) -> SyncWindow {
    SyncWindow::since(CalendarDate::new(2026, month, 1).unwrap())
}

fn received(id: &str, mailbox: &str, received: &str) -> Message {
    let mut message = message(id, mailbox, id);
    message.received_at = Some(received.parse().unwrap());
    message
}

/// What a widening's commits reported: each message with its arrival.
async fn pass(
    provider: &Banded,
    store: &SqliteStore<ManualClock>,
    window: MailboxWindows,
) -> Vec<(String, Option<UtcDateTime>)> {
    let widened = Mutex::new(Vec::new());
    let observer = |commit: &SyncCommit<'_>| {
        if commit.widening {
            widened.lock().unwrap().extend(
                commit
                    .upserted
                    .iter()
                    .map(|message| (message.id.as_str().to_owned(), message.received_at)),
            );
        }
    };
    let report = sync_mail(
        core::slice::from_ref(provider),
        store,
        &account(),
        worker(),
        Duration::from_mins(1),
        StreamTuning::new(0, 1).within(window),
        &observer,
    )
    .await;
    assert!(report.is_ok(), "{report:?}");
    widened.into_inner().unwrap()
}

/// Every stored message with its date, newest first.
async fn listed(store: &SqliteStore<ManualClock>) -> Vec<(String, String)> {
    let rows = store
        .list_mail(&[account()], MailSelector::Newest, usize::MAX)
        .await
        .unwrap();
    rows.iter()
        .map(|row| {
            let date = row.mail.date_utc.expect("a stored message has an arrival");
            (row.mail.key.as_str().to_owned(), date.to_string())
        })
        .collect()
}

fn entry(id: &str, date: &str) -> (String, String) {
    (id.to_owned(), date.to_owned())
}

#[tokio::test]
async fn mail_a_band_adds_without_a_readable_arrival_is_older_than_what_was_held() {
    let mut provider = Banded::new(vec![
        received("held", "INBOX", "2026-05-01T09:00:00Z"),
        received("floor", "INBOX", "2026-04-01T00:00:00Z"),
        received("band", "INBOX", "2026-02-15T09:00:00Z"),
        received("older", "INBOX", "2026-01-15T09:00:00Z"),
    ]);
    provider.unreadable = BTreeSet::from(["held", "band"]);
    let clock = ManualClock::new("2026-07-01T00:00:00Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock.clone()).unwrap();
    pass(&provider, &store, since(4).into()).await;

    clock.advance(Duration::from_hours(1));
    let widened = pass(&provider, &store, since(1).into()).await;
    let expected = vec![
        entry("held", "2026-07-01T00:00:00Z"),
        entry("floor", "2026-04-01T00:00:00Z"),
        entry("band", "2026-03-31T23:59:59Z"),
        entry("older", "2026-01-15T09:00:00Z"),
    ];
    assert_eq!(listed(&store).await, expected);
    assert_eq!(
        widened[0],
        (
            "band".to_owned(),
            Some("2026-03-31T23:59:59Z".parse().unwrap())
        ),
        "the commit reports the date the store keeps"
    );

    // A later whole read of the same mail leaves the date where it is.
    clock.advance(Duration::from_hours(1));
    for id in ["band", "held"] {
        let mut server = provider.server.lock().unwrap();
        let held = server.messages.iter().find(|(m, _)| m.id.as_str() == id);
        let message = held.unwrap().0.clone();
        server.put(message);
    }
    pass(&provider, &store, since(1).into()).await;
    assert_eq!(listed(&store).await, expected);
}

/// A mailbox already held further back gave its mail to that depth, so what a widening adds there
/// is older than that depth and not merely than the account's.
#[tokio::test]
async fn a_mailbox_held_further_back_sets_its_own_bound() {
    let mut provider = Banded::new(vec![
        received("inbox", "INBOX", "2026-01-15T09:00:00Z"),
        received("sent", "Sent", "2026-01-15T09:00:00Z"),
    ]);
    provider.unreadable = BTreeSet::from(["inbox", "sent"]);
    let clock = ManualClock::new("2026-07-01T00:00:00Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    let sent = MailboxId::try_from("Sent").unwrap();
    let narrow = MailboxWindows::new(since(4)).deepen(sent, since(2));
    pass(&provider, &store, narrow).await;
    pass(&provider, &store, since(1).into()).await;
    assert_eq!(
        listed(&store).await,
        [
            entry("inbox", "2026-03-31T23:59:59Z"),
            entry("sent", "2026-01-31T23:59:59Z"),
        ]
    );
}
