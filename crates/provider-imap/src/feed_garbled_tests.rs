//! An answer for one message that came and cannot be read, among good ones. That is a fault of the
//! reader's and not mail the server withheld, so the pass fails with it, where a message that is
//! only left out is gone past (`feed_unread_tests.rs`).

use engine_core::sync::Widening;

use super::{unread::passes, *};

/// UID 3's row as the server might send it and nobody can read it. Each has the UID or its number
/// in it, since a host's log has to say which message it was.
const GARBLED: [&str; 7] = [
    "* 3 FETCH (UID 3x FLAGS () RFC822.SIZE 10)\r\n",
    "* 3 FETCH (UID 3 FLAGS () RFC822.SIZE 10 ENVELOPE (NIL \"s3\"\r\n",
    "* 3 FETCH (UID 3 FLAGS () RFC822.SIZE 10 ENVELOPE \"s3\")\r\n",
    "* 3 FETCH (UID 3 FLAGS \\Seen INTERNALDATE \"18-Mar-2026 10:00:00 +0000\")\r\n",
    "* 3 FETCH (UID 3 FLAGS () BODY[HEADER.FIELDS (REFERENCES)] {4x}\r\n",
    "* 3 FETCH (UID 3 FLAGS () RFC822.SIZE ten)\r\n",
    "* 3 FETCH\r\n",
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

#[track_caller]
fn is_ours(error: &engine_provider::ProviderError, name: &str) {
    assert_eq!(error.class(), FailureClass::Permanent, "{name}: {error}");
    let said = error.to_string();
    assert!(
        said.contains("message UID 3 cannot") || said.contains("message number 3 cannot"),
        "{name}: {said}"
    );
}

/// Nothing is checkpointed at or past the message, so a build that can read it finds it.
#[tokio::test]
async fn a_message_whose_answer_cannot_be_read_fails_every_pass_that_asks_for_it() {
    for (capabilities, from, window) in passes() {
        for row in GARBLED {
            let name = format!("{capabilities:?} {from:?} {window:?} {row}");
            let quirk = garbled("ENVELOPE", row);
            let read = read(capabilities, from, window, Folder::of(4), quirk).await;
            let Some(PassFailure::Failed(error)) = &read.failure else {
                panic!("{name}: {read:?}");
            };
            is_ours(error, &name);
            assert_eq!(read.unreadable(), [] as [u32; 0], "{name}");
            let checkpoint = |item: &FeedItem| matches!(item, FeedItem::Checkpoint(_));
            assert!(!read.items.iter().any(checkpoint), "{name}: {read:?}");

            let (conn, _) = serve(capabilities, Folder::of(4), garbled("ENVELOPE", row)).await;
            let provider = ImapProvider::with_connection(conn, inbox());
            let (account, state) = (account(), from.map(SyncState::new));
            let mut stream = provider.stream_email(&account, state.as_ref(), window.into(), 2, 0);
            is_ours(&fails(&mut stream, &name).await, &name);
        }
    }
}

/// The failure of a stream that hands over no cursor and names no message before it.
async fn fails(
    stream: &mut engine_provider::EmailStream<'_>,
    name: &str,
) -> engine_provider::ProviderError {
    while let Some(item) = stream.next().await {
        match item {
            Ok(chunk) => {
                assert!(chunk.advance_to.is_none(), "{name}: {chunk:?}");
                assert_eq!(chunk.not_given(), [], "{name}");
            }
            Err(error) => return error,
        }
    }
    panic!("{name}: the stream ended as if all were read");
}

/// The flags of mail already stored: read as none, a message would turn unread and unflagged.
#[tokio::test]
async fn flags_that_cannot_be_read_fail_the_pass() {
    for (capabilities, from, item) in [
        (WITHOUT[1], RECONCILED, "(UID FLAGS)"),
        (QRESYNC, "v1000;n5;g2;m6;r", "CHANGEDSINCE"),
    ] {
        for row in [
            "* 3 FETCH (UID 3 FLAGS \\Seen)\r\n",
            "* 3 FETCH (UID 3x FLAGS (\\Seen))\r\n",
        ] {
            let quirk = garbled(item, row);
            let window = SyncWindow::full();
            let read = read(capabilities, Some(from), window, Folder::of(4), quirk).await;
            let Some(PassFailure::Failed(error)) = &read.failure else {
                panic!("{item} {row}: {read:?}");
            };
            is_ours(error, row);
        }
    }
}

#[tokio::test]
async fn a_band_fails_at_a_message_whose_answer_cannot_be_read() {
    let widening = Widening::new(
        SyncWindow::since(CalendarDate::new(2026, 4, 1).unwrap()).into(),
        this_year().into(),
    )
    .unwrap();
    for row in GARBLED {
        let (conn, _) = serve(WITHOUT[1], Folder::of(4), garbled("ENVELOPE", row)).await;
        let provider = ImapProvider::with_connection(conn, inbox());
        let (account, state) = (account(), SyncState::new(RECONCILED));
        let mut band = provider.widen_email(&account, &state, &widening, 2, 0);
        is_ours(&fails(&mut band, row).await, row);
    }
}
