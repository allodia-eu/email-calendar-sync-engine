//! The same servers read by `stream_email` and by a widening's band. One message that is not given
//! must not stop a folder's sync, and it is named on the chunk that moves past it, with none
//! removed for it.

use engine_core::sync::Widening;
use engine_provider::{EmailStream, NotGivenReason};

use super::{
    unread::{passes, without_content, without_flags},
    *,
};

/// What a stream that ended without a failure handed over.
#[derive(Debug, Default)]
pub(super) struct Streamed {
    pub(super) changed: Vec<u32>,
    pub(super) patched: Vec<u32>,
    /// The messages held, from a pass that removes the rest.
    pub(super) present: Option<Vec<u32>>,
    pub(super) not_given: Vec<(u32, NotGivenReason)>,
    pub(super) cursor: String,
    pub(super) sent: String,
}

pub(super) async fn drain(mut stream: EmailStream<'_>) -> Streamed {
    let mut read = Streamed::default();
    let mut present = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.expect("a stream that goes on");
        read.changed
            .extend(chunk.changed.iter().map(|m| uid(m.id.as_str())));
        read.patched
            .extend(chunk.patched.iter().map(|p| uid(p.key.as_str())));
        let named = chunk.not_given().iter();
        read.not_given
            .extend(named.map(|one| (uid(one.key.as_str()), one.reason)));
        present.extend(chunk.present.iter().map(|key| uid(key.as_str())));
        assert!(chunk.removed.is_empty(), "{:?}", chunk.removed);
        if chunk.is_reconcile_final() {
            present.sort_unstable();
            read.present = Some(core::mem::take(&mut present));
        }
        if let Some(state) = chunk.advance_to {
            read.cursor = state.as_str().to_owned();
        }
    }
    assert_eq!(
        present,
        [] as [u32; 0],
        "listed by a pass that ends additively"
    );
    read.changed.sort_unstable();
    read.patched.sort_unstable();
    read
}

pub(super) async fn stream(
    capabilities: &[&str],
    from: Option<&str>,
    window: SyncWindow,
    folder: Folder,
    quirk: Quirk,
) -> Streamed {
    let (conn, sent) = serve(capabilities, folder, quirk).await;
    let provider = ImapProvider::with_connection(conn, inbox());
    let (account, state) = (account(), from.map(SyncState::new));
    let mut read =
        drain(provider.stream_email(&account, state.as_ref(), window.into(), 2, 0)).await;
    read.sent = sent.lock().unwrap().clone();
    read
}

const SILENT: [(u32, NotGivenReason); 1] = [(3, NotGivenReason::NoAnswer)];

/// The stream moves on past the message, and says so once.
#[tokio::test]
async fn a_stream_passes_over_a_message_it_cannot_read() {
    for (capabilities, from, window) in passes() {
        let name = format!("{capabilities:?} {from:?} {window:?}");
        let quirk =
            || -> Quirk { Box::new(|command, folder| without_content(command, folder, "")) };
        let first = stream(capabilities, from, window, Folder::of(8), quirk()).await;
        assert!(first.changed.contains(&4), "{name}");
        assert!(!first.changed.contains(&3), "{name}");
        assert_eq!(first.not_given, SILENT, "{name}: {}", first.sent);
        let listed = [1, 2, 3, 4, 5, 6, 7, 8];
        let resumed = from == Some("v1000;n5;g2;m7;b5");
        let present = (!resumed).then(|| listed.to_vec());
        assert_eq!(first.present, present, "{name}: {}", first.sent);
        assert!(!first.cursor.contains(";b"), "{name}: {}", first.cursor);
        assert_eq!(first.cursor.ends_with(";r"), !resumed, "{name}");

        // Past it for good: the next pass asks for no content of it, and does not call it gone.
        let from = Some(first.cursor.as_str());
        let next = stream(capabilities, from, window, Folder::of(8), quirk()).await;
        assert!(!next.changed.contains(&3), "{name}: {}", next.sent);
        assert_eq!(next.not_given, [], "{name}: {}", next.sent);
        assert!(
            next.present.is_none_or(|present| present == listed),
            "{name}"
        );
        assert!(next.cursor.ends_with(";r"), "{name}: {}", next.cursor);
    }
}

