//! A whole sign-in against an issuer on loopback.

use super::{PendingSignIn, SignIn};
use crate::{
    ClientConfig, OAuthError, Timestamp, TokenEndpoint,
    test_support::{client, json, server},
};

const NOW: Timestamp = Timestamp::from_unix(1_800_000_000);

fn sign_in(base: &str) -> SignIn {
    let token = TokenEndpoint::new(&format!("{base}/token"), "client-abc").unwrap();
    let config = ClientConfig::new(
        &format!("{base}/authorize"),
        token,
        "com.example.app://oauth",
    )
    .unwrap();
    SignIn::new(config, client())
}

fn query(url: &str, name: &str) -> String {
    let url = url::Url::parse(url).unwrap();
    let mut pairs = url.query_pairs();
    pairs.find(|(key, _)| key == name).unwrap().1.into_owned()
}

#[tokio::test]
async fn a_redirect_that_answers_the_request_brings_tokens() {
    let (base, seen) = server(|_, _| {
        json(
            "200 OK",
            r#"{"access_token":"AT","refresh_token":"RT","expires_in":60}"#,
        )
    });
    let sign_in = sign_in(&base);
    let pending = sign_in
        .begin(&[("login_hint", "alice@example.com")])
        .unwrap();
    let opened = pending.authorization_url();
    assert_eq!(query(opened, "state"), pending.state().expose());
    assert_eq!(query(opened, "code_challenge"), pending.pkce().challenge());
    assert_eq!(query(opened, "login_hint"), "alice@example.com");

    // A web server keeps the two values between its requests, and nothing else.
    let kept = PendingSignIn::from_stored(pending.state().expose(), pending.pkce().verifier());
    let callback = format!(
        "com.example.app://oauth?code=c&state={}",
        query(opened, "state")
    );
    let tokens = sign_in.complete(&kept, &callback, NOW).await.unwrap();
    assert_eq!(tokens.refresh_token().unwrap().expose(), "RT");
    assert_eq!(tokens.expires_at().as_unix(), NOW.as_unix() + 60);
    let request = seen.lock().unwrap()[0].clone();
    assert!(request.contains(&format!("code_verifier={}", pending.pkce().verifier())));
}

#[tokio::test]
async fn a_redirect_that_answers_something_else_is_never_exchanged() {
    let (base, seen) = server(|_, _| json("200 OK", r#"{"access_token":"AT"}"#));
    let sign_in = sign_in(&base);
    let pending = sign_in.begin(&[]).unwrap();
    let refused = sign_in
        .complete(&pending, "app://oauth?code=c&state=another", NOW)
        .await;
    assert!(matches!(refused, Err(OAuthError::StateMismatch)));
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_exchange_says_how_far_it_got() {
    let pending = PendingSignIn::from_stored("s", "v");
    let callback = "app://oauth?code=c&state=s";

    let (base, _) = server(|_, _| json("400 Bad Request", r#"{"error":"invalid_grant"}"#));
    let refused = sign_in(&base).complete(&pending, callback, NOW).await;
    assert!(matches!(refused, Err(OAuthError::Endpoint(said)) if said.code() == "invalid_grant"));

    let (base, seen) = server(|_, _| String::new());
    let unanswered = sign_in(&base).complete(&pending, callback, NOW).await;
    assert!(matches!(unanswered, Err(OAuthError::NoAnswer(_))));
    assert_eq!(seen.lock().unwrap().len(), 1, "a code is presented once");

    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let unreachable = sign_in(&closed).complete(&pending, callback, NOW).await;
    assert!(matches!(unreachable, Err(OAuthError::Unreachable(_))));
}

#[test]
fn a_pending_sign_in_hides_its_secrets() {
    let hint = ("login_hint", "alice@example.com");
    let pending = sign_in("https://as.example.com").begin(&[hint]).unwrap();
    let dump = format!("{pending:?}");
    let hidden = [
        pending.state().expose(),
        pending.pkce().verifier(),
        pending.pkce().challenge(),
        "alice",
    ];
    for hidden in hidden {
        assert!(!hidden.is_empty() && !dump.contains(hidden), "{dump}");
    }
}
