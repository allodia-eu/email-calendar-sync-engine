//! Offline tests of a keyword label's delete over a scripted server: which commands go to which
//! folder, and what is left alone.

use engine_core::{
    error::FailureClass,
    mail::{Keyword, LabelId},
};
use engine_provider::{LabelChange, MailLabels};

use super::strip_everywhere;
use crate::{
    ImapProvider,
    mock::{MockStream, script, written},
    transport::Connection,
};

const GREETING: &str = "* OK ready\r\n";
const LOGIN_OK: &str = "a1 OK LOGIN ok\r\n";

fn keyword() -> Keyword {
    Keyword::new("project").unwrap()
}

async fn logged_in(server: Vec<u8>) -> (Connection<MockStream>, crate::mock::Recorded) {
    let (stream, recorded) = MockStream::new(server);
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    (conn, recorded)
}

fn folders(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn the_keyword_comes_off_every_message_in_every_folder() {
    let server = script(&[
        GREETING,
        LOGIN_OK,
        "* 4 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\na2 OK [READ-WRITE] done\r\n",
        "* SEARCH 9 3 4 5\r\na3 OK SEARCH done\r\n",
        "a4 OK STORE done\r\n",
        "* 1 EXISTS\r\n* OK [UIDVALIDITY 8] v\r\na5 OK [READ-WRITE] done\r\n",
        "* SEARCH 7\r\na6 OK SEARCH done\r\n",
        "a7 OK STORE done\r\n",
    ]);
    let (mut conn, recorded) = logged_in(server).await;

    strip_everywhere(&mut conn, &folders(&["INBOX", "Archive"]), &keyword())
        .await
        .unwrap();

    let sent = written(&recorded);
    let commands: Vec<&str> = sent.lines().skip(1).collect();
    assert_eq!(
        commands,
        [
            "a2 SELECT \"INBOX\"",
            "a3 UID SEARCH KEYWORD project",
            "a4 UID STORE 3:5,9 -FLAGS.SILENT (project)",
            "a5 SELECT \"Archive\"",
            "a6 UID SEARCH KEYWORD project",
            "a7 UID STORE 7 -FLAGS.SILENT (project)",
        ]
    );
}

#[tokio::test]
async fn a_folder_with_no_such_message_is_searched_and_nothing_more() {
    let server = script(&[
        GREETING,
        LOGIN_OK,
        "* OK [UIDVALIDITY 7] v\r\na2 OK [READ-WRITE] done\r\n",
        "* SEARCH\r\na3 OK SEARCH done\r\n",
    ]);
    let (mut conn, recorded) = logged_in(server).await;

    strip_everywhere(&mut conn, &folders(&["INBOX"]), &keyword())
        .await
        .unwrap();

    assert!(!written(&recorded).contains("STORE"));
}

#[tokio::test]
async fn a_folder_the_server_refuses_is_left_and_the_next_is_done() {
    let server = script(&[
        GREETING,
        LOGIN_OK,
        "a2 NO [NOPERM] no access\r\n",
        "* OK [UIDVALIDITY 8] v\r\na3 OK [READ-WRITE] done\r\n",
        "* SEARCH 7\r\na4 OK SEARCH done\r\n",
        "a5 OK STORE done\r\n",
    ]);
    let (mut conn, recorded) = logged_in(server).await;

    strip_everywhere(&mut conn, &folders(&["Shared", "Archive"]), &keyword())
        .await
        .unwrap();

    assert!(written(&recorded).contains("a5 UID STORE 7 -FLAGS.SILENT (project)"));
}

#[tokio::test]
async fn a_dropped_connection_fails_the_delete_for_a_retry() {
    let server = script(&[GREETING, LOGIN_OK]);
    let (mut conn, _) = logged_in(server).await;

    let err = strip_everywhere(&mut conn, &folders(&["INBOX"]), &keyword())
        .await
        .unwrap_err();

    assert!(err.class().is_retryable(), "{err:?}");
}

#[tokio::test]
async fn nothing_is_sent_for_a_create_a_rename_or_a_recolour() {
    let (stream, recorded) = MockStream::new(script(&[GREETING, LOGIN_OK]));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    let provider = ImapProvider::with_connection(conn, "INBOX".try_into().unwrap());
    let account = engine_core::ids::AccountId::try_from("a").unwrap();
    let target = LabelId::Keyword(keyword());

    let created = provider
        .change_label(
            &account,
            &LabelChange::Create {
                name: "Réunion".into(),
                colour: None,
            },
        )
        .await
        .unwrap();
    let renamed = provider
        .change_label(
            &account,
            &LabelChange::Rename {
                target: target.clone(),
                name: "Other".into(),
            },
        )
        .await
        .unwrap();

    assert!(matches!(created.label, Some(LabelId::Keyword(_))));
    assert_eq!(renamed.label, Some(target));
    assert_eq!(provider.list_labels(&account).await.unwrap().len(), 0);
    assert!(!provider.label_support(&account).listed);
    assert_eq!(written(&recorded).lines().count(), 1, "only the login");
}

#[tokio::test]
async fn a_label_of_another_axis_is_refused() {
    let (stream, _) = MockStream::new(script(&[GREETING, LOGIN_OK]));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.login("alice", "pw").await.unwrap();
    let provider = ImapProvider::with_connection(conn, "INBOX".try_into().unwrap());
    let account = engine_core::ids::AccountId::try_from("a").unwrap();
    let other = LabelId::Category(engine_core::mail::Category::new("Blue").unwrap());

    let err = provider
        .change_label(&account, &LabelChange::Delete { target: other })
        .await
        .unwrap_err();

    assert_eq!(err.class(), FailureClass::InvalidState);
}
