//! What an import asks an address book once, and keeps.

use engine_provider::import::ContactImporter;

use super::tests::{CARD, NONE_HELD, PROPS, account, card, target};
use crate::{
    test_support::{ok, status, wrote},
    transport::DavMethod,
};

fn propfinds(replay: &crate::test_support::Replay) -> usize {
    replay
        .seen()
        .iter()
        .filter(|(method, _)| *method == DavMethod::Propfind)
        .count()
}

#[tokio::test]
async fn single_card_calls_in_a_row_read_the_books_limits_once() {
    let (provider, replay) = target(vec![
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, None),
        ok(NONE_HELD),
        wrote(201, None),
    ])
    .await;
    let before = propfinds(&replay);
    let second = CARD.replace("capture-1@", "capture-2@");

    for text in [CARD, second.as_str()] {
        let answers = provider.import_contacts(&account(), &[card(text)]).await;
        assert!(answers[0].is_ok(), "{answers:?}");
    }

    assert_eq!(
        propfinds(&replay) - before,
        1,
        "limits are read once per book"
    );
}

#[tokio::test]
async fn limits_that_could_not_be_read_are_asked_for_again() {
    let (provider, replay) = target(vec![
        status(500, ""),
        ok(NONE_HELD),
        wrote(201, None),
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, None),
    ])
    .await;
    let before = propfinds(&replay);
    let second = CARD.replace("capture-1@", "capture-2@");

    for text in [CARD, second.as_str()] {
        let answers = provider.import_contacts(&account(), &[card(text)]).await;
        assert!(answers[0].is_ok(), "{answers:?}");
    }

    assert_eq!(propfinds(&replay) - before, 2);
}
