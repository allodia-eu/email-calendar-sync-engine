//! Gated live check that a label is applied to a message and removed from it while the message
//! stays where else it is filed, that archiving it out of the Inbox keeps the label, and that a
//! user label syncs as a label rather than a folder.
//!
//! The label is uniquely named and deleted at the end, and the probe message, sent to the test
//! account itself, is deleted too. Skips unless `GOOGLE_ACCESS_TOKEN` is set:
//!
//! ```sh
//! GOOGLE_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/google-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-google --test live_labels -- --nocapture --test-threads=1
//! ```

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader, ProviderKey},
    mail::{EmailAddress, MailboxKind},
    sync::SyncUpdate,
};
use engine_provider::{Draft, MailEdit, MailboxEdit, MailboxWrites, Provider};
use provider_google::{GmailProvider, GoogleClient};

/// The test account's own address; the probe is self-addressed, so nothing leaves the mailbox.
const SELF_ADDRESS: &str = "allodia.e2e@gmail.com";

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn token() -> Option<String> {
    std::env::var("GOOGLE_ACCESS_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
}

fn provider(token: String) -> GmailProvider {
    let client = GoogleClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GmailProvider::new(client)
}

/// The labels the message `key` carries, as a cursorless sync reads them.
async fn labels(provider: &GmailProvider, key: &ProviderKey) -> Vec<String> {
    let SyncUpdate::Delta { changed, .. } = provider
        .sync_email(&account(), None)
        .await
        .expect("sync")
        .update
    else {
        panic!("a cursorless sync is an additive backfill");
    };
    changed
        .iter()
        .find(|message| message.id.key() == key)
        .map(|message| {
            message
                .mailboxes
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

async fn kind_of(provider: &GmailProvider, id: &MailboxId) -> Option<MailboxKind> {
    let update = provider
        .sync_mailboxes(&account(), None)
        .await
        .expect("labels")
        .update;
    let list = match update {
        SyncUpdate::Snapshot { objects, .. } => objects,
        SyncUpdate::Delta { changed, .. } => changed,
    };
    list.into_iter().find(|m| &m.id == id).map(|m| m.kind)
}

#[tokio::test]
async fn a_label_is_applied_and_removed_while_the_message_stays_filed() {
    let Some(token) = token() else {
        eprintln!("skipping live Gmail label test: GOOGLE_ACCESS_TOKEN unset");
        return;
    };
    let provider = provider(token);
    let marker = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let label = provider
        .edit_mailbox(
            &account(),
            &MailboxEdit::create(format!("Allodia Label Probe {marker}"), None),
        )
        .await
        .expect("create the label")
        .mailbox
        .expect("a create names its label");
    let kind = kind_of(&provider, &label).await;

    let draft = Draft::new(
        MessageIdHeader::new(format!("gmail-labels-{marker}@example.test")).unwrap(),
        EmailAddress::new(SELF_ADDRESS),
        vec![EmailAddress::new(SELF_ADDRESS)],
        format!("Live label probe {marker}"),
        "Label probe body.",
    );
    let key = provider
        .submit_email(
            &account(),
            &draft,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .expect("send the probe")
        .email_key;
    let before = labels(&provider, &key).await;
    let edit = |add: bool| {
        let set = [label.clone()].into_iter().collect();
        let (add, remove) = if add {
            (set, BTreeSet::default())
        } else {
            (BTreeSet::default(), set)
        };
        MailEdit::SetMailboxes {
            target: key.clone(),
            add,
            remove,
        }
    };
    provider
        .edit_mail(&account(), &edit(true))
        .await
        .expect("apply the label");
    let labelled = labels(&provider, &key).await;
    // Archived out of the Inbox, as Gmail's own move does it: the label stays.
    let inbox = MailboxId::try_from("INBOX").unwrap();
    let archive = MailboxId::try_from("ALL_MAIL").unwrap();
    provider
        .edit_mail(
            &account(),
            &MailEdit::move_from(key.clone(), inbox, archive),
        )
        .await
        .expect("archive it");
    let archived = labels(&provider, &key).await;
    provider
        .edit_mail(&account(), &edit(false))
        .await
        .expect("remove the label");
    let unlabelled = labels(&provider, &key).await;

    if let Err(err) = provider.edit_mail(&account(), &MailEdit::delete(key)).await {
        eprintln!("cleanup delete gave up (leaving the probe): {err}");
    }
    provider
        .edit_mailbox(
            &account(),
            &MailboxEdit::Delete {
                target: label.clone(),
            },
        )
        .await
        .expect("delete the label");

    assert_eq!(kind, Some(MailboxKind::Label), "a user label is a label");
    assert!(before.contains(&"SENT".to_owned()), "{before:?}");
    assert!(
        labelled.contains(&label.as_str().to_owned()),
        "{labelled:?}"
    );
    for place in &before {
        assert!(labelled.contains(place), "{place} kept: {labelled:?}");
    }
    assert!(before.contains(&"INBOX".to_owned()), "{before:?}");
    assert!(
        archived.contains(&label.as_str().to_owned()),
        "archiving keeps the label: {archived:?}"
    );
    assert!(!archived.contains(&"INBOX".to_owned()), "{archived:?}");
    assert!(
        !unlabelled.contains(&label.as_str().to_owned()),
        "{unlabelled:?}"
    );
    for place in before.iter().filter(|place| *place != "INBOX") {
        assert!(unlabelled.contains(place), "{place} kept: {unlabelled:?}");
    }
}
