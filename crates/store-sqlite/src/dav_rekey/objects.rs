//! The stored objects themselves: their keys, and the ids inside their payloads.

use std::collections::BTreeMap;

use engine_core::{
    calendar::{Calendar, Event},
    contact::{AddressBook, ContactCard},
    time::UtcDateTime,
    version::RevisionTokens,
};
use engine_store::Result;
use rusqlite::Transaction;

use super::{
    keyed::forget_derived,
    plan::{Held, Plan},
    respell, respelled,
};
use crate::sql;

/// One stored object on its way to its canonical key.
struct Stored {
    scope: String,
    key: String,
    held: Held,
}

/// What decides which of two rows for one object stays.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    /// A listing's body and ETag, not a write's receipt.
    listed: bool,
    updated: Option<UtcDateTime>,
    /// Already under the canonical key.
    canonical: bool,
}

pub(super) fn rekey(tx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    let mut groups: BTreeMap<(String, String), Vec<Stored>> = BTreeMap::new();
    for dav in &plan.scopes {
        let keys: Vec<String> = sql::query_all(
            tx,
            "SELECT provider_key FROM object WHERE scope_key = ?1",
            [&dav.old],
            |row| row.get(0),
        )?;
        for key in keys {
            groups
                .entry((dav.new.clone(), respell(&key)))
                .or_default()
                .push(Stored {
                    scope: dav.old.clone(),
                    key,
                    held: dav.held,
                });
        }
    }
    for ((new_scope, new_key), mut group) in groups {
        let held = group[0].held;
        // A row under the canonical key of a scope the plan does not list (an orphan: no scope
        // row) takes part like any other, or the move would hit its primary key.
        let present = group
            .iter()
            .any(|stored| stored.scope == new_scope && stored.key == new_key);
        if !present && exists(tx, &new_scope, &new_key)? {
            group.push(Stored {
                scope: new_scope.clone(),
                key: new_key.clone(),
                held,
            });
        }
        let newer_etag = if group.len() > 1 {
            drop_all_but_best(tx, &new_key, &mut group)?
        } else {
            None
        };
        let kept = group.pop().expect("a group holds a row");
        let payload = payload_of(tx, &kept.scope, &kept.key)?;
        let patched = newer_etag.and_then(|etag| with_etag(&payload, &etag));
        let current = patched.as_deref().unwrap_or(&payload);
        let rekeyed = rekeyed_payload(held, current).or_else(|| patched.clone());
        if kept.key == new_key && kept.scope == new_scope && rekeyed.is_none() {
            continue;
        }
        sql::execute(
            tx,
            "UPDATE object SET scope_key = ?3, provider_key = ?4, payload = ?5
              WHERE scope_key = ?1 AND provider_key = ?2",
            (
                &kept.scope,
                &kept.key,
                &new_scope,
                &new_key,
                rekeyed.as_deref().unwrap_or(&payload),
            ),
        )?;
    }
    Ok(())
}

fn exists(tx: &Transaction<'_>, scope: &str, key: &str) -> Result<bool> {
    Ok(sql::query_opt(
        tx,
        "SELECT 1 FROM object WHERE scope_key = ?1 AND provider_key = ?2",
        (scope, key),
        |row| row.get::<_, i64>(0),
    )?
    .is_some())
}

fn payload_of(tx: &Transaction<'_>, scope: &str, key: &str) -> Result<String> {
    tx.query_row(
        "SELECT payload FROM object WHERE scope_key = ?1 AND provider_key = ?2",
        (scope, key),
        |row| row.get(0),
    )
    .map_err(crate::convert::backend)
}

