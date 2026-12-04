//! What a body read over IMAP is sized by, and which Gmail id a key names.

use engine_core::ids::ProviderKey;
use engine_provider::ProviderResult;

/// Body reads in flight at once over IMAP.
pub(crate) const IMAP_CONCURRENT_READS: usize = 4;

/// Bodies one IMAP read carries (`provider_imap::GmailMail::sources` searches 50 ids a command).
pub(crate) const IMAP_SOURCES_PER_REQUEST: usize = 50;

/// The Gmail id a message key names: the key is that id in hex.
pub(crate) fn gmail_id(key: &ProviderKey) -> ProviderResult<u64> {
    u64::from_str_radix(key.as_str(), 16).map_err(|_| {
        engine_provider::ProviderError::invalid_state(format!(
            "not a Gmail message id: {}",
            key.as_str()
        ))
    })
}

/// A message no folder holds any more.
pub(crate) fn gone(key: &ProviderKey) -> engine_provider::ProviderError {
    engine_provider::ProviderError::conflict(format!(
        "message {} is no longer on the server: re-sync before reading it",
        key.as_str()
    ))
}
