//! What a failed exchange says about a request that changes something: that the change was not
//! made, or that it may have been.

use crate::error::CalDavError;

impl CalDavError {
    /// What this error means as the end of a `PUT` or `DELETE`: [`Unconfirmed`](Self::Unconfirmed)
    /// where the write may have been applied, and itself where it was not.
    ///
    /// It may have been applied when the request may have reached the server and the exchange
    /// then failed, a reply that never came included, and on a status that can follow a request
    /// carried out ([`engine_http::may_follow_acceptance`]). Two of those are refusals by their
    /// definition: `501`, the server does not do what was asked (RFC 9110 §15.6.2), and `507`, it
    /// cannot store the representation (RFC 4918 §11.5). So is every other status, and a connect
    /// or handshake that never completed sent nothing.
    #[must_use]
    pub(crate) fn after_write(self) -> Self {
        let unknown = match &self {
            Self::Transport(err) => err.may_have_been_received(),
            Self::Status { status, .. } => {
                engine_http::may_follow_acceptance(*status) && !matches!(status, 501 | 507)
            }
            Self::Xml(_)
            | Self::Ical(_)
            | Self::Protocol(_)
            | Self::Incomplete(_)
            | Self::NotStored(_)
            | Self::UnsupportedAuthentication(_)
            | Self::Credential(_)
            | Self::Unconfirmed(_) => false,
        };
        if unknown {
            Self::Unconfirmed(Box::new(self))
        } else {
            self
        }
    }

    /// What the status of an import's `PUT` means: as [`after_write`](Self::after_write) for a
    /// gateway's `502` and `504`, and itself for every other server error, which stays retryable.
    /// Nothing is lost by repeating it: the `PUT` only creates, at a name derived from the `UID`,
    /// so the next attempt either stores the object or finds the one this attempt stored.
    #[cfg(feature = "import")]
    #[must_use]
    pub(crate) fn after_import(self) -> Self {
        match self {
            Self::Status { status, .. } if !engine_http::gateway_without_answer(status) => self,
            other => other.after_write(),
        }
    }

    /// [`after_write`](Self::after_write) for a `method` that writes: a free/busy `POST` asks and
    /// applies nothing, so a lost answer is not an unconfirmed write.
    #[must_use]
    pub(crate) fn after_write_of(self, method: crate::transport::DavMethod) -> Self {
        if method == crate::transport::DavMethod::Post {
            self
        } else {
            self.after_write()
        }
    }
}
