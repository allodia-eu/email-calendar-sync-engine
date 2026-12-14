//! The body source of a mail search: `message_body_fts` over the on-demand-fetched body text.
//!
//! The body has a single `plain` column, so it is matched on the **unscoped** free-text terms.
//! Each of those may be met by the body or by the message's own `fts_index` row (its subject and
//! people), so a search for a subject word and a body word finds the message; the body has to
//! meet at least one. A body hit still has to meet the query's `subject:`/`location:` terms,
//! checked against the same `fts_index` row; otherwise a word in the body would bring in a
//! message whatever its subject.

use engine_search::TextQuery;
use engine_store::Result;
use rusqlite::Connection;

use super::{Filter, Param, in_list, limit_param, quote_term, run, scoped_terms};

/// Runs the lease-free body-text FTS, returning the candidate keys in rank order, or empty when
/// the query has no free-text terms (a purely `subject:`-scoped query does not search the body).
/// The body `message_body_fts` is joined to `message` (live, in-scope keys only) and filtered by
/// `account`, and the same structured `filter` applies (it correlates to the joined `mi`).
pub(super) fn body_candidates(
    conn: &Connection,
    account: &str,
    scope_keys: &[String],
    filter: &Filter,
    text: &TextQuery,
    limit: usize,
) -> Result<Vec<String>> {
    let Some(match_text) = body_match(text) else {
        return Ok(Vec::new());
    };
    let scoped: Vec<String> = scoped_terms(text).collect();
    let scoped_sql = if scoped.is_empty() {
        ""
    } else {
        " AND EXISTS (SELECT 1 FROM fts_doc f JOIN fts_index ON fts_index.rowid = f.rowid \
         WHERE f.scope_key = mi.scope_key AND f.provider_key = mi.provider_key \
         AND fts_index MATCH ?)"
    };
    // With one word the body's own MATCH is the whole condition; with more, each word is met by
    // the body or by the metadata row. Both lookups are uncorrelated, so each runs once.
    let split = text.unscoped.len() > 1;
    let per_word = if split {
        " AND (mb.rowid IN (SELECT rowid FROM message_body_fts WHERE message_body_fts MATCH ?) \
         OR (mi.scope_key, mi.provider_key) IN (SELECT f.scope_key, f.provider_key FROM fts_doc f \
         JOIN fts_index ON fts_index.rowid = f.rowid WHERE fts_index MATCH ?))"
            .repeat(text.unscoped.len())
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT mb.provider_key, bm25(message_body_fts) AS rank \
         FROM message_body mb \
         JOIN message_body_fts ON message_body_fts.rowid = mb.rowid \
         JOIN message mi ON mi.provider_key = mb.provider_key AND mi.scope_key IN ({}) \
         WHERE mb.account = ? AND message_body_fts MATCH ?{per_word}{scoped_sql}{} \
         ORDER BY rank LIMIT ?",
        in_list(scope_keys.len()),
        filter.sql,
    );
    let mut params: Vec<Param> = scope_keys.iter().map(|s| Param::Text(s.clone())).collect();
    params.push(Param::Text(account.to_owned()));
    params.push(Param::Text(match_text));
    if split {
        for word in &text.unscoped {
            params.push(Param::Text(quote_term(word)));
            params.push(Param::Text(quote_term(word)));
        }
    }
    if !scoped.is_empty() {
        params.push(Param::Text(scoped.join(" ")));
    }
    params.extend(filter.params.iter().cloned());
    params.push(Param::Int(limit_param(limit)));
    run(conn, &sql, &params)
}

/// The FTS5 `MATCH` for the body source: any of the unscoped free-text terms, or `None` if there
/// are none. Which of them the body has to hold is the caller's per-word condition.
fn body_match(text: &TextQuery) -> Option<String> {
    if text.unscoped.is_empty() {
        return None;
    }
    Some(
        text.unscoped
            .iter()
            .map(|t| quote_term(t))
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}
