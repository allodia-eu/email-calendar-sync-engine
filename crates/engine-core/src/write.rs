//! The write (outbox) contract.
//!
//! Every UI-visible write is a durable [`PendingOp`] before any provider side
//! effect (`north-star.md` Write Contract). The pure data shapes live here; the
//! async outbox worker and the store's fenced claim/resolve live in
//! `engine-store`/`engine-sync`.
//!
//! Invariants this contract encodes:
//!
//! - **Idempotent enqueue** — each op carries an [`IdempotencyKey`]; re-enqueuing the same key
//!   returns the existing [`PendingOpId`] rather than duplicating.
//! - **Dependencies** — an op may `depends_on` earlier ops, so offline create-then-edit flows order
//!   correctly; a [`CreationId`] stands in for a provider id that is not yet known.
//! - **Serialized resources** — ops sharing a [`ResourceKey`] are not run concurrently.
//! - **Ambiguous sends never blind-retry** — an ambiguous outcome enters
//!   [`PendingOutcome::NeedsConfirmation`], distinct from a plain failure.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{error::FailureClass, ids::ProviderKey, sync::SearchDomain, time::Duration};

#[path = "write_state_edit.rs"]
mod state_edit;

pub use state_edit::StateEdit;

/// Defines a non-empty string newtype used by the write contract.
macro_rules! nonempty_str {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(Box<str>);

        impl $name {
            #[doc = concat!("Creates a [`", stringify!($name), "`].")]
            ///
            /// # Errors
            ///
            /// Returns [`WriteKeyError`] if the value is empty.
            pub fn new(value: impl Into<String>) -> Result<Self, WriteKeyError> {
                let value = value.into();
                if value.is_empty() {
                    return Err(WriteKeyError);
                }
                Ok(Self(value.into_boxed_str()))
            }

            #[doc = "Returns the value as a string slice."]
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl ::core::convert::TryFrom<String> for $name {
            type Error = WriteKeyError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl ::core::convert::From<$name> for String {
            fn from(value: $name) -> Self {
                value.0.into()
            }
        }
    };
}

/// Error returned when a write-contract key is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("write key must not be empty")]
pub struct WriteKeyError;

nonempty_str! {
    /// A client-supplied key that makes enqueuing idempotent: re-enqueuing the
    /// same key returns the existing [`PendingOpId`].
    IdempotencyKey
}

nonempty_str! {
    /// Identifies the provider resource an op targets; ops sharing one are
    /// serialized so writes to the same resource never race.
    ResourceKey
}

/// What a message's [`ResourceKey`] starts with, before its provider key.
const MESSAGE_RESOURCE: &str = "mail:";

impl ResourceKey {
    /// The resource every write to the stored message `key` shares.
    #[must_use]
    pub fn of_message(key: &ProviderKey) -> Self {
        Self(format!("{MESSAGE_RESOURCE}{}", key.as_str()).into())
    }

    /// The provider key of the message this names ([`of_message`](Self::of_message)), if it is one.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.as_str().strip_prefix(MESSAGE_RESOURCE)
    }
}

nonempty_str! {
    /// A client-minted local id standing in for a provider id that is not yet
    /// known, used to wire up offline create-then-edit dependency chains until
    /// the create resolves (JMAP creation-id concept, RFC 8620 §5.3).
    CreationId
}

/// A store-assigned id for a durable pending operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PendingOpId(u64);

