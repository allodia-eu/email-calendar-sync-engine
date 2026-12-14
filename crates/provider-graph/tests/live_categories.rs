//! Gated live check that categories are added to a message and removed from it by name,
//! ignoring case, leaving every other category (one standing for a keyword included), and that
//! a sync reads them back as the message's categories.
//!
//! Skips unless `GRAPH_ACCESS_TOKEN` is set; run it as `live_drafts.rs` describes. Nothing is
//! sent: the probe is a draft addressed to the test account itself, deleted at the end. The
//! category names carry the run's own suffix and are set only on the probe, so the master list
//! is left as it was.

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader, ProviderKey},
    mail::{Category, EmailAddress, Keyword, Message, MessageMetadata},
    sync::SyncUpdate,
};
use engine_provider::{Draft, KeywordName, MailEdit, Provider};
use provider_graph::{GraphClient, GraphProvider};

const SELF_ADDRESS: &str = "allodia-e2e@outlook.com";

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn token() -> Option<String> {
    std::env::var("GRAPH_ACCESS_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
}

fn keyword() -> Keyword {
    Keyword::new("engine-category-probe").unwrap()
}

fn provider(token: &str, names: Vec<KeywordName>) -> GraphProvider {
    let client = GraphClient::connect(
        token.to_owned(),
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GraphProvider::new(client, MailboxId::try_from("drafts").unwrap()).with_keyword_names(names)
}

/// The stored draft `key`, as a sync reads it.
async fn read(provider: &GraphProvider, key: &ProviderKey) -> Message {
    let emails = provider.sync_email(&account(), None).await.expect("sync");
    let SyncUpdate::Snapshot { objects, .. } = emails.update else {
        panic!("a cursorless sync is a snapshot");
    };
    objects
        .into_iter()
        .find(|m| m.id.key() == key)
        .expect("the saved draft syncs back")
}

fn names(message: &Message) -> Vec<&str> {
    message.categories.iter().map(Category::as_str).collect()
}

#[tokio::test]
async fn live_categories_are_added_and_removed_by_name_leaving_the_rest() {
    let Some(token) = token() else {
        eprintln!("skipping live category test: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let named = KeywordName::new(keyword(), format!("zz-allodia-test-{unique}-kw")).unwrap();
    let provider = provider(&token, vec![named]);
    let first = format!("zz-allodia-test-{unique}-a");
    let second = format!("zz-allodia-test-{unique}-b");
    let category = |name: &str| Category::new(name).unwrap();
    let me = EmailAddress::new(SELF_ADDRESS);
    let draft = Draft::new(
        MessageIdHeader::new(format!("graph-categories-{unique}@allodia-e2e.test")).unwrap(),
        me.clone(),
        vec![me],
        "provider-graph category probe",
        "Category probe body.",
    );
    let key = provider
        .put_draft(
            &account(),
            &draft,
            None,
            &MessageMetadata::default().with_keywords(BTreeSet::from([keyword()])),
        )
        .await
        .expect("save the probe")
        .key;

    provider
        .edit_mail(
            &account(),
            &MailEdit::SetCategories {
                target: key.clone(),
                add: BTreeSet::from([category(&first), category(&second)]),
                remove: BTreeSet::new(),
            },
        )
        .await
        .expect("add two categories");
    let added = read(&provider, &key).await;

    provider
        .edit_mail(
            &account(),
            &MailEdit::SetCategories {
                target: key.clone(),
                add: BTreeSet::from([category(&first.to_uppercase())]),
                remove: BTreeSet::from([category(&second.to_uppercase())]),
            },
        )
        .await
        .expect("remove one, in another case");
    let removed = read(&provider, &key).await;

    provider
        .delete_draft(&account(), &key)
        .await
        .expect("discard the probe");

    assert_eq!(names(&added), [first.as_str(), second.as_str()]);
    assert!(added.keywords.contains(&keyword()), "{:?}", added.keywords);
    assert_eq!(
        names(&removed),
        [first.as_str()],
        "matched ignoring case, and the name already held is not added again"
    );
    assert!(
        removed.keywords.contains(&keyword()),
        "the category standing for a keyword stays: {:?}",
        removed.keywords
    );
}
