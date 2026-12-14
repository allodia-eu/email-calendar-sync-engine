//! `label:` finds a message by its label on whichever axis the label lives: a keyword, a label
//! mailbox, or a category.

use engine_core::{
    ids::MailboxId,
    mail::{Category, Keyword, LabelId},
    membership::Memberships,
};

use super::*;

async fn found(store: &SqliteStore<ManualClock>, scope: &SyncScope, query: &str) -> Vec<String> {
    let results = store
        .search_mail(std::slice::from_ref(scope), &parse_mail(query), 10)
        .await
        .unwrap();
    let mut keys: Vec<String> = results
        .keys()
        .iter()
        .map(|key| key.as_str().to_owned())
        .collect();
    keys.sort_unstable();
    keys
}

#[tokio::test]
async fn a_label_is_found_on_each_axis_by_its_id() {
    let store = store();
    let scope = mail_scope();

    let mut tagged = message("tagged", "x", "a@example.com", "inbox");
    tagged.keywords.insert(Keyword::new("todo").unwrap());
    let mut labelled = message("labelled", "x", "a@example.com", "inbox");
    labelled.mailboxes = Memberships::new([
        MailboxId::try_from("inbox").unwrap(),
        MailboxId::try_from("Label_17").unwrap(),
    ])
    .unwrap();
    let mut categorised = message("categorised", "x", "a@example.com", "inbox");
    categorised
        .categories
        .insert(Category::new("Rode categorie").unwrap());
    let plain = message("plain", "x", "a@example.com", "inbox");
    ingest_mail(&store, &scope, vec![tagged, labelled, categorised, plain]).await;

    let query = |id: LabelId| format!("label:\"{id}\"");
    assert_eq!(
        found(
            &store,
            &scope,
            &query(LabelId::Keyword(Keyword::new("ToDo").unwrap()))
        )
        .await,
        ["tagged"]
    );
    assert_eq!(
        found(
            &store,
            &scope,
            &query(LabelId::Mailbox(MailboxId::try_from("Label_17").unwrap()))
        )
        .await,
        ["labelled"]
    );
    assert_eq!(
        found(
            &store,
            &scope,
            &query(LabelId::Category(Category::new("Rode categorie").unwrap()))
        )
        .await,
        ["categorised"]
    );
    // A category matches ignoring case, as Graph matches it.
    assert_eq!(
        found(&store, &scope, "label:\"category:RODE CATEGORIE\"").await,
        ["categorised"]
    );
    // Two labels are alternatives, as two values of any operator are.
    assert_eq!(
        found(
            &store,
            &scope,
            "label:keyword:todo label:\"category:Rode categorie\""
        )
        .await,
        ["categorised", "tagged"]
    );
    // A value that is no label id is a mailbox id, as `label:` read before labels had axes.
    assert_eq!(found(&store, &scope, "label:Label_17").await, ["labelled"]);
}
