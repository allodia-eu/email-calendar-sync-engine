//! The one thing that lets a pass remove what it did not see: messages that number what the folder
//! states when it is opened again. Each server here answers a plain `OK` and leaves mail out.

use super::{
    stream::{Streamed, stream},
    *,
};

/// Dates, flags and content without `uid`, and searches that do not name it either.
fn silent_on(uid: u32, command: &str, folder: &Folder) -> Option<String> {
    let mut without = folder.clone();
    without.messages.remove(&uid);
    let answered = command.starts_with("UID FETCH ") || command.starts_with("UID SEARCH ");
    answered.then(|| without.answer(command))
}

/// Every pass, as a feed and as a stream, ends unproven: nothing is removed.
#[track_caller]
fn unproven(feed: &Read, stream: &Streamed, name: &str) {
    let ended = matches!(feed.outcome(), PassOutcome::Listed { .. });
    assert!(ended, "{name}: {:?}\n{}", feed.outcome(), feed.sent);
    assert_eq!(feed.present(), [] as [u32; 0], "{name}");
    assert_eq!(stream.present, None, "{name}: {}", stream.sent);
    let at = feed.outcome().checkpoint().state().as_str();
    assert_eq!(at, stream.cursor, "{name}");
    assert!(!at.contains(";r"), "{name}: {at}");
}

#[tokio::test]
async fn a_search_shorter_than_the_folder_removes_nothing() {
    for capabilities in [WITHOUT[1], WITHOUT[0], &["ESEARCH"], QRESYNC] {
        for from in [
            None,
            Some("v1000;n9;g2;m6;r"),
            Some("v1000;n9;g2;m6"),
            Some("v999;n9;g2;r"),
        ] {
            for window in [SyncWindow::full(), this_year()] {
                if (capabilities, from) == (QRESYNC, Some("v1000;n9;g2;m6;r")) {
                    continue;
                }
                let name = format!("{capabilities:?} {from:?} {window:?}");
                let quirk =
                    || -> Quirk { Box::new(|command, folder| silent_on(3, command, folder)) };
                let feed = read(capabilities, from, window, Folder::of(8), quirk()).await;
                let stream = stream(capabilities, from, window, Folder::of(8), quirk()).await;
                unproven(&feed, &stream, &name);
            }
        }
    }
}

/// The newest `cut` matches, one of them expunged as the server took them, and nothing to say so.
fn newest_but_one(command: &str, folder: &Folder, cut: usize) -> Option<String> {
    let found = folder.search(command.strip_prefix("UID SEARCH ")?);
    let newest = &found[found.len().saturating_sub(cut)..];
    let line: Vec<String> = newest.iter().skip(1).map(u32::to_string).collect();
    Some(format!("* SEARCH {}\r\n", line.join(" ")))
}

#[tokio::test]
async fn a_window_cut_to_one_less_than_the_limit_is_not_the_window() {
    let all: Vec<u32> = (1..=2578).collect();
    let yahoo: &[&str] = &["MESSAGELIMIT=1000", "PARTIAL"];
    for from in [None, Some("v1000;n2579;g2;r")] {
        let quirk: Quirk = Box::new(|command, folder| newest_but_one(command, folder, 1000));
        let read = read(yahoo, from, this_year(), Folder::of(2578), quirk).await;
        read.completes_with(&all);
    }
}

/// No `UIDNEXT`, no row for the newest message, and a search that names nothing. The folder states
/// four messages, so it is not an empty one, and they come with the first pass that is told of
/// them.
#[tokio::test]
async fn a_folder_that_names_nothing_and_states_messages_is_not_empty() {
    let mut folder = Folder::of(4);
    folder.uid_next = None;
    for window in [SyncWindow::full(), this_year()] {
        let quirk: Quirk = Box::new(|command, _| {
            let search = command.starts_with("UID SEARCH");
            let line = if search { "* SEARCH\r\n" } else { "" };
            command.starts_with("UID ").then(|| line.to_owned())
        });
        let short = stream(WITHOUT[1], None, window, folder.clone(), quirk).await;
        assert_eq!(short.present, None, "{window:?}: {}", short.sent);
        let next = Some(short.cursor.as_str());
        let healed = stream(WITHOUT[1], next, window, folder.clone(), as_it_is()).await;
        assert_eq!(healed.changed, [1, 2, 3, 4], "{window:?}: {}", healed.sent);
        assert_eq!(healed.present, Some(vec![1, 2, 3, 4]), "{window:?}");
    }
}

/// An empty folder states that it is one.
#[tokio::test]
async fn an_empty_folder_is_one_that_states_no_messages() {
    for (uid_next, stated) in [
        (Some(5), true),
        (None, true),
        (Some(5), false),
        (None, false),
    ] {
        let mut folder = Folder::of(0);
        (folder.uid_next, folder.states_exists) = (uid_next, stated);
        for from in [None, Some("v1000;n5;g2;m6;r")] {
            for window in [SyncWindow::full(), this_year()] {
                let name = format!("{uid_next:?} {stated} {from:?} {window:?}");
                let read = stream(WITHOUT[1], from, window, folder.clone(), as_it_is()).await;
                assert_eq!(read.present, stated.then(Vec::new), "{name}: {}", read.sent);
                assert_eq!(
                    read.cursor.contains(";r"),
                    stated,
                    "{name}: {}",
                    read.cursor
                );
            }
        }
    }
}

