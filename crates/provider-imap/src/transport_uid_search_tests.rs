//! What a caller that acts on a match's absence is told when the search does not settle it.

use engine_core::{
    error::FailureClass,
    ids::{MessageIdHeader, ProviderKey},
    mail::MessageMetadata,
};
use engine_provider::ProviderError;

use crate::{
    capability::Negotiated,
    drafts::delete_draft,
    mock::{MockStream, Recorded, script, written},
    place::{Filing, place_if_absent},
    store::{MailStore, Namespaces},
    target::select_message,
    transport::Connection,
};

const LIST: &str = "* LIST (\\Drafts) \"/\" \"Drafts\"\r\n* LIST (\\Sent) \"/\" \"Sent\"\r\n\
                    a1 OK done\r\n";
const OPEN: &str = "* 2 EXISTS\r\n* OK [UIDVALIDITY 70] v\r\n* OK [UIDNEXT 9] n\r\na2 OK done\r\n";

/// Answers to a search for a message the folder holds, none of which says it is not there: no
/// result line and none for the opposite search, an opposite search that leaves one message out, a
/// line with a part no UID, and one the server cut off before it named any.
const UNSETTLED: [&[&str]; 5] = [
    &["a3 OK done\r\n", "a4 OK done\r\n"],
    &["a3 OK done\r\n", "a4 NO not supported\r\n"],
    &["a3 OK done\r\n", "* SEARCH 7\r\na4 OK done\r\n"],
    &["* SEARCH 8x\r\na3 OK done\r\n"],
    &["* SEARCH\r\na3 OK [MESSAGELIMIT 1 7] partial\r\n"],
];
/// Two that do: a result line with nothing on it, and none, with every message the folder holds
/// named by the opposite search.
const ABSENT: [&[&str]; 2] = [
    &["* SEARCH\r\na3 OK done\r\n"],
    &["a3 OK done\r\n", "* SEARCH 4 7\r\na4 OK done\r\n"],
];

async fn connected(replies: &[&[&str]]) -> (Connection<MockStream>, Recorded) {
    let mut server = vec!["* OK ready\r\n"];
    server.extend(replies.iter().flat_map(|replies| replies.iter()));
    let (stream, recorded) = MockStream::new(script(&server));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.negotiated = Negotiated::from_capabilities(&["UIDPLUS".to_owned()]);
    (conn, recorded)
}

fn own() -> MailStore {
    MailStore::own(&Namespaces::default())
}

fn refused(error: &ProviderError, sent: &str) {
    let class = error.class();
    let expected = [FailureClass::Retryable, FailureClass::Permanent];
    assert!(expected.contains(&class), "{error:?}: {sent}");
    assert!(sent.contains("UID SEARCH"), "{error:?}: {sent}");
    for change in ["STORE", "APPEND", "EXPUNGE", "MOVE"] {
        assert!(!sent.contains(change), "{sent}");
    }
}

#[tokio::test]
async fn a_draft_the_search_did_not_settle_is_not_called_deleted() {
    let draft = ProviderKey::new("draft:compose-1@test.local").unwrap();
    for replies in UNSETTLED {
        let (mut conn, recorded) = connected(&[&[LIST, OPEN], replies]).await;
        let failed = delete_draft(&mut conn, &own(), &draft).await;
        let sent = written(&recorded);
        refused(&failed.expect_err(&sent), &sent);
    }
    for replies in ABSENT {
        let (mut conn, _) = connected(&[&[LIST, OPEN], replies]).await;
        delete_draft(&mut conn, &own(), &draft).await.unwrap();
    }
}

#[tokio::test]
async fn a_copy_the_search_did_not_settle_is_not_filed_a_second_time() {
    let id = MessageIdHeader::new("sent-1@test.local").unwrap();
    let asked = MessageMetadata::default();
    for replies in UNSETTLED {
        let (mut conn, recorded) = connected(&[&[LIST, OPEN], replies]).await;
        let failed = place_if_absent(&mut conn, &own(), Filing::Sent, &id, b"x", &asked).await;
        let sent = written(&recorded);
        let failed = failed.err().unwrap_or_else(|| panic!("filed: {sent}"));
        refused(&failed, &sent);
    }
    for (index, replies) in ABSENT.into_iter().enumerate() {
        let tag = 4 + index;
        let ready = "+ go on\r\n";
        let filed = format!("a{tag} OK [APPENDUID 70 9] done\r\n");
        let (mut conn, recorded) = connected(&[&[LIST, OPEN], replies, &[ready, &filed]]).await;
        let placed = place_if_absent(&mut conn, &own(), Filing::Sent, &id, b"x", &asked).await;
        let sent = written(&recorded);
        let placed = placed.unwrap_or_else(|error| panic!("{error:?}: {sent}"));
        assert_eq!(placed.append_uid, Some((70, 9)));
        assert!(sent.contains("APPEND"), "{sent}");
    }
}

#[tokio::test]
async fn a_message_the_search_did_not_settle_is_not_called_gone() {
    let key = ProviderKey::new("imap:v70:u8@Filed").unwrap();
    let open = OPEN.replace("a2", "a1");
    let shifted = |replies: &[&str]| -> Vec<String> {
        let tag = |reply: &&str| reply.replace("a3 ", "a2 ").replace("a4 ", "a3 ");
        replies.iter().map(tag).collect()
    };
    for replies in UNSETTLED {
        let replies = shifted(replies);
        let replies: Vec<&str> = replies.iter().map(String::as_str).collect();
        let (mut conn, recorded) = connected(&[&[&open], &replies]).await;
        let failed = select_message(&mut conn, &key).await;
        refused(&failed.unwrap_err(), &written(&recorded));
    }
    for replies in ABSENT {
        let replies = shifted(replies);
        let replies: Vec<&str> = replies.iter().map(String::as_str).collect();
        let (mut conn, _) = connected(&[&[&open], &replies]).await;
        let gone = select_message(&mut conn, &key).await.unwrap_err();
        assert_eq!(gone.class(), FailureClass::Conflict);
    }
}

/// In a folder above the limit a search may be cut off without a word.
#[tokio::test]
async fn above_a_message_limit_the_message_itself_is_asked_for() {
    let key = ProviderKey::new("imap:v70:u8@Filed").unwrap();
    let open = OPEN.replace("a2", "a1");
    for (row, held) in [("* 2 FETCH (UID 8)\r\n", true), ("", false)] {
        let row = format!("{row}a3 OK done\r\n");
        let (mut conn, _) = connected(&[&[&open, "* SEARCH\r\na2 OK done\r\n", &row]]).await;
        conn.negotiated = Negotiated::from_capabilities(&["MESSAGELIMIT=1".to_owned()]);
        let selected = select_message(&mut conn, &key).await;
        assert_eq!(selected.is_ok(), held, "{:?}", selected.err());
    }
}

/// A change read by mod-sequence is as whole as its answer.
#[tokio::test]
async fn changes_that_were_cut_off_or_renumbered_are_no_answer() {
    let row = "* 1 FETCH (UID 4 FLAGS ())\r\n";
    for end in [
        "a2 OK [MESSAGELIMIT 1 4] partial\r\n",
        "* OK [UIDVALIDITY 71] moved\r\na2 OK done\r\n",
    ] {
        let open = OPEN.replace("a2", "a1");
        let (mut conn, _) = connected(&[&[&open, &[row, end].concat()]]).await;
        conn.select("Filed").await.unwrap();
        let changed = conn.uid_fetch_changed("1:8", "UID FLAGS", 5).await;
        assert!(changed.is_err(), "{end}: {changed:?}");
    }
}