/// Keeps the best-ranked row of `group` as its last element and removes the others, with the
/// rows derived from them.
///
/// Returns the ETag of a dropped row that was written after the survivor was last updated: a
/// write's receipt carries the ETag the server holds now, and the listing's body is older than
/// it, so a guarded write on the survivor would send a stale `If-Match`.
fn drop_all_but_best(
    tx: &Transaction<'_>,
    new_key: &str,
    group: &mut Vec<Stored>,
) -> Result<Option<String>> {
    let mut ranked = Vec::with_capacity(group.len());
    for stored in group.drain(..) {
        let payload = payload_of(tx, &stored.scope, &stored.key)?;
        let (mut rank, etag) = rank_of(stored.held, &payload);
        rank.canonical = stored.key == new_key;
        ranked.push((rank, etag, stored));
    }
    // Ties go to the smaller key, so the choice does not depend on the order rows were read.
    ranked.sort_by(|(a, _, x), (b, _, y)| a.cmp(b).then_with(|| y.key.cmp(&x.key)));
    let (best, best_etag, _) = ranked.last().expect("a group holds a row");
    let mut newer: Option<(&Rank, &String)> = None;
    for (rank, etag, _) in &ranked[..ranked.len() - 1] {
        if let Some(etag) = etag
            && Some(etag) != best_etag.as_ref()
            && rank.updated.is_some()
            && rank.updated > best.updated
            && newer.is_none_or(|(held, _)| rank.updated > held.updated)
        {
            newer = Some((rank, etag));
        }
    }
    let newer = newer.map(|(_, etag)| etag.clone());
    for (_, _, loser) in ranked.drain(..ranked.len() - 1).collect::<Vec<_>>() {
        sql::execute(
            tx,
            "DELETE FROM object WHERE scope_key = ?1 AND provider_key = ?2",
            (&loser.scope, &loser.key),
        )?;
        forget_derived(tx, &loser.scope, &loser.key)?;
    }
    group.extend(ranked.into_iter().map(|(_, _, stored)| stored));
    Ok(newer)
}

/// `payload` with the ETag of its revision tokens replaced, `None` when it holds no tokens.
fn with_etag(payload: &str, etag: &str) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let revisions = value.get_mut("revisions")?.as_object_mut()?;
    revisions.insert("etag".to_owned(), etag.into());
    serde_json::to_string(&value).ok()
}

fn listed(raw: bool, revisions: &RevisionTokens) -> bool {
    raw && revisions.etag.is_some()
}

fn etag(revisions: &RevisionTokens) -> Option<String> {
    revisions.etag.as_ref().map(|etag| etag.as_str().to_owned())
}

fn rank_of(held: Held, payload: &str) -> (Rank, Option<String>) {
    let (listed, updated, etag) = match held {
        Held::Events => serde_json::from_str::<Event>(payload)
            .map(|e| {
                (
                    listed(e.raw_ical.is_some(), &e.revisions),
                    e.updated,
                    etag(&e.revisions),
                )
            })
            .unwrap_or_default(),
        Held::Cards => serde_json::from_str::<ContactCard>(payload)
            .map(|c| {
                (
                    listed(c.raw_vcard.is_some(), &c.revisions),
                    c.updated,
                    etag(&c.revisions),
                )
            })
            .unwrap_or_default(),
        Held::Calendars => serde_json::from_str::<Calendar>(payload)
            .map(|c| (c.revisions.etag.is_some(), None, None))
            .unwrap_or_default(),
        Held::AddressBooks => serde_json::from_str::<AddressBook>(payload)
            .map(|b| (b.revisions.etag.is_some(), None, None))
            .unwrap_or_default(),
    };
    (
        Rank {
            listed,
            updated,
            canonical: false,
        },
        etag,
    )
}

/// The payload with its ids respelled, or `None` when none changes or it does not decode.
fn rekeyed_payload(held: Held, payload: &str) -> Option<String> {
    match held {
        Held::Events => respelled::<Event>(payload),
        Held::Cards => respelled::<ContactCard>(payload),
        Held::Calendars => respelled::<Calendar>(payload),
        Held::AddressBooks => respelled::<AddressBook>(payload),
    }
}
