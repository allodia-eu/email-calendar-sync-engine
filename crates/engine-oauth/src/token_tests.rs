//! Every kind of answer a token endpoint gives, by the class it is read as.

use std::time::Duration;

use reqwest::{StatusCode, header::HeaderMap};

use super::{Answer, TokenSet, retry_after};
use crate::{OAuthError, Timestamp, http::Reply};

const NOW: Timestamp = Timestamp::from_unix(1_800_000_000);

fn reply(status: u16, body: &str) -> Reply {
    Reply {
        status: StatusCode::from_u16(status).unwrap(),
        headers: HeaderMap::new(),
        body: body.as_bytes().to_vec(),
    }
}

fn read(status: u16, body: &str) -> Answer {
    Answer::read(&reply(status, body), NOW)
}

fn tokens(body: &str) -> TokenSet {
    match read(200, body) {
        Answer::Tokens(tokens) => tokens,
        other => panic!("{body}: {other:?}"),
    }
}

/// The class of an answer, for the table below.
fn class(answer: &Answer) -> &'static str {
    match answer {
        Answer::Tokens(_) => "tokens",
        Answer::RefreshTokenOnly(_) => "refresh token only",
        Answer::Refused(_) => "refused",
        Answer::Throttled(_) => "throttled",
        Answer::Temporary(_) => "temporary",
        Answer::Declined(_) => "declined",
        Answer::Unreadable(_) => "unreadable",
    }
}

#[test]
fn an_answers_tokens_are_read_with_the_moment_the_access_token_expires() {
    let set = tokens(
        r#"{"token_type":"Bearer","scope":"Mail.Read","expires_in":3600,"access_token":"AT","refresh_token":"RT","username":"alice@example.org","id_token":"a.b.c"}"#,
    );
    assert_eq!(set.access_token().expose(), "AT");
    assert_eq!(set.refresh_token().unwrap().expose(), "RT");
    assert_eq!(set.obtained_at(), NOW);
    assert_eq!(set.expires_at(), NOW.after(Duration::from_secs(3600)));
    assert_eq!(set.scope(), "Mail.Read");
    assert_eq!(set.token_type(), "Bearer");
    assert_eq!(set.username(), Some("alice@example.org"));
    assert_eq!(set.unverified_id_token().unwrap().expose(), "a.b.c");
}

