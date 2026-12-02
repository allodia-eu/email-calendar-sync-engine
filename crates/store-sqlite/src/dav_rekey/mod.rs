//! Gives every stored CalDAV and CardDAV href its one canonical spelling (schema v26).
//!
//! Until then the store held an object under whichever spelling the code path that wrote it
//! used: the server's listing spelling or the one the engine minted. [`DavHref::respell`] is the
//! one rule now, and this step applies it to every key, payload and queued write that names a
//! DAV object, so a queued edit still finds its row and a sync does not see two rows for one
//! object.
//!
//! **Which rows.** DAV is recognised by the scope key (the JSON of a [`SyncScope`]): the two
//! collection scopes and the two lists that hold the collections as objects. An account has one
//! provider kind, so the accounts of those scopes are the DAV accounts, and every table keyed by
//! account is rewritten for them and left alone for the rest. Mail tables hold no href.
//!
//! **Collisions.** Two rows that meet under one canonical key (a write's receipt and a listing's
//! row for one object) keep the one with a listing's body and ETag, then the later `updated`;
//! the other goes with its derived rows. Every queued write names the object by its canonical id
//! after the step, so one that named the dropped row names the survivor.
//!
//! **No cursor is written.** An epoch-less cursor is a snapshot to the adapter, which heals what
//! this step cannot know. The one thing cleared is the collection tag: a listing whose tag equals
//! the stored one skips the sync, and the heal would wait for the next change of the calendar.
//!
//! It never fails over a row it cannot read: an undecodable payload keeps its text, an id that
//! `respell` refuses keeps its spelling. The step is idempotent.
//!
//! [`DavHref::respell`]: engine_core::dav_href::DavHref::respell

mod keyed;
mod objects;
mod outbox;
mod people;
mod plan;
mod scopes;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_collisions;
#[cfg(test)]
mod tests_introspection;
#[cfg(test)]
mod tests_outbox;

use engine_core::dav_href::{DavHref, RekeyIds};
use engine_store::Result;
use plan::Plan;
use rusqlite::Transaction;
use serde::{Serialize, de::DeserializeOwned};

/// The `Migration::filled` move of schema v26.
pub(crate) fn dav_hrefs(tx: &Transaction<'_>) -> Result<()> {
    let plan = Plan::read(tx)?;
    if plan.is_empty() {
        return Ok(());
    }
    objects::rekey(tx, &plan)?;
    keyed::rekey_derived(tx, &plan)?;
    people::rekey(tx, &plan)?;
    outbox::rekey(tx, &plan)?;
    scopes::rekey(tx, &plan)
}

/// The canonical spelling of an id, or the id as it is when the rule refuses it: a listed member
/// that did not parse is kept under its verbatim href.
pub(crate) fn respell(id: &str) -> String {
    DavHref::respell(id).unwrap_or_else(|_| id.to_owned())
}

/// `text` re-keyed as a `T`, or `None` when it holds no id the rule changes or is not a `T`.
///
/// Compared as the value serializes before and after, not against `text`, so a payload an
/// earlier build wrote with other whitespace or field order is not rewritten for nothing.
pub(crate) fn respelled<T>(text: &str) -> Option<String>
where
    T: RekeyIds + Serialize + DeserializeOwned,
{
    let mut value: T = serde_json::from_str(text).ok()?;
    let before = serde_json::to_string(&value).ok()?;
    value.respell_ids();
    let after = serde_json::to_string(&value).ok()?;
    (before != after).then_some(after)
}
