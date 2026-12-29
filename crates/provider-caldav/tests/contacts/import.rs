//! The live contact import scenario, run against both harness servers with CardDAV (Stalwart,
//! Nextcloud): create an address book, import into it, import again, meet a `UID` someone else
//! stored, and read it all back through the book's own delta from the import cursor.
//!
//! What only a real server answers: the extended `MKCOL` and what it keeps, the vCard versions a
//! book takes, whether the `addressbook-query` with `match-type="equals"` is a shape it takes, how
//! it refuses a second `UID`, and whether a rich card comes back with every property.

use engine_core::{
    contact::{ContactCard, VcardVersion},
    ids::{AccountId, AddressBookId, ContactId},
    raw::RawVcard,
    sync::SyncUpdate,
    version::RevisionTokens,
};
use engine_provider::{
    ContactSourceSync, ContactsProvider, NewAddressBook, Provider,
    import::{ContactImport, ContactReplacement, ImportedContact, ReplaceOutcome},
};
use futures_util::FutureExt;
use provider_caldav::{CardDavConfig, CardDavProvider, Credentials};

/// Where a harness server is and who signs in.
pub(crate) struct DavServer {
    pub(crate) base: String,
    pub(crate) user: String,
    pub(crate) pass: String,
    /// Whether the server refuses a second card with a `UID` the book holds (Stalwart and
    /// Nextcloud do; SabreDAV stores it).
    pub(crate) refuses_second_uid: bool,
}

/// The name every scratch book this scenario makes is given, so an interrupted run is swept.
const SCRATCH: &str = "Import scratch (live suite)";

/// The survey's rich vCard 4.0: 26 properties, a `data:` photo, a group-less `RELATED`, an `X-`.
fn rich(uid: &str) -> String {
    [
        "BEGIN:VCARD",
        "VERSION:4.0",
        &format!("UID:{uid}"),
        "KIND:individual",
        "FN:Rich Person",
        "N:Person;Rich;Middle;Dr.;Jr.",
        "NICKNAME:Richie",
        "EMAIL;TYPE=work;PREF=1:rich.work@example.com",
        "EMAIL;TYPE=home:rich.home@example.org",
        "TEL;VALUE=uri;TYPE=cell:tel:+31-6-0000-0004",
        "ADR;TYPE=home:;;1 Example Street;Exampletown;;1234 AB;Netherlands",
        "ORG:Example Org;Unit",
        "TITLE:Engineer",
        "ROLE:Lead",
        "BDAY:19800102",
        "ANNIVERSARY:20100605",
        "NOTE:A note\\, with comma",
        "URL:https://www.example.com/rich",
        "PHOTO:data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4\
         2mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
        "CATEGORIES:friends,work",
        "IMPP:xmpp:rich@example.com",
        "GENDER:M",
        "LANG:nl",
        "TZ:Europe/Amsterdam",
        "GEO:geo:52.37,4.89",
        "RELATED;TYPE=spouse:urn:uuid:live-import-spouse",
        "X-CUSTOM-THING:kept?",
        "END:VCARD",
        "",
    ]
    .join("\r\n")
}

/// A vCard 3.0 card.
fn three(uid: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:Three Person\r\nN:Person;Three;;;\r\n\
         EMAIL;TYPE=INTERNET,WORK:three@example.com\r\nEND:VCARD\r\n"
    )
}

