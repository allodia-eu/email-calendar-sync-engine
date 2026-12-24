//! Which URL a document may send discovery to.

use super::*;

/// `url` in a document of a server elsewhere, or of one on this machine.
fn followed(url: &str, from_this_machine: bool) -> Result<String, DiscoveryError> {
    let source = if from_this_machine {
        "http://localhost:28081"
    } else {
        "https://as.example.com"
    };
    Named::by(&parse_https(source)?).follow(url)
}

#[test]
fn only_https_urls_are_followed() {
    assert!(followed("https://api.example.com/x", false).is_ok());
    // A plaintext hop would put the authorisation code (and the token it mints) in the
    // clear. Refused, not warned about.
    assert!(matches!(
        followed("http://api.example.com/x", false),
        Err(DiscoveryError::InsecureUrl(_))
    ));
    // Non-HTTP schemes are equally unacceptable as a discovery hop.
    assert!(followed("file:///etc/passwd", false).is_err());
    assert!(followed("not a url", false).is_err());
}

/// A stranger's document may not turn a request to its server into one to a service here.
#[test]
fn a_document_from_elsewhere_does_not_lead_to_this_machine() {
    for url in [
        "https://localhost/token",
        "https://127.0.0.1:8443/token",
        "http://127.0.0.1:8080/token",
        "https://[::ffff:127.0.0.1]/token",
        "https://app.localhost./token",
    ] {
        assert!(
            matches!(followed(url, false), Err(DiscoveryError::AddressRefused(_))),
            "{url}"
        );
        assert!(followed(url, true).is_ok(), "{url}");
    }
}

#[test]
fn a_url_is_passed_on_as_the_server_wrote_it() {
    // The resource a server publishes goes back to it as the RFC 8707 `resource`, and a server
    // may compare that as a string: `https://mail.example.com/` is not the
    // `https://mail.example.com` it published, and it answers `invalid_target`.
    assert_eq!(
        followed("https://mail.example.com", false).unwrap(),
        "https://mail.example.com"
    );
    assert_eq!(
        followed("http://localhost:28081", true).unwrap(),
        "http://localhost:28081"
    );
}
