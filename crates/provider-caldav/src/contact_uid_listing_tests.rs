//! The set of `UID`s an address book holds, listed once.

use engine_provider::import::ContactImporter;

use super::tests::{CARD, NONE_HELD, PROPS, account, card, target};
use crate::{
    test_support::{ok, status, wrote},
    transport::DavMethod,
    uid_listing::Listings,
};

#[tokio::test]
async fn cards_follow_the_same_listing() {
    let (mut provider, replay) =
        target(vec![ok(PROPS), ok(NONE_HELD), wrote(201, None), ok(PROPS)]).await;
    provider.uid_listings = Listings::default();

    let stored = provider.import_contacts(&account(), &[card(CARD)]).await;
    let again = provider.import_contacts(&account(), &[card(CARD)]).await;

    assert!(!stored[0].as_ref().expect("stored").already_there);
    assert!(again[0].as_ref().expect("linked").already_there);
    assert_eq!(replay.writes().len(), 1);
    let asked: Vec<String> = replay
        .reads()
        .iter()
        .filter(|read| read.0 == DavMethod::Report)
        .map(|read| read.3.clone())
        .collect();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains(r#"<a:prop name="UID"/>"#), "{}", asked[0]);
}

#[tokio::test]
async fn a_card_deleted_since_the_listing_is_stored_again() {
    let held = "BEGIN:VCARD\r\nUID:capture-1@example.com\r\nEND:VCARD\r\n";
    let listing = format!(
        "<D:multistatus xmlns:D=\"DAV:\" xmlns:B=\"urn:ietf:params:xml:ns:carddav\">\
         <D:response><D:href>/dav/addressbooks/alice/friends/gone.vcf</D:href><D:propstat><D:prop>\
         <B:address-data><![CDATA[{held}]]></B:address-data></D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\
         <D:sync-token>t1</D:sync-token></D:multistatus>"
    );
    let (mut provider, replay) = target(vec![
        ok(PROPS),
        ok(&listing),
        status(404, ""),
        wrote(201, None),
    ])
    .await;
    provider.uid_listings = Listings::default();

    let answers = provider.import_contacts(&account(), &[card(CARD)]).await;

    assert!(!answers[0].as_ref().expect("stored").already_there);
    assert_eq!(replay.writes().len(), 1);
}