/// The whole scenario.
pub(crate) async fn import_round_trip(
    provider: &CardDavProvider,
    account: &AccountId,
    server: &DavServer,
) {
    sweep(provider, account, server).await;
    let book = provider
        .address_book_collections()
        .expect("CardDAV creates address books")
        .create_address_book(
            account,
            &NewAddressBook::new(SCRATCH).with_description("Imported by the live suite"),
        )
        .await
        .expect("extended MKCOL");
    assert_eq!(book.name, SCRATCH);
    assert_eq!(
        book.description.as_deref(),
        Some("Imported by the live suite")
    );
    assert!(book.is_writable);

    let outcome = std::panic::AssertUnwindSafe(steps(provider, account, &book.id, server))
        .catch_unwind()
        .await;
    remove(server, book.id.as_str()).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[allow(
    clippy::cognitive_complexity,
    reason = "a live scenario: each step builds on the server state the one before it left, and \
              splitting would hide that order"
)]
async fn steps(
    provider: &CardDavProvider,
    account: &AccountId,
    book: &AddressBookId,
    server: &DavServer,
) {
    let importer = provider.contact_importer().expect("CardDAV imports cards");
    let limits = importer
        .contact_import_limits(account, book)
        .await
        .expect("limits");
    let versions = limits.versions().expect("both servers name their versions");
    assert!(versions.contains(&VcardVersion::V3) && versions.contains(&VcardVersion::V4));
    assert!(limits.max_card_size().is_some());
    let cursor = importer.import_cursor(account, book).await.expect("cursor");

    // A `urn:uuid:` UID, as a host mints for a card that has none: its colons are in the name.
    let (person, legacy) = (
        "live-import-rich@example.com",
        "urn:uuid:5e1f0c2a-7d3b-4c1e-9a6f-000000000003",
    );
    let anonymous = three("x").replace("UID:x\r\n", "");
    let batch = [
        ContactImport::new(RawVcard::new(rich(person)), book.clone()),
        ContactImport::new(RawVcard::new(three(legacy)), book.clone()),
        ContactImport::new(RawVcard::new(anonymous), book.clone()),
        ContactImport::new(RawVcard::new("not a card"), book.clone()),
        ContactImport::new(RawVcard::new(rich(person)), book.clone()),
    ];
    let answers = importer.import_contacts(account, &batch).await;
    assert_eq!(answers.len(), 5);
    for answer in &answers[..3] {
        assert!(
            !answer.as_ref().expect("stored").already_there,
            "{answers:?}"
        );
    }
    assert!(answers[3].as_ref().unwrap_err().is_item_unavailable());
    assert_eq!(
        answers[4].as_ref().expect("linked"),
        &ImportedContact::existing(answers[0].as_ref().unwrap().key.clone()),
        "a UID the batch just stored is not stored twice"
    );

    let again = importer.import_contacts(account, &batch[..3]).await;
    for (answer, earlier) in again.iter().zip(&answers) {
        let answer = answer.as_ref().expect("a re-import is answered");
        assert!(
            answer.already_there,
            "a re-import stores nothing: {answer:?}"
        );
        assert_eq!(answer.key, earlier.as_ref().unwrap().key);
    }

    // A provider lists the book at its first import, so one that first imports after another
    // client stored a card holds its `UID`, on every server.
    let bound = CardDavProvider::connect(
        CardDavConfig::new(
            server.base.clone(),
            Credentials::Basic {
                username: server.user.clone(),
                password: server.pass.clone(),
            },
            engine_http::test_server::user_agent(),
        )
        .with_address_book(book.as_str()),
    )
    .await
    .expect("connect bound to the scratch book");
    let foreign = "live-import-foreign@example.com";
    let elsewhere = format!("{}someone-else.vcf", book.as_str());
    put(server, &elsewhere, &three(foreign)).await;
    let linked = import_foreign(&bound, account, book, foreign).await;
    assert!(linked.already_there, "{linked:?}");
    assert_eq!(
        linked.key.as_ref().map(ContactId::as_str),
        Some(elsewhere.as_str())
    );
    if server.refuses_second_uid {
        // Stored after `bound` listed the book: the server's refusal names the holder.
        let late = "live-import-foreign-late@example.com";
        let elsewhere = format!("{}someone-else-late.vcf", book.as_str());
        put(server, &elsewhere, &three(late)).await;
        let linked = import_foreign(&bound, account, book, late).await;
        assert!(linked.already_there, "{linked:?}");
        assert_eq!(
            linked.key.as_ref().map(ContactId::as_str),
            Some(elsewhere.as_str())
        );
    }

    let ContactSourceSync::Available { sync, .. } = bound
        .sync_contacts(account, Some(&cursor))
        .await
        .expect("the delta from the import cursor")
    else {
        panic!("the book is available");
    };
    let cards: Vec<ContactCard> = match sync.update {
        SyncUpdate::Snapshot { objects, .. } => objects,
        SyncUpdate::Delta { changed, .. } => changed,
    };
    assert_eq!(
        cards.len(),
        if server.refuses_second_uid { 5 } else { 4 },
        "the rich, the 3.0, the anonymous and the foreign cards"
    );
    // The id the import answered is the id the server lists: what a host records is what it will
    // read back.
    for (answer, uid) in answers.iter().zip([person, legacy]) {
        let listed = cards
            .iter()
            .find(|card| card.uid.as_ref().map(engine_core::ids::Uid::as_str) == Some(uid))
            .expect("listed");
        assert_eq!(
            answer.as_ref().unwrap().key.as_ref(),
            Some(&listed.id),
            "{uid}"
        );
    }
    let stored = cards
        .iter()
        .find(|card| card.uid.as_ref().map(engine_core::ids::Uid::as_str) == Some(person))
        .expect("the rich card");
    every_property_kept(stored, &rich(person));
    a_deleted_card_is_stored_again(provider, account, book, server).await;
    a_changed_card_is_stored_over_its_copy(provider, account, book, server).await;
}

/// The importer's replacement: stored while the copy is at the version last seen, refused once it
/// is not, and refused where the copy was deleted.
async fn a_changed_card_is_stored_over_its_copy(
    provider: &CardDavProvider,
    account: &AccountId,
    book: &AddressBookId,
    server: &DavServer,
) {
    let source = three("live-import-replaced@example.com");
    let item = |text: &str| ContactImport::new(RawVcard::new(text), book.clone());
    let importer = provider.contact_importer().expect("CardDAV imports cards");
    let stored = importer.import_contacts(account, &[item(&source)]).await;
    let stored = stored[0].as_ref().expect("stored");
    let key = stored.key.clone().expect("named");
    let replace = async |text: &str, seen: &RevisionTokens| {
        let copy = ContactReplacement::new(item(text), key.clone(), seen.clone());
        let mut answers = importer.replace_contacts(account, &[copy]).await;
        answers.remove(0).expect("answered")
    };

    let renamed = source.replace("FN:Three Person", "FN:Renamed Person");
    let ReplaceOutcome::Replaced(now) = replace(&renamed, &stored.revisions).await else {
        panic!("the copy is at the version the import answered");
    };
    assert!(now.etag.is_some(), "every harness names a new version");
    let read = client(server, reqwest::Method::GET, key.as_str())
        .send()
        .await
        .expect("read the copy");
    assert!(read.text().await.unwrap().contains("Renamed Person"));
    assert_eq!(
        replace(&source, &stored.revisions).await,
        ReplaceOutcome::Changed
    );
    assert!(matches!(
        replace(&source, &now).await,
        ReplaceOutcome::Replaced(_)
    ));
    remove(server, key.as_str()).await;
    assert_eq!(replace(&source, &now).await, ReplaceOutcome::Gone);
}

/// A card the provider stored and listed, deleted by another client: importing it again stores it,
/// where an answer from the provider's own set would link to a dead address.
async fn a_deleted_card_is_stored_again(
    provider: &CardDavProvider,
    account: &AccountId,
    book: &AddressBookId,
    server: &DavServer,
) {
    let batch = [ContactImport::new(
        RawVcard::new(three("live-import-deleted@example.com")),
        book.clone(),
    )];
    let importer = provider.contact_importer().expect("CardDAV imports cards");
    let first = importer.import_contacts(account, &batch).await;
    let first = first[0].as_ref().expect("stored");
    assert!(!first.already_there, "{first:?}");
    remove(server, first.key.as_ref().unwrap().as_str()).await;

    let again = importer.import_contacts(account, &batch).await;
    let again = again[0].as_ref().expect("stored again");
    assert!(
        !again.already_there,
        "a dead address is not linked: {again:?}"
    );
    let third = importer.import_contacts(account, &batch).await;
    assert!(third[0].as_ref().expect("linked").already_there);
}

/// Every property the rich card was sent with is in the stored card, whatever the server did to
/// its spelling (Stalwart upper-cases `TYPE` values; Nextcloud stores as sent).
fn every_property_kept(stored: &ContactCard, sent: &str) {
    let names = |text: &str| -> std::collections::BTreeSet<String> {
        text.replace("\r\n ", "")
            .lines()
            .filter_map(|line| line.split([';', ':']).next())
            .map(|name| name.trim().to_ascii_uppercase())
            .filter(|name| !name.is_empty())
            .collect()
    };
    let held = names(stored.raw_vcard.as_ref().expect("raw").as_str());
    let missing: Vec<String> = names(sent).difference(&held).cloned().collect();
    assert!(missing.is_empty(), "the server dropped {missing:?}");
}

/// Removes every scratch book an interrupted run left behind.
async fn sweep(provider: &CardDavProvider, account: &AccountId, server: &DavServer) {
    let ContactSourceSync::Available { sync, .. } = provider
        .sync_address_books(account, None)
        .await
        .expect("list address books")
    else {
        return;
    };
    let SyncUpdate::Snapshot { objects, .. } = sync.update else {
        return;
    };
    for book in objects.iter().filter(|book| book.name == SCRATCH) {
        remove(server, book.id.as_str()).await;
    }
}

fn client(server: &DavServer, method: reqwest::Method, href: &str) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .request(method, format!("{}{href}", server.base))
        .basic_auth(&server.user, Some(&server.pass))
}

/// Another client storing a card under a name of its own.
async fn put(server: &DavServer, href: &str, card: &str) {
    let answer = client(server, reqwest::Method::PUT, href)
        .header("Content-Type", "text/vcard; charset=utf-8")
        .body(card.to_owned())
        .send()
        .await
        .expect("PUT");
    assert!(answer.status().is_success(), "{}", answer.status());
}

/// `DELETE` of an address book, which no engine verb does.
pub(crate) async fn remove(server: &DavServer, href: &str) {
    let answer = client(server, reqwest::Method::DELETE, href)
        .send()
        .await
        .expect("DELETE the scratch book");
    assert!(answer.status().is_success(), "{}", answer.status());
}

async fn import_foreign(
    importing: &CardDavProvider,
    account: &AccountId,
    book: &AddressBookId,
    uid: &str,
) -> ImportedContact {
    let answers = importing
        .contact_importer()
        .expect("CardDAV imports cards")
        .import_contacts(
            account,
            &[ContactImport::new(RawVcard::new(three(uid)), book.clone())],
        )
        .await;
    answers.into_iter().next().unwrap().expect("answered")
}
