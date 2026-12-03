//! Gated live integration: the order a folder created imported messages in, as
//! `MailImporter::creation_mark` reads it from the keys the target answers with, against every
//! configured IMAP server.
//!
//! Three messages are imported into one new folder, one batch at a time, with received dates in
//! the **opposite** order to their creation, so a mark that followed the date would be reversed.
//! Their marks must rise in creation order, and the folder's listing, which the server and the
//! adapter order newest first, must give the same order once sorted by mark.
//!
//! On Stalwart it runs as the scratch account `carol@`; the Dovecot harness has only Alice, and
//! the folder this creates is deleted at the end. Skips per server when its address variable is
//! unset.

#![cfg(feature = "import")]

#[path = "common/imap_live.rs"]
mod imap_live;

use std::time::{SystemTime, UNIX_EPOCH};

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader},
    mail::MessageMetadata,
    membership::Memberships,
    raw::RawMime,
    sync::SyncUpdate,
    time::UtcDateTime,
};
use engine_provider::{
    MailboxEdit, MailboxWrites, Provider,
    import::{MailImporter, MessageImport},
};
use imap_live::{DOVECOT_REV1, DOVECOT_REV2, Server, connect_to};

const STALWART_SCRATCH: Server = Server {
    label: "stalwart",
    addr_var: "STALWART_IMAP_ADDR",
    account: "carol@test.local",
    password: "harness-carol-pw",
};

const SERVERS: [Server; 3] = [STALWART_SCRATCH, DOVECOT_REV1, DOVECOT_REV2];

fn account() -> AccountId {
    AccountId::try_from("live-harness").unwrap()
}

fn eml(id: &MessageIdHeader, n: usize) -> Vec<u8> {
    format!(
        "From: a@example.com\r\nTo: b@example.com\r\nSubject: creation order {n}\r\n\
         Message-ID: <{}>\r\nDate: Mon, 01 Jan 2024 10:00:00 +0000\r\n\r\nbody {n}\r\n",
        id.as_str()
    )
    .into_bytes()
}

#[tokio::test]
async fn marks_rise_in_creation_order_whatever_the_received_dates() {
    let test = "marks_rise_in_creation_order";
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for server in &SERVERS {
        let Some(importer) = connect_to(server, "INBOX", test).await else {
            eprintln!("{}: skipped (no address)", server.label);
            continue;
        };
        let label = server.label;
        eprintln!("{label}: ran");
        let folder: MailboxId = importer
            .edit_mailbox(
                &account(),
                &MailboxEdit::create(format!("CreationMark{nanos}"), None),
            )
            .await
            .unwrap_or_else(|err| panic!("create the folder on {label}: {err}"))
            .mailbox
            .expect("the create names its folder");

        let mut keys = Vec::new();
        for n in 0..3_u8 {
            let id = MessageIdHeader::new(format!("mark-{nanos}-{n}@example.com")).unwrap();
            // Created first, dated last.
            let dated = UtcDateTime::new(2024 - i32::from(n), 6, 1, 9, 0, 0).unwrap();
            let import = MessageImport::new(
                RawMime::new(eml(&id, usize::from(n))),
                Memberships::of_one(folder.clone()),
            )
            .with_metadata(MessageMetadata::default().with_received_at(dated));
            let mut answers = importer.import_messages(&account(), &[import]).await;
            let stored = answers.remove(0).unwrap_or_else(|e| panic!("{label}: {e}"));
            keys.push(
                stored
                    .key
                    .unwrap_or_else(|| panic!("{label}: no UIDPLUS key")),
            );
        }
        let marks: Vec<_> = keys.iter().map(|k| importer.creation_mark(k)).collect();
        assert!(marks.iter().all(Option::is_some), "{label}: {marks:?}");
        assert!(
            marks[0] < marks[1] && marks[1] < marks[2],
            "{label}: {marks:?}"
        );

        // The listing is newest first, so sorting it by mark gives creation order.
        let reader = connect_to(server, folder.as_str(), test)
            .await
            .expect("configured");
        let SyncUpdate::Snapshot { objects, .. } = reader
            .sync_email(&account(), None)
            .await
            .unwrap_or_else(|e| panic!("{label}: {e}"))
            .update
        else {
            panic!("a first pass is a snapshot");
        };
        let mut listed: Vec<_> = objects.iter().map(|m| m.id.key().clone()).collect();
        listed.sort_by(|a, b| {
            importer
                .creation_mark(a)
                .partial_cmp(&importer.creation_mark(b))
                .expect("one folder, one validity")
        });
        assert_eq!(listed, keys, "{label}");

        importer
            .edit_mailbox(&account(), &MailboxEdit::Delete { target: folder })
            .await
            .unwrap_or_else(|err| panic!("delete the folder on {label}: {err}"));
    }
}
