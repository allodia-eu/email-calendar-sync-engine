//! What a registration sends, and what it keeps of the answer.

use serde_json::{Value, json as value};

use super::Software;
use crate::{
    AuthServerMetadata, DiscoveryError,
    test_support::{discovery, json, path, server},
};

/// The metadata of a server that offers registration (at `/register`) or does not.
async fn metadata(registers: bool, answer: &'static str) -> (AuthServerMetadata, Requests) {
    let (base, seen) = server(move |base, request| {
        if path(request) == "/register" {
            return answer.to_owned();
        }
        let mut document = value!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "code_challenge_methods_supported": ["S256"],
        });
        if registers {
            document["registration_endpoint"] = format!("{base}/register").into();
        }
        json("200 OK", &document.to_string())
    });
    (discovery().auth_server(&base).await.unwrap(), seen)
}

type Requests = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

fn software() -> Software {
    Software::new(
        "Example Mail",
        "00000000-0000-4000-8000-000000000000",
        "1.2.3",
    )
}

async fn register(server: &AuthServerMetadata) -> Result<crate::RegisteredClient, DiscoveryError> {
    let scopes = ["offline_access".to_owned(), "mail".to_owned()];
    discovery()
        .register(server, &software(), "com.example.app://oauth", &scopes)
        .await
}

#[tokio::test]
async fn a_registration_describes_a_public_native_client() {
    let answer = "HTTP/1.1 201 Created\r\nContent-Length: 19\r\n\r\n{\"client_id\":\"abc\"}";
    let (server, seen) = metadata(true, answer).await;
    let client = register(&server).await.unwrap();
    assert_eq!(client.client_id, "abc");
    assert!(client.client_secret.is_none());
    let requests = seen.lock().unwrap();
    let sent = requests.last().unwrap().split("\r\n\r\n").nth(1).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(sent).unwrap(),
        value!({
            "client_name": "Example Mail",
            "software_id": "00000000-0000-4000-8000-000000000000",
            "software_version": "1.2.3",
            "redirect_uris": ["com.example.app://oauth"],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "application_type": "native",
            "scope": "offline_access mail",
        })
    );
}

#[tokio::test]
async fn a_secret_the_server_insists_on_is_kept() {
    let answer = "HTTP/1.1 201 Created\r\nContent-Length: 39\r\n\r\n{\"client_id\":\"abc\",\"client_secret\":\"s\"}";
    let (server, _) = metadata(true, answer).await;
    let client = register(&server).await.unwrap();
    assert_eq!(client.client_secret.unwrap().expose(), "s");
}

#[tokio::test]
async fn no_registration_is_an_answer_a_host_can_act_on() {
    let refused = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
    let nameless = "HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\n{}";
    for (registers, answer) in [(false, ""), (true, refused), (true, nameless)] {
        let (server, _) = metadata(registers, answer).await;
        let failed = register(&server).await.unwrap_err();
        assert!(
            matches!(failed, DiscoveryError::Registration { .. }),
            "{failed}"
        );
    }
}

#[tokio::test]
async fn an_answer_without_end_is_not_read_to_it() {
    let body: &'static str = " ".repeat(2 * 1024 * 1024).leak();
    let answer: &'static str = json("201 Created", body).leak();
    let (server, _) = metadata(true, answer).await;
    let failed = register(&server).await.unwrap_err();
    assert!(failed.to_string().contains("too large"), "{failed}");
}

#[tokio::test]
async fn a_registration_endpoint_is_held_to_the_hosts_addresses() {
    let (server, seen) = metadata(true, "").await;
    let asked = seen.lock().unwrap().len();
    let tls = engine_tls::TlsClientConfig::bundled();
    let agent = engine_http::test_server::user_agent();
    let discovery = crate::Discovery::new(&tls, &agent, crate::AddressPolicy::PublicOnly).unwrap();
    let refused = discovery
        .register(&server, &software(), "com.example.app://oauth", &[])
        .await;
    assert!(matches!(refused, Err(DiscoveryError::AddressRefused(_))));
    assert_eq!(seen.lock().unwrap().len(), asked);
}
