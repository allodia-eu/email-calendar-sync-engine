//! A message the server holds and gives no content of, or no flags, on every pass that asks for
//! some: asked for again, then named, and never called gone.

use super::*;

/// Every pass that reads content, and how much of it: the first sync, a renumbered folder's, a
/// resync whose arrivals are UIDs 3 and 4, each over the whole folder and in a window, and a
/// QRESYNC delta with the same arrivals, of a folder reconciled before and not. And the rest of a
/// backfill, UIDs 1 to 4.
fn passes() -> Vec<(&'static [&'static str], Option<&'static str>, SyncWindow)> {
    let mut passes = Vec::new();
    for window in [SyncWindow::full(), this_year()] {
        passes.extend([
            (QRESYNC, None, window),
            (WITHOUT[1], None, window),
            (QRESYNC, Some("v999;n5;g1;m7;r"), window),
            (WITHOUT[1], Some("v1000;n3;g1;r"), window),
            (QRESYNC, Some("v1000;n3;g1;m6;r"), window),
            (QRESYNC, Some("v1000;n3;g1;m6"), window),
            (WITHOUT[0], Some("v1000;n5;g1;m7;b5"), window),
        ]);
    }
    passes
}

/// UID 3 left out of any answer that would hold its content, in the ways a server does that.
fn without_content(command: &str, folder: &Folder, with: &str) -> Option<String> {
    let arguments = command.strip_prefix("UID FETCH ")?;
    if !arguments.contains("ENVELOPE") || !folder.messages.contains_key(&3) {
        return None;
    }
    let mut without = folder.clone();
    without.messages.remove(&3);
    let named = folder.in_set(arguments.split_once(' ')?.0).contains(&3);
    named.then(|| with.to_owned() + &without.fetch(arguments))
}

const LEFT_OUT: [&str; 3] = [
    "* NO message 3 unreadable\r\n",
    "* 3 FETCH (UID 3x FLAGS () RFC822.SIZE 10)\r\n",
    "* 3 FETCH (UID 3 FLAGS (\\Seen))\r\n",
];

/// The host holds UID 3, or has never seen it. It is not gone, and it is named so that no cursor
/// moves past it unseen.
#[tokio::test]
async fn a_message_the_server_holds_and_does_not_give_is_present_and_named() {
    for (capabilities, from, window) in passes() {
        for with in LEFT_OUT {
            let name = format!("{capabilities:?} {from:?} {window:?} {with}");
            let quirk: Quirk = Box::new(|command, folder| without_content(command, folder, with));
            let read = read(capabilities, from, window, Folder::of(4), quirk).await;
            assert_eq!(read.unreadable(), [3], "{name}: {}", read.sent);
            assert!(!read.changed().contains(&3), "{name}");
            assert!(read.changed().contains(&4), "{name}");
            match read.outcome() {
                PassOutcome::Complete { .. } => {
                    assert_eq!(read.present(), [1, 2, 3, 4], "{name}: {}", read.sent);
                }
                PassOutcome::Exhausted { .. } => assert_eq!(from, Some("v1000;n3;g1;m6;r")),
                PassOutcome::Listed { .. } => assert_eq!(from, Some("v1000;n5;g1;m7;b5")),
                other => panic!("{name}: {other:?}"),
            }
        }
    }
}

/// The flags of a message already stored, left out of a pass that reads every one.
#[tokio::test]
async fn flags_the_server_does_not_give_are_asked_for_again_and_then_named() {
    for window in [SyncWindow::full(), this_year()] {
        for times in [1, usize::MAX] {
            let mut left = times;
            let quirk: Quirk = Box::new(move |command, folder| {
                let arguments = command.strip_prefix("UID FETCH ")?;
                let set = arguments.strip_suffix(" (UID FLAGS)")?;
                if left == 0 || !folder.in_set(set).contains(&3) {
                    return None;
                }
                left -= 1;
                let mut without = folder.clone();
                without.messages.remove(&3);
                Some(without.fetch(arguments))
            });
            let read = read(WITHOUT[1], Some(RECONCILED), window, Folder::of(4), quirk).await;
            read.completes_with(&[1, 2, 3, 4]);
            let patched = read.uids(|c| c.patched.iter().map(|p| uid(p.key.as_str())).collect());
            let given = times == 1;
            assert_eq!(patched.contains(&3), given, "{window:?}");
            assert_eq!(read.unreadable().is_empty(), given, "{window:?}");
        }
    }
}

