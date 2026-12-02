//! Which scopes and accounts the step rewrites.

use std::collections::BTreeSet;

use engine_core::{dav_href::RekeyIds, sync::SyncScope};
use engine_store::Result;
use rusqlite::Transaction;

use crate::{convert, sql};

/// What a DAV scope holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    /// A calendar collection's events.
    Events,
    /// The calendar collections themselves.
    Calendars,
    /// An address book's cards.
    Cards,
    /// The address books themselves.
    AddressBooks,
}

/// One DAV scope, under the key it is stored by and the key it moves to.
pub(super) struct DavScope {
    pub(super) old: String,
    pub(super) new: String,
    pub(super) held: Held,
}

pub(super) struct Plan {
    pub(super) scopes: Vec<DavScope>,
    /// The accounts of those scopes.
    pub(super) accounts: BTreeSet<String>,
}

impl Plan {
    /// Reads every scope key the store holds, from the scope table and from the tables keyed by
    /// scope that outlive a scope row.
    pub(super) fn read(tx: &Transaction<'_>) -> Result<Self> {
        let mut keys: BTreeSet<String> = BTreeSet::new();
        for table in ["sync_scope", "contact_source_availability"] {
            let found: Vec<String> =
                sql::query_all(tx, &format!("SELECT scope_key FROM {table}"), (), |row| {
                    row.get(0)
                })?;
            keys.extend(found);
        }
        let mut scopes = Vec::new();
        let mut accounts = BTreeSet::new();
        for key in keys {
            let Ok(mut scope) = serde_json::from_str::<SyncScope>(&key) else {
                continue;
            };
            let held = match &scope {
                SyncScope::DavCollection { .. } => Held::Events,
                SyncScope::DavCollectionList { .. } => Held::Calendars,
                SyncScope::CardDavAddressBook { .. } => Held::Cards,
                SyncScope::CardDavAddressBookList { .. } => Held::AddressBooks,
                _ => continue,
            };
            accounts.insert(scope.account().as_str().to_owned());
            scope.respell_ids();
            scopes.push(DavScope {
                new: convert::scope_key(&scope),
                old: key,
                held,
            });
        }
        Ok(Self { scopes, accounts })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.scopes.is_empty()
    }
}
