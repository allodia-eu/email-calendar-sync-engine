//! The count that decides whether a listing is whole, over the numbers an open can state.

use super::*;
use crate::mock_folder::{Folder, Quirk, serve};

fn extent(exists: Option<u32>, uid_next: Option<u32>) -> Extent {
    Extent { exists, uid_next }
}

/// Counts `listed` and `outside`, read while the folder went from stating `before` to `after`.
async fn counted(before: Extent, after: Extent, listed: &[u32], outside: usize) -> Counted {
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
    let listed = listed.iter().copied().collect();
    conn.count(before, &listed, outside).await.unwrap()
}

#[tokio::test]
async fn a_listing_is_whole_when_it_numbers_what_the_folder_states() {
    let four = extent(Some(4), Some(5));
    let whole = Counted::Whole(Proof(()));
    for (before, after, listed, outside, expected) in [
        (four, four, &[1, 2, 3, 4][..], 0, whole),
        (four, four, &[2, 3], 2, whole),
        (four, four, &[1, 2, 3], 0, Counted::Short),
        (four, four, &[1, 2, 3], 2, Counted::Short),
        // What arrived has a UID of its own, listed or not.
        (four, extent(Some(5), Some(6)), &[1, 2, 3, 4, 5], 0, whole),
        (
            four,
            extent(Some(5), Some(6)),
            &[1, 2, 3, 4],
            0,
            Counted::Moved,
        ),
        (four, four, &[1, 2, 3, 5], 0, Counted::Short),
        // One was expunged, and the number listed is right by accident.
        (
            four,
            extent(Some(3), Some(5)),
            &[1, 2, 4],
            0,
            Counted::Moved,
        ),
        (
            four,
            extent(Some(4), Some(6)),
            &[1, 2, 3, 5],
            0,
            Counted::Moved,
        ),
        (
            four,
            extent(Some(3), Some(4)),
            &[1, 2, 3],
            0,
            Counted::Moved,
        ),
        // An empty folder says so.
        (four, extent(Some(0), Some(5)), &[], 0, whole),
        (four, extent(Some(0), None), &[], 0, whole),
        (four, extent(None, Some(5)), &[], 0, Counted::Moved),
        (
            extent(None, Some(5)),
            extent(None, Some(5)),
            &[1, 2, 3, 4],
            0,
            Counted::Short,
        ),
        (
            extent(Some(4), None),
            extent(Some(4), None),
            &[],
            0,
            Counted::Short,
        ),
        (
            extent(Some(4), None),
            extent(Some(4), None),
            &[1, 2, 3, 4],
            0,
            Counted::Short,
        ),
    ] {
        let counted = counted(before, after, listed, outside).await;
        assert_eq!(
            counted, expected,
            "{before:?} {after:?} {listed:?} {outside}"
        );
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
