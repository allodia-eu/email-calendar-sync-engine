//! Which redirects are taken as an answer, and which are refused before their code goes anywhere.

use super::{is_callback, parse_callback};
use crate::OAuthError;

#[test]
fn the_redirect_is_a_state_with_a_code_or_an_error() {
    assert!(is_callback("/?state=s&code=c&scope=x"));
    assert!(is_callback("http://127.0.0.1:53126/?code=c&state=s"));
    assert!(is_callback("/?error=access_denied&state=s"));
}

#[test]
fn anything_else_a_browser_asks_the_port_for_is_not() {
    assert!(!is_callback("/favicon.ico"));
    assert!(!is_callback("/"));
    assert!(!is_callback("/?code=c"));
    assert!(!is_callback("/?state=s"));
    assert!(!is_callback("/?statefoo=s&code=c"));
    assert!(!is_callback("/#state=s&code=c"));
}

#[test]
fn the_code_is_read_from_every_shape_of_redirect() {
    // A custom scheme, one with dots in it (some registrations fix the scheme to a reversed
    // domain), a loopback port, and a web route.
    for base in [
        "com.example.app://oauth",
        "msauth.com.example.app://auth",
        "http://127.0.0.1:53126/",
        "https://mail.example.com/oauth/callback",
    ] {
        let url = format!("{base}?code=the-code&state=state-xyz");
        assert_eq!(parse_callback("state-xyz", None, &url).unwrap(), "the-code");
    }
}

#[test]
fn another_state_is_another_request_whatever_else_the_redirect_says() {
    for rest in [
        "code=c&state=attacker",
        "error=access_denied&state=attacker",
        "code=c&state=",
    ] {
        let err = parse_callback("expected", None, &format!("app://oauth?{rest}")).unwrap_err();
        assert!(matches!(err, OAuthError::StateMismatch), "{rest}: {err}");
    }
}

#[test]
fn a_redirect_without_a_state_is_refused_even_when_it_carries_an_error() {
    for rest in ["code=c", "error=access_denied"] {
        let err = parse_callback("expected", None, &format!("app://oauth?{rest}")).unwrap_err();
        assert!(
            matches!(&err, OAuthError::Callback(why) if why.contains("state")),
            "{rest}: {err}"
        );
    }
}

#[test]
fn an_error_for_this_request_is_the_issuers() {
    let err = parse_callback(
        "s",
        None,
        "app://oauth?error=access_denied&error_description=user%20cancelled&state=s",
    )
    .unwrap_err();
    let OAuthError::Endpoint(said) = err else {
        panic!("expected the issuer's error, got {err:?}");
    };
    assert_eq!(said.code(), "access_denied");
    assert_eq!(said.description(), Some("user cancelled"));
}

#[test]
fn a_missing_code_an_unparseable_url_and_a_repeated_parameter_are_malformed() {
    for (url, why) in [
        ("app://oauth?state=s", "code"),
        ("not a url", "unparseable"),
        ("app://oauth?state=s&code=a&code=b", "twice"),
        ("app://oauth?state=s&state=s&code=a", "twice"),
    ] {
        let err = parse_callback("s", None, url).unwrap_err();
        assert!(
            matches!(&err, OAuthError::Callback(said) if said.contains(why)),
            "{url}: {err}"
        );
    }
}

#[test]
fn a_matching_iss_passes_and_a_trailing_slash_is_not_a_difference() {
    let code = parse_callback(
        "s",
        Some("https://as.example.com"),
        "app://oauth?code=c&state=s&iss=https%3A%2F%2Fas.example.com%2F",
    )
    .unwrap();
    assert_eq!(code, "c");
}

#[test]
fn an_iss_naming_another_server_aborts_before_the_code_is_sent_anywhere() {
    // The mix-up attack: an honest server's code arrives after a malicious authorisation server
    // relayed the request. `state` matches, so `iss` is the only thing that catches it.
    for answer in ["code=c", "error=access_denied"] {
        let url = format!("app://oauth?{answer}&state=s&iss=https%3A%2F%2Fattacker.example.net");
        let err = parse_callback("s", Some("https://honest.example.com"), &url).unwrap_err();
        assert!(
            matches!(&err, OAuthError::Callback(why) if why.contains("attacker.example.net")),
            "{answer}: {err}"
        );
    }
}

#[test]
fn a_code_without_the_iss_the_server_said_it_sends_is_refused() {
    let issuer = Some("https://as.example.com");
    let err = parse_callback("s", issuer, "app://oauth?code=c&state=s").unwrap_err();
    assert!(matches!(&err, OAuthError::Callback(why) if why.contains("iss")));
    // A cancelled sign-in carries no code to protect, and stays readable.
    let err = parse_callback("s", issuer, "app://oauth?error=access_denied&state=s").unwrap_err();
    assert!(matches!(err, OAuthError::Endpoint(_)));
}

#[test]
fn an_iss_nobody_advertised_changes_no_decision() {
    let url = "app://oauth?code=c&state=s&iss=https%3A%2F%2Fanything.example.net";
    assert_eq!(parse_callback("s", None, url).unwrap(), "c");
}
