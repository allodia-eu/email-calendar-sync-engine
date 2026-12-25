//! The count that decides whether a listing is whole, over the numbers an open can state.

use super::*;
use crate::mock_folder::{Folder, Quirk, serve};

fn extent(exists: Option<u32>, uid_next: Option<u32>) -> Extent {
    Extent { exists, uid_next }
}

/// Counts `found` messages, read while the folder went from stating `before` to `after`.
async fn counted(before: Extent, after: Extent, found: usize) -> bool {
    let answer = format!(
        "* OK [UIDVALIDITY 1000] v\r\n{}{}",
        after
            .exists
            .map_or(String::new(), |n| format!("* {n} EXISTS\r\n")),
        after
            .uid_next
            .map_or(String::new(), |n| format!("* OK [UIDNEXT {n}] n\r\n")),
    );
    let quirk: Quirk = Box::new(move |command, _| {
        if command.starts_with("EXAMINE") {
            return Some(answer.clone());
        }
        command.starts_with("UID ").then(String::new)
    });
    let (mut conn, _) = serve(&[], Folder::of(4), quirk).await;
    conn.select("INBOX").await.unwrap();
    conn.count(before, found).await.unwrap().is_some()
}

#[tokio::test]
async fn a_listing_is_whole_when_it_numbers_what_the_folder_states() {
    let four = extent(Some(4), Some(5));
    let (uncounted, endless) = (extent(None, Some(5)), extent(Some(4), None));
    for (before, after, found, whole) in [
        (four, four, 4, true),
        (four, four, 3, false),
        (four, four, 5, false),
        // One arrived, one was expunged, or both.
        (four, extent(Some(5), Some(6)), 5, false),
        (four, extent(Some(3), Some(5)), 3, false),
        (four, extent(Some(4), Some(6)), 4, false),
        // An open that states less than it might is no number to go by.
        (uncounted, uncounted, 0, false),
        (uncounted, uncounted, 4, false),
        (endless, endless, 4, false),
    ] {
        let counted = counted(before, after, found).await;
        assert_eq!(counted, whole, "{before:?} {after:?} {found}");
    }
}

/// Each of the three things a QRESYNC delta stands on.
#[test]
fn a_delta_that_listed_nothing_stands_on_all_that_the_server_said() {
    for (reconciled, vanished, arrivals) in [
        (true, true, true),
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let proof = Proof::of_changes(reconciled, vanished, arrivals);
        assert_eq!(proof.is_some(), reconciled && vanished && arrivals);
    }
}