#[tokio::test]
async fn a_stream_leaves_the_state_of_a_message_whose_flags_do_not_come() {
    for window in [SyncWindow::full(), this_year()] {
        let quirk: Quirk = Box::new(|command, folder| without_flags(command, folder));
        let read = stream(WITHOUT[1], Some(RECONCILED), window, Folder::of(4), quirk).await;
        assert_eq!(read.patched, [1, 2, 4], "{window:?}: {}", read.sent);
        assert_eq!(read.not_given, SILENT, "{window:?}: {}", read.sent);
        assert_eq!(
            read.present.as_deref(),
            Some(&[1, 2, 3, 4][..]),
            "{window:?}"
        );
        assert!(read.cursor.ends_with(";r"), "{window:?}");
    }
}

/// Which messages the folder holds stays unknown, on every pass. What is known is read, nothing is
/// removed, and the cursor asks the next pass to list the folder.
#[tokio::test]
async fn a_stream_that_cannot_list_a_folder_reads_on_and_removes_nothing() {
    for capabilities in SHORT {
        for (from, expected) in [
            (None, &[1, 2, 3, 4, 6, 7, 8, 9][..]),
            (Some("v999;n5;g2;r"), &[1, 2, 3, 4, 6, 7, 8, 9]),
            // An arrival is read whether it was listed or not.
            (Some(RECONCILED), &[5, 6, 7, 8, 9]),
        ] {
            let name = format!("{capabilities:?} {from:?}");
            let quirk = || -> Quirk {
                Box::new(move |command, folder| short(capabilities, command, folder))
            };
            let folder = Folder::of(9);
            let mut read = stream(capabilities, from, this_year(), folder.clone(), quirk()).await;
            assert_eq!(read.changed, expected, "{name}: {}", read.sent);
            for _ in 0..2 {
                assert_eq!(read.present, None, "{name}: {}", read.sent);
                let missed = if expected.contains(&5) { "" } else { ";x" };
                assert_eq!(read.cursor, format!("v1000;n10;g2;m7{missed}"), "{name}");
                let from = Some(read.cursor.as_str());
                let next = stream(capabilities, from, this_year(), folder.clone(), quirk()).await;
                assert_eq!(next.changed, [] as [u32; 0], "{name}: {}", next.sent);
                read = next;
            }
            // The folder is listed as soon as the server answers.
            let from = Some(read.cursor.as_str());
            let healed = stream(capabilities, from, this_year(), folder, as_it_is()).await;
            assert_eq!(healed.present, Some((1..=9).collect()), "{name}");
            assert!(
                healed.changed.contains(&5) || expected.contains(&5),
                "{name}: {}",
                healed.sent
            );
            assert!(healed.cursor.ends_with(";r"), "{name}: {}", healed.cursor);
        }
    }
}

/// Every date read is before the window, and the one that is not told may be in it.
#[tokio::test]
async fn a_window_that_only_seems_empty_removes_nothing() {
    let mut folder = Folder::of(9);
    for date in folder.messages.values_mut() {
        *date = BEFORE;
    }
    for capabilities in SHORT {
        let quirk: Quirk = Box::new(move |command, folder| {
            // Yahoo names as many as its limit, so that its search is doubted.
            if capabilities != WITHOUT[1] && command.starts_with("UID SEARCH") {
                return Some("* SEARCH 1 2 3\r\n".to_owned());
            }
            short(capabilities, command, folder)
        });
        let read = stream(capabilities, None, this_year(), folder.clone(), quirk).await;
        assert_eq!(read.present, None, "{capabilities:?}: {}", read.sent);
        assert_eq!(read.cursor, "v1000;n10;g2;m7;x", "{capabilities:?}");
    }
}

/// A QRESYNC delta asks for the arrivals that gave nothing, and a cursor never reconciled for the
/// folder. Neither list comes whole.
#[tokio::test]
async fn a_qresync_stream_without_a_whole_list_removes_nothing() {
    for (from, window) in [
        ("v1000;n3;g2;m6;r", SyncWindow::full()),
        ("v1000;n3;g2;m6", SyncWindow::full()),
        ("v1000;n3;g2;m6", this_year()),
    ] {
        let quirk: Quirk = Box::new(|command, folder| {
            without_content(command, folder, "").or_else(|| short(WITHOUT[1], command, folder))
        });
        let read = stream(QRESYNC, Some(from), window, Folder::of(6), quirk).await;
        assert_eq!(read.changed, [4, 5, 6], "{from}: {}", read.sent);
        assert_eq!(read.present, None, "{from}");
        assert_eq!(read.cursor, "v1000;n7;g2;m7;x", "{from}");
    }
}

