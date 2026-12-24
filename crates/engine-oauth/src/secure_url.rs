//! The one rule for a URL a credential may travel to.

/// Requires `url` to be a syntactically valid HTTPS URL, or a **loopback** one.
///
/// This is the single choke point for "every hop is TLS": a discovery document can name any URL it
/// likes, and following an `http://` one would put a token, or the authorisation code that mints
/// it, on the wire in the clear.
///
/// **Loopback is the one exemption**, because the rule does not apply to it: a request to
/// `127.0.0.1`, `[::1]` or `localhost` never reaches a network, so there is no hop for anyone to
/// read. RFC 8252 §7.3 makes the same allowance for redirect URIs, and an authorisation server
/// running on a developer's own machine cannot present a certificate for a name it does not own.
///
/// `localhost` is accepted beside the literals, with the caveat of RFC 8252 §8.3: it is a name, so
/// it depends on the resolver. Refusing it would refuse the address such servers publish as their
/// issuer, and an attacker who can redirect `localhost` already owns the machine.
pub(crate) fn secure(url: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(url).map_err(|err| format!("{url}: {err}"))?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if is_loopback(&parsed) => Ok(parsed),
        _ => Err(url.to_owned()),
    }
}

/// Whether `url`'s host is this machine, and therefore off any network.
///
/// By the parsed host and not the string: `http://127.0.0.1.example.com/` and
/// `http://evil.example/?x=localhost` both contain a loopback-looking substring and are neither.
pub(crate) fn is_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::secure;

    #[test]
    fn a_plaintext_hop_to_a_real_host_is_refused() {
        for url in [
            "http://example.com/.well-known/oauth-authorization-server",
            "http://192.168.1.10:3000/",
            "ftp://example.com/",
            "not a url",
        ] {
            assert!(secure(url).is_err(), "{url} should not have been accepted");
        }
    }

    #[test]
    fn loopback_over_plaintext_is_allowed_because_there_is_no_hop() {
        for url in [
            "http://127.0.0.1:3000/",
            "http://localhost:3000/",
            "http://LOCALHOST:3000/",
            "http://[::1]:3000/",
        ] {
            assert!(secure(url).is_ok(), "{url} should have been accepted");
        }
    }

    #[test]
    fn a_host_that_merely_looks_like_loopback_is_not_loopback() {
        for url in [
            "http://127.0.0.1.example.com/",
            "http://localhost.example.com/",
            "http://evil.example/?redirect=localhost",
        ] {
            assert!(secure(url).is_err(), "{url} should not have been accepted");
        }
    }
}
