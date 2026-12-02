//! The rows that name a contact by account: the people index and the photo cache.

use std::collections::BTreeSet;

use engine_core::{dav_href::RekeyIds, people::Person};
use engine_store::Result;
use rusqlite::Transaction;

use super::{keyed::BY_ACCOUNT, plan::Plan, respell};
use crate::sql;

pub(super) fn rekey(tx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    let accounts: Vec<(&str, Option<&str>)> =
        plan.accounts.iter().map(|a| (a.as_str(), None)).collect();
    rekey_people(tx, plan)?;
    BY_ACCOUNT
        .iter()
        .try_for_each(|table| table.rekey(tx, &accounts))
}

/// A person joins cards of several accounts, so `person.payload` is rewritten for every person
/// with a DAV source, and only the ids of sources whose account is a DAV account.
fn rekey_people(tx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    let mut ids = std::collections::BTreeSet::new();
    for account in &plan.accounts {
        let found: Vec<i64> = sql::query_all(
            tx,
            "SELECT DISTINCT person_id FROM person_source WHERE account = ?1",
            [account],
            |row| row.get(0),
        )?;
        ids.extend(found);
    }
    for id in ids {
        let payload = sql::query_opt(
            tx,
            "SELECT payload FROM person WHERE id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )?;
        if let Some(rekeyed) = payload.and_then(|text| rekeyed_person(&text, &plan.accounts)) {
            sql::execute(
                tx,
                "UPDATE person SET payload = ?2 WHERE id = ?1",
                (id, rekeyed),
            )?;
        }
    }
    Ok(())
}

/// A person with the contact ids of its DAV accounts' sources respelled, `None` when none changes.
/// An id of any other account's source is held back by name, so it stays whatever it looks like.
fn rekeyed_person(text: &str, accounts: &BTreeSet<String>) -> Option<String> {
    let mut person: Person = serde_json::from_str(text).ok()?;
    let before = serde_json::to_string(&person).ok()?;
    let dav = |account: &str| accounts.contains(account);
    let ours: BTreeSet<String> = person
        .sources
        .iter()
        .filter(|source| dav(source.account.as_str()))
        .map(|source| source.contact.as_str().to_owned())
        .collect();
    let held: BTreeSet<String> = person
        .sources
        .iter()
        .filter(|source| !dav(source.account.as_str()))
        .map(|source| source.contact.as_str().to_owned())
        .filter(|id| !ours.contains(id))
        .collect();
    person.rekey_ids(&mut |id| {
        if held.contains(id) {
            id.to_owned()
        } else {
            respell(id)
        }
    });
    let after = serde_json::to_string(&person).ok()?;
    (before != after).then_some(after)
}
