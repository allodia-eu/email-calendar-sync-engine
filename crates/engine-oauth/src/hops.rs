//! The URLs discovery goes on to, and what each is held to.

use crate::{DiscoveryError, addresses::names_this_machine, secure_url::secure};

/// The URLs in a document that one the host named led to.
///
/// Held to the rule for every hop, and to one more: only a chain that began on this machine may
/// stay on it. A server elsewhere that names `localhost` is asking for a request from inside.
#[derive(Clone, Copy)]
pub(crate) struct Named {
    from_this_machine: bool,
}

impl Named {
    pub(crate) fn by(url: &url::Url) -> Self {
        Self {
            from_this_machine: names_this_machine(url),
        }
    }

    /// `url` as it was given, once it is one a credential may travel to.
    ///
    /// As given, and not as the parser would write it: serialising adds `/` to an empty path, and
    /// a resource indicator that gains a character is a different string to a server comparing it.
    pub(crate) fn follow(self, url: &str) -> Result<String, DiscoveryError> {
        let parsed = parse_https(url)?;
        if names_this_machine(&parsed) && !self.from_this_machine {
            return Err(DiscoveryError::AddressRefused(url.to_owned()));
        }
        Ok(url.to_owned())
    }

    pub(crate) fn follow_any(self, url: Option<&str>) -> Result<Option<String>, DiscoveryError> {
        url.map(|url| self.follow(url)).transpose()
    }
}

pub(crate) fn parse_https(url: &str) -> Result<url::Url, DiscoveryError> {
    secure(url).map_err(DiscoveryError::InsecureUrl)
}

#[cfg(test)]
#[path = "hops_tests.rs"]
mod tests;
