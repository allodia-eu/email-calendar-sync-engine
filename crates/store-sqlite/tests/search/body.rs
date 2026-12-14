//! End-to-end body/full-text mail search: the on-demand-fetched body text is
//! searchable (including by prefix), survives a re-snapshot that re-derives the
//! message, and ignores tombstoned or other-account body rows.

use engine_core::mail::MessageBody;
use engine_store::MessageBodyStore;

use super::*;

#[tokio::test]
async fn search_matches_a_word_only_in_a_fetched_body_and_survives_re_snapshot() {
    let store = store();
    let scope = mail_scope();
    // The subject and addresses deliberately omit the word "quarterly".
    ingest_mail(
        &store,
        &scope,
        vec![message("m1", "Status update", "a@example.com", "inbox")],
    )
    .await;

    // Before the body is fetched, the word is not searchable.
    let before = store
        .search_mail(std::slice::from_ref(&scope), &parse_mail("quarterly"), 10)
        .await
        .unwrap();
    assert!(before.keys().is_empty(), "body word not yet indexed");

    // The on-demand body fetch caches the extracted text (lease-free).
    let body = MessageBody::new(Some("Here are the quarterly numbers.".to_owned()), None);
    store
        .put_message_body(&account(), &ProviderKey::new("m1").unwrap(), &body)
        .await
        .unwrap();

    let after = store
        .search_mail(std::slice::from_ref(&scope), &parse_mail("quarter"), 10)
        .await
        .unwrap();
    assert_eq!(
        after.keys().len(),
        1,
        "body text is searchable (prefix too)"
    );
    assert_eq!(after.keys()[0].as_str(), "m1");

    // A full re-snapshot (the IMAP reconcile path) re-projects the scope-derived
    // rows but must NOT wipe the lease-free body index.
    let claim = store
        .claim_sync_scope(account(), &scope, lease())
        .await
        .unwrap();
    let msg = message("m1", "Status update", "a@example.com", "inbox");
    let mut derived = DerivedWrite::empty();
    derived.removed.push(ProviderKey::new("m1").unwrap());
    derived.push_mail(project_message(&msg));
    let snapshot = SyncUpdate::snapshot(
        vec![msg],
        std::collections::BTreeSet::from([ProviderKey::new("m1").unwrap()]),
    );
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&snapshot, &derived, &[], &SyncState::new("c2")),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();

    let survived = store
        .search_mail(std::slice::from_ref(&scope), &parse_mail("quarterly"), 10)
        .await
        .unwrap();
    assert_eq!(
        survived.keys().len(),
        1,
        "body search survives a re-snapshot that re-derived the message"
    );
}

#[tokio::test]
async fn body_search_ignores_a_tombstoned_message_and_other_accounts() {
    let store = store();
    let scope = mail_scope();
    ingest_mail(
        &store,
        &scope,
        vec![message("m1", "Status update", "a@example.com", "inbox")],
    )
    .await;
    let body = MessageBody::new(Some("the quarterly numbers".to_owned()), None);
    store
        .put_message_body(&account(), &ProviderKey::new("m1").unwrap(), &body)
        .await
        .unwrap();

    // A body row for another account's key (same string) must not surface in this
    // account's search.
    let other = engine_core::ids::AccountId::try_from("acct-2").unwrap();
    store
        .put_message_body(&other, &ProviderKey::new("m1").unwrap(), &body)
        .await
        .unwrap();
    // And one for a key with no live mail_index row (tombstoned/never-synced).
    store
        .put_message_body(&account(), &ProviderKey::new("ghost").unwrap(), &body)
        .await
        .unwrap();

    let hits = store
        .search_mail(std::slice::from_ref(&scope), &parse_mail("quarterly"), 10)
        .await
        .unwrap();
    assert_eq!(
        hits.keys().len(),
        1,
        "only the live, in-account, in-scope key"
    );
    assert_eq!(hits.keys()[0].as_str(), "m1");
}

/// A message found through its body still has to meet the query's `subject:` and `location:`
/// terms: the body source holds no subject, so those terms are checked on the message's own
/// fields. Without that, `planning subject:quarterly` listed every message whose body mentions a
/// plan, whatever its subject.
#[tokio::test]
async fn a_body_match_still_has_to_meet_the_subject_terms() {
    let store = store();
    let scope = mail_scope();
    ingest_mail(
        &store,
        &scope,
        vec![
            message("quarterly", "Quarterly planning", "a@example.com", "inbox"),
            message("move", "Office move", "a@example.com", "inbox"),
        ],
    )
    .await;
    for (key, text) in [
        ("quarterly", "Agenda attached."),
        ("move", "The plan, week by week."),
    ] {
        let body = MessageBody::new(Some(text.to_owned()), None);
        store
            .put_message_body(&account(), &ProviderKey::new(key).unwrap(), &body)
            .await
            .unwrap();
    }
    let keys = |query: &'static str| {
        let store = &store;
        let scope = scope.clone();
        async move {
            let mut keys: Vec<String> = store
                .search_mail(std::slice::from_ref(&scope), &parse_mail(query), 10)
                .await
                .unwrap()
                .keys()
                .iter()
                .map(|key| key.as_str().to_owned())
                .collect();
            keys.sort();
            keys
        }
    };

    // "planning" stems to "plan", which the office move's body holds.
    assert_eq!(keys("planning").await, ["move", "quarterly"]);
    assert_eq!(keys("planning subject:quarterly").await, ["quarterly"]);
    assert_eq!(keys("week subject:quarterly").await, Vec::<String>::new());
    // A body word and a subject word together, each in its own source.
    assert_eq!(keys("week subject:office").await, ["move"]);
}

/// Each word of a search may be met by a different part of the message: one in the subject or the
/// people on it, another in the body. A word met nowhere in the message still keeps it out.
#[tokio::test]
async fn the_words_of_a_search_may_be_split_between_subject_and_body() {
    let store = store();
    let scope = mail_scope();
    ingest_mail(
        &store,
        &scope,
        vec![
            message("quarterly", "Quarterly planning", "a@example.com", "inbox"),
            message("move", "Office move", "b@example.com", "inbox"),
        ],
    )
    .await;
    for (key, text) in [
        ("quarterly", "Agenda attached."),
        ("move", "The plan, week by week."),
    ] {
        let body = MessageBody::new(Some(text.to_owned()), None);
        store
            .put_message_body(&account(), &ProviderKey::new(key).unwrap(), &body)
            .await
            .unwrap();
    }
    let keys = |query: &'static str| {
        let store = &store;
        let scope = scope.clone();
        async move {
            let mut keys: Vec<String> = store
                .search_mail(std::slice::from_ref(&scope), &parse_mail(query), 10)
                .await
                .unwrap()
                .keys()
                .iter()
                .map(|key| key.as_str().to_owned())
                .collect();
            keys.sort();
            keys
        }
    };

    // A subject word and a body word.
    assert_eq!(keys("office week").await, ["move"]);
    assert_eq!(keys("agenda quarterly").await, ["quarterly"]);
    // A sender's address and a body word.
    assert_eq!(keys("week b@example").await, ["move"]);
    // Each word in a different message: neither message holds both.
    assert_eq!(keys("office agenda").await, Vec::<String>::new());
    // A word met nowhere in the message.
    assert_eq!(keys("week harbour").await, Vec::<String>::new());
}
