//! What the two live search suites share: the servers they run on, and the import of one message.

#![allow(dead_code, unreachable_pub)]

use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Keyword, MessageMetadata},
    membership::Memberships,
    raw::RawMime,
    time::UtcDateTime,
};
use engine_provider::import::{MailImporter, MessageImport};

use super::imap_live::{DOVECOT_REV1, DOVECOT_REV2, Server};

pub const STALWART_SCRATCH: Server = Server {
    label: "stalwart",
    addr_var: "STALWART_IMAP_ADDR",
    account: "carol@test.local",
    password: "harness-carol-pw",
};

pub const SERVERS: [Server; 3] = [STALWART_SCRATCH, DOVECOT_REV1, DOVECOT_REV2];

pub fn account() -> AccountId {
    AccountId::try_from("live-harness").unwrap()
}

pub fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

pub fn terms(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

pub async fn import(
    importer: &impl MailImporter,
    folder: &MailboxId,
    raw: Vec<u8>,
    at: UtcDateTime,
    flagged: bool,
) {
    let mut metadata = MessageMetadata::default().with_received_at(at);
    if flagged {
        metadata = metadata.with_keywords(BTreeSet::from([Keyword::new("$flagged").unwrap()]));
    }
    let import = MessageImport::new(RawMime::new(raw), Memberships::of_one(folder.clone()))
        .with_metadata(metadata);
    let mut answers = importer.import_messages(&account(), &[import]).await;
    answers
        .remove(0)
        .unwrap_or_else(|err| panic!("import: {err}"));
}
