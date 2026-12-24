//! The discovery chain: which documents are trusted, and where a credential may be sent.
//!
//! The rules on a document (HTTPS alone, the issuer's match, S256) are tested on the functions that
//! hold them, since a loopback server would need the first of them switched off. The requests
//! between them run against a server on loopback, which the HTTPS rule exempts.

use engine_http::test_server::user_agent;

use super::*;
use crate::test_support::{discovery, json, path, server};

fn raw(issuer: &str, pkce: &[&str]) -> RawAuthServerMetadata {
    RawAuthServerMetadata {
        authorization_response_iss_parameter_supported: false,
        issuer: issuer.to_owned(),
        authorization_endpoint: Some("https://as.example.com/authorize".to_owned()),
        token_endpoint: Some("https://as.example.com/token".to_owned()),
        registration_endpoint: Some("https://as.example.com/register".to_owned()),
        revocation_endpoint: None,
        userinfo_endpoint: Some("https://as.example.com/userinfo".to_owned()),
        scopes_supported: vec!["offline_access".to_owned()],
        code_challenge_methods_supported: pkce.iter().map(|m| (*m).to_owned()).collect(),
        end_session_endpoint: None,
        prompt_values_supported: Vec::new(),
        protected_resources: Vec::new(),
    }
}

#[test]
fn the_issuer_parameter_flag_is_carried_off_the_document() {
    // What a caller does with it is refuse a callback whose `iss` is missing or wrong
    // (`parse_callback`), so reading it as `false` when the server said `true` would silently
    // switch the mix-up defence off for every account on that server.
    let mut advertised = raw("https://as.example.com", &["S256"]);
    advertised.authorization_response_iss_parameter_supported = true;
    let metadata = validate(advertised, "https://as.example.com", "url").unwrap();
    assert!(metadata.issuer_parameter_supported);

    // Absent is the pre-RFC-9207 status quo: nothing to compare, and not a reason to refuse.
    let metadata = validate(
        raw("https://as.example.com", &["S256"]),
        "https://as.example.com",
        "url",
    )
    .unwrap();
    assert!(!metadata.issuer_parameter_supported);
}

/// Every endpoint of a document is held to the rule in `hops.rs`.
#[test]
fn no_endpoint_from_elsewhere_is_on_this_machine() {
    let endpoints: [fn(&mut RawAuthServerMetadata) -> &mut Option<String>; 6] = [
        |raw| &mut raw.authorization_endpoint,
        |raw| &mut raw.token_endpoint,
        |raw| &mut raw.registration_endpoint,
        |raw| &mut raw.revocation_endpoint,
        |raw| &mut raw.userinfo_endpoint,
        |raw| &mut raw.end_session_endpoint,
    ];
    for endpoint in endpoints {
        let mut document = raw("https://as.example.com", &["S256"]);
        *endpoint(&mut document) = Some("https://localhost/x".to_owned());
        let refused = validate(document, "https://as.example.com", "url");
        assert!(matches!(refused, Err(DiscoveryError::AddressRefused(_))));
    }
}

