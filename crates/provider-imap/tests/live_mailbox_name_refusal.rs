//! Gated live integration: a folder name the server refuses, against every configured IMAP
//! server.
//!
//! A name the server refuses, against every configured IMAP server.
//!
//! Dovecot says `NO [CANNOT]` to a `CREATE` or `RENAME` of a name that is too long, and the
//! adapter must report the neutral [`TargetRefusal::NameRefused`] for both. Stalwart answers a
//! bare `NO`, which is as likely a permission or a quota, so there a refused name cannot be told
//! from any other refusal: it must stay `InvalidState` and not claim to be the name. A folder of
//! an ordinary name is made beside it as the control, so a refusal cannot be a create the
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

/// Each server, and whether it says `[CANNOT]` to a name it refuses.
const SERVERS: [(Server, bool); 3] = [
    (STALWART_SCRATCH, false),
    (DOVECOT_REV1, true),
    (DOVECOT_REV2, true),
];

#[tokio::test]
async fn a_name_the_server_refuses_is_a_refusal_of_the_name() {
    let test = "a_name_the_server_refuses_is_a_refusal_of_the_name";
    let account = AccountId::try_from("live-harness").unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for (server, says_cannot) in &SERVERS {
        let Some(provider) = connect_to(server, "INBOX", test).await else {
            eprintln!("{}: skipped (no address)", server.label);
            continue;
        };
        let label = server.label;
        eprintln!("{label}: ran");
        let too_long = format!("NameRefusal{nanos}{}", "L".repeat(1200));
        // The control: a name of ordinary length is made, and later renamed to the long one.
        let ordinary = format!("NameRefusal{nanos}");
        let made = provider
            .edit_mailbox(&account, &MailboxEdit::create(ordinary.clone(), None))
            .await
            .unwrap_or_else(|e| panic!("{label}: an ordinary name is accepted: {e}"))
            .mailbox
            .expect("a create names its folder");

        let created = provider
            .edit_mailbox(&account, &MailboxEdit::create(too_long.clone(), None))
            .await
            .expect_err("the server refuses a name of 1200 characters");
        let renamed = provider
            .edit_mailbox(
                &account,
                &MailboxEdit::Update {
                    target: made.clone(),
                    name: too_long,
                    parent: None,
                },
            )
            .await
            .expect_err("and the same name on a rename");
        for (verb, err) in [("create", created), ("rename", renamed)] {
            assert_eq!(
                err.class(),
                FailureClass::InvalidState,
                "{label} {verb}: {err}"
            );
            let expected = says_cannot.then_some(TargetRefusal::NameRefused);
            assert_eq!(err.target_refusal(), expected, "{label} {verb}: {err}");
        }
        let listed = folders(&provider).await;
        assert!(
            listed
                .iter()
                .all(|m| !m.name.starts_with(&format!("{ordinary}L"))),
            "{label}: a refused name made nothing"
        );
        provider
            .edit_mailbox(&account, &MailboxEdit::Delete { target: made })
            .await
            .unwrap_or_else(|e| panic!("{label}: cleaning up: {e}"));
    }
}
