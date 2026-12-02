//! What a request is addressed to, and how the hrefs in its answer are read.
//!
//! A request names either an id of the engine's own, canonical by construction ([`DavHref`]), or a
//! string a server handed over and the adapter follows once without keeping it (a discovery step,
//! a redirect, a principal, a photo URL). The two are different types so a stored id can never be
//! sent in a spelling of its own and an issued string can never become an id without passing
//! through [`DavHref`].

use engine_core::dav_href::{DavHref, HrefContext};

use crate::{error::CalDavError, href::resolve_reference};

/// The target of a read.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Target<'a> {
    /// An id of the engine's: sent as it is.
    Href(&'a DavHref),
    /// What a server handed over, to be followed once and never stored.
    Issued(&'a str),
}

impl Target<'_> {
    /// The text that goes on the wire, which the transport resolves against its base.
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Href(href) => href.as_str(),
            Self::Issued(text) => text,
        }
    }
}

impl<'a> From<&'a DavHref> for Target<'a> {
    fn from(href: &'a DavHref) -> Self {
        Self::Href(href)
    }
}

/// Where the hrefs in one answer are read from: the URL of the request that returned them, which
/// they resolve against (RFC 4918 §8.3), and the context that decides which origin is home.
#[derive(Debug, Clone)]
pub(crate) struct HrefReader {
    at: String,
    cx: HrefContext,
}

impl HrefReader {
    /// A reader for an answer to a request at `at`, absolute where the transport has an origin.
    pub(crate) fn new(at: String, cx: HrefContext) -> Self {
        Self { at, cx }
    }

    /// The canonical href of the member `raw` names, or `None` when it names none: a collection,
    /// or an href that cannot be read.
    pub(crate) fn member(&self, raw: &str) -> Option<DavHref> {
        DavHref::member(&self.resolve(raw).ok()?, &self.cx).ok()
    }

    /// The canonical href of the collection `raw` names, or `None` for an href that cannot be
    /// read.
    pub(crate) fn collection(&self, raw: &str) -> Option<DavHref> {
        DavHref::collection(&self.resolve(raw).ok()?, &self.cx).ok()
    }

    /// `raw` resolved against the request that returned it.
    pub(crate) fn resolve(&self, raw: &str) -> Result<String, CalDavError> {
        resolve_reference(&self.at, raw)
    }
}