/// Mail that comes or goes while the folder is counted is no mail left out: it is counted again.
#[tokio::test]
async fn a_folder_that_moves_while_it_is_counted_is_counted_again() {
    for (from, window) in [
        (None, SyncWindow::full()),
        (None, this_year()),
        (Some("v1000;n9;g2;r"), SyncWindow::full()),
        (Some("v1000;n9;g2;r"), this_year()),
    ] {
        for arrives in [true, false] {
            let mut left = 1;
            let quirk: Quirk = Box::new(move |command, folder| {
                if left > 0 && command.starts_with("EXAMINE") {
                    left -= 1;
                    if arrives {
                        // Its UID is not the next one, so that the count alone cannot place it.
                        folder.messages.insert(12, crate::mock_folder::INSIDE);
                        folder.uid_next = Some(13);
                    } else {
                        folder.messages.remove(&5);
                    }
                }
                None
            });
            let read = stream(WITHOUT[1], from, window, Folder::of(8), quirk).await;
            let present = read
                .present
                .unwrap_or_else(|| panic!("{from:?}: {}", read.sent));
            assert!(
                [1, 2, 3, 4, 6, 7, 8]
                    .iter()
                    .all(|uid| present.contains(uid)),
                "{present:?}"
            );
        }
    }
}

/// A message left out of the listing and another expunged behind it make up each other's number.
#[tokio::test]
async fn an_expunge_does_not_make_up_for_a_message_left_out() {
    for window in [SyncWindow::full(), this_year()] {
        let quirk: Quirk = Box::new(|command, folder| {
            if command.starts_with("EXAMINE") {
                folder.messages.remove(&6);
            }
            silent_on(3, command, folder)
        });
        let read = stream(
            WITHOUT[1],
            Some("v1000;n9;g2;r"),
            window,
            Folder::of(8),
            quirk,
        )
        .await;
        assert_eq!(read.present, None, "{window:?}: {}", read.sent);
    }
}

/// What is outside a window is counted, not listed, where the server can count.
#[tokio::test]
async fn the_mail_outside_a_window_is_counted_where_the_server_can() {
    let mut folder = Folder::of(6);
    folder.messages.insert(1, BEFORE);
    folder.messages.insert(4, BEFORE);
    for capabilities in [&["ESEARCH"][..], WITHOUT[1]] {
        let read = read(capabilities, None, this_year(), folder.clone(), as_it_is()).await;
        read.completes_with(&[2, 3, 5, 6]);
        let counted = read.asked("UID SEARCH RETURN (COUNT) BEFORE 31-Dec-2025");
        assert_eq!(
            counted,
            usize::from(capabilities == ["ESEARCH"]),
            "{}",
            read.sent
        );
        assert_eq!(read.asked("INTERNALDATE)"), 0, "{}", read.sent);
    }
}

/// The mod-sequence alone went back: a backup older than the cursor, in which UID 3 is still there.
#[tokio::test]
async fn a_mod_sequence_that_goes_back_is_a_mailbox_restored() {
    let mut folder = Folder::of(4);
    folder.modseq = 40;
    for capabilities in [QRESYNC, WITHOUT[0], &["XYMHIGHESTMODSEQ"]] {
        for from in ["v1000;n5;g2;m45;r", "v1000;n5;g2;m45", "v1000;n5;g2;m45;b2"] {
            for window in [SyncWindow::full(), this_year()] {
                let from = Some(from);
                let read = stream(capabilities, from, window, folder.clone(), as_it_is()).await;
                assert_eq!(read.changed, [1, 2, 3, 4], "{from:?}: {}", read.sent);
                assert_eq!(read.present, Some(vec![1, 2, 3, 4]), "{from:?}");
                assert_eq!(read.cursor, "v1000;n5;g2;m40;r");
            }
        }
    }
}

/// The end rests on an open after the last message was read. The count's own is that one, but for a
/// window, which is counted before.
#[tokio::test]
async fn an_end_opens_the_folder_again_after_the_last_message_it_read() {
    for (capabilities, from, window, opens) in [
        (WITHOUT[1], None, SyncWindow::full(), 1),
        (WITHOUT[1], None, this_year(), 2),
        (WITHOUT[1], Some("v1000;n9;g2;r"), this_year(), 2),
        (QRESYNC, Some("v1000;n9;g2;m6"), SyncWindow::full(), 1),
        (QRESYNC, Some("v1000;n9;g2;m6"), this_year(), 1),
        (QRESYNC, Some("v1000;n9;g2;m6;r"), SyncWindow::full(), 1),
    ] {
        let read = read(capabilities, from, window, Folder::of(8), as_it_is()).await;
        assert!(!matches!(read.outcome(), PassOutcome::Listed { .. }));
        assert_eq!(read.asked("EXAMINE"), opens, "{from:?}: {}", read.sent);
    }
}

/// A folder made again unseen after its window was counted: the session holding the old one is told
/// of no message, and that is no word on the new one.
#[tokio::test]
async fn a_folder_made_again_after_its_window_was_counted_ends_no_pass() {
    for from in [None, Some("v1000;n10;g2;m6;r")] {
        let quirk: Quirk = Box::new(|command, folder| {
            if command.starts_with("UID FETCH ") && !command.contains("INTERNALDATE) (PARTIAL") {
                folder.uid_validity = 2000;
                return Some(String::new());
            }
            cut_search(command, folder)
        });
        let read = read(YAHOO, from, this_year(), Folder::of(9), quirk).await;
        let failed = matches!(read.failure, Some(PassFailure::Failed(_)));
        assert!(failed, "{from:?}: {:?}", read.items.last());
    }
}
