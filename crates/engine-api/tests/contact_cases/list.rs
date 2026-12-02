//! The whole matching list in one read, for a host that draws every person rather than a page.

use engine_api::AddressBookPeople;

use super::*;

#[tokio::test]
async fn people_lists_every_match_in_page_order_past_the_page_cap() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = FakeContacts {
        extra: 250,
        ..FakeContacts::default()
    };
    let account = AccountId::try_from("account-1").unwrap();
    engine.sync_contacts(&provider, &account).await.unwrap();

    let list = engine.people(&PeopleFilter::default()).await.unwrap();
    assert_eq!(list.people.len(), 253);

    // The same people, in the same order, as walking every page.
    let mut paged = Vec::new();
    let mut cursor = None;
    loop {
        let page = engine
            .people_page(&PeopleQuery {
                cursor,
                limit: 200,
                ..PeopleQuery::default()
            })
            .await
            .unwrap();
        paged.extend(page.people);
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(list.people, paged);
    assert_eq!(
        list.generation,
        engine
            .people_page(&PeopleQuery::default())
            .await
            .unwrap()
            .generation
    );
}

#[tokio::test]
async fn people_filters_as_a_page_does() {
    let engine = Engine::open_in_memory().unwrap();
    let account = AccountId::try_from("account-1").unwrap();
    engine
        .sync_contacts(&FakeContacts::default(), &account)
        .await
        .unwrap();

    let found = engine
        .people(&PeopleFilter {
            query: "foreman".into(),
            ..PeopleFilter::default()
        })
        .await
        .unwrap();
    let names: Vec<_> = found
        .people
        .iter()
        .map(|p| p.display_name.as_deref())
        .collect();
    assert_eq!(names, [Some("Bob Builder")]);

    let groups = engine
        .people(&PeopleFilter {
            kind: Some(ContactKind::Group),
            ..PeopleFilter::default()
        })
        .await
        .unwrap();
    let names: Vec<_> = groups
        .people
        .iter()
        .map(|p| p.display_name.as_deref())
        .collect();
    assert_eq!(names, [Some("Friends")]);
}

#[tokio::test]
async fn people_names_the_address_books_holding_each_match() {
    let engine = Engine::open_in_memory().unwrap();
    let work = AccountId::try_from("account-1").unwrap();
    let home = AccountId::try_from("account-2").unwrap();
    engine
        .sync_contacts(&FakeContacts::default(), &work)
        .await
        .unwrap();
    engine
        .sync_contacts(&FakeContacts::default(), &home)
        .await
        .unwrap();
    let book = AddressBookId::try_from("book").unwrap();

    // Ada is one person filed in both accounts' books, so each book names her.
    let ada = engine
        .people(&PeopleFilter {
            query: "ada".into(),
            ..PeopleFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(ada.people.len(), 1);
    let id = ada.people[0].id;
    assert_eq!(
        ada.address_books,
        [
            AddressBookPeople {
                account: work.clone(),
                address_book: book.clone(),
                people: vec![id],
            },
            AddressBookPeople {
                account: home.clone(),
                address_book: book.clone(),
                people: vec![id],
            },
        ]
    );

    // A book is named only for the cards the filter admits: narrowed to one account, the other
    // account's copy of the same book holds nobody the filter matched.
    let at_work = engine
        .people(&PeopleFilter {
            account: Some(work.clone()),
            ..PeopleFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(at_work.address_books.len(), 1);
    assert_eq!(at_work.address_books[0].account, work);
    let listed: Vec<_> = at_work.people.iter().map(|person| person.id).collect();
    assert_eq!(at_work.address_books[0].people, listed);

    // Nobody matched, so no book is named.
    let nobody = engine
        .people(&PeopleFilter {
            query: "nobody-by-this-name".into(),
            ..PeopleFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(nobody.people, []);
    assert_eq!(nobody.address_books, []);
}
