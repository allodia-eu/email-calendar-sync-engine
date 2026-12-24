//! A backfill whose first listing came short counts the folder once more before it ends.

use engine_core::sync::Widening;

use super::{
    stream::{Streamed, drain, stream},
    *,
};

/// Neither the search nor the dates name `uid`, until the content of `after` groups was read.
fn short_until(uid: u32, after: usize) -> Quirk {
    let mut groups = 0;
    Box::new(move |command, folder| {
        groups += usize::from(command.contains("ENVELOPE"));
        let listing = command.starts_with("UID SEARCH ") || command.contains("INTERNALDATE)");
        if groups >= after || !listing {
            return None;
        }
        let mut without = folder.clone();
        without.messages.remove(&uid);
        Some(without.answer(command))
    })
}

fn whole(read: &Streamed, cursor: &str) {
    let all: Vec<u32> = (1..=8).collect();
    assert_eq!(read.changed, all, "{}", read.sent);
    assert_eq!(read.present, Some(all), "{}", read.sent);
    assert_eq!(read.cursor, cursor, "{}", read.sent);
}

#[tokio::test]
async fn a_listing_that_came_short_early_is_taken_again_at_the_end() {
    for capabilities in [WITHOUT[1], QRESYNC, &["ESEARCH"]] {
        for from in [None, Some("v999;n9;g2;r")] {
            let read = stream(
                capabilities,
                from,
                this_year(),
                Folder::of(8),
                short_until(3, 2),
            );
            whole(&read.await, "v1000;n9;g2;m7;r");
        }
    }
}

/// The message it now names was in no group, and it is not given: named, as one of a group is.
#[tokio::test]
async fn what_the_second_listing_names_and_the_server_does_not_give_is_named() {
    let mut listed = short_until(3, 2);
    let quirk: Quirk = Box::new(move |command, folder| {
        listed(command, folder).or_else(|| unread::without_content(command, folder, ""))
    });
    let read = read(WITHOUT[1], None, this_year(), Folder::of(8), quirk).await;
    read.completes_with(&[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(read.unreadable(), [3], "{}", read.sent);
}

/// The rest of an interrupted backfill: nothing it read is missing, so the pass after it lists the
/// folder and does not fetch it again.
#[tokio::test]
async fn a_resumed_backfill_counts_again_before_it_doubts_what_it_read() {
    let from = Some("v1000;n9;g2;m7;b7");
    let read = stream(
        WITHOUT[1],
        from,
        this_year(),
        Folder::of(8),
        short_until(3, 2),
    )
    .await;
    assert_eq!(read.changed, [1, 2, 3, 4, 5, 6], "{}", read.sent);
    assert_eq!(
        (read.present, read.cursor.as_str()),
        (None, "v1000;n9;g2;m7")
    );
}

/// Named too late by more than one group holds: the next pass reads the folder, a group at a time.
#[tokio::test]
async fn a_second_listing_that_names_many_more_leaves_them_to_the_next_pass() {
    let all: Vec<u32> = (1..=1200).collect();
    let mut first = true;
    let quirk: Quirk = Box::new(move |command, folder| {
        let listing = command.starts_with("UID SEARCH ") || command.contains("INTERNALDATE)");
        first &= !command.contains("ENVELOPE");
        (first && listing).then(|| {
            let mut without = folder.clone();
            without.messages.retain(|uid, _| *uid > 1198);
            without.answer(command)
        })
    });
    let read = stream(WITHOUT[1], None, this_year(), Folder::of(1200), quirk).await;
    assert_eq!(
        (read.present, read.cursor.as_str()),
        (None, "v1000;n1201;g2;m7;x")
    );
    let from = Some(read.cursor.as_str());
    let next = stream(WITHOUT[1], from, this_year(), Folder::of(1200), as_it_is()).await;
    assert_eq!((next.changed, next.present), (all.clone(), Some(all)));
}

/// The second listing names 3 and 4, and 4 is refused for now: 3 is kept, and the pass does not
/// answer for 4.
#[tokio::test]
async fn a_message_the_second_listing_names_and_the_server_refuses_for_now_is_not_let_go() {
    let mut short = true;
    let quirk: Quirk = Box::new(move |command, folder| {
        short &= !command.contains("ENVELOPE");
        if command.starts_with("UID SEARCH ") || command.contains("INTERNALDATE)") {
            return short.then(|| {
                let mut without = folder.clone();
                without.messages.retain(|uid, _| ![3, 4].contains(uid));
                without.answer(command)
            });
        }
        let (set, items) = command.strip_prefix("UID FETCH ")?.split_once(' ')?;
        let named = folder.in_set(set);
        let refused = items.contains("ENVELOPE") && named.contains(&4);
        let code = if named.len() == 1 {
            "[UNAVAILABLE] "
        } else {
            ""
        };
        refused.then(|| format!("%tag NO {code}cannot read it\r\n"))
    });
    let read = stream(WITHOUT[1], None, this_year(), Folder::of(8), quirk).await;
    assert_eq!(read.changed, [1, 2, 3, 5, 6, 7, 8], "{}", read.sent);
    assert_eq!(
        (read.present, read.cursor.as_str()),
        (None, "v1000;n9;g2;m7;x")
    );
}

/// A band ends on the cursor it keeps, `;r` and all, once its second listing is whole.
#[tokio::test]
async fn a_band_whose_listing_came_short_early_is_counted_again() {
    let kept = "v1000;n9;g2;m7;r";
    let widening = Widening::new(
        SyncWindow::since(CalendarDate::new(2026, 4, 1).unwrap()).into(),
        this_year().into(),
    )
    .unwrap();
    for (short_for, cursor) in [(2, kept), (usize::MAX, "v1000;n9;g2;m7;x")] {
        let quirk = short_until(3, short_for);
        let (conn, sent) = serve(WITHOUT[1], Folder::of(8), quirk).await;
        let provider = ImapProvider::with_connection(conn, inbox());
        let (account, state) = (account(), SyncState::new(kept));
        let read = drain(provider.widen_email(&account, &state, &widening, 2, 0)).await;
        assert_eq!(read.cursor, cursor, "{}", sent.lock().unwrap());
        assert_eq!(read.changed.contains(&3), cursor == kept);
    }
}
