//! The order of an extended sort's answer, which is the point of asking the server to sort.

#![allow(clippy::field_reassign_with_default, clippy::assert_is_empty)]

use super::*;

fn lines(items: &[&str]) -> Vec<Vec<u8>> {
    items.iter().map(|line| line.as_bytes().to_vec()).collect()
}

#[test]
fn the_sequence_set_keeps_the_sort_order() {
    let got = parse_sorted(&lines(&[r#"ESEARCH (TAG "a5") UID ALL 9,4,7,2"#]));
    assert_eq!(got, [9, 4, 7, 2]);
}

#[test]
fn a_range_expands_ascending_whichever_end_is_written_first() {
    // RFC 5267 §3.2: ranges are "ordered in increasing numerical order after expansion", so
    // `7:5` is 5, 6, 7 and a descending run must be written as a list.
    assert_eq!(
        parse_sorted(&lines(&[r#"ESEARCH (TAG "a") UID ALL 12,5:7,3"#])),
        [12, 5, 6, 7, 3]
    );
    assert_eq!(
        parse_sorted(&lines(&[r#"ESEARCH (TAG "a") UID ALL 12,7:5,3"#])),
        [12, 5, 6, 7, 3]
    );
}

#[test]
fn other_return_data_around_all_is_skipped() {
    let got = parse_sorted(&lines(&[
        r#"ESEARCH (TAG "a") UID MIN 2 MAX 9 ALL 9,2 COUNT 2"#,
    ]));
    assert_eq!(got, [9, 2]);
}

#[test]
fn no_match_has_no_all() {
    assert!(parse_sorted(&lines(&[r#"ESEARCH (TAG "a") UID"#])).is_empty());
    assert!(parse_sorted(&lines(&[r#"ESEARCH (TAG "a") UID COUNT 0"#])).is_empty());
    assert!(parse_sorted(&[]).is_empty());
}

#[test]
fn other_untagged_lines_are_skipped_and_garbage_is_dropped() {
    let got = parse_sorted(&lines(&[
        "3 EXISTS",
        r#"esearch (TAG "a") uid all 4,x,2:z,1"#,
    ]));
    assert_eq!(got, [4, 1]);
    // `ALL` as the last token names no set.
    assert!(parse_sorted(&lines(&["ESEARCH UID ALL"])).is_empty());
}

#[test]
fn a_hostile_range_is_capped() {
    let got = parse_sorted(&lines(&["ESEARCH UID ALL 1:4294967295"]));
    assert_eq!(got.len(), MAX_SEARCH_UIDS);
}

/// What each real server sent for the eight messages of `tests/fixtures/esort_all.txt`: arrival
/// 1 to 4 January in UIDs 1 to 4, then 4 down to 1 June in UIDs 5 to 8.
#[test]
fn the_orders_the_real_servers_sent_read_in_sort_order() {
    let fixture = include_str!("../tests/fixtures/esort_all.txt");
    let mut read = 0;
    for row in fixture.lines() {
        let [server, criteria, line] = row.splitn(3, '\t').collect::<Vec<_>>()[..] else {
            panic!("a fixture row has three columns: {row}");
        };
        let line = line.strip_prefix("* ").unwrap().as_bytes().to_vec();
        let expected: &[u32] = match criteria {
            "ALL" => &[5, 6, 7, 8, 4, 3, 2, 1],
            "SINCE 3-Jun-2024 FLAGGED" => &[5, 6],
            c if c.starts_with("ALL (") => &[1, 2, 3, 4, 8, 7, 6, 5],
            _ => &[],
        };
        assert_eq!(parse_sorted(&[line]), expected, "{server}: {criteria}");
        read += 1;
    }
    assert_eq!(read, 12);
}

#[test]
fn a_plain_sort_answer_is_read_in_the_order_sent() {
    assert_eq!(parse_sorted(&lines(&["SORT 9 4 7 2"])), [9, 4, 7, 2]);
    assert_eq!(parse_sorted(&lines(&["sort 3 x 1"])), [3, 1]);
    assert!(parse_sorted(&lines(&["SORT"])).is_empty());
}
