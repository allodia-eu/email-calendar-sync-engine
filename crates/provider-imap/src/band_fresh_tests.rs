//! What a fresh pass keeps of the day it searches before the window starts.

use super::*;

/// A fresh pass since 19 February over the one message `fetched` answers with.
async fn fresh_since_19_february(fetched: &str) -> (Vec<EmailChunk>, String) {
    let select = select_resp("a2", 1000, 6).replace("9 EXISTS", "2 EXISTS");
    let server = script(&[
        GREETING,
        LOGIN_OK,
        &select,
        &search_resp("a3", &[5]),
        fetched,
    ]);
    let (stream, recorded) = MockStream::recounting_with(server, &[(4, "17-Feb-2026")]);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    let mailbox = MailboxId::try_from("INBOX").unwrap();
    let window = SyncWindow::since(CalendarDate::new(2026, 2, 19).unwrap());
    let chunks: Vec<EmailChunk> = crate::stream::stream_email(
        &mut conn,
        None,
        &mailbox,
        None,
        window,
        50,
        0,
        engine_provider::MessageDetail::Full,
        crate::unanswered::Unread::PassedOver,
    )
    .map(Result::unwrap)
    .collect()
    .await;
    (chunks, written(&recorded))
}

/// The server found the message, and only its arrival could say it lies before the window.
#[tokio::test]
async fn a_fresh_pass_keeps_a_message_whose_arrival_cannot_be_read() {
    let fetched = fetch_resp("a4", &[5])
        .replace("18-Feb-2026", "18-Foo-2026")
        .replace(
            "ENVELOPE (NIL",
            "ENVELOPE (\"Wed, 18 Feb 2026 10:00:00 +0000\"",
        );
    let (chunks, _) = fresh_since_19_february(&fetched).await;
    let kept = &chunks.last().unwrap().changed;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].received_at, None);
    assert!(kept[0].sent_at.is_some(), "the header has an older date");
}

#[tokio::test]
async fn a_fresh_pass_searches_a_day_early_and_keeps_only_what_the_window_admits() {
    // The window starts 19 February; the server's day for the message is the 18th, and so is the
    // UTC day the engine judges by, so it is enumerated (its key is present) and not stored.
    let (chunks, sent) = fresh_since_19_february(&fetch_resp("a4", &[5])).await;
    assert!(sent.contains("a3 UID SEARCH SINCE 18-Feb-2026\r\n"));
    let last = chunks.last().unwrap();
    assert!(last.is_reconcile_final());
    assert_eq!(last.changed, []);
    assert_eq!(
        last.present.len(),
        1,
        "enumerated, so nothing held is tombstoned for it"
    );
}
