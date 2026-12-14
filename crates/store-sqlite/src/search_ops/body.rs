//! The body source of a mail search: `message_body_fts` over the on-demand-fetched body text.
//!
//! The body has a single `plain` column, so it is matched on the **unscoped** free-text terms.
//! A body hit still has to meet the query's `subject:`/`location:` terms, checked against the
//! message's own `fts_index` row; otherwise a word in the body would bring in a message whatever
//! its subject.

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
    let sql = format!(
        "SELECT mb.provider_key, bm25(message_body_fts) AS rank \
         FROM message_body mb \
         JOIN message_body_fts ON message_body_fts.rowid = mb.rowid \
         JOIN message mi ON mi.provider_key = mb.provider_key AND mi.scope_key IN ({}) \
         WHERE mb.account = ? AND message_body_fts MATCH ?{scoped_sql}{} \
         ORDER BY rank LIMIT ?",
        in_list(scope_keys.len()),
        filter.sql,
    );
    let mut params: Vec<Param> = scope_keys.iter().map(|s| Param::Text(s.clone())).collect();
    params.push(Param::Text(account.to_owned()));
    params.push(Param::Text(match_text));
    if !scoped.is_empty() {
        params.push(Param::Text(scoped.join(" ")));
    }
    params.extend(filter.params.iter().cloned());
    params.push(Param::Int(limit_param(limit)));
    run(conn, &sql, &params)
}

/// The FTS5 `MATCH` for the body source: the unscoped free-text terms only, or `None` if there
/// are none.
fn body_match(text: &TextQuery) -> Option<String> {
    if text.unscoped.is_empty() {
        return None;
    }
    Some(
        text.unscoped
            .iter()
            .map(|t| quote_term(t))
            .collect::<Vec<_>>()
            .join(" "),
    )
}
