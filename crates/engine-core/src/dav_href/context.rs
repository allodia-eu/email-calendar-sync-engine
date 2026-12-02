//! The context a href is read in: the home origin, which is the one place `url` is used.

use std::sync::Arc;

use super::DavHrefError;

/// What an href is read against: the origin of the home the connection bound to.
///
/// Fixed once when a connection ends discovery, so the ids it produces do not depend on the
/// order discovery ran in or on the configured base URL. Cheap to clone and holding no shared
/// state, so a host without a connection can build one per request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HrefContext {
    home: Option<Arc<str>>,
}

impl HrefContext {
    /// A context with no home: an absolute href keeps its origin, a path stays a path.
    #[must_use]
    pub fn unbound() -> Self {
        Self::default()
    }

    /// A context whose home is the origin of `url`, the URL of the home the connection bound to.
    /// Any user name, path, query or fragment of `url` plays no part.
    ///
    /// # Errors
    ///
    /// [`DavHrefError::Authority`] when `url` is not an `http` or `https` URL with a host.
    pub fn at_home(url: &str) -> Result<Self, DavHrefError> {
        let parsed = url::Url::parse(url).map_err(|_| DavHrefError::Authority)?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
            return Err(DavHrefError::Authority);
        }
        Ok(Self {
            home: Some(parsed.origin().ascii_serialization().into()),
        })
    }

    /// Whether `origin`, in canonical form, is the home.
    pub(super) fn is_home(&self, origin: &str) -> bool {
        self.home.as_deref() == Some(origin)
    }
}

/// The canonical origin of `scheme://authority`, the one origin step `build` and `respell`
/// share: scheme and host in lower case, an IDN host as
/// punycode, an IPv6 host in brackets, the default port dropped.
pub(super) fn origin_of(scheme_authority: &str) -> Result<String, DavHrefError> {
    let parsed =
        url::Url::parse(&format!("{scheme_authority}/")).map_err(|_| DavHrefError::Authority)?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(DavHrefError::Userinfo);
    }
    // A backslash or a space in the authority would make `url` read a path of its own.
    if parsed.path() != "/" || parsed.host().is_none() {
        return Err(DavHrefError::Authority);
    }
    Ok(parsed.origin().ascii_serialization())
}
