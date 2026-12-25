//! The answer to an extended `UID SORT` (RFC 5267): the matched UIDs **in sort order**.
//!
//! `* ESEARCH (TAG "a5") UID ALL 9,7:5,2` carries the order in the sequence-set: its elements
//! are listed as the sort puts them. A range is not an order of its own. RFC 5267 §3.2 has every
//! range "ordered in increasing numerical order after expansion", so `7:5` and `5:7` are both
//! 5, 6, 7, and a server that means 7, 6, 5 writes `7,6,5` (its §3.3 example does exactly that).
//! [`parse_search`](crate::parse_search) expands a range the same way, but it is the UID set a
//! window needs, and this is the one that keeps the order; they read the same line alike.
//!
//! A server that answers a plain `* SORT 3 1 2` is read too, in the order sent.
//!
//! A search with no match answers with no `ALL` at all (RFC 4731 §3.1).

use crate::parse_search::MAX_SEARCH_UIDS;

/// The UIDs of the first `ESEARCH` line among `lines`, in the order the sort gave them. Empty
/// when there is none or it has no `ALL`.
pub(crate) fn parse_sorted(lines: &[Vec<u8>]) -> Vec<u32> {
    for line in lines {
        let text = String::from_utf8_lossy(line);
        let mut tokens = text.split_whitespace();
        let Some(head) = tokens.next() else { continue };
        if head.eq_ignore_ascii_case("SORT") {
            // A server that answers a plain `* SORT 3 1 2` despite `RETURN` (RFC 5256 §4): the
            // numbers are the UIDs in sort order.
            return tokens
                .filter_map(|token| token.parse().ok())
                .take(MAX_SEARCH_UIDS)
                .collect();
        }
        if !head.eq_ignore_ascii_case("ESEARCH") {
            continue;
        }
        if !tokens
            .by_ref()
            .any(|token| token.eq_ignore_ascii_case("ALL"))
        {
            return Vec::new();
        }
        return tokens.next().map(expand).unwrap_or_default();
    }
    Vec::new()
}

/// A sequence-set, element by element: a single number as itself, `a:b` as every number from the
/// lower to the higher, ascending. Capped at [`MAX_SEARCH_UIDS`].
fn expand(set: &str) -> Vec<u32> {
    let mut uids = Vec::new();
    for element in set.split(',') {
        let (first, last) = element.split_once(':').unwrap_or((element, element));
        let (Ok(first), Ok(last)) = (first.parse::<u32>(), last.parse::<u32>()) else {
            continue;
        };
        let room = MAX_SEARCH_UIDS.saturating_sub(uids.len());
        uids.extend((first.min(last)..=first.max(last)).take(room));
    }
    uids
}

#[cfg(test)]
#[path = "parse_sort_tests.rs"]
mod tests;
