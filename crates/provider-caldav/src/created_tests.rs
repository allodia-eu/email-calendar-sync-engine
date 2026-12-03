use engine_core::error::FailureClass;

use super::created;
use crate::{
    error::CalDavError,
    test_support::{Replay, dav, ok, status, wrote},
    transport::DavMethod,
};

fn answered(code: u16, location: Option<&str>) -> crate::response::HttpResponse {
    let mut response = wrote(code, Some("\"e1\""));
    response.location = location.map(str::to_owned);
    response
}

/// Google's CardDAV names a card by an id of its own and says so in `Location` (GOOGLE-4): that
/// member is the id. A `Location` outside the collection is not taken.
#[tokio::test]
async fn a_201_names_the_object_where_its_location_is_a_member_of_the_collection() {
    let exec = Replay::new(vec![]).with_home("https://dav.example.test");
    let requested = dav("/book/u%40x.vcf");
    let made = created(
        &exec,
        &requested,
        answered(201, Some("https://dav.example.test/book/6a0cc357")),
    )
    .await
    .unwrap();
    assert_eq!(made.at.as_str(), "/book/6a0cc357");
    assert_eq!(made.etag.as_deref(), Some("\"e1\""));
    for elsewhere in [
        "/other/6a0cc357",
        "/book/deeper/x.vcf",
        "https://elsewhere.test/book/y",
    ] {
        let made = created(&exec, &requested, answered(201, Some(elsewhere)))
            .await
            .unwrap();
        assert_eq!(made.at, requested, "{elsewhere}");
    }
    let made = created(&exec, &requested, answered(201, None))
        .await
        .unwrap();
    assert_eq!(made.at, requested);
    assert!(exec.seen().is_empty(), "a 201 is taken at its word");
}

/// Google answers a retried create `204` on the card the first attempt made: the address answers,
/// so it is stored.
#[tokio::test]
async fn a_204_whose_address_answers_is_stored() {
    let exec = Replay::new(vec![ok("BEGIN:VCARD\r\nEND:VCARD\r\n")]);
    let made = created(
        &exec,
        &dav("/book/u.vcf"),
        answered(204, Some("/book/6a0cc357")),
    )
    .await
    .unwrap();
    assert_eq!(made.at.as_str(), "/book/6a0cc357");
    assert_eq!(
        *exec.seen(),
        [(DavMethod::Get, "/book/6a0cc357".to_owned())]
    );
}

/// Yahoo's CardDAV answers `204` when it folded the card into another and stored nothing
/// (YAHOO-19): the object's refusal, never retried.
#[tokio::test]
async fn a_204_whose_address_holds_nothing_stored_nothing() {
    let exec = Replay::new(vec![status(404, ""), status(404, "")]);
    let err = created(&exec, &dav("/book/u.vcf"), answered(204, None))
        .await
        .unwrap_err();
    assert!(matches!(err, CalDavError::NotStored(204)), "{err:?}");
    assert_eq!(err.failure_class(), FailureClass::Permanent);
    let refused = err.refused_write("importing a card");
    assert_eq!(refused.class(), FailureClass::Permanent);
    assert!(refused.to_string().contains("HTTP 204"), "{refused}");
}

/// A server that stores late, or reads from a replica behind, is read a second time.
#[tokio::test]
async fn an_object_found_at_the_second_read_is_stored() {
    let exec = Replay::new(vec![status(404, ""), ok("BEGIN:VCARD\r\nEND:VCARD\r\n")]);
    let made = created(&exec, &dav("/book/u.vcf"), answered(204, None))
        .await
        .unwrap();
    assert_eq!(made.at.as_str(), "/book/u.vcf");
    assert_eq!(exec.seen().len(), 2);
}

/// A refusal is read as every write's is; a read that fails after a `204` leaves the create
/// unconfirmed, since it may have landed.
#[tokio::test]
async fn a_refusal_and_a_failed_read_are_classified() {
    let exec = Replay::new(vec![]);
    let err = created(&exec, &dav("/book/u.vcf"), status(412, ""))
        .await
        .unwrap_err();
    assert_eq!(err.failure_class(), FailureClass::Conflict);
    let exec = Replay::new(vec![status(503, "")]);
    let err = created(&exec, &dav("/book/u.vcf"), answered(204, None))
        .await
        .unwrap_err();
    assert!(matches!(err, CalDavError::Unconfirmed(_)), "{err:?}");
}

