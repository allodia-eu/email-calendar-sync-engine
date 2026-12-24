//! The record's format, read and written by the rules in `docs/agent-guidance/oauth.md`.

use serde_json::{Value, json};

use super::*;
use crate::{test_support, token::Answer};

const NOW: Timestamp = Timestamp::from_unix(1_798_002_700);

fn read(record: &Value) -> GrantRecord {
    GrantRecord::read(record.to_string().as_bytes()).expect("a record")
}

fn written(record: &GrantRecord) -> Value {
    serde_json::from_slice(&record.to_bytes()).expect("JSON")
}

fn tokens(body: &str) -> TokenSet {
    match Answer::read(&test_support::reply(200, body), NOW) {
        Answer::Tokens(tokens) => tokens,
        other => panic!("{other:?}"),
    }
}

/// A record with every member, and some a later release might add.
fn full() -> Value {
    json!({
        "v": 1, "generation": 3, "refresh_token": "rt-1",
        "access_token": "at-1", "obtained_at": 1_798_000_000, "expires_at": 1_798_003_600,
        "access_refused": false,
        "sending": {"tries": 1, "last": 1_798_002_700, "later": true},
        "refusals": {"count": 1, "first": 1_798_000_100, "last": 1_798_000_100},
        "recovered_at": 1_798_000_000, "not_before": 1_798_000_000,
        "failing_since": 1_798_000_000, "notice": false,
        "host_data": "[example]\nemail = \"alice@example.org\"\n",
        "later": {"a": [1, null]},
    })
}

#[test]
fn a_record_is_written_back_as_it_was_read() {
    let record = read(&full());
    assert_eq!(written(&record), full());
    assert_eq!(record.generation(), 3);
    assert!(record.host_data().unwrap().contains("alice@example.org"));
    assert_eq!(written(&record.with_state(record.state())), full());
}

#[test]
fn a_record_with_a_higher_version_is_newer_whatever_else_it_holds() {
    for bytes in [
        &br#"{"v":2,"generation":1,"refresh_token":"rt","host_data":""}"#[..],
        br#"{"v":2}"#,
        br#"{"v":3,"generation":"three","sending":1,"x":1,"x":2}"#,
    ] {
        assert_eq!(GrantRecord::read(bytes), Err(RecordError::Newer));
    }
}

