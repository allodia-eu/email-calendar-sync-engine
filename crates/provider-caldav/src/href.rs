//! Href arithmetic: the collection href a calendar id names, and the canonical
//! percent-encoding a minted resource href must use.
//!
//! Split out of `provider.rs` — these are pure string functions with no transport and no
//! provider state, and they are where two subtle CalDAV rules live: a collection href
//! always ends in a slash, and a minted href must be encoded the way the server
//! canonicalizes it or a later `If-Match`/`DELETE` misses the resource.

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

/// The collection href a calendar id names: the href the listing gave the calendar, ending in
/// the slash every collection path ends in.
///
/// A calendar is named by that href alone, because its event scope and its events are keyed on
/// the id: a second spelling of one calendar would sync it twice. A bare name is refused.
///
/// # Errors
///
/// Returns [`CalDavError::Protocol`] when `calendar` is neither an absolute path nor a URL.
pub(crate) fn collection_href(calendar: &str) -> Result<String, CalDavError> {
    if calendar.starts_with('/') || calendar.contains("://") {
        return Ok(with_trailing_slash(calendar));
    }
    Err(CalDavError::protocol(format!(
        "{calendar:?} is not a calendar's href"
    )))
}

/// Ensures `href` ends with a single trailing slash.
fn with_trailing_slash(href: &str) -> String {
    if href.ends_with('/') {
        href.to_owned()
    } else {
        format!("{href}/")
    }
}

/// The longest encoded `UID` a resource name carries verbatim, in bytes: with `.ics` or `.vcf`
/// that is 255, the longest name Nextcloud 35 (on PostgreSQL) stored. Measured live: a 255-byte
/// name was stored and a 260-byte one answered `500`; Stalwart and the SabreDAV fixture (SQLite)
/// took 1,004. An Outlook meeting `UID`, about 112 characters, is far inside it.
const MAX_VERBATIM_NAME: usize = 251;

/// The resource name (without `.ics`) a new object with `uid` is stored under: the `UID`
/// percent-encoded as one segment with its `@`, `:`, `(` and `)` left as they are, or `sha256-` and
/// the hex SHA-256 of the `UID` when that would exceed [`MAX_VERBATIM_NAME`], so a server with a
/// 255-byte name column refuses nothing for its length (and does not answer `500`, which reads as
/// retryable).
///
/// One rule for every write that creates an object, so a create and an import of the same `UID`
/// name the same resource, and a retried one meets its own earlier write (`If-None-Match`).
///
/// Those four are `pchar`s (RFC 3986 §3.3) and are left unencoded because that is how the
/// servers list the object afterwards: Stalwart, SabreDAV and Nextcloud each answer a `PUT` to
/// `uid%40example.com.ics` by listing `uid@example.com.ics` in `sync-collection`, `PROPFIND` and
/// `calendar-query` alike, and the same for `%3A`, `%28` and `%29` (observed live; a minted
/// `urn:uuid:` UID has colons). Named the way it is listed, the object's id from the write is the
/// id every later read reports. The other sub-delims are listed as sent by Stalwart and in
/// lower-case `%xx` by SabreDAV and Nextcloud, so no one spelling matches every server. (Stalwart
/// does encode the `@` of an account in the home's own segment, which the listing supplies.)
pub(crate) fn resource_name(uid: &str) -> String {
    let encoded = encode_path_segment(uid)
        .replace("%40", "@")
        .replace("%3A", ":")
        .replace("%28", "(")
        .replace("%29", ")");
    if encoded.len() <= MAX_VERBATIM_NAME {
        return encoded;
    }
    hashed_name(uid.as_bytes())
}

/// `sha256-` and the hex SHA-256 of `bytes`: a resource name every schema takes, the same for the
/// same bytes.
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

/// Percent-encodes one URL path segment: only RFC 3986 `unreserved` bytes (`ALPHA` / `DIGIT` /
/// `-` / `.` / `_` / `~`) are kept verbatim, and every other byte (`@`, sub-delims, path-unsafe
/// bytes) is `%`-encoded. A resource name then puts its `@` back ([`resource_name`]), because
/// that is how the servers list an object; Stalwart encodes the `@` of an account in a home's
/// own segment, which a listing supplies rather than this.
pub(crate) fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for &byte in segment.as_bytes() {
        if is_unreserved(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

/// Whether `byte` is an RFC 3986 `unreserved` character (never percent-encoded;
/// `%XX` and the literal byte are equivalent only for this set, §2.3).
fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// The upper-case hex digit for a 0–15 nibble.
fn hex_upper(nibble: u8) -> char {
    char::from_digit(u32::from(nibble), 16).map_or('0', |c| c.to_ascii_uppercase())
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
