//! Commands in flight together: one write out, the completions read back in order.

#![allow(clippy::field_reassign_with_default, clippy::assert_is_empty)]

use std::sync::atomic::Ordering;

use crate::{
    error::ImapError,
    mock::{MockStream, script, written},
    transport::Connection,
};

fn commands(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn three_commands_are_one_write_in_order() {
    let (stream, recorded, writes) = MockStream::counting(script(&[
        "* OK ready\r\n",
        "a1 OK one\r\na2 OK two\r\na3 OK three\r\n",
    ]));
    let mut conn = Connection::open(stream).await.unwrap();
    let answers = conn
        .pipeline(&commands(&["NOOP", "CHECK", "NOOP"]))
        .await
        .unwrap();
    assert_eq!(answers.len(), 3);
    assert!(answers.iter().all(Result::is_ok));
    assert_eq!(written(&recorded), "a1 NOOP\r\na2 CHECK\r\na3 NOOP\r\n");
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn untagged_lines_belong_to_the_command_they_come_before() {
    let (stream, _) = MockStream::new(script(&[
        "* OK ready\r\n",
        "* 1 EXISTS\r\na1 OK one\r\n* 2 EXISTS\r\n* 3 EXISTS\r\na2 OK two\r\n",
    ]));
    let mut conn = Connection::open(stream).await.unwrap();
    let answers = conn.pipeline(&commands(&["NOOP", "NOOP"])).await.unwrap();
    let counts: Vec<usize> = answers
        .into_iter()
        .map(|answer| answer.unwrap().untagged().len())
        .collect();
    assert_eq!(counts, [1, 2]);
}

#[tokio::test]
async fn a_refused_command_is_its_own_answer_and_the_rest_are_read() {
    let (stream, _) = MockStream::new(script(&[
        "* OK ready\r\n",
        "a1 NO [NONEXISTENT] no such folder\r\na2 BAD no folder\r\na3 OK fine\r\n",
    ]));
    let mut conn = Connection::open(stream).await.unwrap();
    let answers = conn.pipeline(&commands(&["A", "B", "C"])).await.unwrap();
    assert!(matches!(answers[0], Err(ImapError::No(_))));
    assert!(matches!(answers[1], Err(ImapError::Bad(_))));
    assert!(answers[2].is_ok());
    // Everything was read, so nothing is left to drain.
    assert!(conn.pending_tag.is_none());
}

#[tokio::test]
async fn a_dead_stream_fails_the_read_and_leaves_the_last_tag_to_drain() {
    let (stream, _) = MockStream::new(script(&["* OK ready\r\n", "a1 OK one\r\n"]));
    let mut conn = Connection::open(stream).await.unwrap();
    let Err(err) = conn.pipeline(&commands(&["A", "B"])).await else {
        panic!("a dead stream is a failure");
    };
    assert!(matches!(err, ImapError::Io(_)), "{err:?}");
    assert_eq!(conn.pending_tag.as_deref(), Some("a2"));
}

#[tokio::test]
async fn an_abandoned_read_is_finished_off_before_the_next_command() {
    // The first call's reads stopped after `a1`; the next command skips `a2`'s completion.
    let (stream, recorded) = MockStream::new(script(&[
        "* OK ready\r\n",
        "* 1 EXISTS\r\na2 OK two\r\na3 OK next\r\n",
    ]));
    let mut conn = Connection::open(stream).await.unwrap();
    conn.tag = 2;
    conn.pending_tag = Some("a2".to_owned());
    conn.command("NOOP").await.unwrap();
    assert_eq!(written(&recorded), "a3 NOOP\r\n");
}

#[tokio::test]
async fn no_commands_send_nothing() {
    let (stream, recorded) = MockStream::new(script(&["* OK ready\r\n"]));
    let mut conn = Connection::open(stream).await.unwrap();
    assert!(conn.pipeline(&[]).await.unwrap().is_empty());
    assert_eq!(written(&recorded), "");
}
