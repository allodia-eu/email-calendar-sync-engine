//! A broker that alone owns the tokens, and hands a worker nothing but a [`CredentialSource`]: over
//! one person's grant, and over an application's own credential.

use std::sync::Arc;

use async_trait::async_trait;
use engine_core::error::FailureClass;
use engine_http::test_server::{reply, scripted, user_agent};
use engine_oauth::{Grant, GrantError, GrantRecord, Standing};
use engine_provider::{
    Credential, CredentialProtocol, CredentialRequest, CredentialSource, CredentialSubject, Origin,
    ProviderError, Secret,
};

use crate::{
    issuer::{REFUSAL, Reuse},
    support::World,
};

/// What the worker holds: no refresh token, no store and no issuer.
#[derive(Debug)]
struct Brokered {
    subject: CredentialSubject,
    grant: Grant,
}

fn classed(error: &GrantError) -> ProviderError {
    match error {
        GrantError::SignInAgain(_)
        | GrantError::SignedOut
        | GrantError::NotRenewable
        | GrantError::Record(_) => ProviderError::authentication(error.to_string()),
        _ => ProviderError::retryable(error.to_string()),
    }
}

fn bearer(token: &engine_oauth::AccessToken) -> Credential {
    Credential::Bearer {
        username: None,
        token: token.secret().clone(),
    }
}

#[async_trait]
impl CredentialSource for Brokered {
    fn subject(&self) -> &CredentialSubject {
        &self.subject
    }

    async fn credential(&self, _: &CredentialRequest<'_>) -> Result<Credential, ProviderError> {
        let token = self.grant.access_token().await;
        token
            .map(|token| bearer(&token))
            .map_err(|error| classed(&error))
    }

    async fn replace(
        &self,
        refused: &Credential,
        _: &CredentialRequest<'_>,
    ) -> Result<Option<Credential>, ProviderError> {
        let Credential::Bearer { token, .. } = refused else {
            return Ok(None);
        };
        match self.grant.access_token_refused(token).await {
            Ok(token) => Ok(Some(bearer(&token))),
            Err(GrantError::Waiting { .. }) => Ok(None),
            Err(error) => Err(classed(&error)),
        }
    }
}