impl PendingOpId {
    /// Wraps a store-assigned id value.
    #[must_use]
    pub fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw id value.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

/// Which write an op's `payload` describes.
///
/// The payload itself is an untagged serialization of a provider-layer request type, and
/// this contract sits below that layer, so the envelope carries the discriminator instead.
/// Without it a stored row cannot be dispatched: `resource_key` collides across verbs (a
/// mail edit and a report both serialize on `mail:{key}`, and every calendar verb on
/// `event:{uid}`) and the idempotency key is caller-minted for all but a submission.
///
/// One variant per outbox driver. A row written before the store recorded a kind has
/// none, which is why the store reads it back as `Option`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PendingOpKind {
    /// Submitting a message for delivery.
    MailSubmit,
    /// Mutating a stored message: keywords, a move, or a permanent delete.
    MailEdit,
    /// Reporting a message as junk, not junk, or phishing.
    MailReport,
    /// Storing a draft on the server, replacing the copy it supersedes.
    MailDraftPut,
    /// Removing a stored draft: discarded, or sent and now stale.
    MailDraftDelete,
    /// Changing an account's folder tree: creating, renaming, moving, trashing or deleting
    /// a folder.
    MailboxEdit,
    /// Changing an account's list of labels: creating, renaming, recolouring or deleting one.
    MailLabelEdit,
    /// Creating an event.
    CalendarCreate,
    /// Applying an edit to a stored event.
    CalendarPatch,
    /// Replacing an event's whole document.
    CalendarDocument,
    /// Answering an invitation.
    CalendarRsvp,
    /// Deleting an event.
    CalendarDelete,
    /// Creating a contact card.
    ContactCreate,
    /// Applying an edit to a stored contact card.
    ContactPatch,
    /// Deleting a contact card.
    ContactDelete,
}

impl PendingOpKind {
    /// Every kind, for a caller that has to handle all of them.
    ///
    /// Hand-maintained, and the store's `kind_to_text` is the exhaustive match that makes
    /// a new variant impossible to forget: adding one there is a compile error, and the
    /// round-trip test over this list is what then catches a missing decode arm, which no
    /// compiler sees because decoding matches strings.
    pub const ALL: [Self; 15] = [
        Self::MailSubmit,
        Self::MailEdit,
        Self::MailReport,
        Self::MailDraftPut,
        Self::MailDraftDelete,
        Self::MailboxEdit,
        Self::MailLabelEdit,
        Self::CalendarCreate,
        Self::CalendarPatch,
        Self::CalendarDocument,
        Self::CalendarRsvp,
        Self::CalendarDelete,
        Self::ContactCreate,
        Self::ContactPatch,
        Self::ContactDelete,
    ];

    /// The domain this op writes to, so forgetting a domain withdraws its queued writes and
    /// only those.
    #[must_use]
    pub fn domain(self) -> SearchDomain {
        match self {
            Self::MailSubmit
            | Self::MailEdit
            | Self::MailReport
            | Self::MailDraftPut
            | Self::MailDraftDelete
            | Self::MailboxEdit
            | Self::MailLabelEdit => SearchDomain::Mail,
            Self::CalendarCreate
            | Self::CalendarPatch
            | Self::CalendarDocument
            | Self::CalendarRsvp
            | Self::CalendarDelete => SearchDomain::Calendar,
            Self::ContactCreate | Self::ContactPatch | Self::ContactDelete => {
                SearchDomain::Contacts
            }
        }
    }
}

/// A durable pending write operation.
///
/// The `payload` shape (create draft, set keywords, move, submit, RSVP, …) is
/// defined by the outbox/provider layer; this contract fixes the envelope that
/// the store reasons about. Does not implement `Eq`: payloads are arbitrary JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingOp {
    /// Makes enqueuing idempotent.
    pub idempotency_key: IdempotencyKey,
    /// Which write [`payload`](Self::payload) describes, so a drainer can dispatch it.
    pub kind: PendingOpKind,
    /// Earlier ops that must reach terminal success before this one runs.
    pub depends_on: Vec<PendingOpId>,
    /// The resource this op serializes on.
    pub resource_key: ResourceKey,
    /// The operation description, interpreted by the outbox/provider layer.
    pub payload: Value,
    /// The state change this op makes, which the store shows from the moment it is queued
    /// until the server confirms it or refuses it for good ([`StateEdit`]). `None` for every
    /// op whose effect the store learns only from the server. Serialized under its earlier
    /// name, so an op queued before the rename reads back with it.
    #[serde(default, rename = "keyword_edit")]
    pub state_edit: Option<StateEdit>,
}

impl PendingOp {
    /// Creates a pending op with no dependencies.
    #[must_use]
    pub fn new(
        idempotency_key: IdempotencyKey,
        kind: PendingOpKind,
        resource_key: ResourceKey,
        payload: Value,
    ) -> Self {
        Self {
            idempotency_key,
            kind,
            depends_on: Vec::new(),
            resource_key,
            payload,
            state_edit: None,
        }
    }

