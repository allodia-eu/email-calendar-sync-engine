//! One endpoint, several subjects: every request carries its own subject's token, a refusal
//! replaces only that subject's token, and each subject has a request gate of its own.

use std::sync::{Arc, Mutex};

use engine_http::test_server::{authorization, scripted};
use engine_provider::{
    Credential, CredentialRequest, CredentialSource, CredentialSubject, EndpointLimits,
    ProviderError,
};

use crate::{
    GoogleEndpoint,
    test_support::{retry, tls, user_agent},
};

/// A source of one subject whose token is `token-<user>`, and `replaced-<user>` after a refusal.
#[derive(Debug)]
struct User {
    subject: CredentialSubject,
    token: String,
    replacements: Mutex<usize>,
}

impl User {
    fn new(user: &str) -> Arc<Self> {
        Arc::new(Self {
            subject: CredentialSubject::new(user),
            token: format!("token-{user}"),
            replacements: Mutex::new(0),
        })
    }
}

#[async_trait::async_trait]
impl CredentialSource for User {
    fn subject(&self) -> &CredentialSubject {
        &self.subject
    }

    async fn credential(&self, _: &CredentialRequest<'_>) -> Result<Credential, ProviderError> {
        Ok(Credential::bearer(self.token.clone()))
    }

    async fn replace(
        &self,
        _: &Credential,
        _: &CredentialRequest<'_>,
    ) -> Result<Option<Credential>, ProviderError> {
        *self.replacements.lock().unwrap() += 1;
        Ok(Some(Credential::bearer(format!("new-{}", self.token))))
    }
}

fn reply(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
}

fn ok() -> String {
    reply("200 OK", "", r#"{"value":[]}"#)
}

fn refused() -> String {
    reply(
        "401 Unauthorized",
        "WWW-Authenticate: Bearer realm=\"google\"\r\n",
        r#"{"error":{"code":"authError"}}"#,
    )
}

fn endpoint(base: &str) -> GoogleEndpoint {
    GoogleEndpoint::new(base, tls(), &retry(), &user_agent(), EndpointLimits::new())
        .expect("an endpoint")
}

#[tokio::test]
async fn two_subjects_on_one_endpoint_each_present_their_own_token() {
    let (base, seen) = scripted(vec![ok(), ok(), ok()]);
    let endpoint = endpoint(&base);
    let a = endpoint.bind(User::new("a"));
    let b = endpoint.bind(User::new("b"));
    for client in [&a, &b, &a] {
        client
            .get(&client.url("/gmail/v1/users/me/labels"))
            .await
            .expect("a page");
    }
    let presented: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|request| authorization(request))
        .collect();
    assert_eq!(
        presented,
        [
            Some("Bearer token-a".to_owned()),
            Some("Bearer token-b".to_owned()),
            Some("Bearer token-a".to_owned())
        ]
    );
}

#[tokio::test]
async fn one_subjects_refusal_replaces_that_subjects_token_only() {
    let (base, seen) = scripted(vec![ok(), refused(), ok()]);
    let endpoint = endpoint(&base);
    let (a, b) = (User::new("a"), User::new("b"));
    let (client_a, client_b) = (endpoint.bind(a.clone()), endpoint.bind(b.clone()));
    client_b
        .get(&client_b.url("/gmail/v1/users/me/labels"))
        .await
        .expect("b's page");
    client_a
        .get(&client_a.url("/gmail/v1/users/me/labels"))
        .await
        .expect("a's page, after the replacement");
    let presented: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|request| authorization(request))
        .collect();
    assert_eq!(
        presented,
        [
            Some("Bearer token-b".to_owned()),
            Some("Bearer token-a".to_owned()),
            Some("Bearer new-token-a".to_owned())
        ]
    );
    assert_eq!(*a.replacements.lock().unwrap(), 1);
    assert_eq!(
        *b.replacements.lock().unwrap(),
        0,
        "B's token was left alone"
    );
}

#[test]
fn a_subject_has_a_gate_of_its_own() {
    let endpoint = endpoint("http://127.0.0.1:1");
    let a = endpoint.transport(User::new("a"), None);
    let a_again = endpoint.transport(User::new("a"), None);
    let b = endpoint.transport(User::new("b"), None);
    a.gate().narrow_to(1);
    assert_eq!(a_again.gate().limit(), Some(1), "one subject, one gate");
    assert_ne!(
        b.gate().limit(),
        Some(1),
        "A's ceiling is not B's (the adapter's own width applies to each)"
    );
}

#[test]
fn a_bound_client_records_who_it_signs_in_as() {
    let client = endpoint("http://127.0.0.1:1").bind(User::new("a"));
    assert_eq!(client.subject(), Some(&CredentialSubject::new("a")));
}
