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

/// The flags and the search leave UID 3 out, and its date does not.
#[tokio::test]
async fn a_search_shorter_than_the_folder_is_settled_by_the_dates() {
    let quirk: Quirk = Box::new(|command, folder| {
        let dated = command.contains("INTERNALDATE)");
        silent_on(3, command, folder).filter(|_| !dated)
    });
    let from = Some("v1000;n9;g2;r");
    let read = read(WITHOUT[1], from, SyncWindow::full(), Folder::of(8), quirk).await;
    read.completes_with(&[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(read.unreadable(), [3], "{}", read.sent);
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
    for capabilities in [yahoo, WITHOUT[1]] {
        for from in [None, Some("v1000;n2579;g2;r")] {
            let quirk: Quirk = Box::new(|command, folder| newest_but_one(command, folder, 1000));
            let read = read(capabilities, from, this_year(), Folder::of(2578), quirk).await;
            read.completes_with(&all);
        }
    }
}

/// No `UIDNEXT`, no row for the newest message, and a search that names nothing. The folder states
/// four messages, so it is not an empty one.
#[tokio::test]
async fn a_folder_that_names_nothing_and_states_messages_is_not_empty() {
    let mut folder = Folder::of(4);
    folder.uid_next = None;
    for from in [None, Some("v1000;n5;g2;m6;r"), Some("v999;n5;g2;r")] {
        for window in [SyncWindow::full(), this_year()] {
            for line in ["* SEARCH\r\n", ""] {
                let quirk = || -> Quirk {
                    Box::new(move |command, _| {
                        let answered = command.starts_with("UID ");
                        answered
                            .then(|| command.contains("SEARCH").then_some(line))?
                            .map(str::to_owned)
                            .or(Some(String::new()))
                    })
                };
                let name = format!("{from:?} {window:?} {line}");
                let feed = read(WITHOUT[1], from, window, folder.clone(), quirk()).await;
                let short = stream(WITHOUT[1], from, window, folder.clone(), quirk()).await;
                unproven(&feed, &short, &name);
                // And the mail comes with the first pass that is told of it.
                let next = Some(short.cursor.as_str());
                let healed = stream(WITHOUT[1], next, window, folder.clone(), as_it_is()).await;
                assert_eq!(
                    healed.present,
                    Some(vec![1, 2, 3, 4]),
                    "{name}: {}",
                    healed.sent
                );
                if from.is_none() {
                    assert_eq!(healed.changed, [1, 2, 3, 4], "{name}: {}", healed.sent);
                }
            }
        }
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

/// A server that will not list a folder is asked for its dates.
#[tokio::test]
async fn a_folder_the_server_refuses_to_list_is_counted_by_its_dates() {
    let mut folder = Folder::of(8);
    folder.messages.remove(&4);
    for refusal in ["%tag NO not now\r\n", "%tag BAD what\r\n"] {
        for from in [None, Some("v1000;n9;g2;m6;r"), Some("v1000;n9;g2;m6")] {
            for capabilities in [WITHOUT[1], QRESYNC] {
                let quirk: Quirk = Box::new(move |command, _| {
                    command
                        .starts_with("UID SEARCH")
                        .then(|| refusal.to_owned())
                });
                let window = SyncWindow::full();
                let read = read(capabilities, from, window, folder.clone(), quirk).await;
                if (capabilities, from) != (QRESYNC, Some("v1000;n9;g2;m6;r")) {
                    read.completes_with(&[1, 2, 3, 5, 6, 7, 8]);
                }
            }
        }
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

/// A folder that is never told whole costs one read of its dates a pass, and none while it is quiet
/// and larger than what is read for that.
#[tokio::test]
async fn a_folder_never_told_whole_costs_a_bounded_read_a_pass() {
    let capabilities: &[&str] = &["MESSAGELIMIT=1000", "PARTIAL", "XYMHIGHESTMODSEQ"];
    for (messages, first, quiet) in [(2578, 3, 3), (12_000, 12, 0)] {
        let quirk = || -> Quirk {
            Box::new(|command, folder| {
                if command.contains("INTERNALDATE)") {
                    return silent_on(1, command, folder);
                }
                newest_but_one(command, folder, 1000)
            })
        };
        let folder = Folder::of(messages);
        let from = format!("v1000;n{};g2;m6;r", messages + 1);
        let mut read = stream(
            capabilities,
            Some(&from),
            this_year(),
            folder.clone(),
            quirk(),
        )
        .await;
        let pages = |read: &Streamed| read.sent.matches("(PARTIAL").count();
        assert_eq!(pages(&read), first, "{}", read.present.is_none());
        let mut moved = folder.clone();
        moved.modseq = 8;
        read = stream(
            capabilities,
            Some(&read.cursor),
            this_year(),
            moved.clone(),
            quirk(),
        )
        .await;
        assert_eq!((pages(&read), read.present), (first, None));
        for _ in 0..2 {
            let from = Some(read.cursor.as_str());
            let next = stream(capabilities, from, this_year(), moved.clone(), quirk()).await;
            assert_eq!(pages(&next), quiet);
            assert!(!next.sent.contains("(UID FLAGS)"));
            assert_eq!((next.present.clone(), &next.cursor), (None, &read.cursor));
            read = next;
        }
        // The next change has it asked again. Every arrival was read, so nothing is read twice.
        moved.modseq = 9;
        let from = Some(read.cursor.as_str());
        let healed = stream(capabilities, from, this_year(), moved, as_it_is()).await;
        assert_eq!(healed.changed, [] as [u32; 0]);
        assert_eq!(
            healed.present.map(|uids| uids.len()),
            Some(messages as usize)
        );
        assert!(healed.cursor.ends_with(";r"), "{}", healed.cursor);
    }
}

/// A `CHANGEDSINCE` row that names no message at all.
#[tokio::test]
async fn a_change_that_names_no_message_does_not_end_a_delta() {
    for row in [
        "* 3 FETCH (FLAGS (\\Seen))\r\n",
        "* 3 FETCH (UID 3x FLAGS ())\r\n",
    ] {
        let quirk: Quirk =
            Box::new(|command, _| command.contains("CHANGEDSINCE").then(|| row.to_owned()));
        let from = Some("v1000;n5;g2;m6;r");
        let read = read(QRESYNC, from, SyncWindow::full(), Folder::of(4), quirk).await;
        read.completes_with(&[1, 2, 3, 4]);
    }
}

/// A backfill that could not be told whole, then interrupted, then resumed by a healthy server:
/// what its first part missed is still fetched.
#[tokio::test]
async fn a_message_missed_before_an_interruption_is_fetched_after_it() {
    for window in [SyncWindow::full(), this_year()] {
        let mut groups = 0;
        let quirk: Quirk = Box::new(move |command, folder| {
            groups += u32::from(command.contains("ENVELOPE"));
            if groups == 4 {
                return Some(crate::mock_folder::CLOSED.to_owned());
            }
            silent_on(7, command, folder)
        });
        let (conn, _) = serve(WITHOUT[1], Folder::of(8), quirk).await;
        let provider = ImapProvider::with_connection(conn, inbox());
        let account = account();
        let mut cursor = None;
        let mut cut = provider.stream_email(&account, None, window.into(), 2, 0);
        while let Some(Ok(chunk)) = cut.next().await {
            cursor = chunk.advance_to.or(cursor);
        }
        let mut cursor = cursor.unwrap().as_str().to_owned();
        assert!(cursor.contains(";b"), "{cursor}");
        let mut changed = Vec::new();
        for _ in 0..2 {
            let from = Some(cursor.as_str());
            let read = stream(WITHOUT[1], from, window, Folder::of(8), as_it_is()).await;
            changed.extend(read.changed);
            cursor = read.cursor;
        }
        assert!(changed.contains(&7), "{window:?}: {changed:?} {cursor}");
        assert!(cursor.ends_with(";r"), "{cursor}");
    }
}

/// A cursor of an older build over a folder too large for a quiet pass to read the dates of: it was
/// never listed, so the first pass reads them all the same, and the ones after it do not.
#[tokio::test]
async fn a_large_quiet_folder_of_an_older_build_is_counted_once() {
    let capabilities: &[&str] = &["MESSAGELIMIT=1000", "PARTIAL", "XYMHIGHESTMODSEQ"];
    let folder = || Folder::of(12_000);
    let cut = || -> Quirk { Box::new(|command, folder| newest_but_one(command, folder, 1000)) };
    let from = Some("v1000;n12001;g1;m7;r");
    let first = stream(capabilities, from, SyncWindow::full(), folder(), cut()).await;
    assert_eq!(first.present.map(|uids| uids.len()), Some(12_000));
    assert_eq!(first.cursor, "v1000;n12001;g2;m7;r");
    // One that the server keeps short is not read again until something changes.
    let short = || -> Quirk {
        Box::new(|command, folder| {
            newest_but_one(command, folder, 1000).or_else(|| silent_on(1, command, folder))
        })
    };
    let mut from = "v1000;n12001;g1;m7;r".to_owned();
    for pages in [12, 0] {
        let read = stream(
            capabilities,
            Some(&from),
            SyncWindow::full(),
            folder(),
            short(),
        )
        .await;
        assert_eq!(read.sent.matches("(PARTIAL").count(), pages);
        assert_eq!(
            (read.present, read.cursor.as_str()),
            (None, "v1000;n12001;g2;m7")
        );
        from = read.cursor;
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

/// A folder too large to be listed twice without need, counted and then made again unseen. The
/// session holding the old one is told of no message, and that is no word on the new one.
#[tokio::test]
async fn a_large_folder_made_again_after_its_window_was_counted_ends_no_pass() {
    let capabilities: &[&str] = &["MESSAGELIMIT=1000", "PARTIAL", "XYMHIGHESTMODSEQ"];
    for from in [None, Some("v1000;n12001;g2;m6;r")] {
        let quirk: Quirk = Box::new(|command, folder| {
            if command.starts_with("UID FETCH ") && !command.contains("INTERNALDATE) (PARTIAL") {
                folder.uid_validity = 2000;
                return Some(String::new());
            }
            newest_but_one(command, folder, 1000)
        });
        let read = read(capabilities, from, this_year(), Folder::of(12_000), quirk).await;
        assert!(
            matches!(read.failure, Some(PassFailure::Failed(_))),
            "{from:?}: {:?}",
            read.items.last()
        );
    }
}
