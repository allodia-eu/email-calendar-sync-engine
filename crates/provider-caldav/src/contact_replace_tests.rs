//! Storing a card's new version over the copy an import made (`calendar_replace_tests` has the
//! rules both share).

use engine_core::{
    error::FailureClass,
    ids::ContactId,
    version::{ETag, RevisionTokens},
};
use engine_provider::{
    ProviderResult,
    import::{ContactImporter, ContactReplacement, ReplaceOutcome},
};

use super::tests::{CARD, PROPS, account, card, target};
use crate::{
    response::HttpResponse,
    test_support::{Replay, ok, status, wrote},
    transport::{DavMethod, Precondition},
};

const SABRE_STALE: &str = include_str!("../tests/fixtures/import/sabredav-replace-stale.xml");
const NEXTCLOUD_GONE: &str = include_str!("../tests/fixtures/import/nextcloud-replace-gone.xml");
const HREF: &str = "/dav/addressbooks/alice/friends/capture-1@example.com.vcf";

fn copy_of(text: &str) -> ContactReplacement {
    ContactReplacement::new(
        card(text),
        ContactId::try_from(HREF).unwrap(),
        RevisionTokens::from_etag(ETag::new("\"2687519010\"")),
    )
}

async fn replace(
    after: Vec<HttpResponse>,
) -> (ProviderResult<ReplaceOutcome>, std::sync::Arc<Replay>) {
    let mut answers = vec![ok(PROPS)];
    answers.extend(after);
    let (provider, replay) = target(answers).await;
    let mut answers = provider
        .replace_contacts(&account(), &[copy_of(CARD)])
        .await;
    assert_eq!(answers.len(), 1);
    (answers.remove(0), replay)
}

#[tokio::test]
async fn a_card_is_stored_whole_over_the_version_last_seen() {
    let (answer, replay) = replace(vec![wrote(204, Some("\"897029750\""))]).await;
    assert_eq!(
        answer.expect("answered"),
        ReplaceOutcome::Replaced(RevisionTokens::from_etag(ETag::new("\"897029750\"")))
    );
    let put = replay.writes().remove(0);
    assert_eq!((put.method, put.href.as_str()), (DavMethod::Put, HREF));
    assert_eq!(
        put.precondition,
        Precondition::IfMatch("\"2687519010\"".to_owned())
    );
    assert_eq!(put.content_type, Some("text/vcard; charset=utf-8"));
    assert_eq!(put.body, CARD);

    let (answer, _) = replace(vec![wrote(204, None)]).await;
    assert_eq!(
        answer.expect("answered"),
        ReplaceOutcome::Replaced(RevisionTokens::none())
    );
}

#[tokio::test]
async fn a_changed_card_a_gone_one_and_a_lost_answer_are_told_apart() {
    let (answer, _) = replace(vec![status(412, SABRE_STALE), ok("")]).await;
    assert_eq!(answer.expect("answered"), ReplaceOutcome::Changed);
    // Missing in each spelling it is asked for in (`crate::keyed`).
    let mut gone = vec![status(412, NEXTCLOUD_GONE)];
    gone.resize_with(4, || status(404, ""));
    let (answer, _) = replace(gone).await;
    assert_eq!(answer.expect("answered"), ReplaceOutcome::Gone);
    let (answer, replay) = replace(vec![status(504, "")]).await;
    assert!(answer.unwrap_err().requires_confirmation());
    assert_eq!(replay.writes().len(), 1);
}

#[tokio::test]
async fn a_text_the_book_does_not_take_is_not_sent_and_a_refused_credential_ends_the_batch() {
    let (provider, replay) = target(vec![ok(PROPS), status(401, "")]).await;
    let old = CARD.replace("VERSION:4.0", "VERSION:9.9");
    let batch = [
        copy_of("not a card"),
        copy_of(&old),
        copy_of(CARD),
        copy_of(CARD),
    ];
    let answers = provider.replace_contacts(&account(), &batch).await;
    assert_eq!(answers.len(), 4);
    for refused in &answers[..2] {
        assert!(refused.as_ref().unwrap_err().is_item_unavailable());
    }
    for ended in &answers[2..] {
        assert_eq!(
            ended.as_ref().unwrap_err().class(),
            FailureClass::Authentication
        );
    }
    assert_eq!(replay.writes().len(), 1);
}