#[tokio::test]
async fn a_host_on_a_network_of_its_own_asks_public_addresses_only() {
    let (base, seen) = server(|base, _| json("200 OK", &document(base)));
    let tls = TlsClientConfig::bundled();
    let discovery = Discovery::new(&tls, &user_agent(), AddressPolicy::PublicOnly).unwrap();
    let refused = |result| matches!(result, Err(DiscoveryError::AddressRefused(_)));
    assert!(refused(discovery.auth_server(&base).await.map(drop)));
    assert!(refused(discovery.protected_resource(&base).await.map(drop)));
    let private = discovery.auth_server("https://192.168.1.10").await;
    assert!(refused(private.map(drop)));
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_document_without_end_is_not_read_to_it() {
    let (base, _) = server(|_, _| json("200 OK", &" ".repeat(2 * 1024 * 1024)));
    let refused = discovery().auth_server(&base).await.unwrap_err();
    assert!(refused.to_string().contains("too large"), "{refused}");
}

/// RFC 9728 §3.3: a server cannot describe a resource that is not its own.
#[tokio::test]
async fn a_document_about_another_origin_is_not_used() {
    for (claimed, used) in [
        ("https://mail.example.com/jmap", false),
        ("BASE/jmap/session", true),
        ("BASE", true),
    ] {
        let (base, _) = server(move |base, _| {
            let claimed = claimed.replace("BASE", base);
            let body = format!(r#"{{"resource":"{claimed}","authorization_servers":["{base}"]}}"#);
            json("200 OK", &body)
        });
        let found = discovery()
            .protected_resource(&format!("{base}/jmap"))
            .await;
        match found {
            Ok(found) => assert!(used && found.resource.is_some(), "{claimed}"),
            Err(DiscoveryError::ResourceMismatch { claimed, .. }) => assert!(!used, "{claimed}"),
            Err(other) => panic!("{other}"),
        }
    }
}

/// A host may go to any of them, so each is held to what the first is.
#[tokio::test]
async fn an_authorisation_server_that_may_not_be_followed_is_not_named() {
    let (base, _) = server(|base, _| {
        let servers = format!(r#"["{base}","http://as.example.com","https://as.example.com"]"#);
        json(
            "200 OK",
            &format!(r#"{{"authorization_servers":{servers}}}"#),
        )
    });
    let found = discovery().protected_resource(&base).await.unwrap();
    assert_eq!(found.issuer, base);
    let expected = [base, "https://as.example.com".to_owned()];
    assert_eq!(found.authorization_servers, expected);
}

/// An issuer names itself with a trailing slash in one document and without it in another.
#[tokio::test]
async fn a_resource_that_names_its_issuer_with_a_slash_vouches_for_it() {
    let (base, _) = server(|base, _| {
        let body = format!(r#"{{"resource":"{base}","authorization_servers":["{base}/"]}}"#);
        json("200 OK", &body)
    });
    let mut issuer = validate(raw(&base, &["S256"]), &base, "url").unwrap();
    issuer.issuer.clone_from(&base);
    let named = discovery()
        .resource_for(&issuer, &format!("{base}/dav"))
        .await;
    assert_eq!(named.unwrap(), Some(base));
}

#[test]
fn the_well_known_path_is_inserted_before_the_issuer_path_not_appended() {
    // RFC 8414 §3.1. Getting this backwards silently 404s on every tenant-scoped issuer and
    // looks like "the server doesn't support discovery".
    let issuer = url::Url::parse("https://example.com/tenant-a").unwrap();
    assert_eq!(
        well_known_url(&issuer, AS_WELL_KNOWN),
        "https://example.com/.well-known/oauth-authorization-server/tenant-a"
    );
    // A path-less issuer just takes the prefix (and no trailing slash is left behind).
    let bare = url::Url::parse("https://example.com/").unwrap();
    assert_eq!(
        well_known_url(&bare, AS_WELL_KNOWN),
        "https://example.com/.well-known/oauth-authorization-server"
    );
}

#[test]
fn the_resource_metadata_pointer_is_read_out_of_the_challenge() {
    // The shape a deployed JMAP server sends.
    assert_eq!(
        resource_metadata_url(
            r#"Bearer resource_metadata="https://api.example.com/.well-known/oauth-protected-resource""#
        )
        .as_deref(),
        Some("https://api.example.com/.well-known/oauth-protected-resource")
    );
    // Other params before it, and another challenge after it, must not confuse the read.
    assert_eq!(
        resource_metadata_url(
            r#"Basic realm="jmap", Bearer realm="x", resource_metadata="https://as.example.com/meta", error="invalid_token""#
        )
        .as_deref(),
        Some("https://as.example.com/meta")
    );
    // A bare (unquoted) value is legal token68-ish syntax in the wild.
    assert_eq!(
        resource_metadata_url("Bearer resource_metadata=https://as.example.com/meta").as_deref(),
        Some("https://as.example.com/meta")
    );
    // A challenge with no pointer falls through to the well-known default, not a wrong URL.
    assert!(resource_metadata_url(r#"Basic realm="jmap""#).is_none());
    assert!(resource_metadata_url("Bearer").is_none());
}

#[test]
fn metadata_claiming_a_different_issuer_is_rejected() {
    // RFC 8414 §3.3, and the reason it exists: a compromised resource that points us at an
    // attacker-controlled issuer must not be able to hand us its token endpoint.
    let err = validate(
        raw("https://evil.example.net", &["S256"]),
        "https://as.example.com",
        "https://as.example.com/.well-known/oauth-authorization-server",
    )
    .unwrap_err();
    assert!(matches!(err, DiscoveryError::IssuerMismatch { .. }));
}

#[test]
fn a_trailing_slash_does_not_count_as_an_issuer_mismatch() {
    // Trailing slashes are not significant in an issuer identifier; treating them as a
    // mismatch would break real servers for no security gain.
    assert!(
        validate(
            raw("https://as.example.com/", &["S256"]),
            "https://as.example.com",
            "https://as.example.com/.well-known/oauth-authorization-server",
        )
        .is_ok()
    );
}

#[test]
fn a_server_without_s256_pkce_is_declined() {
    // Without S256 a public client's code exchange is unprotected. We fall back to the manual
    // secret rather than run a weaker flow the user cannot see.
    let err = validate(
        raw("https://as.example.com", &["plain"]),
        "https://as.example.com",
        "https://as.example.com/.well-known/oauth-authorization-server",
    )
    .unwrap_err();
    assert!(matches!(err, DiscoveryError::NoPkce(_)));

    // …and advertising none at all is the same answer.
    assert!(matches!(
        validate(
            raw("https://as.example.com", &[]),
            "https://as.example.com",
            "https://as.example.com/.well-known/oauth-authorization-server",
        ),
        Err(DiscoveryError::NoPkce(_))
    ));
}

#[test]
fn endpoints_named_over_plaintext_are_rejected_even_when_the_issuer_matches() {
    // A valid, matching issuer that names an http:// token endpoint is still refused; the
    // per-URL check is what actually guards the wire, not the issuer comparison.
    let mut doc = raw("https://as.example.com", &["S256"]);
    doc.token_endpoint = Some("http://as.example.com/token".to_owned());
    assert!(matches!(
        validate(
            doc,
            "https://as.example.com",
            "https://as.example.com/.well-known/oauth-authorization-server",
        ),
        Err(DiscoveryError::InsecureUrl(_))
    ));
}

#[test]
fn metadata_missing_a_required_endpoint_is_malformed() {
    let mut doc = raw("https://as.example.com", &["S256"]);
    doc.authorization_endpoint = None;
    assert!(matches!(
        validate(
            doc,
            "https://as.example.com",
            "https://as.example.com/.well-known/oauth-authorization-server",
        ),
        Err(DiscoveryError::MalformedMetadata { .. })
    ));
}

#[test]
fn a_valid_document_yields_the_endpoints_and_optional_registration() {
    let metadata = validate(
        raw("https://as.example.com", &["S256", "plain"]),
        "https://as.example.com",
        "https://as.example.com/.well-known/oauth-authorization-server",
    )
    .unwrap();
    assert_eq!(
        metadata.authorization_endpoint,
        "https://as.example.com/authorize"
    );
    assert_eq!(metadata.token_endpoint, "https://as.example.com/token");
    assert_eq!(
        metadata.registration_endpoint.as_deref(),
        Some("https://as.example.com/register")
    );
    assert!(metadata.revocation_endpoint.is_none());
    assert_eq!(
        metadata.userinfo_endpoint.as_deref(),
        Some("https://as.example.com/userinfo")
    );
}

#[test]
fn a_document_naming_no_logout_or_prompt_support_yields_neither() {
    // The absent case is the one that matters: a caller reads these to decide whether to send a
    // `prompt` at all and whether a sign-out has anywhere to go, and inventing either would put an
    // unadvertised parameter on a request a server is free to refuse outright.
    let metadata = validate(
        raw("https://as.example.com", &["S256"]),
        "https://as.example.com",
        "https://as.example.com/.well-known/oauth-authorization-server",
    )
    .unwrap();
    assert!(metadata.end_session_endpoint.is_none());
    assert_eq!(metadata.prompt_values_supported, [] as [String; 0]);
}

#[test]
fn a_logout_endpoint_and_the_prompt_values_are_read_when_advertised() {
    let mut document = raw("https://as.example.com", &["S256"]);
    document.end_session_endpoint = Some("https://as.example.com/end-session".to_owned());
    document.prompt_values_supported = ["login", "create"]
        .iter()
        .map(|value| (*value).to_owned())
        .collect();
    let metadata = validate(
        document,
        "https://as.example.com",
        "https://as.example.com/.well-known/oauth-authorization-server",
    )
    .unwrap();
    assert_eq!(
        metadata.end_session_endpoint.as_deref(),
        Some("https://as.example.com/end-session")
    );
    assert!(
        metadata
            .prompt_values_supported
            .iter()
            .any(|value| value == "create")
    );
}

#[test]
fn a_logout_endpoint_named_over_plaintext_is_rejected() {
    // It is opened in the person's browser carrying an id_token_hint, which names them.
    let mut document = raw("https://as.example.com", &["S256"]);
    document.end_session_endpoint = Some("http://as.example.com/end-session".to_owned());
    assert!(matches!(
        validate(
            document,
            "https://as.example.com",
            "https://as.example.com/.well-known/oauth-authorization-server",
        ),
        Err(DiscoveryError::InsecureUrl(_))
    ));
}

#[test]
fn a_userinfo_endpoint_is_held_to_the_same_tls_rule_as_every_other() {
    // It carries an access token like the token endpoint does, so it is not the "merely
    // informational" URL its name suggests -- a plaintext one would put a live bearer on the wire.
    let mut document = raw("https://as.example.com", &["S256"]);
    document.userinfo_endpoint = Some("http://as.example.com/userinfo".to_owned());
    assert!(matches!(
        validate(
            document,
            "https://as.example.com",
            "https://as.example.com/.well-known/oauth-authorization-server",
        ),
        Err(DiscoveryError::InsecureUrl(_))
    ));
}

#[tokio::test]
async fn a_server_that_could_not_be_reached_is_not_asked_again_at_the_oidc_location() {
    // The OpenID Connect location is a fallback for a server that publishes only that document.
    // Both are on one host, so a second request to a host that just failed costs a second wait.
    use std::io::Read;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let (asked, paths) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0_u8; 1024];
            let read = stream.read(&mut request).unwrap_or(0);
            let line = String::from_utf8_lossy(&request[..read]).into_owned();
            let _ = asked.send(line.split(' ').nth(1).unwrap_or_default().to_owned());
        }
    });

    let found = discovery().auth_server(&issuer).await;
    assert!(
        matches!(found, Err(DiscoveryError::Transport(_))),
        "{found:?}"
    );
    let timeout = std::time::Duration::from_millis(200);
    assert_eq!(paths.recv_timeout(timeout).unwrap(), AS_WELL_KNOWN);
    assert!(paths.recv_timeout(timeout).is_err());
}

/// The metadata document of the issuer at `base`.
fn document(base: &str) -> String {
    format!(
        r#"{{"issuer":"{base}","authorization_endpoint":"{base}/authorize","token_endpoint":"{base}/token","code_challenge_methods_supported":["S256"]}}"#
    )
}

#[tokio::test]
async fn a_resource_leads_to_its_issuer_and_the_issuer_to_its_endpoints() {
    // The resource redirects within its own origin, and only the page it lands on answers with a
    // challenge. The issuer publishes the OpenID Connect document alone.
    let (base, asked) = server(|base, request| match path(request) {
        "/.well-known/jmap" => {
            "HTTP/1.1 302 Found\r\nLocation: /jmap/session\r\nContent-Length: 0\r\n\r\n".to_owned()
        }
        "/jmap/session" => format!(
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer resource_metadata=\"{base}/meta\"\r\nContent-Length: 0\r\n\r\n"
        ),
        "/meta" => json(
            "200 OK",
            &format!(r#"{{"resource":"{base}/jmap/session","authorization_servers":["{base}"]}}"#),
        ),
        OIDC_WELL_KNOWN => json("200 OK", &document(base)),
        _ => json("404 Not Found", "{}"),
    });
    let discovery = discovery();
    let found = discovery
        .protected_resource(&format!("{base}/.well-known/jmap"))
        .await
        .unwrap();
    assert_eq!(found.issuer, base);
    assert_eq!(found.resource, Some(format!("{base}/jmap/session")));
    let issuer = discovery.auth_server(&found.issuer).await.unwrap();
    assert_eq!(issuer.token_endpoint, format!("{base}/token"));

    // The endpoint is named by the resource its own metadata gives, since this issuer is in it.
    let endpoint = format!("{base}/jmap/session");
    let named = discovery.resource_for(&issuer, &endpoint).await.unwrap();
    assert_eq!(named, Some(endpoint));
    let of_a_host = discovery.resource_for(&issuer, "imap.example.com").await;
    assert_eq!(of_a_host.unwrap(), None);
    let requests = asked.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.to_lowercase().contains("authorization:")),
        "nothing here carries a credential"
    );
}

#[tokio::test]
async fn an_issuers_own_list_names_an_endpoint_without_asking_it() {
    let mut metadata = raw("https://as.example.com", &["S256"]);
    metadata.protected_resources = vec!["imap.example.com".to_owned()];
    let issuer = validate(metadata, "https://as.example.com", "").unwrap();
    let named = discovery().resource_for(&issuer, "imap.example.com").await;
    assert_eq!(named.unwrap().as_deref(), Some("imap.example.com"));
}

#[tokio::test]
async fn a_resource_without_a_pointer_is_asked_at_the_well_known_location() {
    let (base, _) = server(|base, request| {
        if path(request) == "/.well-known/oauth-protected-resource/dav" {
            json(
                "200 OK",
                &format!(r#"{{"authorization_servers":["{base}"]}}"#),
            )
        } else {
            json("401 Unauthorized", "{}")
        }
    });
    let found = discovery().protected_resource(&format!("{base}/dav")).await;
    let found = found.unwrap();
    assert_eq!((found.issuer, found.resource), (base, None));
}

#[tokio::test]
async fn a_resource_that_names_nobody_or_somebody_in_plaintext_ends_the_chain() {
    let (base, _) = server(|_, _| json("200 OK", r#"{"authorization_servers":[]}"#));
    let nobody = discovery().protected_resource(&base).await;
    assert!(matches!(
        nobody,
        Err(DiscoveryError::NoAuthorizationServer(_))
    ));

    let (base, _) = server(|_, _| {
        json(
            "200 OK",
            r#"{"authorization_servers":["http://as.example.com"]}"#,
        )
    });
    let plaintext = discovery().protected_resource(&base).await;
    assert!(matches!(plaintext, Err(DiscoveryError::InsecureUrl(_))));

    let (base, _) = server(|_, _| json("200 OK", "<html>"));
    let page = discovery().auth_server(&base).await;
    assert!(matches!(
        page,
        Err(DiscoveryError::MalformedMetadata { .. })
    ));
}
