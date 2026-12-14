//! Gated live integration: whether an IMAP server keeps a message's UID after later imports join
//! its thread (the JMAP counterpart, `live_email_id_stability`, finds Stalwart re-ids a message
//! there), against every configured IMAP server.
//!
//! The same three messages, imported newest, oldest, middle, into two folders, and the same in
//! the order oldest first. The key each import answered is compared with the one the folder
//! lists afterwards.

#![cfg(feature = "import")]

#[path = "common/imap_live.rs"]
mod imap_live;

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId},
    membership::Memberships,
    raw::RawMime,
    sync::SyncUpdate,
};
use engine_provider::{
    MailboxEdit, MailboxWrites, Provider,
    import::{MailImporter, MessageImport},
};
use futures_util::FutureExt;
use imap_live::{DOVECOT_REV1, DOVECOT_REV2, Server, connect_to};

const STALWART_SCRATCH: Server = Server {
    label: "stalwart",
    addr_var: "STALWART_IMAP_ADDR",
    account: "carol@test.local",
    password: "harness-carol-pw",
};

fn account() -> AccountId {
    AccountId::try_from("live-harness").unwrap()
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn chained(name: &str, reply: Option<&str>, run: u128) -> RawMime {
    let id = |n: &str| format!("<{n}-{run}@example.com>");
    let reply = reply
        .map(|r| format!("In-Reply-To: {}\r\n", id(r)))
        .unwrap_or_default();
    RawMime::new(format!(
        "From: Sender <sender@example.com>\r\n\
         To: Receiver <receiver@example.com>\r\n\
         Subject: chain {run}\r\n\
         Message-ID: {}\r\n\
         {reply}\
         Date: Mon, 01 Jan 2024 10:00:00 +0000\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         The {name} of the chain.\r\n",
        id(name)
    ))
}

#[tokio::test]
async fn live_a_thread_merge_keeps_an_imported_messages_uid() {
    for server in &[STALWART_SCRATCH, DOVECOT_REV1, DOVECOT_REV2] {
        let Some(importer) = connect_to(server, "INBOX", "live_a_thread_merge_keeps_…").await
        else {
            continue;
        };
        let run = nanos();
        let mut folders = Vec::new();
        for side in ["A", "B"] {
            let created = importer
                .edit_mailbox(
                    &account(),
                    &MailboxEdit::create(format!("Id stability {side} {run}"), None),
                )
                .await
                .expect("create a scratch folder");
            folders.push(created.mailbox.expect("the create names its folder"));
        }
        let checked = AssertUnwindSafe(check(server, &importer, &folders, run))
            .catch_unwind()
            .await;
        for target in folders {
            importer
                .edit_mailbox(&account(), &MailboxEdit::Delete { target })
                .await
                .expect("delete a scratch folder");
        }
        if let Err(failed) = checked {
            resume_unwind(failed);
        }
    }
}

async fn check(
    server: &Server,
    importer: &imap_live::LiveProvider,
    folders: &[MailboxId],
    run: u128,
) {
    let reply = |name: &str| match name {
        "middle" => Some("oldest"),
        "newest" => Some("middle"),
        _ => None,
    };
    for (round, order) in [
        [("oldest", 0), ("middle", 0), ("newest", 0)],
        [("newest", 0), ("oldest", 1), ("middle", 0)],
    ]
    .iter()
    .enumerate()
    {
        let run = run + round as u128;
        let mut answered = Vec::new();
        for (name, at) in order {
            let message = MessageImport::new(
                chained(name, reply(name), run),
                Memberships::of_one(folders[*at].clone()),
            );
            let key = importer
                .import_messages(&account(), &[message])
                .await
                .remove(0)
                .expect("imported")
                .key
                .expect("UIDPLUS names the key");
            answered.push((*name, *at, key));
        }
        for (name, at, key) in answered {
            let reader = connect_to(server, folders[at].as_str(), "live_a_thread_merge_keeps_…")
                .await
                .expect("configured");
            let SyncUpdate::Snapshot { objects, .. } = reader
                .sync_email(&account(), None)
                .await
                .expect("a snapshot")
                .update
            else {
                panic!("no cursor gives a snapshot");
            };
            let now: Vec<_> = objects
                .iter()
                .filter(|m| {
                    m.envelope.message_id[0]
                        .as_str()
                        .starts_with(&format!("{name}-"))
                        && m.envelope.subject.as_deref() == Some(&format!("chain {run}"))
                })
                .map(|m| m.id.key().clone())
                .collect();
            eprintln!(
                "{}: round {round} {name}: imported as {key:?}, listed as {now:?}",
                server.label
            );
            assert_eq!(now, [key], "{}: {name} keeps its key", server.label);
        }
    }
}
