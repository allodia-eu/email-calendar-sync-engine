//! The rows that name a contact by account: the people index and the photo cache.

use engine_core::people::Person;
use engine_store::Result;
use rusqlite::Transaction;

use super::{keyed::BY_ACCOUNT, plan::Plan, respelled};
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
/// with a DAV source. Another account's source is left as it is because `respell` refuses an id
/// that is no href.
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
        if let Some(rekeyed) = payload.and_then(|text| respelled::<Person>(&text)) {
            sql::execute(
                tx,
                "UPDATE person SET payload = ?2 WHERE id = ?1",
                (id, rekeyed),
            )?;
        }
    }
    Ok(())
}
