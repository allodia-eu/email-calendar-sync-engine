//! Href arithmetic for the strings a server hands over: where discovery starts, where a redirect
//! leads, how a reference resolves, and the hash a name falls back to.
//!
//! What names an object is not decided here. Every id the adapter hands out is a
//! [`DavHref`](engine_core::dav_href::DavHref), canonical whichever way a server listed it; a
//! string in this file is one a server issued, followed once and never stored.

use crate::error::CalDavError;

/// Where discovery starts for `base_url`: the path it names, or `well_known` when it names
/// only a server. A person who entered a path entered the resource to ask.
pub(crate) fn discovery_start(base_url: &str, well_known: &str) -> String {
    match reqwest::Url::parse(base_url) {
        Ok(url) if url.path() != "/" => url.path().to_owned(),
        _ => well_known.to_owned(),
    }
}

/// Resolves a discovery redirect's `Location` against the href that issued it.
///
/// DAV discovery walks in **href space**: most hrefs are server-issued paths that the
/// transport resolves onto the connection base, and a `Location` naming a bare path is
/// one of those, so it is passed along untouched. Once a hop has moved the chain to an
/// absolute URL, though, the next `Location` belongs to *that* origin. Leaving it a
/// path would resolve it onto the connection base instead, which after an origin change
/// is a different server: the request goes somewhere real, answers plausibly, and is
/// the wrong host.
///
/// An absolute `current` therefore resolves per RFC 9110 §10.2.2 (via
/// [`engine_provider::redirect_target`], which also refuses a hop that leaves TLS,
/// since these requests carry the account's credentials). `None` means the redirect
/// could not be resolved and the caller should fail rather than re-request `current`.
pub(crate) fn redirect_href(current: &str, location: &str) -> Option<String> {
    if current.contains("://") {
        return engine_provider::redirect_target(current, location);
    }
    Some(location.to_owned())
}

/// Why [`redirect_href`] refused `location`: a hop off TLS, as the insecure credential failure it
/// is (every discovery request carries the credential), or else a `Location` that does not
/// resolve.
pub(crate) fn redirect_refusal(current: &str, location: &str) -> crate::CalDavError {
    match engine_provider::redirect_off_tls(current, location) {
        Some(insecure) => insecure.into(),
        None => crate::CalDavError::protocol(engine_provider::redirect_refused(location)),
    }
}

/// Resolves `reference`, an href a response carried, against `at`, the URL of the request
/// that returned it (RFC 4918 §8.3; RFC 3986 §5).
///
/// An absolute `reference` stands as it is. Against an absolute `at` a path resolves onto
/// `at`'s origin, which is how a principal named as `/123/principal/` by one host stays on that
/// host after discovery has moved on to another. Against a bare path (a replay fake, which has
/// no origin) a path stays a path.
///
/// # Errors
///
/// Returns [`CalDavError`] when `reference` cannot be resolved against `at`.
pub(crate) fn resolve_reference(at: &str, reference: &str) -> Result<String, CalDavError> {
    let Ok(base) = reqwest::Url::parse(at) else {
        return Ok(reference.to_owned());
    };
    if reqwest::Url::parse(reference).is_ok() {
        return Ok(reference.to_owned());
    }
    base.join(reference)
        .map(String::from)
        .map_err(|e| CalDavError::protocol(format!("bad href {reference:?}: {e}")))
}

/// `sha256-` and the hex SHA-256 of `bytes`: a resource name every schema takes, the same for the
/// same bytes.
#[cfg(any(test, feature = "import"))]
pub(crate) fn hashed_name(bytes: &[u8]) -> String {
    digest_name(&<sha2::Sha256 as sha2::Digest>::digest(bytes).into())
}

/// `sha256-` and the hex of `digest`, a SHA-256 already taken: [`hashed_name`]'s form.
pub(crate) fn digest_name(digest: &[u8; 32]) -> String {
    let mut name = String::from("sha256-");
    for byte in digest {
        name.push(hex_lower(byte >> 4));
        name.push(hex_lower(byte & 0x0f));
    }
    name
}

/// The lower-case hex digit for a 0–15 nibble.
fn hex_lower(nibble: u8) -> char {
    char::from_digit(u32::from(nibble), 16).unwrap_or('0')
}

/// `url` with every `%25` that is followed by two hex digits decoded once, so `%2540` becomes
/// `%40`; `None` when there is none.
///
/// Yahoo lists the events it names after their `UID` with the `%` of `%40` encoded again, then
/// refuses a request to that href with a `400` (`docs/spec-deviations.md`, YAHOO-8). The resource
/// answers once the extra layer is removed.
pub(crate) fn single_encoded(url: &reqwest::Url) -> Option<reqwest::Url> {
    let path = url.path();
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(path.len());
    let mut changed = false;
    let mut at = 0;
    while at < bytes.len() {
        let doubled = bytes[at..].starts_with(b"%25")
            && bytes.get(at + 3).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(at + 4).is_some_and(u8::is_ascii_hexdigit);
        if doubled {
            out.push('%');
            at += 3;
            changed = true;
        } else {
            out.push(char::from(bytes[at]));
            at += 1;
        }
    }
    changed.then(|| {
        let mut once = url.clone();
        once.set_path(&out);
        once
    })
}