async fn book_over(
    after: Vec<crate::response::HttpResponse>,
) -> (crate::CardDavProvider, std::sync::Arc<Replay>) {
    use crate::{
        carddav_tests::{BOOKS, PRINCIPAL},
        test_support::options,
    };
    let mut answers = vec![ok(PRINCIPAL), options(Some("1, 3, addressbook")), ok(BOOKS)];
    answers.extend(after);
    let replay = std::sync::Arc::new(Replay::new(answers));
    let provider = crate::CardDavProvider::with_executor(
        Box::new(std::sync::Arc::clone(&replay)),
        "/.well-known/carddav",
        "default",
        &engine_provider::IgnoreConnectSteps,
    )
    .await
    .expect("discovery");
    (provider, replay)
}

/// A sync host's create takes the id the server named the card by.
#[tokio::test]
async fn a_created_card_is_keyed_by_the_member_the_server_named() {
    use engine_core::{
        contact::{ContactCard, ContactDraft},
        ids::{AccountId, AddressBookId, ContactId, Uid},
        membership::Memberships,
    };
    use engine_provider::ContactsProvider;
    let (provider, _) = book_over(vec![answered(
        201,
        Some("/dav/addressbooks/alice/default/6a0cc357"),
    )])
    .await;
    let book = AddressBookId::try_from("/dav/addressbooks/alice/default/").unwrap();
    let mut card = ContactCard::new(
        ContactId::try_from("ignored").unwrap(),
        Memberships::of_one(book.clone()),
    );
    card.uid = Some(Uid::new("keep-me-1@example.com").unwrap());
    let receipt = provider
        .create_contact(
            &AccountId::try_from("acct").unwrap(),
            &ContactDraft {
                address_book: book,
                card,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        receipt.contact.as_str(),
        "/dav/addressbooks/alice/default/6a0cc357"
    );
}

/// An import the server answered `204` and then holds nothing of is the card's refusal: not
/// copied, never retried.
#[cfg(feature = "import")]
#[tokio::test]
async fn an_import_the_server_did_not_store_is_refused() {
    use engine_core::{ids::AccountId, raw::RawVcard};
    use engine_provider::import::{ContactImport, ContactImporter};
    let (provider, replay) = book_over(vec![
        ok(include_str!(
            "../tests/fixtures/import/stalwart-card-import-props.xml"
        )),
        ok(include_str!(
            "../tests/fixtures/import/stalwart-card-uid-query-empty.xml"
        )),
        wrote(204, None),
        // Absent in every spelling the read asks (as sent, and with `@` escaped), twice.
        status(404, ""),
        status(404, ""),
        status(404, ""),
        status(404, ""),
    ])
    .await;
    let text = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:twin-2@example.com\r\nFN:Twin\r\nEND:VCARD\r\n";
    let mut answers = provider
        .import_contacts(
            &AccountId::try_from("acct").unwrap(),
            &[ContactImport::new(
                RawVcard::new(text),
                engine_core::ids::AddressBookId::try_from("/dav/addressbooks/alice/default/")
                    .unwrap(),
            )],
        )
        .await;
    let err = answers.remove(0).unwrap_err();
    assert!(err.is_item_unavailable(), "{err}");
    assert_eq!(replay.seen().len(), 10, "nothing sent after the reads");
}

/// A sync host's create of a card the server refused, or folded into another and did not store, is
/// the card's refusal, as an event's is.
#[tokio::test]
async fn a_card_refused_or_not_stored_is_the_cards_refusal() {
    use engine_core::{
        contact::{ContactCard, ContactDraft},
        ids::{AccountId, AddressBookId, ContactId, Uid},
        membership::Memberships,
    };
    use engine_provider::ContactsProvider;
    let mut not_stored = vec![answered(204, None)];
    not_stored.extend((0..4).map(|_| status(404, "")));
    for answers in [vec![status(400, "")], not_stored] {
        let (provider, _) = book_over(answers).await;
        let book = AddressBookId::try_from("/dav/addressbooks/alice/default/").unwrap();
        let mut card = ContactCard::new(
            ContactId::try_from("ignored").unwrap(),
            Memberships::of_one(book.clone()),
        );
        card.uid = Some(Uid::new("twin@example.com").unwrap());
        let err = provider
            .create_contact(
                &AccountId::try_from("acct").unwrap(),
                &ContactDraft {
                    address_book: book,
                    card,
                },
            )
            .await
            .unwrap_err();
        assert!(err.is_item_unavailable(), "{err}");
    }
}