/// A folder nobody can list names no reader's end but the one that says so.
#[tokio::test]
async fn a_folder_that_cannot_be_listed_is_marked_unproven() {
    for (from, after) in [
        (None, ListedAfter::NoCheckpoint),
        (Some("v999;n5;g2;r"), ListedAfter::LostCheckpoint),
        (Some(RECONCILED), ListedAfter::LostCheckpoint),
    ] {
        let quirk: Quirk = Box::new(|command, folder| short(YAHOO, command, folder));
        let (conn, _) = serve(YAHOO, Folder::of(9), quirk).await;
        let provider = ImapProvider::with_connection(conn, inbox());
        let (account, state) = (account(), from.map(SyncState::new));
        let chunks: Vec<_> = provider
            .stream_email(&account, state.as_ref(), this_year().into(), 2, 0)
            .map(Result::unwrap)
            .collect()
            .await;
        assert_eq!(chunks.last().unwrap().unproven(), Some(after), "{from:?}");
    }
}

/// The highest UID comes from a search cut at the limit. Named, it is the folder's; and one too low
/// leaves the mail above it to the next pass, with nothing removed for it.
#[tokio::test]
async fn a_highest_message_named_by_a_cut_search_is_no_end_of_the_folder() {
    let mut folder = Folder::of(9);
    folder.uid_next = None;
    for (newest, present, changed, cursor) in [
        (true, Some((1..=9).collect()), 9, "v1000;n10;g2;m7;r"),
        (false, None, 3, "v1000;n4;g2;m7;x"),
    ] {
        let quirk: Quirk = Box::new(move |command, folder| {
            if command.starts_with("UID FETCH * ") {
                return Some(String::new());
            }
            if newest || !command.starts_with("UID SEARCH") {
                return cut_search(command, folder);
            }
            Some("* SEARCH 1 2 3\r\n".to_owned())
        });
        let read = stream(YAHOO, None, SyncWindow::full(), folder.clone(), quirk).await;
        assert_eq!(read.present, present, "{}", read.sent);
        assert_eq!(read.changed, (1..=changed).collect::<Vec<_>>());
        assert_eq!(read.cursor, cursor);
    }
}

/// A server that closes the session as it answers has not said that it cannot read the rest, `OK`
/// or not.
#[tokio::test]
async fn an_answer_the_server_closed_on_passes_over_nothing() {
    for (capabilities, from, window) in passes() {
        for bye in ["* BYE\r\n", "* bye closing\r\n"] {
            let quirk: Quirk =
                Box::new(move |command, _| command.contains("ENVELOPE").then(|| bye.to_owned()));
            let (conn, _) = serve(capabilities, Folder::of(4), quirk).await;
            let provider = ImapProvider::with_connection(conn, inbox());
            let (account, state) = (account(), from.map(SyncState::new));
            let mut stream = provider.stream_email(&account, state.as_ref(), window.into(), 2, 0);
            let error = stream.next().await.unwrap().unwrap_err();
            assert_eq!(error.class(), FailureClass::Retryable, "{from:?}: {error}");
            assert!(stream.next().await.is_none());
        }
    }
}

/// A band ends on the cursor it keeps. Where it could not be listed whole, that cursor has the
/// next pass list the folder and fetch what it was not told of.
#[tokio::test]
async fn a_band_passes_over_what_it_cannot_read() {
    let kept = "v1000;n10;g2;m7;r";
    let widening = Widening::new(
        SyncWindow::since(CalendarDate::new(2026, 4, 1).unwrap()).into(),
        this_year().into(),
    )
    .unwrap();
    for (capabilities, missing, cursor) in [(WITHOUT[1], 3, kept), (YAHOO, 5, "v1000;n10;g2;m7;x")]
    {
        let quirk: Quirk = Box::new(move |command, folder| {
            if missing == 3 {
                without_content(command, folder, "")
            } else {
                short(YAHOO, command, folder)
            }
        });
        let (conn, sent) = serve(capabilities, Folder::of(9), quirk).await;
        let provider = ImapProvider::with_connection(conn, inbox());
        let (account, state) = (account(), SyncState::new(kept));
        let read = drain(provider.widen_email(&account, &state, &widening, 2, 0)).await;
        let expected: Vec<u32> = (1..=9).filter(|uid| *uid != missing).collect();
        assert_eq!(read.changed, expected, "{}", sent.lock().unwrap());
        // The one nobody listed is the next pass's to find.
        let named: &[_] = if missing == 3 { &SILENT } else { &[] };
        assert_eq!(read.not_given, named, "{}", sent.lock().unwrap());
        assert_eq!(read.cursor, cursor);
    }
}