/// Above a message limit no search says whether the message is still there, and the dates do.
#[tokio::test]
async fn above_a_message_limit_a_message_not_given_is_named_and_one_expunged_is_let_go() {
    for (from, window) in [
        (None, SyncWindow::full()),
        (None, this_year()),
        (Some("v1000;n3;g1;r"), SyncWindow::full()),
        (Some("v1000;n3;g1;r"), this_year()),
    ] {
        for expunged in [false, true] {
            let quirk: Quirk = Box::new(move |command, folder| {
                let answer =
                    without_content(command, folder, "").or_else(|| cut_search(command, folder))?;
                if expunged && command.contains("ENVELOPE") {
                    folder.messages.remove(&3);
                }
                Some(answer)
            });
            let read = read(YAHOO, from, window, Folder::of(9), quirk).await;
            assert!(matches!(read.outcome(), PassOutcome::Complete { .. }));
            let unread: &[u32] = if expunged { &[] } else { &[3] };
            assert_eq!(
                read.unreadable(),
                unread,
                "{from:?} {window:?}: {}",
                read.sent
            );
            assert!(expunged || read.present().contains(&3));
            assert!(read.present().ends_with(&[4, 5, 6, 7, 8, 9]));
        }
    }
}

/// A message filed while the pass runs, and mentioned by the server, makes up the number the folder
/// opened with. It does not stand in for the one left out.
#[tokio::test]
async fn a_message_filed_meanwhile_does_not_hide_one_left_out() {
    let quirk: Quirk = Box::new(|command, folder| {
        without_content(command, folder, "* 5 FETCH (UID 5 FLAGS ())\r\n")
    });
    let from = Some("v1000;n3;g1;r");
    let read = read(WITHOUT[1], from, SyncWindow::full(), Folder::of(4), quirk).await;
    assert_eq!(read.unreadable(), [3], "{}", read.sent);
    read.completes_with(&[1, 2, 3, 4, 5]);
}

/// The same passes read as a stream, whose chunks have no place to name the message.
#[tokio::test]
async fn a_stream_fails_at_a_message_it_cannot_read_and_stores_no_cursor_past_it() {
    for (capabilities, from, window) in passes() {
        let quirk: Quirk =
            Box::new(|command, folder| without_content(command, folder, LEFT_OUT[0]));
        // Five groups of two, so that some checkpoint before the one with UID 3.
        let (conn, _) = serve(capabilities, Folder::of(8), quirk).await;
        let provider = ImapProvider::with_connection(conn, inbox());
        let (account, state) = (account(), from.map(SyncState::new));
        let mut stream = provider.stream_email(&account, state.as_ref(), window.into(), 2, 0);
        let (mut changed, mut last, mut failure) = (Vec::new(), None, None);
        while let Some(item) = stream.next().await {
            match item {
                Ok(chunk) => {
                    changed.extend(chunk.changed.iter().map(|m| uid(m.id.as_str())));
                    last = chunk.advance_to.or(last);
                }
                Err(error) => failure = Some(error),
            }
        }
        let name = format!("{capabilities:?} {from:?} {window:?}");
        let failure = failure.unwrap_or_else(|| panic!("{name} ended"));
        assert_eq!(failure.class(), FailureClass::Permanent, "{name}");
        assert!(changed.contains(&4) && !changed.contains(&3), "{name}");
        // A backfill keeps the groups above; a delta moves nothing.
        let kept = last.map(|state| state.as_str().to_owned());
        let backfill = from.is_none_or(|from| from.starts_with("v999"));
        assert_eq!(kept.is_some(), backfill, "{name}: {kept:?}");
        assert!(kept.is_none_or(|kept| kept.ends_with(";b5")), "{name}");
    }
}

/// Left out once and given when asked again, or expunged as its group was read: nothing is left to
/// name.
#[tokio::test]
async fn a_message_left_out_once_is_asked_for_again_and_one_expunged_is_let_go() {
    for (capabilities, from, window) in passes() {
        for expunged in [false, true] {
            let name = format!("{capabilities:?} {from:?} {window:?} {expunged}");
            let mut before = true;
            let quirk: Quirk = Box::new(move |command, folder| {
                let answer = without_content(command, folder, "").filter(|_| before)?;
                before = false;
                if expunged {
                    folder.messages.remove(&3);
                }
                Some(answer)
            });
            let read = read(capabilities, from, window, Folder::of(4), quirk).await;
            read.outcome();
            assert_eq!(read.unreadable(), [] as [u32; 0], "{name}");
            assert_eq!(read.changed().contains(&3), !expunged, "{name}");
            if expunged && window == SyncWindow::full() {
                assert!(!read.present().contains(&3), "{name}");
            }
        }
    }
}
