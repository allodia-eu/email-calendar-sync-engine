//! A broker that alone owns the tokens, and hands a worker nothing but a [`CredentialSource`].

use std::sync::Arc;

use async_trait::async_trait;
use engine_core::error::FailureClass;
use engine_oauth::{Grant, GrantError};
use engine_provider::{
    Credential, CredentialProtocol, CredentialRequest, CredentialSource, CredentialSubject, Origin,
    ProviderError,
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
        GrantError::SignInAgain(_) | GrantError::SignedOut => {
            ProviderError::authentication(error.to_string())
        }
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
