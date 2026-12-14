//! Gated live integration: deleting a keyword label over JMAP takes the keyword off every message
//! carrying it, in whichever mailbox, and leaves the messages and other keywords alone.
//!
//! Two probe drafts carry a unique `zz-engine-test-…` keyword, one left in Drafts and one moved to
//! Trash; a third carries another keyword. After the delete the first two lack the keyword, the
//! third keeps its own, and all three are still there. A second delete is done. The probes are
//! deleted at the end. Skips with no `STALWART_HTTP_ADDR`. Run it under the harness lock:
//! `~/.local/share/allodia-tools/harness-run.sh <lane> cargo test -p provider-jmap --test
//! live_keyword_labels`.

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MessageIdHeader, ProviderKey},
    mail::{
        EmailAddress, Keyword, LabelId, MailboxRole, Message, MessageMetadata, keyword_for_label,
    },
    sync::SyncUpdate,
};
use engine_provider::{Draft, LabelChange, MailEdit, MailLabels, Provider};
use provider_jmap::{Credentials, JmapConfig, JmapProvider};
use stalwart_harness::Harness;

fn account() -> AccountId {
    AccountId::try_from("live-keyword-labels").unwrap()
}

async fn connect(harness: &Harness) -> JmapProvider {
    JmapProvider::connect(JmapConfig::new(
        format!("http://{}", harness.http_addr),
        Credentials::basic(&harness.account, &harness.password),
        engine_http::test_server::user_agent(),
    ))
    .await
    .expect("connect")
}

fn draft(message_id: &str, from: &str) -> Draft {
    Draft::new(
        MessageIdHeader::new(message_id).unwrap(),
        EmailAddress::new(from),
        vec![EmailAddress::new("bob@test.local")],
        "Keyword label probe",
        "Saved as a draft by the live test (never sent).",
    )
}

async fn messages(provider: &JmapProvider) -> Vec<Message> {
    let SyncUpdate::Snapshot { objects, .. } = provider
        .sync_email(&account(), None)
        .await
        .expect("sync")
        .update
    else {
        panic!("a cursorless sync is a snapshot");
    };
    objects
}

fn named<'a>(all: &'a [Message], key: &ProviderKey) -> Option<&'a Message> {
    all.iter().find(|m| m.id.key() == key)
}

async fn save(provider: &JmapProvider, harness: &Harness, id: &str, tag: &Keyword) -> ProviderKey {
    let keep = MessageMetadata::default().with_keywords(BTreeSet::from([tag.clone()]));
    provider
        .put_draft(&account(), &draft(id, &harness.account), None, &keep)
        .await
        .expect("save the probe")
        .key
}

#[tokio::test]
async fn live_jmap_deleting_a_keyword_label_strips_it_from_every_message() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_keyword_labels: STALWART_HTTP_ADDR unset");
        return;
    };
    let provider = connect(&harness).await;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_nanos();
    let tag = keyword_for_label(&format!("zz-engine-test-{nanos}")).unwrap();
    let other = keyword_for_label(&format!("zz-engine-other-{nanos}")).unwrap();
    let id = |part: &str| format!("live-jmap-kwlabel-{part}-{nanos}@test.local");

    let SyncUpdate::Snapshot { objects, .. } = provider
        .sync_mailboxes(&account(), None)
        .await
        .expect("mailboxes")
        .update
    else {
        panic!("a cursorless folder sync is a snapshot");
    };
    let trash = objects
        .iter()
        .find(|m| m.role == Some(MailboxRole::Trash))
        .expect("a Trash mailbox")
        .id
        .clone();

    let a = save(&provider, &harness, &id("a"), &tag).await;
    let b = save(&provider, &harness, &id("b"), &tag).await;
    let c = save(&provider, &harness, &id("c"), &other).await;
    provider
        .edit_mail(&account(), &MailEdit::move_to(b.clone(), trash))
        .await
        .expect("move the second probe to Trash");
    let before = messages(&provider).await;
    let carrying = |all: &[Message]| {
        [&a, &b].map(|key| named(all, key).is_some_and(|m| m.keywords.contains(&tag)))
    };
    let had = carrying(&before);

    let delete = LabelChange::Delete {
        target: LabelId::Keyword(tag.clone()),
    };
    let first = provider.change_label(&account(), &delete).await;
    let again = provider.change_label(&account(), &delete).await;
    let after = messages(&provider).await;

    for key in [&a, &b, &c] {
        let _ = provider
            .edit_mail(&account(), &MailEdit::delete(key.clone()))
            .await;
    }

    assert_eq!(had, [true, true], "both probes carried the keyword");
    first.expect("delete the label");
    again.expect("a second delete is done");
    for key in [&a, &b] {
        let message = named(&after, key).expect("the probe stays");
        assert!(!message.keywords.contains(&tag), "{:?}", message.keywords);
    }
    let control = named(&after, &c).expect("the control stays");
    assert!(control.keywords.contains(&other));
}
