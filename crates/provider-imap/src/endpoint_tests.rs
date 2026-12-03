//! What the endpoint adds to a pool's dials: the subject's latest source answers them.

use std::sync::Arc;

use engine_provider::{
    Credential, CredentialProtocol, CredentialRequest, CredentialSource, CredentialSubject,
    FixedCredential, Origin,
};

use super::LatestSource;

fn source(password: &str) -> Arc<dyn CredentialSource> {
    Arc::new(FixedCredential::new(
        CredentialSubject::new("a"),
        Credential::password("a@example.com", password),
    ))
}

async fn asked(latest: &LatestSource, request: &CredentialRequest<'_>) -> String {
    match latest.credential(request).await.expect("a credential") {
        Credential::Password { password, .. } => password.expose().to_owned(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_dial_after_a_second_bind_presents_what_the_second_bind_answers() {
    let latest = LatestSource {
        subject: CredentialSubject::new("a"),
        current: std::sync::Mutex::new(source("first")),
    };
    let origin = Origin::new("imaps", "imap.example.com", 993);
    let request = CredentialRequest::new(CredentialProtocol::Imap, &origin);
    assert_eq!(asked(&latest, &request).await, "first");
    latest.set(source("second"));
    assert_eq!(asked(&latest, &request).await, "second");
    assert_eq!(latest.subject(), &CredentialSubject::new("a"));
}