fn token_of(credential: &Credential) -> &str {
    match credential {
        Credential::Bearer { token, .. } => token.expose(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_worker_gets_credentials_from_a_grant_it_never_sees() {
    let world = World::new(Reuse::Revokes);
    let source: Arc<dyn CredentialSource> = Arc::new(Brokered {
        subject: CredentialSubject::new("mailbox-1"),
        grant: world.process(),
    });
    let origin = Origin::new("https", "mail.example.com", 443);
    let request = CredentialRequest::new(CredentialProtocol::Http, &origin);
    let first = source.credential(&request).await.unwrap();
    assert_eq!(token_of(&first), "at-2");

    // Refused while new, it is not replaced; later one request serves the whole worker.
    assert!(source.replace(&first, &request).await.unwrap().is_none());
    world.clock.pass(120);
    let (one, other) = tokio::join!(
        source.replace(&first, &request),
        source.replace(&first, &request),
    );
    for next in [one, other] {
        assert_eq!(token_of(&next.unwrap().unwrap()), "at-3");
    }
    assert_eq!(world.issuer.requests(), 2);

    // A refusal by the issuer is still no reason to sign in.
    world.clock.pass(3600);
    world.issuer.next([REFUSAL]);
    let error = source.credential(&request).await.unwrap_err();
    assert_eq!(error.class(), FailureClass::Retryable);
}

/// An application's own credential (RFC 6749 §4.4), which reaches every mailbox it was given.
///
/// It is presented as often as a token is needed and never replaced, so there is nothing a lost
/// answer or a second presenter could cost: no guard, no record of what was sent, nobody to ask.
/// The broker needs no [`Grant`] for it, and the worker cannot tell.
#[derive(Debug)]
struct Application {
    token_url: String,
    secret: Secret,
    http: reqwest::Client,
    /// The token in use. Held through a request, so callers share one.
    current: tokio::sync::Mutex<Option<Secret>>,
}

impl Application {
    async fn token(&self, refused: Option<&Secret>) -> Result<Secret, ProviderError> {
        let mut current = self.current.lock().await;
        let refused = refused.map(Secret::expose);
        if let Some(token) = &*current
            && Some(token.expose()) != refused
        {
            return Ok(token.clone());
        }
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "client_credentials")
            .append_pair("client_id", "application-1")
            .append_pair("client_secret", self.secret.expose())
            .finish();
        let unreached = |error: reqwest::Error| ProviderError::retryable(error.to_string());
        let answer = self.http.post(&self.token_url).body(form).send().await;
        let answer = answer.map_err(unreached)?;
        let answer: serde_json::Value = answer.json().await.map_err(unreached)?;
        let token = answer["access_token"].as_str().expect("a token");
        Ok(current.insert(Secret::new(token)).clone())
    }
}

#[derive(Debug)]
struct Mailbox {
    subject: CredentialSubject,
    application: Arc<Application>,
}

#[async_trait]
impl CredentialSource for Mailbox {
    fn subject(&self) -> &CredentialSubject {
        &self.subject
    }

    async fn credential(&self, _: &CredentialRequest<'_>) -> Result<Credential, ProviderError> {
        let token = self.application.token(None).await?;
        Ok(Credential::Bearer {
            username: None,
            token,
        })
    }

    async fn replace(
        &self,
        refused: &Credential,
        _: &CredentialRequest<'_>,
    ) -> Result<Option<Credential>, ProviderError> {
        let Credential::Bearer { token, .. } = refused else {
            return Ok(None);
        };
        let token = self.application.token(Some(token)).await?;
        Ok(Some(Credential::Bearer {
            username: None,
            token,
        }))
    }
}

#[tokio::test]
async fn a_worker_cannot_tell_an_applications_credential_from_a_persons_grant() {
    let answer = |token: &str| {
        let body = format!(r#"{{"access_token":"{token}","expires_in":3600}}"#);
        reply("200 OK", "application/json", &body)
    };
    let (base, asked) = scripted(vec![answer("app-1"), answer("app-2")]);
    let tls = engine_tls::TlsClientConfig::bundled();
    let application = Arc::new(Application {
        token_url: format!("{base}/token"),
        secret: Secret::new("the-secret"),
        http: engine_http::client(&tls, &user_agent()).build().unwrap(),
        current: tokio::sync::Mutex::default(),
    });
    let mailbox = |name: &str| -> Arc<dyn CredentialSource> {
        Arc::new(Mailbox {
            subject: CredentialSubject::new(name),
            application: Arc::clone(&application),
        })
    };
    let (one, other) = (mailbox("mailbox-1"), mailbox("mailbox-2"));
    assert_ne!(one.subject(), other.subject());
    let origin = Origin::new("https", "mail.example.com", 443);
    let request = CredentialRequest::new(CredentialProtocol::Http, &origin);
    let (first, second) = tokio::join!(one.credential(&request), other.credential(&request));
    let first = first.unwrap();
    assert_eq!(token_of(&first), "app-1");
    assert_eq!(token_of(&second.unwrap()), "app-1");

    let (first, second) = tokio::join!(
        one.replace(&first, &request),
        other.replace(&first, &request)
    );
    assert_eq!(token_of(&first.unwrap().unwrap()), "app-2");
    assert_eq!(token_of(&second.unwrap().unwrap()), "app-2");
    assert_eq!(asked.lock().unwrap().len(), 2);

    // A broker with one store keeps the credential there as a record without a grant. Nothing
    // refreshes it, and nobody is asked to sign in for it.
    let world = World::new(Reuse::Revokes);
    let record = GrantRecord::new(None, Some("the application's own document"));
    world.disk.put(record.to_bytes());
    let kept = world.process();
    assert_eq!(kept.standing().await.unwrap(), Standing::NotRenewable);
    assert!(kept.access_token().await.is_err());
    assert_eq!(world.issuer.requests(), 0);
}