#[test]
fn an_answer_may_leave_out_all_but_the_access_token() {
    let set = tokens(r#"{"access_token":"AT","refresh_token":null}"#);
    assert!(set.refresh_token().is_none());
    assert_eq!(set.scope(), "");
    assert_eq!(set.token_type(), "Bearer");
    assert!(set.username().is_none() && set.unverified_id_token().is_none());
}

#[test]
fn a_life_nobody_named_or_that_is_no_life_is_an_hour() {
    for (expires_in, seconds) in [
        ("7200", 7200),
        (r#""7200""#, 7200),
        ("0", 3600),
        ("-5", 3600),
        ("null", 3600),
        (r#""soon""#, 3600),
    ] {
        let set = tokens(&format!(
            r#"{{"access_token":"AT","expires_in":{expires_in}}}"#
        ));
        assert_eq!(
            set.expires_at().since(NOW),
            Some(Duration::from_secs(seconds)),
            "{expires_in}"
        );
    }
}

/// Only an answer that refuses the grant, and that stands, counts against it.
#[test]
fn every_answer_has_one_class() {
    for (status, body, says) in [
        (400, r#"{"error":"invalid_grant"}"#, "refused"),
        (401, r#"{"error":"invalid_grant"}"#, "refused"),
        (
            400,
            r#"{"error":"invalid_grant","temporary":false}"#,
            "refused",
        ),
        (
            400,
            r#"{"error":"invalid_grant","temporary":true}"#,
            "temporary",
        ),
        (
            400,
            r#"{"error":"invalid_grant","temporary":"true"}"#,
            "temporary",
        ),
        (
            400,
            r#"{"error":"interaction_required","suberror":"basic_action"}"#,
            "refused",
        ),
        (400, r#"{"error":"consent_required"}"#, "refused"),
        (400, r#"{"error":"login_required"}"#, "refused"),
        (400, r#"{"error":"invalid_scope"}"#, "declined"),
        (401, r#"{"error":"invalid_client"}"#, "declined"),
        (400, "invalid_grant", "declined"),
        (403, "<html>blocked</html>", "declined"),
        (429, r#"{"error":"invalid_grant"}"#, "throttled"),
        (503, r#"{"error":"invalid_grant"}"#, "throttled"),
        (500, r#"{"error":"invalid_grant"}"#, "unreadable"),
        (502, "<html>bad gateway</html>", "unreadable"),
        (307, "", "unreadable"),
        (200, r#"{"error":"invalid_grant"}"#, "unreadable"),
        (200, "<html>Welcome to the hotel</html>", "unreadable"),
        (200, "", "unreadable"),
        (200, r#"{"access_token":"AT"} trailing"#, "unreadable"),
        (200, r#"{"access_token":""}"#, "unreadable"),
        (200, r#"{"refresh_token":"RT"}"#, "refresh token only"),
    ] {
        let answer = read(status, body);
        assert_eq!(class(&answer), says, "{status} {body}: {answer:?}");
    }
}

/// The next refresh token may be in a body that never finished. One that arrived with its closing
/// quote is the one to keep; half of one is nothing.
#[test]
fn a_success_cut_short_still_gives_what_arrived_whole() {
    let whole = r#"{"access_token":"AT","expires_in":60,"refresh_token":"R\"T","scope":"a"}"#;
    for cut in 0..whole.len() {
        let answer = read(200, &whole[..cut]);
        let arrived = whole[..cut].contains(r#""R\"T""#);
        match &answer {
            Answer::Tokens(set) => {
                assert!(arrived, "{cut}");
                assert_eq!(set.refresh_token().unwrap().expose(), "R\"T");
                assert_eq!(set.access_token().expose(), "AT");
            }
            other => {
                assert!(!arrived, "{cut}: {other:?}");
                assert_eq!(class(other), "unreadable", "{cut}");
            }
        }
    }
    let refresh_first = r#"{"refresh_token":"RT","access_token":"A"#;
    assert_eq!(class(&read(200, refresh_first)), "refresh token only");
}

#[test]
fn an_issuers_wait_is_read_as_seconds_or_as_a_date() {
    let date =
        httpdate::fmt_http_date(std::time::UNIX_EPOCH + Duration::from_secs(NOW.as_unix() + 90));
    for (value, seconds) in [
        ("120", Some(120)),
        (" 5 ", Some(5)),
        (date.as_str(), Some(90)),
        // A date that has passed, and nothing readable, name no wait.
        ("Sun, 06 Nov 1994 08:49:37 GMT", None),
        ("soon", None),
        ("-1", None),
    ] {
        assert_eq!(
            retry_after(value, NOW),
            seconds.map(Duration::from_secs),
            "{value}"
        );
    }
    let mut throttled = reply(429, "");
    throttled
        .headers
        .insert("retry-after", "7".parse().unwrap());
    assert!(matches!(
        Answer::read(&throttled, NOW),
        Answer::Throttled(Some(wait)) if wait == Duration::from_secs(7)
    ));
}

#[test]
fn an_exchange_ends_in_tokens_or_in_what_stopped_it() {
    assert!(read(200, r#"{"access_token":"AT"}"#).into_tokens().is_ok());
    for (status, body) in [
        (
            400,
            r#"{"error":"invalid_grant","error_description":"code expired"}"#,
        ),
        (400, r#"{"error":"invalid_grant","temporary":true}"#),
        (400, r#"{"error":"invalid_target"}"#),
        (429, ""),
    ] {
        let failed = read(status, body).into_tokens().unwrap_err();
        assert!(matches!(failed, OAuthError::Endpoint(_)), "{failed}");
    }
    for body in ["", r#"{"refresh_token":"RT"}"#] {
        let failed = read(200, body).into_tokens().unwrap_err();
        assert!(matches!(failed, OAuthError::NoAnswer(_)), "{failed}");
    }
}

#[test]
fn nothing_secret_or_personal_is_in_a_dump() {
    let set = tokens(
        r#"{"access_token":"secret-at","refresh_token":"secret-rt","id_token":"secret-id","username":"alice@example.org"}"#,
    );
    let dump = format!("{set:?}");
    assert!(
        !dump.contains("secret") && !dump.contains("alice"),
        "{dump}"
    );
}
