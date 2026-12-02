//! The whole people list in one read, and the two contact reads that name a *source card*
//! rather than a unified person.
//!
//! [`Engine::people`] is for a host that draws every match (an A–Z list with a section index),
//! where walking [`Engine::people_page`] would read and sort the whole index once per page.
//!
//! [`super::contacts`] answers "who is this person"; the source-card reads answer the questions a
//! host has to settle before it can write one. A create needs a destination, and a destination is
//! an address book on one account. An edit needs the exact stored card its values came from,
//! because a person is several cards and writing a merged person's values back would file one
//! account's details in another's book.

use std::collections::BTreeMap;

use engine_core::{
    contact::AddressBook,
    ids::{AccountId, AddressBookId, PersonId},
    people::{Person, PersonSource},
    sync::ObjectKind,
};
use engine_store::ContactStore;
use serde::{Deserialize, Serialize};

use super::{
    contact_query::{PeopleMatcher, person_key, sources_by_id},
    contacts::PeopleFilter,
    decode_error,
};
use crate::{ApiError, Engine};

/// Every person a filter admits, from one people-index generation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeopleList {
    /// The matching people, in [`Engine::people_page`]'s order.
    pub people: Vec<Person>,
    /// Each address book a matching card is filed in, by account and then book, with the
    /// people it holds. A book no match is filed in is absent.
    pub address_books: Vec<AddressBookPeople>,
    /// Contact-source generation this list represents.
    pub generation: u64,
}

/// The matching people filed in one address book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressBookPeople {
    /// The account holding the book.
    pub account: AccountId,
    /// The book.
    pub address_book: AddressBookId,
    /// The people with a card the filter admits in this book, in the list's order.
    pub people: Vec<PersonId>,
}

impl Engine {
    /// Every person `filter` admits, in [`Engine::people_page`]'s order, and the address books
    /// their admitted cards are filed in.
    ///
    /// One read of the index, unbounded: the page cap exists for a caller that shows a window,
    /// and a host drawing the whole list would otherwise walk the cursor and re-read the whole
    /// index once per page.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] when the people or source snapshot cannot be read.
    pub async fn people(&self, filter: &PeopleFilter) -> Result<PeopleList, ApiError> {
        let source_snapshot = self.store.contact_sources().await?;
        let snapshot = self.store.people_snapshot().await?;
        let sources = sources_by_id(source_snapshot.sources);
        let matcher = PeopleMatcher::new(&sources, filter);
        let mut people: Vec<Person> = snapshot
            .people
            .into_iter()
            .filter(|person| matcher.matches(person))
            .collect();
        people.sort_by_key(person_key);
        let mut books: BTreeMap<(AccountId, AddressBookId), Vec<PersonId>> = BTreeMap::new();
        for person in &people {
            for source in matcher.admitted(person) {
                for book in source.card.address_books.iter() {
                    let held = books
                        .entry((source.id.account.clone(), book.clone()))
                        .or_default();
                    // A person with two cards in one book is in it once.
                    if held.last() != Some(&person.id) {
                        held.push(person.id);
                    }
                }
            }
        }
        Ok(PeopleList {
            address_books: books
                .into_iter()
                .map(|((account, address_book), people)| AddressBookPeople {
                    account,
                    address_book,
                    people,
                })
                .collect(),
            people,
            generation: source_snapshot.generation,
        })
    }

    /// Lists one account's synced address books, the contacts counterpart of
    /// [`Engine::calendars`].
    ///
    /// Every discovered book, writable or not: a host filters by
    /// [`AddressBook::is_writable`] for a save destination and lists the rest as sources.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn address_books(&self, account: &AccountId) -> Result<Vec<AddressBook>, ApiError> {
        let mut books = Vec::new();
        for payload in self.objects_of(account, ObjectKind::AddressBook).await? {
            books.push(serde_json::from_value(payload).map_err(|err| decode_error(&err))?);
        }
        Ok(books)
    }

    /// The live source cards one person was assembled from, ordered by `(account, card)`.
    ///
    /// Resolves a retired id through the alias table exactly as [`Engine::person`] does, so a
    /// row a host is still holding after a merge names the surviving person's cards. A person
    /// that no longer exists yields an empty vector, which is also what a person whose every
    /// card has since been tombstoned yields; the two are indistinguishable here and equally
    /// mean "there is nothing left to edit".
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] when the people or source snapshot cannot be read.
    pub async fn person_sources(&self, id: PersonId) -> Result<Vec<PersonSource>, ApiError> {
        let Some(person) = self.store.people_snapshot().await?.resolve(id).cloned() else {
            return Ok(Vec::new());
        };
        let mut sources: Vec<PersonSource> = self
            .store
            .contact_sources()
            .await?
            .sources
            .into_iter()
            .filter(|source| person.sources.contains(&source.id))
            .collect();
        sources.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(sources)
    }
}
