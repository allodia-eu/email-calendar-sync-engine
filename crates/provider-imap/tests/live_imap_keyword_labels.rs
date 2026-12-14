//! Gated live integration: deleting a keyword label over IMAP takes the keyword off the messages
//! carrying it in every folder, and leaves the messages and other keywords alone.
//!
//! Two probe drafts carry a unique `zz-engine-test-…` keyword, one left in Drafts and one moved to
//! Trash; a third carries another keyword. After the delete the first two lack the keyword, the
//! third keeps its own, and all three are still there. A second delete is done. The probes are
//! deleted at the end. Skips with no `STALWART_IMAP_ADDR`. Run it under the harness lock:
//! `~/.local/share/allodia-tools/harness-run.sh <lane> cargo test -p provider-imap --test
//! live_imap_keyword_labels`.

use std::{collections::BTreeSet, time::Duration};

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader, ProviderKey},
    mail::{
        EmailAddress, Keyword, LabelId, MailboxRole, Message, MessageMetadata, keyword_for_label,
    },
    sync::SyncUpdate,
};
use engine_provider::{Credential, Draft, LabelChange, MailEdit, MailLabels, Provider};
use provider_imap::{ImapAccount, ImapConfig, ImapProvider};
use stalwart_harness::Harness;
use tokio_rustls::client::TlsStream;

type Live = ImapProvider<TlsStream<tokio::net::TcpStream>>;

fn account() -> AccountId {
    AccountId::try_from("imap-live-keyword-labels").unwrap()
}

async fn connect(harness: &Harness, mailbox: &str) -> Live {
    let host = harness
        .imap_addr
        .rsplit_once(':')
        .map_or("localhost", |(host, _)| host);
    let config = ImapConfig::new(
        harness.imap_addr.as_str(),
        host,
        Credential::password(harness.account.as_str(), harness.password.as_str()),
    );
    let connector = engine_tls::TlsClientConfig::dangerous_accept_any().connector();
    ImapAccount::connect(&config, connector)
        .await
        .map(|account| account.provider(MailboxId::try_from(mailbox).unwrap()))
        .expect("connect IMAP")
}

async fn folder_with(harness: &Harness, role: MailboxRole, fallback: &str) -> String {
    let SyncUpdate::Snapshot { objects, .. } = connect(harness, "INBOX")
        .await
        .sync_mailboxes(&account(), None)
        .await
        .expect("list folders")
        .update
    else {
        panic!("a cursorless folder sync is a snapshot");
    };
    objects
        .into_iter()
        .find(|mailbox| mailbox.role.as_ref() == Some(&role))
        .map_or_else(|| fallback.to_owned(), |mailbox| mailbox.name)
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

/// The message in `folder` carrying `message_id`, if there is one.
async fn find(harness: &Harness, folder: &str, message_id: &str) -> Option<Message> {
    let SyncUpdate::Snapshot { objects, .. } = connect(harness, folder)
        .await
        .sync_email(&account(), None)
        .await
        .expect("sync")
        .update
    else {
        panic!("a cursorless sync is a snapshot");
    };
    objects.into_iter().find(|m| {
        m.envelope
            .message_id
            .iter()
            .any(|id| id.as_str() == message_id)
    })
}

async fn save(provider: &Live, harness: &Harness, id: &str, tag: &Keyword) -> ProviderKey {
    let keep = MessageMetadata::default().with_keywords(BTreeSet::from([tag.clone()]));
    provider
        .put_draft(&account(), &draft(id, &harness.account), None, &keep)
        .await
        .expect("save the probe")
        .key
}

#[tokio::test]
async fn live_imap_deleting_a_keyword_label_strips_it_from_every_folder() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_imap_keyword_labels: STALWART_IMAP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    let drafts = folder_with(&harness, MailboxRole::Drafts, "Drafts").await;
    let trash = folder_with(&harness, MailboxRole::Trash, "Trash").await;
    let provider = connect(&harness, &drafts).await;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_nanos();
    let tag = keyword_for_label(&format!("zz-engine-test-{nanos}")).unwrap();
    let other = keyword_for_label(&format!("zz-engine-other-{nanos}")).unwrap();
    let ids: Vec<String> = ["a", "b", "c"]
        .iter()
        .map(|part| format!("live-imap-kwlabel-{part}-{nanos}@test.local"))
        .collect();

    save(&provider, &harness, &ids[0], &tag).await;
    let moving = save(&provider, &harness, &ids[1], &tag).await;
    save(&provider, &harness, &ids[2], &other).await;
    let to_trash = MailEdit::move_to(moving, MailboxId::try_from(trash.as_str()).unwrap());
    provider
        .edit_mail(&account(), &to_trash)
        .await
        .expect("move the second probe to Trash");
    let before = (
        find(&harness, &drafts, &ids[0]).await,
        find(&harness, &trash, &ids[1]).await,
    );

    let label = LabelId::Keyword(tag.clone());
    let delete = LabelChange::Delete { target: label };
    let first = provider.change_label(&account(), &delete).await;
    let again = provider.change_label(&account(), &delete).await;
    let after = (
        find(&harness, &drafts, &ids[0]).await,
        find(&harness, &trash, &ids[1]).await,
        find(&harness, &drafts, &ids[2]).await,
    );

    for (folder, id) in [(&drafts, &ids[0]), (&trash, &ids[1]), (&drafts, &ids[2])] {
        if let Some(message) = find(&harness, folder, id).await {
            let _ = provider
                .edit_mail(&account(), &MailEdit::delete(message.id.key().clone()))
                .await;
        }
    }

    let (kept_a, kept_b) = before;
    assert!(kept_a.expect("probe a").keywords.contains(&tag));
    assert!(kept_b.expect("probe b, in Trash").keywords.contains(&tag));
    first.expect("delete the label");
    again.expect("a second delete is done");
    let (a, b, c) = after;
    assert!(!a.expect("probe a stays").keywords.contains(&tag));
    assert!(!b.expect("probe b stays").keywords.contains(&tag));
    assert!(c.expect("probe c stays").keywords.contains(&other));
}
