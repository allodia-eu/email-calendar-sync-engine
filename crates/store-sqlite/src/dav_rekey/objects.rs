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
    scope: usize,
    key: String,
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
    let mut groups: BTreeMap<(&str, String), Vec<Stored>> = BTreeMap::new();
    for (scope, dav) in plan.scopes.iter().enumerate() {
        let keys: Vec<String> = sql::query_all(
            tx,
            "SELECT provider_key FROM object WHERE scope_key = ?1",
            [&dav.old],
            |row| row.get(0),
        )?;
        for key in keys {
            groups
                .entry((&dav.new, respell(&key)))
                .or_default()
                .push(Stored { scope, key });
        }
    }
    for ((new_scope, new_key), mut group) in groups {
        if group.len() > 1 {
            drop_all_but_best(tx, plan, &new_key, &mut group)?;
        }
        let kept = group.pop().expect("a group holds a row");
        let dav = &plan.scopes[kept.scope];
        let payload: String = tx
            .query_row(
                "SELECT payload FROM object WHERE scope_key = ?1 AND provider_key = ?2",
                (&dav.old, &kept.key),
                |row| row.get(0),
            )
            .map_err(crate::convert::backend)?;
        let rekeyed = rekeyed_payload(dav.held, &payload);
        if kept.key == new_key && dav.old == new_scope && rekeyed.is_none() {
            continue;
        }
        sql::execute(
            tx,
            "UPDATE object SET scope_key = ?3, provider_key = ?4, payload = ?5
              WHERE scope_key = ?1 AND provider_key = ?2",
            (
                &dav.old,
                &kept.key,
                new_scope,
                &new_key,
                rekeyed.as_deref().unwrap_or(&payload),
            ),
        )?;
    }
    Ok(())
}

/// Keeps the best-ranked row of `group` as its last element and removes the others, with the
/// rows derived from them.
fn drop_all_but_best(
    tx: &Transaction<'_>,
    plan: &Plan,
    new_key: &str,
    group: &mut Vec<Stored>,
) -> Result<()> {
    let mut ranked = Vec::with_capacity(group.len());
    for stored in group.drain(..) {
        let dav = &plan.scopes[stored.scope];
        let payload: String = tx
            .query_row(
                "SELECT payload FROM object WHERE scope_key = ?1 AND provider_key = ?2",
                (&dav.old, &stored.key),
                |row| row.get(0),
            )
            .map_err(crate::convert::backend)?;
        let mut rank = rank_of(dav.held, &payload);
        rank.canonical = stored.key == new_key;
        ranked.push((rank, stored));
    }
    // Ties go to the smaller key, so the choice does not depend on the order rows were read.
    ranked.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| y.key.cmp(&x.key)));
    for (_, loser) in ranked.drain(..ranked.len() - 1).collect::<Vec<_>>() {
        let dav = &plan.scopes[loser.scope];
        sql::execute(
            tx,
            "DELETE FROM object WHERE scope_key = ?1 AND provider_key = ?2",
            (&dav.old, &loser.key),
        )?;
        forget_derived(tx, &dav.old, &loser.key)?;
    }
    group.extend(ranked.into_iter().map(|(_, stored)| stored));
    Ok(())
}

fn listed(raw: bool, revisions: &RevisionTokens) -> bool {
    raw && revisions.etag.is_some()
}

fn rank_of(held: Held, payload: &str) -> Rank {
    let (listed, updated) = match held {
        Held::Events => serde_json::from_str::<Event>(payload)
            .map(|e| (listed(e.raw_ical.is_some(), &e.revisions), e.updated))
            .unwrap_or_default(),
        Held::Cards => serde_json::from_str::<ContactCard>(payload)
            .map(|c| (listed(c.raw_vcard.is_some(), &c.revisions), c.updated))
            .unwrap_or_default(),
        Held::Calendars => serde_json::from_str::<Calendar>(payload)
            .map(|c| (c.revisions.etag.is_some(), None))
            .unwrap_or_default(),
        Held::AddressBooks => serde_json::from_str::<AddressBook>(payload)
            .map(|b| (b.revisions.etag.is_some(), None))
            .unwrap_or_default(),
    };
    Rank {
        listed,
        updated,
        canonical: false,
    }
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