#[test]
fn a_record_outside_the_format_is_unreadable() {
    let whole = |more: &str| format!(r#"{{"v":1,"generation":1,"host_data":"x"{more}}}"#);
    for more in [
        "",
        r#","access_token":"at","obtained_at":1,"expires_at":2"#,
        r#","access_token":null,"obtained_at":null,"notice":null"#,
        r#","later":[{"a":1.5,"b":-1,"c":false,"d":"x"}]"#,
    ] {
        assert!(GrantRecord::read(whole(more).as_bytes()).is_ok(), "{more}");
    }
    for bytes in [
        "not json".to_owned(),
        "[]".to_owned(),
        String::new(),
        format!("{} trailing", whole("")),
        format!("\u{feff}{}", whole("")),
        r#"{"generation":1}"#.to_owned(),
        r#"{"v":null,"generation":1}"#.to_owned(),
        r#"{"v":0,"generation":1}"#.to_owned(),
        r#"{"v":1}"#.to_owned(),
        r#"{"v":1,"generation":0}"#.to_owned(),
        r#"{"v":1.0,"generation":1}"#.to_owned(),
        r#"{"v":1,"generation":1e0}"#.to_owned(),
        r#"{"v":1,"generation":9007199254740992}"#.to_owned(),
        // A name that occurs twice, at any depth.
        whole(r#","generation":2"#),
        whole(r#","later":{"a":1,"a":2}"#),
        whole(r#","later":[{"a":1,"a":2}]"#),
        whole(r#","refresh_token":7"#),
        whole(r#","refresh_token":"""#),
        whole(r#","notice":"yes""#),
        whole(r#","not_before":-1"#),
        // An access token without its times, and its times without it.
        whole(r#","access_token":"at""#),
        whole(r#","access_token":"at","obtained_at":1"#),
        whole(r#","access_token":"at","expires_at":2"#),
        whole(r#","obtained_at":1,"expires_at":2"#),
        whole(r#","access_token":null,"obtained_at":1"#),
        whole(r#","sending":{"tries":0,"last":1}"#),
        whole(r#","sending":{"tries":1}"#),
        whole(r#","refusals":[1]"#),
        r#"{"v":1,"generation":1,"host_data":{}}"#.to_owned(),
    ] {
        let read = GrantRecord::read(bytes.as_bytes());
        assert_eq!(read, Err(RecordError::Unreadable), "{bytes}");
    }
}

#[test]
fn the_same_refresh_token_keeps_what_this_release_does_not_know() {
    let brought_none = r#"{"access_token":"at-2","expires_in":60}"#;
    let brought_the_same = r#"{"access_token":"at-2","expires_in":60,"refresh_token":"rt-1"}"#;
    for body in [brought_none, brought_the_same] {
        let next = read(&full()).refreshed(&tokens(body), NOW);
        assert_eq!(
            written(&next),
            json!({
                "v": 1, "generation": 3, "refresh_token": "rt-1",
                "access_token": "at-2", "obtained_at": 1_798_002_700, "expires_at": 1_798_002_760,
                "host_data": full()["host_data"], "later": full()["later"],
            })
        );
    }
}

#[test]
fn another_refresh_token_drops_all_that_described_the_last() {
    let mut stored = full();
    stored["sending"]["tries"] = 2.into();
    let body = r#"{"access_token":"at-2","expires_in":60,"refresh_token":"rt-2"}"#;
    let next = read(&stored).refreshed(&tokens(body), NOW);
    assert_eq!(
        written(&next),
        json!({
            "v": 1, "generation": 3, "refresh_token": "rt-2",
            "access_token": "at-2", "obtained_at": 1_798_002_700, "expires_at": 1_798_002_760,
            "recovered_at": 1_798_002_700, "host_data": full()["host_data"],
        })
    );
    let rotated = written(&read(&stored).rotated(&Secret::new("rt-3"), NOW));
    assert_eq!(rotated["refresh_token"], "rt-3");
    assert_eq!(rotated.get("access_token"), None);
    assert_eq!(rotated.get("expires_at"), None);
}

#[test]
fn a_new_sign_in_raises_the_generation_and_keeps_the_hosts_document() {
    let body = r#"{"access_token":"at-9","expires_in":60,"refresh_token":"rt-1"}"#;
    let next = read(&full()).signed_in_again(&tokens(body), None);
    assert_eq!(
        written(&next),
        json!({
            "v": 1, "generation": 4, "refresh_token": "rt-1",
            "access_token": "at-9", "obtained_at": 1_798_002_700, "expires_at": 1_798_002_760,
            "host_data": full()["host_data"],
        })
    );
    let other = read(&full()).signed_in_again(&tokens(body), Some("other"));
    assert_eq!(other.host_data(), Some("other"));
    assert_eq!(GrantRecord::signed_in(&tokens(body), None).generation(), 1);
}

#[test]
fn a_host_stores_a_grant_or_a_password_it_already_has() {
    let grant = GrantRecord::new(Some(&Secret::new("rt")), Some("doc"));
    assert_eq!(
        written(&grant),
        json!({"v": 1, "generation": 1, "refresh_token": "rt", "host_data": "doc"})
    );
    let password = GrantRecord::new(None, Some("doc"));
    assert!(password.expected().is_none());
    let changed = read(&full()).with_host_data(None);
    let mut expected = full();
    expected.as_object_mut().unwrap().remove("host_data");
    assert_eq!(written(&changed), expected);
}

#[test]
fn an_answer_belongs_to_the_generation_and_the_token_it_was_asked_with() {
    let record = read(&full());
    let expected = record.expected().unwrap();
    assert!(record.presenting(NOW).is(&expected));
    assert!(record.clone().with_host_data(Some("other")).is(&expected));
    for (member, value) in [("generation", json!(4)), ("refresh_token", json!("rt-2"))] {
        let mut other = full();
        other[member] = value;
        assert!(!read(&other).is(&expected), "{member}");
    }
}

#[test]
fn every_change_of_state_is_one_the_format_reads_back() {
    let mut record = GrantRecord::new(Some(&Secret::new("rt")), None);
    for outcome in [
        Outcome::Refused,
        Outcome::Declined,
        Outcome::Temporary,
        Outcome::Throttled(None),
    ] {
        for _ in 0..2 {
            record = record.presenting(NOW);
            record = record.answered(outcome, NOW);
            let read = GrantRecord::read(&record.to_bytes()).expect("a record");
            assert_eq!(read.state(), record.state());
        }
    }
    let body = r#"{"access_token":"at","expires_in":60}"#;
    let refused = record.refreshed(&tokens(body), NOW).access_refused();
    assert_eq!(written(&refused)["access_refused"], true);
    assert!(read(&written(&refused)).state().access.unwrap().refused);
}

#[test]
fn a_dump_holds_no_token_and_nothing_of_the_host() {
    let dump = format!("{:?}", read(&full()));
    for hidden in ["rt-1", "at-1", "alice"] {
        assert!(!dump.contains(hidden), "{dump}");
    }
}
