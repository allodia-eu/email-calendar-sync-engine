//! A message whose date nobody can read, on the passes that ask by date. The engine admits it to
//! any window, so a host may hold it, and no pass may call it gone.

use engine_core::sync::Widening;

use super::{
    stream::{drain, stream},
    *,
};
use crate::mock_folder::UNDATED;

/// UID 1 before the window, 2 undated, the rest in it.
fn folder() -> Folder {
    let mut folder = Folder::of(4);
    folder.messages.insert(1, BEFORE);
    folder.messages.insert(2, UNDATED);
    folder
}

/// What the server names on each side of the floor is short of the folder by one, so the dates are
/// read, and they show which.
#[tokio::test]
async fn an_undated_message_is_not_counted_as_mail_outside_the_window() {
    for capabilities in [&["ESEARCH"][..], WITHOUT[1], &["QRESYNC", "ESEARCH"]] {
        for from in [None, Some("v1000;n5;g2;m6"), Some("v999;n5;g2;r")] {
            let name = format!("{capabilities:?} {from:?}");
            let feed = read(capabilities, from, this_year(), folder(), as_it_is()).await;
            feed.completes_with(&[2, 3, 4]);
            let read = stream(capabilities, from, this_year(), folder(), as_it_is()).await;
            assert_eq!(read.present, Some(vec![2, 3, 4]), "{name}: {}", read.sent);
            assert!(read.cursor.ends_with(";r"), "{name}");
        }
    }
}

/// In no band, since the window it widens has it: the band is counted and the cursor kept.
#[tokio::test]
async fn an_undated_message_is_in_no_band_and_costs_it_no_proof() {
    let kept = "v1000;n5;g2;m7;r";
    let widening = Widening::new(
        this_year().into(),
        SyncWindow::since(CalendarDate::new(2025, 1, 1).unwrap()).into(),
    )
    .unwrap();
    for capabilities in [&["ESEARCH"][..], WITHOUT[1]] {
        let (conn, sent) = serve(capabilities, folder(), as_it_is()).await;
        let provider = ImapProvider::with_connection(conn, inbox());
        let (account, state) = (account(), SyncState::new(kept));
        let read = drain(provider.widen_email(&account, &state, &widening, 2, 0)).await;
        let sent = sent.lock().unwrap().clone();
        assert_eq!(
            (read.changed, read.cursor.as_str()),
            (vec![1], kept),
            "{sent}"
        );
        assert!(sent.contains("INTERNALDATE)"), "{sent}");
    }
}

/// The days beside a floor, and the floor itself: each message is on one side.
#[tokio::test]
async fn every_dated_message_is_on_one_side_of_a_floor() {
    let mut folder = Folder::of(4);
    for (uid, day) in [(1, "30-Dec-2025"), (2, "31-Dec-2025"), (3, "1-Jan-2026")] {
        folder.messages.insert(uid, day);
    }
    // The window reaches one server day past its floor.
    for (capabilities, asked) in [
        (
            &["ESEARCH"][..],
            "UID SEARCH RETURN (COUNT) BEFORE 31-Dec-2025",
        ),
        (WITHOUT[1], "UID SEARCH BEFORE 31-Dec-2025"),
    ] {
        let read = read(capabilities, None, this_year(), folder.clone(), as_it_is()).await;
        read.completes_with(&[2, 3, 4]);
        assert_eq!(read.asked(asked), 1, "{}", read.sent);
        assert_eq!(read.asked("INTERNALDATE)"), 0, "{}", read.sent);
    }
}
