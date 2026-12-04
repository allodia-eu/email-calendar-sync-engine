//! What a DAV refusal says that can be shown: its status and the precondition it names.
//!
//! A `DAV:error` body (RFC 4918 §14.5) names the precondition that failed as an element. The
//! element names that standards define are a closed set ([`PRECONDITIONS`]); one outside it
//! reads as `other`, so a server cannot put a word of its own in the code. Its own file for the
//! 500-line limit, beside `error.rs`.

use engine_provider::{CauseCode, FailureCause};
use quick_xml::{Reader, events::Event};

use crate::error::CalDavError;

/// The precondition and postcondition elements RFC 4918, 3744, 4331, 4791, 6352 and 6578 define,
/// and the ones the servers this adapter is proven against add (`resource-must-be-null`, which
/// SabreDAV answers a `MKCOL` on a taken name).
const PRECONDITIONS: &[&str] = &[
    "lock-token-matches-request-uri",
    "lock-token-submitted",
    "no-conflicting-lock",
    "no-external-entities",
    "preserved-live-properties",
    "propfind-finite-depth",
    "cannot-modify-protected-property",
    "resource-must-be-null",
    "need-privileges",
    "no-ace-conflict",
    "no-protected-ace-conflict",
    "no-inherited-ace-conflict",
    "limited-number-of-aces",
    "deny-before-grant",
    "grant-only",
    "no-invert",
    "no-abstract",
    "not-supported-privilege",
    "recognized-principal",
    "allowed-principal",
    "quota-not-exceeded",
    "sufficient-disk-space",
    "supported-report",
    "valid-sync-token",
    "number-of-matches-within-limits",
    "sync-traversal-supported",
    "supported-calendar-data",
    "valid-calendar-data",
    "valid-filter",
    "supported-filter",
    "valid-calendar-object-resource",
    "supported-calendar-component",
    "no-uid-conflict",
    "calendar-collection-location-ok",
    "max-resource-size",
    "min-date-time",
    "max-date-time",
    "max-instances",
    "max-attendees-per-instance",
    "initialize-calendar-collection",
    "supported-collation",
    "supported-address-data",
    "valid-address-data",
    "addressbook-collection-location-ok",
];

/// Elements SabreDAV (and so Nextcloud) puts in an error document beside the precondition: the
/// exception's class and message, and its version. They are no precondition, and not read.
const SABRE_NOTES: &[&str] = &[
    "exception",
    "message",
    "sabredav-version",
    "line",
    "code",
    "file",
];

/// The precondition a `DAV:error` body names: an entry of [`PRECONDITIONS`], else `other` where
/// the document names an element the set does not list, else none (not a `DAV:error`).
fn precondition(body: &str) -> Option<&'static str> {
    let body = crate::dav::escape_stray_ampersands(body);
    let mut reader = Reader::from_str(&body);
    let (mut depth, mut unlisted) = (0_usize, false);
    loop {
        let event = reader.read_event().ok()?;
        let (Event::Start(element) | Event::Empty(element)) = &event else {
            match event {
                Event::End(_) => depth = depth.saturating_sub(1),
                Event::Eof => break,
                _ => {}
            }
            continue;
        };
        let name = element.local_name().as_ref().to_ascii_lowercase();
        match depth {
            0 if name != "error" => return None,
            1 => {
                if let Some(known) = PRECONDITIONS.iter().find(|known| **known == name) {
                    return Some(known);
                }
                unlisted |= !SABRE_NOTES.contains(&name.as_str());
            }
            _ => {}
        }
        if matches!(event, Event::Start(_)) {
            depth += 1;
        }
    }
    unlisted.then_some(CauseCode::OTHER)
}

impl CalDavError {
    /// What the server answered, as a status and the precondition it names, and nothing it wrote
    /// in prose; `None` where no answer is behind the error. The one reading of a DAV refusal
    /// for a host.
    #[must_use]
    pub fn cause(&self) -> Option<FailureCause> {
        match self {
            Self::Status { status, body, .. } => {
                let cause = FailureCause::http(*status);
                let body = body.as_str();
                Some(if crate::throttle::is_concurrency_limit(body) {
                    cause
                        .with_code("limit")
                        .with_qualifier("maxConcurrentRequests")
                } else {
                    precondition(body).map_or(cause.clone(), |name| cause.with_code(name))
                })
            }
            Self::NotStored(status) => Some(FailureCause::http(*status)),
            Self::Unconfirmed(inner) => inner.cause(),
            Self::Credential(source) => source.cause().cloned(),
            _ => None,
        }
    }

    /// `error` with this error as its source and what the server answered as its cause: the one
    /// way an adapter turns a DAV error into the engine's.
    pub(crate) fn carrying(
        self,
        error: engine_provider::ProviderError,
    ) -> engine_provider::ProviderError {
        error.with_cause(self.cause()).with_source(self)
    }
}
