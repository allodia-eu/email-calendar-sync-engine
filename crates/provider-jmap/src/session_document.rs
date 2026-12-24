//! The session resource as a server served it, read by this crate or by a host itself.

use std::sync::Arc;

use reqwest::Url;
use serde_json::Value;

use crate::{JmapError, session_fetch::refused_redirect};

/// A JMAP session resource (RFC 8620 §2) as the server served it, and the URL that served it.
///
/// A host that reads its users' sessions for calls of its own hands them on
/// ([`JmapBinding::with_session`](crate::JmapBinding::with_session)), so they are not read twice.
///
/// # Examples
///
/// ```
/// use provider_jmap::SessionDocument;
/// use serde_json::json;
///
/// let served = json!({ "apiUrl": "/api", "capabilities": {}, "primaryAccounts": {} });
/// let document = SessionDocument::new(served, "https://jmap.example.com/jmap/session")?;
/// # Ok::<(), provider_jmap::JmapError>(())
/// ```
#[derive(Clone)]
pub struct SessionDocument {
    pub(crate) document: Value,
    pub(crate) served_by: Url,
}

impl core::fmt::Debug for SessionDocument {
    /// The document names the user, so only its server is shown.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SessionDocument")
            .field("served_by", &self.served_by.origin().ascii_serialization())
            .finish_non_exhaustive()
    }
}

impl SessionDocument {
    /// `document`, as `served_by` answered it: the URL behind every redirect, not the one asked
    /// first, because the URLs the document advertises are read against it.
    ///
    /// # Errors
    ///
    /// [`JmapError::Session`] when `served_by` is no absolute URL. The document itself is checked
    /// when a client is connected over it, as one read from the server is.
    pub fn new(document: Value, served_by: &str) -> Result<Self, JmapError> {
        let served_by = Url::parse(served_by)
            .map_err(|e| JmapError::session(format!("bad session URL: {e}")))?;
        Ok(Self {
            document,
            served_by,
        })
    }

    /// This document where discovery from `start` could have arrived at it: by the rule each
    /// redirect of a discovery is held to, so it takes no credential off TLS.
    pub(crate) fn reached_from(self: Arc<Self>, start: &str) -> Result<Arc<Self>, JmapError> {
        let served_by = self.served_by.as_str();
        let reached = engine_provider::redirect_target(start, served_by)
            .ok_or_else(|| refused_redirect(start, served_by))?;
        if reached == served_by {
            return Ok(self);
        }
        Self::new(self.document.clone(), &reached).map(Arc::new)
    }
}
