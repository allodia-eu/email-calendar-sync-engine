//! Reading a `UID SEARCH` result: which UIDs it names, and whether that is all it had to name.
//!
//! What a window's search leaves out is removed from the store, so a result with a part nobody
//! can read, or one line of several, must not pass for the whole. A server that found nothing may
//! send no line at all, which looks the same as a lost one.

/// The most UIDs one search result is expanded to. A bound on what a hostile server's
/// `ALL 1:4294967295` can make the client allocate, far above any mailbox a window covers.
pub(crate) const MAX_SEARCH_UIDS: usize = 4_000_000;

/// What the untagged responses to a `UID SEARCH` said.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) uids: Vec<u32>,
    /// Whether there was a `SEARCH` or `ESEARCH` line. Without one, no match and a lost answer
    /// read alike.
    pub(crate) answered: bool,
    /// Whether every part of those lines was read, and none cut at [`MAX_SEARCH_UIDS`].
    pub(crate) whole: bool,
}

/// Reads every search result line: the classic `SEARCH <n> <n> …` (RFC 3501 §7.2.5), and the
/// extended `ESEARCH … ALL <sequence-set>` (RFC 9051 §7.3.4) with its ranges expanded, since the
/// caller fetches the list. A server may split a long result over several. Other lines are
/// skipped.
pub(crate) fn parse_search(lines: &[Vec<u8>]) -> Found {
    let mut found = Found {
        uids: Vec::new(),
        answered: false,
        whole: true,
    };
    for line in lines {
        let text = String::from_utf8_lossy(line);
        let mut tokens = text.split_whitespace();
        let Some(head) = tokens.next() else { continue };
        if head.eq_ignore_ascii_case("SEARCH") {
            found.answered = true;
            // `SEARCH 3 7 9 (MODSEQ 12)`: the UIDs end where the mod-sequence begins (RFC 7162
            // §3.1.5).
            for token in tokens.take_while(|token| !token.starts_with('(')) {
                found.take(token);
            }
        } else if head.eq_ignore_ascii_case("ESEARCH") {
            found.answered = true;
            // `ESEARCH (TAG "a3") UID ALL 1:3,7`; no `ALL` is no match (RFC 4731 §3.1).
            if tokens.any(|token| token.eq_ignore_ascii_case("ALL")) {
                match tokens.next() {
                    Some(set) => set.split(',').for_each(|range| found.take(range)),
                    None => found.whole = false,
                }
            }
        }
    }
    found
}

/// The number an `ESEARCH … COUNT <n>` line states (RFC 4731 §3.1).
pub(crate) fn parse_count(lines: &[Vec<u8>]) -> Option<usize> {
    lines.iter().find_map(|line| {
        let text = String::from_utf8_lossy(line);
        let mut tokens = text.split_whitespace();
        if !tokens.next()?.eq_ignore_ascii_case("ESEARCH") {
            return None;
        }
        tokens.find(|token| token.eq_ignore_ascii_case("COUNT"))?;
        tokens.next()?.parse().ok()
    })
}

impl Found {
    /// Adds one UID or `a:b` range, its ends in either order.
    fn take(&mut self, range: &str) {
        let (first, last) = range.split_once(':').unwrap_or((range, range));
        let (Ok(first @ 1..), Ok(last @ 1..)) = (first.parse::<u32>(), last.parse::<u32>()) else {
            self.whole = false;
            return;
        };
        let (first, last) = (first.min(last), first.max(last));
        let room = MAX_SEARCH_UIDS.saturating_sub(self.uids.len());
        let named = usize::try_from(last - first).unwrap_or(usize::MAX);
        self.whole &= named < room; // `named` is one less than the UIDs in the range.
        self.uids.extend((first..=last).take(room));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(lines: &[&str]) -> (Vec<u32>, bool, bool) {
        let lines: Vec<Vec<u8>> = lines.iter().map(|line| line.as_bytes().to_vec()).collect();
        let found = parse_search(&lines);
        (found.uids, found.answered, found.whole)
    }

    #[test]
    fn a_result_is_every_uid_of_every_line() {
        for (lines, uids) in [
            (&["SEARCH 3 7 9"][..], &[3, 7, 9][..]),
            (&["SEARCH"], &[]),
            (&["search 3 7 (MODSEQ 12)"], &[3, 7]),
            (&["ESEARCH (TAG \"a3\") UID ALL 1:3,7"], &[1, 2, 3, 7]),
            // A range may name its ends in either order (RFC 9051 `seq-range`).
            (&["ESEARCH (TAG \"a3\") UID ALL 9:7"], &[7, 8, 9]),
            (&["ESEARCH (TAG \"a3\") UID ALL 2 MODSEQ 12"], &[2]),
            (&["ESEARCH (TAG \"a3\") UID"], &[]),
            (&["SEARCH 1", "4 EXISTS", "SEARCH 2 3"], &[1, 2, 3]),
            (
                &["SEARCH 1", "ESEARCH (TAG \"a3\") UID ALL 2:3"],
                &[1, 2, 3],
            ),
        ] {
            assert_eq!(found(lines), (uids.to_vec(), true, true), "{lines:?}");
        }
    }

    #[test]
    fn a_part_that_is_no_uid_is_not_a_whole_result() {
        for (line, uids) in [
            ("SEARCH 3 x 9", &[3, 9][..]),
            ("SEARCH 0", &[]),
            ("ESEARCH (TAG \"a3\") UID ALL 1:*", &[]),
            ("ESEARCH (TAG \"a3\") UID ALL 1,,3", &[1, 3]),
            ("ESEARCH (TAG \"a3\") UID ALL", &[]),
        ] {
            assert_eq!(found(&[line]), (uids.to_vec(), true, false), "{line}");
        }
    }

    #[test]
    fn a_count_is_the_number_an_extended_result_states() {
        for (line, count) in [
            ("ESEARCH (TAG \"a3\") UID COUNT 12", Some(12)),
            ("esearch (TAG \"a3\") UID MIN 2 COUNT 0", Some(0)),
            ("ESEARCH (TAG \"a3\") UID COUNT x", None),
            ("ESEARCH (TAG \"a3\") UID", None),
            ("SEARCH 1 2", None),
        ] {
            assert_eq!(parse_count(&[line.as_bytes().to_vec()]), count, "{line}");
        }
    }

    #[test]
    fn no_result_line_is_no_answer() {
        assert_eq!(found(&["OK noted", "4 EXISTS"]), (Vec::new(), false, true));
    }

    /// A server announcing every UID there could be must not make the client allocate for them.
    #[test]
    fn a_hostile_range_is_bounded_and_not_whole() {
        let (uids, answered, whole) = found(&["ESEARCH (TAG \"a3\") UID ALL 1:4294967295"]);
        assert_eq!(
            (uids.len(), answered, whole),
            (MAX_SEARCH_UIDS, true, false)
        );
        let all = format!("ESEARCH (TAG \"a3\") UID ALL 1:{MAX_SEARCH_UIDS}");
        let (uids, _, whole) = found(&[&all]);
        assert_eq!((uids.len(), whole), (MAX_SEARCH_UIDS, true));
    }
}
