use reqwest::{
    Url,
    header::{HeaderMap, HeaderValue, WWW_AUTHENTICATE},
};

use super::CredentialScope;

fn challenges(values: &[&str]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for value in values {
        headers.append(WWW_AUTHENTICATE, HeaderValue::from_str(value).unwrap());
    }
    headers
}

#[test]
fn no_origin_is_sent_the_credential_before_it_asks() {
    let configured = Url::parse("https://dav.example.net/").unwrap();
    let home = Url::parse("https://p1.dav.example.net/u/calendars/").unwrap();
    let scope = CredentialScope::new(&configured);

    let anywhere = configured.join("/anything").unwrap();
    assert!(!scope.sends_to(&anywhere), "not even the configured server");
    assert!(scope.answers(&configured, &challenges(&[r#"Basic realm="cal""#]), "basic"));
    assert!(scope.sends_to(&anywhere));
    scope.trust(&home);
    assert!(!scope.sends_to(&home), "trusted is not the same as asked");
    assert!(scope.answers(&home, &challenges(&[r#"Basic realm="cal""#]), "basic"));
    assert!(
        scope.sends_to(&home),
        "an origin that asked keeps receiving it"
    );
}

#[test]
fn an_origin_discovery_never_reached_is_not_answered_however_it_asks() {
    let scope = CredentialScope::new(&Url::parse("https://dav.example.net/").unwrap());
    let photo = Url::parse("https://photos.example.org/ada.png").unwrap();

    assert!(!scope.answers(&photo, &challenges(&[r#"Basic realm="x""#]), "basic"));
    assert!(!scope.sends_to(&photo));
}

/// A password does not answer a challenge for a token, and no credential answers one for a method
/// HTTP gives it no form in.
#[test]
fn a_challenge_for_another_scheme_is_not_answered() {
    let configured = Url::parse("https://dav.example.net/").unwrap();
    let home = Url::parse("https://p1.dav.example.net/").unwrap();
    let scope = CredentialScope::new(&configured);
    scope.trust(&home);

    for (offered, scheme) in [
        (r#"Bearer realm="cal""#, "basic"),
        ("Negotiate", "bearer"),
        (r#"Digest realm="cal", nonce="n""#, "basic"),
    ] {
        assert!(
            !scope.answers(&home, &challenges(&[offered]), scheme),
            "{offered}"
        );
        assert!(
            scope
                .unanswerable(&home, &challenges(&[offered]), scheme)
                .is_some()
        );
    }
    assert!(!scope.sends_to(&home));
}

/// Google's CardDAV challenges a request without a credential for `Basic` only, and takes a bearer
/// token (GOOGLE-5): a token answers a `Basic` challenge from a trusted origin. A server that wants
/// only `Basic` refuses it with another `Basic` challenge, which is final.
#[test]
fn a_token_answers_a_trusted_origin_that_asks_for_basic() {
    let scope = CredentialScope::new(&Url::parse("https://dav.example.net/").unwrap());
    let configured = Url::parse("https://dav.example.net/carddav/").unwrap();
    let basic = challenges(&[r#"basic realm="Google APIs""#]);
    assert!(scope.unanswerable(&configured, &basic, "bearer").is_none());
    assert!(scope.answers(&configured, &basic, "bearer"));
    assert!(scope.sends_to(&configured));

    let photo = Url::parse("https://photos.example.org/ada.png").unwrap();
    assert!(
        !scope.answers(&photo, &basic, "bearer"),
        "only a trusted origin"
    );
}
