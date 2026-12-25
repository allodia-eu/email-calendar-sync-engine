//! An answer for one message that came and cannot be read, among good ones: the reader's own fault,
//! so the pass fails, where a message only left out is gone past (`feed_unread_tests.rs`).

use engine_core::sync::Widening;
use engine_provider::{EmailStream, ProviderError};

use super::{unread::passes, *};

const GARBLED: [&str; 6] = [
    "* 3 FETCH (UID 3x FLAGS () RFC822.SIZE 10)\r\n",
    "* 3 FETCH (UID 3 FLAGS () ENVELOPE (NIL \"s3\"\r\n",
    "* 3 FETCH (UID 3 FLAGS () ENVELOPE \"s3\")\r\n",
    "* 3 FETCH (UID 3 FLAGS \\Seen)\r\n",
    "* 3 FETCH (UID 3 FLAGS () RFC822.SIZE)\r\n",
    "* 3 FETCH NIL\r\n",
];

/// `row` in place of UID 3's, wherever a command that holds `item` asks for it.
fn garbled(item: &'static str, row: &'static str) -> Quirk {
    Box::new(move |command, folder| {
        let arguments = command.strip_prefix("UID FETCH ")?;
        let (set, items) = arguments.split_once(' ')?;
        if !items.contains(item) || !folder.in_set(set).contains(&3) {
            return None;
        }
        let mut without = folder.clone();
        without.messages.remove(&3);
        Some(without.fetch(arguments) + row)
    })
}

/// The failure of a stream that hands over no cursor before it.
async fn failure(mut stream: EmailStream<'_>) -> ProviderError {
    loop {
        match stream.next().await.expect("a stream that fails") {
            Ok(chunk) => assert_eq!(chunk.advance_to, None),
            Err(error) => return error,
        }
    }
}

#[tokio::test]
async fn an_answer_that_cannot_be_read_fails_the_stream_and_the_feed() {
    for (capabilities, from, window) in passes() {
        for row in GARBLED {
            let name = format!("{capabilities:?} {from:?} {window:?} {row}");
            let quirk = garbled("ENVELOPE", row);
            let read = read(capabilities, from, window, Folder::of(4), quirk).await;
            let Some(PassFailure::Failed(error)) = &read.failure else {
                panic!("{name}: {read:?}");
            };
            assert_eq!(error.class(), FailureClass::Permanent, "{name}: {error}");
            let moved = |item: &FeedItem| matches!(item, FeedItem::Checkpoint(_));
            assert!(!read.items.iter().any(moved), "{name}: {read:?}");

            let (conn, _) = serve(capabilities, Folder::of(4), garbled("ENVELOPE", row)).await;
            let provider = ImapProvider::with_connection(conn, inbox());
            let (account, state) = (account(), from.map(SyncState::new));
            let stream = provider.stream_email(&account, state.as_ref(), window.into(), 2, 0);
            let error = failure(stream).await;
            assert_eq!(error.class(), FailureClass::Permanent, "{name}: {error}");
        }
    }
}

/// Read as none, the flags of a stored message would turn it unread.
#[tokio::test]
async fn flags_that_cannot_be_read_fail_the_pass() {
    for (capabilities, from, item) in [
        (WITHOUT[1], RECONCILED, "(UID FLAGS)"),
        (QRESYNC, "v1000;n5;g2;m6;r", "CHANGEDSINCE"),
    ] {
        let quirk = garbled(item, GARBLED[3]);
        let window = SyncWindow::full();
        let read = read(capabilities, Some(from), window, Folder::of(4), quirk).await;
        assert!(matches!(&read.failure, Some(PassFailure::Failed(error))
            if error.class() == FailureClass::Permanent));
    }
}

#[tokio::test]
async fn an_answer_that_cannot_be_read_fails_a_band() {
    let april = SyncWindow::since(CalendarDate::new(2026, 4, 1).unwrap());
    let widening = Widening::new(april.into(), this_year().into()).unwrap();
    for row in GARBLED {
        let (conn, _) = serve(WITHOUT[1], Folder::of(4), garbled("ENVELOPE", row)).await;
        let provider = ImapProvider::with_connection(conn, inbox());
        let (account, state) = (account(), SyncState::new(RECONCILED));
        let band = provider.widen_email(&account, &state, &widening, 2, 0);
        assert_eq!(
            failure(band).await.class(),
            FailureClass::Permanent,
            "{row}"
        );
    }
}
