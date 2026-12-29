//! Offline tests for [`edit_mail`], driven over a scripted mock stream.

use std::collections::BTreeSet;

use engine_core::{
    error::FailureClass,
    ids::{MailboxId, ProviderKey},
    mail::{Keyword, SystemKeyword},
};
use engine_provider::MailEdit;

use super::edit_mail;
use crate::{
    mock::{MockStream, script, written},
    transport::Connection,
};

const GREETING: &str = "* OK ready\r\n";
const LOGIN_OK: &str = "a1 OK LOGIN ok\r\n";
/// A `SELECT` whose `UIDVALIDITY` matches the keys below (`v7`).
const SELECT_V7: &str = "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\na2 OK [READ-WRITE] done\r\n";

/// The answer that the mailbox still holds UID 42.
const HELD: &str = "* SEARCH 42\r\na3 OK SEARCH done\r\n";

/// The provider key for INBOX UID 42 under UIDVALIDITY 7.
fn target() -> ProviderKey {
    ProviderKey::new("imap:v7:u42@INBOX").unwrap()
}

/// Opens a connection over `server`, consuming the greeting + login.
async fn logged_in(server: Vec<u8>) -> (Connection<MockStream>, crate::mock::Recorded) {
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    (conn, recorded)
}

#[tokio::test]
async fn mark_read_selects_then_stores_seen() {
    let server = script(&[GREETING, LOGIN_OK, SELECT_V7, HELD, "a4 OK STORE done\r\n"]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::mark_seen(target(), true);
    let receipt = edit_mail(&mut conn, &edit).await.unwrap();
    assert_eq!(receipt.message_key, target());

    let sent = written(&recorded);
    assert!(sent.contains("a2 SELECT \"INBOX\""), "{sent}");
    assert!(
        sent.contains("a4 UID STORE 42 +FLAGS.SILENT (\\Seen)"),
        "{sent}"
    );
}

#[tokio::test]
async fn mark_unread_stores_a_minus_seen() {
    let server = script(&[GREETING, LOGIN_OK, SELECT_V7, HELD, "a4 OK STORE done\r\n"]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::mark_seen(target(), false);
    edit_mail(&mut conn, &edit).await.unwrap();
    assert!(
        written(&recorded).contains("a4 UID STORE 42 -FLAGS.SILENT (\\Seen)"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn flag_stores_a_plus_flagged() {
    let server = script(&[GREETING, LOGIN_OK, SELECT_V7, HELD, "a4 OK STORE done\r\n"]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::set_flagged(target(), true);
    edit_mail(&mut conn, &edit).await.unwrap();
    assert!(
        written(&recorded).contains("a4 UID STORE 42 +FLAGS.SILENT (\\Flagged)"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn set_keywords_with_both_sides_issues_two_stores() {
    let server = script(&[
        GREETING,
        LOGIN_OK,
        SELECT_V7,
        HELD,
        "a4 OK STORE done\r\n",
        "a5 OK STORE done\r\n",
    ]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::SetKeywords {
        target: target(),
        add: BTreeSet::from([Keyword::system(SystemKeyword::Seen)]),
        remove: BTreeSet::from([Keyword::system(SystemKeyword::Flagged)]),
    };
    edit_mail(&mut conn, &edit).await.unwrap();

    let sent = written(&recorded);
    assert!(
        sent.contains("a4 UID STORE 42 +FLAGS.SILENT (\\Seen)"),
        "{sent}"
    );
    assert!(
        sent.contains("a5 UID STORE 42 -FLAGS.SILENT (\\Flagged)"),
        "{sent}"
    );
}

#[tokio::test]
async fn set_keywords_with_both_sides_empty_is_a_select_only_no_op() {
    // No STORE is issued; only the SELECT guard runs, and a receipt resolves the op.
    let server = script(&[GREETING, LOGIN_OK, SELECT_V7]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::SetKeywords {
        target: target(),
        add: BTreeSet::new(),
        remove: BTreeSet::new(),
    };
    let receipt = edit_mail(&mut conn, &edit).await.unwrap();
    assert_eq!(receipt.message_key, target());
    assert!(
        !written(&recorded).contains("UID STORE"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn move_issues_a_quoted_uid_move() {
    let server = script(&[GREETING, LOGIN_OK, SELECT_V7, HELD, "a4 OK MOVE done\r\n"]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::move_to(target(), MailboxId::try_from("Archive").unwrap());
    let receipt = edit_mail(&mut conn, &edit).await.unwrap();
    // The receipt carries the source key (the destination copy reconciles on sync).
    assert_eq!(receipt.message_key, target());
    assert!(
        written(&recorded).contains("a4 UID MOVE 42 \"Archive\""),
        "{}",
        written(&recorded)
    );
}

/// The key a move of INBOX UID 2 to `Archive` says the message has now, for a server answering
/// `answer` (LF line ends, the capture's `a9` tag).
async fn moved_key(answer: &str) -> Option<ProviderKey> {
    let held = "* SEARCH 2\r\na3 OK SEARCH done\r\n";
    let answer = answer.replace("a9 ", "a4 ").replace('\n', "\r\n");
    let (mut conn, _) = logged_in(script(&[
        GREETING,
        LOGIN_OK,
        SELECT_V7,
        held,
        answer.as_str(),
    ]))
    .await;
    let key = ProviderKey::new("imap:v7:u2@INBOX").unwrap();
    let edit = MailEdit::move_to(key.clone(), MailboxId::try_from("Archive").unwrap());
    let receipt = edit_mail(&mut conn, &edit).await.unwrap();
    assert_eq!(receipt.message_key, key);
    receipt.moved_key
}

#[tokio::test]
async fn a_move_says_the_key_the_servers_copyuid_names() {
    for (answer, key) in [
        (
            include_str!("../tests/fixtures/uid_move_stalwart.txt"),
            "imap:v2603206677:u1@Archive",
        ),
        (
            include_str!("../tests/fixtures/uid_move_dovecot_rev1.txt"),
            "imap:v1797959235:u1@Archive",
        ),
        (
            include_str!("../tests/fixtures/uid_move_dovecot_rev2.txt"),
            "imap:v1797959231:u1@Archive",
        ),
        // In the tagged `OK`, where RFC 4315 §3 puts it.
        (
            "* 2 EXPUNGE\na9 OK [COPYUID 9 2 31] Done\n",
            "imap:v9:u31@Archive",
        ),
    ] {
        assert_eq!(
            moved_key(answer).await,
            Some(ProviderKey::new(key).unwrap()),
            "{answer}"
        );
    }
}

#[tokio::test]
async fn a_move_whose_answer_does_not_pair_the_message_with_one_uid_says_no_key() {
    for answer in [
        // No UIDPLUS.
        "* 2 EXPUNGE\na9 OK Done\n",
        // Another message, more than one, uneven sets, and values that are no UID.
        "* OK [COPYUID 9 3 31] Moved\na9 OK Done\n",
        "* OK [COPYUID 9 2:3 31:32] Moved\na9 OK Done\n",
        "* OK [COPYUID 9 2 31:32] Moved\na9 OK Done\n",
        "* OK [COPYUID 9 2 31 32] Moved\na9 OK Done\n",
        "* OK [COPYUID 9 2] Moved\na9 OK Done\n",
        "* OK [COPYUID 0 2 0] Moved\na9 OK Done\n",
        // Prose, not a response code.
        "a9 OK Done, see [COPYUID 9 2 31]\n",
    ] {
        assert_eq!(moved_key(answer).await, None, "{answer}");
    }
}

#[tokio::test]
async fn delete_stores_deleted_then_uid_expunges() {
    let server = script(&[
        GREETING,
        LOGIN_OK,
        SELECT_V7,
        HELD,
        "a4 OK STORE done\r\n",
        "a5 OK EXPUNGE done\r\n",
    ]);
    let (mut conn, recorded) = logged_in(server).await;
    conn.negotiated = crate::capability::Negotiated::from_capabilities(&["UIDPLUS".to_owned()]);

    let edit = MailEdit::delete(target());
    let receipt = edit_mail(&mut conn, &edit).await.unwrap();
    assert_eq!(receipt.message_key, target());

    let sent = written(&recorded);
    assert!(
        sent.contains("a4 UID STORE 42 +FLAGS.SILENT (\\Deleted)"),
        "{sent}"
    );
    assert!(sent.contains("a5 UID EXPUNGE 42"), "{sent}");
}

#[tokio::test]
async fn uidvalidity_mismatch_is_a_conflict() {
    // The mailbox now reports UIDVALIDITY 99, but the key was synthesized under 7:
    // every prior key is stale, so the edit is a Conflict (re-sync, then retry) —
    // never a blind write against a renumbered UID space.
    let select_v99 = "* 3 EXISTS\r\n* OK [UIDVALIDITY 99] v\r\na2 OK [READ-WRITE] done\r\n";
    let server = script(&[GREETING, LOGIN_OK, select_v99]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::mark_seen(target(), true);
    let err = edit_mail(&mut conn, &edit).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::Conflict);
    // No STORE is attempted once the guard fails.
    assert!(
        !written(&recorded).contains("UID STORE"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn an_unparseable_target_key_is_invalid_state() {
    // A foreign/garbage key never reaches the wire — it is rejected before SELECT.
    let server = script(&[GREETING, LOGIN_OK]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::mark_seen(ProviderKey::new("jmap:Mxyz").unwrap(), true);
    let err = edit_mail(&mut conn, &edit).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
    assert!(
        !written(&recorded).contains("SELECT"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn a_move_destination_with_crlf_is_rejected_before_the_wire() {
    // A mailbox id is only validated non-empty, so a destination could carry CR/LF;
    // since `quote` escapes only "/\, admitting it would inject a second command.
    // The edit must be rejected before any IMAP command reaches the wire.
    let server = script(&[GREETING, LOGIN_OK, SELECT_V7]);
    let (mut conn, recorded) = logged_in(server).await;

    let evil = MailboxId::try_from("Archive\r\na9 DELETE INBOX").unwrap();
    let edit = MailEdit::move_to(target(), evil);
    let err = edit_mail(&mut conn, &edit).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
    // The SELECT may run, but no UID MOVE (and certainly no injected command) is sent.
    assert!(
        !written(&recorded).contains("UID MOVE") && !written(&recorded).contains("DELETE"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn a_custom_keyword_passes_through_as_a_bare_atom() {
    let server = script(&[GREETING, LOGIN_OK, SELECT_V7, HELD, "a4 OK STORE done\r\n"]);
    let (mut conn, recorded) = logged_in(server).await;

    let edit = MailEdit::SetKeywords {
        target: target(),
        add: BTreeSet::from([Keyword::new("project-x").unwrap()]),
        remove: BTreeSet::new(),
    };
    edit_mail(&mut conn, &edit).await.unwrap();
    assert!(
        written(&recorded).contains("a4 UID STORE 42 +FLAGS.SILENT (project-x)"),
        "{}",
        written(&recorded)
    );
}

#[tokio::test]
async fn a_change_of_mailboxes_or_categories_is_refused_before_anything_is_sent() {
    let refused = [
        MailEdit::SetMailboxes {
            target: target(),
            add: BTreeSet::from([MailboxId::try_from("Work").unwrap()]),
            remove: BTreeSet::new(),
        },
        MailEdit::SetCategories {
            target: target(),
            add: BTreeSet::from([engine_core::mail::Category::new("Blue").unwrap()]),
            remove: BTreeSet::new(),
        },
    ];
    for edit in refused {
        let (mut conn, recorded) = logged_in(script(&[GREETING, LOGIN_OK])).await;
        let err = edit_mail(&mut conn, &edit).await.unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState, "{edit:?}");
        assert!(!written(&recorded).contains("SELECT"), "{edit:?}");
    }
}
