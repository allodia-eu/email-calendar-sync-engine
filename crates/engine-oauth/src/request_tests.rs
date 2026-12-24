//! The authorisation request and the two token request bodies, by the parameters they carry.

use engine_provider::Secret;

use super::{ClientConfig, TokenEndpoint};
use crate::OAuthError;

fn endpoint() -> TokenEndpoint {
    TokenEndpoint::new("https://as.example.com/token", "client-abc").unwrap()
}

fn config() -> ClientConfig {
    ClientConfig::new(
        "https://as.example.com/authorize",
        endpoint(),
        "com.example.app://oauth",
    )
    .unwrap()
}

/// The query of the URL `config` opens, in order.
fn asked(config: &ClientConfig, parameters: &[(&str, &str)]) -> Vec<(String, String)> {
    let url = config
        .authorization_url("the-state", "the-challenge", parameters)
        .unwrap();
    let url = url::Url::parse(&url).unwrap();
    assert_eq!(url.path(), "/authorize");
    url.query_pairs().into_owned().collect()
}

fn values<'a>(pairs: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    pairs
        .iter()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .collect()
}

fn form(body: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect()
}

#[test]
fn the_request_carries_the_code_flow_pkce_and_state() {
    let config = config().with_scopes(["offline_access", "https://api.example.com/Mail.ReadWrite"]);
    let pairs = asked(&config, &[]);
    for (name, value) in [
        ("client_id", "client-abc"),
        ("response_type", "code"),
        ("redirect_uri", "com.example.app://oauth"),
        (
            "scope",
            "offline_access https://api.example.com/Mail.ReadWrite",
        ),
        ("state", "the-state"),
        ("code_challenge", "the-challenge"),
        ("code_challenge_method", "S256"),
    ] {
        assert_eq!(values(&pairs, name), [value], "{name}");
    }
    assert_eq!(pairs.len(), 7, "and nothing an issuer did not document");
}

#[test]
fn an_issuer_that_grants_what_the_client_is_registered_for_is_asked_for_no_scope() {
    assert_eq!(values(&asked(&config(), &[]), "scope"), [] as [&str; 0]);
}

#[test]
fn an_issuers_own_parameters_are_added_per_request() {
    let pairs = asked(
        &config(),
        &[
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("login_hint", "alice@example.com"),
        ],
    );
    assert_eq!(values(&pairs, "access_type"), ["offline"]);
    assert_eq!(values(&pairs, "login_hint"), ["alice@example.com"]);
}

#[test]
fn a_parameter_of_the_protocol_cannot_be_replaced() {
    for name in super::RESERVED {
        let refused = config().authorization_url("s", "c", &[(name, "x")]);
        assert!(
            matches!(refused, Err(OAuthError::Configuration(_))),
            "{name}"
        );
    }
}

#[test]
fn an_endpoint_with_a_query_of_its_own_keeps_it() {
    let config = ClientConfig::new(
        "https://as.example.com/authorize?tenant=a",
        endpoint(),
        "app://oauth",
    )
    .unwrap();
    assert_eq!(values(&asked(&config, &[]), "tenant"), ["a"]);
}

#[test]
fn an_endpoint_a_credential_must_not_travel_to_is_refused() {
    for url in ["http://as.example.com/token", "nonsense"] {
        let token = TokenEndpoint::new(url, "c");
        assert!(matches!(token, Err(OAuthError::Configuration(_))), "{url}");
        let config = ClientConfig::new(url, endpoint(), "app://oauth");
        assert!(matches!(config, Err(OAuthError::Configuration(_))), "{url}");
    }
}

#[test]
fn the_resource_rides_on_the_request_the_exchange_and_the_refresh() {
    let resource = "https://api.example.com/jmap/session";
    let token = endpoint().with_resource(resource);
    let config =
        ClientConfig::new("https://as.example.com/authorize", token, "app://oauth").unwrap();
    assert_eq!(values(&asked(&config, &[]), "resource"), [resource]);
    let endpoint = config.token_endpoint();
    let exchange = form(&endpoint.exchange_form("code", config.redirect_uri(), "verifier"));
    assert_eq!(values(&exchange, "resource"), [resource]);
    let refresh = form(&endpoint.refresh_form(&Secret::new("rt")));
    assert_eq!(values(&refresh, "resource"), [resource]);
}

#[test]
fn further_resources_are_named_on_the_request_alone_and_none_twice() {
    let config = ClientConfig::new(
        "https://as.example.com/authorize",
        endpoint().with_resource("https://a.example.com"),
        "app://oauth",
    )
    .unwrap()
    .with_further_resources(vec![
        "https://a.example.com".to_owned(),
        "imap.example.com".to_owned(),
    ]);
    assert_eq!(
        values(&asked(&config, &[]), "resource"),
        ["https://a.example.com", "imap.example.com"]
    );
    let refresh = config.token_endpoint().refresh_form(&Secret::new("rt"));
    assert!(!refresh.contains("imap.example.com"));
}

#[test]
fn an_exchange_sends_the_code_and_the_verifier() {
    let body = endpoint().exchange_form("the code", "com.example.app://oauth", "the-verifier");
    let pairs = form(&body);
    for (name, value) in [
        ("client_id", "client-abc"),
        ("grant_type", "authorization_code"),
        ("code", "the code"),
        ("redirect_uri", "com.example.app://oauth"),
        ("code_verifier", "the-verifier"),
    ] {
        assert_eq!(values(&pairs, name), [value], "{name}");
    }
    assert_eq!(
        pairs.len(),
        5,
        "no secret and no resource unless there is one"
    );
}

/// RFC 6749 §6: a scope the grant does not hold is refused, so a list that grew since the sign-in
/// would break every older grant. An absent one means "as granted", which cannot go stale.
#[test]
fn a_refresh_names_no_scope_unless_the_issuer_needs_one() {
    let refresh = form(&endpoint().refresh_form(&Secret::new("old-rt")));
    assert_eq!(values(&refresh, "refresh_token"), ["old-rt"]);
    assert_eq!(values(&refresh, "grant_type"), ["refresh_token"]);
    assert_eq!(refresh.len(), 3);
    let asked = endpoint().with_refresh_scope("a b");
    let refresh = form(&asked.refresh_form(&Secret::new("old-rt")));
    assert_eq!(values(&refresh, "scope"), ["a b"]);
}

#[test]
fn a_client_secret_rides_on_both_token_requests_and_never_on_the_front_channel() {
    let token = endpoint().with_client_secret(Secret::new("not-confidential"));
    let config =
        ClientConfig::new("https://as.example.com/authorize", token, "app://oauth").unwrap();
    let endpoint = config.token_endpoint();
    let exchange = form(&endpoint.exchange_form("c", "app://oauth", "v"));
    let refresh = form(&endpoint.refresh_form(&Secret::new("rt")));
    assert_eq!(values(&exchange, "client_secret"), ["not-confidential"]);
    assert_eq!(values(&refresh, "client_secret"), ["not-confidential"]);
    assert_eq!(
        values(&asked(&config, &[]), "client_secret"),
        [] as [&str; 0]
    );
    assert!(!format!("{config:?}").contains("not-confidential"));
}