    /// The same op, showing `edit` in the store while it is queued.
    #[must_use]
    pub fn with_state_edit(mut self, edit: StateEdit) -> Self {
        self.state_edit = Some(edit);
        self
    }
}

/// The result of attempting a pending operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PendingOutcome {
    /// The op succeeded and the provider assigned this key (resolving any
    /// creation id).
    Succeeded {
        /// The provider key now backing the created/updated object.
        provider_key: ProviderKey,
    },
    /// The op failed; classified for retry/resync decisions.
    Failed {
        /// Why it failed.
        class: FailureClass,
        /// How long to wait before retrying, if retryable.
        retry_after: Option<Duration>,
    },
    /// The outcome is unknown: the server may have made the write, and no answer says so.
    /// The op is **never** attempted again on its own. A send, and a draft save, is held until
    /// its copy syncs back or the host says what became of it; any other change is let go, and
    /// the next sync shows what the server holds.
    NeedsConfirmation {
        /// Human-facing context for the ambiguity.
        detail: String,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn keys_reject_empty() {
        assert_eq!(IdempotencyKey::new(""), Err(WriteKeyError));
        assert_eq!(ResourceKey::new(""), Err(WriteKeyError));
        assert_eq!(CreationId::new(""), Err(WriteKeyError));
        assert_eq!(IdempotencyKey::new("k1").unwrap().as_str(), "k1");
    }

    #[test]
    fn pending_op_defaults_to_no_dependencies() {
        let op = PendingOp::new(
            IdempotencyKey::new("idem-1").unwrap(),
            PendingOpKind::MailEdit,
            ResourceKey::new("message:m1").unwrap(),
            json!({ "op": "setKeywords", "add": ["$seen"] }),
        );
        assert_eq!(op.depends_on, []);
        let json = serde_json::to_string(&op).unwrap();
        assert_eq!(serde_json::from_str::<PendingOp>(&json).unwrap(), op);
    }

    #[test]
    fn dependencies_order_offline_chains() {
        let create = PendingOpId::new(1);
        let mut edit = PendingOp::new(
            IdempotencyKey::new("idem-2").unwrap(),
            PendingOpKind::MailSubmit,
            ResourceKey::new("draft:#local-1").unwrap(),
            json!({ "op": "update" }),
        );
        edit.depends_on.push(create);
        assert_eq!(edit.depends_on, vec![create]);
    }

    #[test]
    fn a_kind_names_the_driver_that_wrote_the_payload() {
        // The payload is untagged, so the kind is the only thing that says which
        // request type to deserialize it as. It must survive the store round trip.
        for kind in PendingOpKind::ALL {
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(serde_json::from_str::<PendingOpKind>(&json).unwrap(), kind);
        }
        // Two verbs that share a resource key are still told apart by the kind.
        assert_ne!(PendingOpKind::MailEdit, PendingOpKind::MailReport);
    }

    #[test]
    fn every_kind_belongs_to_the_domain_it_writes() {
        use crate::sync::SearchDomain::{Calendar, Contacts, Mail};
        for kind in PendingOpKind::ALL {
            let name = format!("{kind:?}");
            let expected = if name.starts_with("Mail") {
                Mail
            } else if name.starts_with("Calendar") {
                Calendar
            } else {
                Contacts
            };
            assert_eq!(kind.domain(), expected, "{kind:?}");
        }
    }

    #[test]
    fn outcomes_distinguish_failure_from_ambiguity() {
        let succeeded = PendingOutcome::Succeeded {
            provider_key: ProviderKey::new("server-id").unwrap(),
        };
        let failed = PendingOutcome::Failed {
            class: FailureClass::RateLimited,
            retry_after: Some("PT30S".parse().unwrap()),
        };
        let ambiguous = PendingOutcome::NeedsConfirmation {
            detail: "post-DATA timeout".into(),
        };
        for outcome in [&succeeded, &failed, &ambiguous] {
            let json = serde_json::to_string(outcome).unwrap();
            assert_eq!(
                &serde_json::from_str::<PendingOutcome>(&json).unwrap(),
                outcome
            );
        }
        assert_ne!(failed, ambiguous);
    }
}
