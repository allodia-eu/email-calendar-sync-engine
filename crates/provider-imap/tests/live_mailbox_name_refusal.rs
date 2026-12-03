//! Gated live integration: a folder name the server refuses, against every configured IMAP
//! server.
//!
//! Neither harness server lists a name length limit the adapter could check first, so the
//! name goes to the server and its refusal must come back as the neutral
//! [`TargetRefusal::NameRefused`], with the server's own wording out of the error. Observed
//! on the harnesses: Dovecot answers `NO [CANNOT]`, Stalwart a bare `NO`. A folder of a name
//! the server accepts is made beside it as the control, so the refusal cannot be a create the
//! adapter never sent, or a server that refuses everything.
//!
//! Runs as the scratch account `carol@` on Stalwart. Skips per server when its address
//! variable is unset.

#[path = "common/imap_live.rs"]
mod imap_live;

use std::time::{SystemTime, UNIX_EPOCH};

use engine_core::{error::FailureClass, ids::AccountId};
use engine_provider::{MailboxEdit, MailboxWrites, TargetRefusal};
use imap_live::{DOVECOT_REV1, DOVECOT_REV2, Server, connect_to, folders};

const STALWART_SCRATCH: Server = Server {
    label: "stalwart",
    addr_var: "STALWART_IMAP_ADDR",
    account: "carol@test.local",
    password: "harness-carol-pw",
};

const SERVERS: [Server; 3] = [STALWART_SCRATCH, DOVECOT_REV1, DOVECOT_REV2];

#[tokio::test]
async fn a_name_the_server_refuses_is_a_refusal_of_the_name() {
    let test = "a_name_the_server_refuses_is_a_refusal_of_the_name";
    let account = AccountId::try_from("live-harness").unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for server in &SERVERS {
        let Some(provider) = connect_to(server, "INBOX", test).await else {
            continue;
        };
        let label = server.label;
        let too_long = format!("NameRefusal{nanos}{}", "L".repeat(1200));
        let err = provider
            .edit_mailbox(&account, &MailboxEdit::create(too_long.clone(), None))
            .await
            .expect_err("the server refuses a name of 1200 characters");
        assert_eq!(err.class(), FailureClass::InvalidState, "{label}: {err}");
        assert_eq!(
            err.target_refusal(),
            Some(TargetRefusal::NameRefused),
            "{label}: {err}"
        );
        assert!(!err.detail().contains("LLLL"), "{label}: {err}");
        let listed = folders(&provider).await;
        assert!(
            listed.iter().all(|m| !m.name.starts_with("NameRefusal")),
            "{label}: the refused create made nothing"
        );

        // The control: a name of ordinary length is made, then removed.
        let ordinary = format!("NameRefusal{nanos}");
        let made = provider
            .edit_mailbox(&account, &MailboxEdit::create(ordinary, None))
            .await
            .unwrap_or_else(|e| panic!("{label}: an ordinary name is accepted: {e}"))
            .mailbox
            .expect("a create names its folder");
        provider
            .edit_mailbox(&account, &MailboxEdit::Delete { target: made })
            .await
            .unwrap_or_else(|e| panic!("{label}: cleaning up: {e}"));
    }
}
