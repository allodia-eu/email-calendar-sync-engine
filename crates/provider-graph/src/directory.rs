//! Listing a tenant's mailboxes and what kind each is: [`GraphClient::list_mailboxes`].
//!
//! A transfer host's discovery step, under **application** access. The directory's users come
//! from `GET /users` (`User.Read.All`), and each one's kind from
//! `GET /users/{id}/mailboxSettings/userPurpose` (`MailboxSettings.Read`), which a delegated
//! credential cannot read for another user (`graph.md`, "Delegated `mailboxSettings` is
//! self-only").
//!
//! # What a tenant answered (observed 2026-11-30, application token)
//!
//! | Request | Answer | Becomes |
//! |---|---|---|
//! | `/users?$select=…` | `200`, entries whose `mail` may be `null`; `@odata.nextLink` when paged | an entry, or skipped without `mail` |
//! | `userPurpose` | `200`, `value` of `user`, `shared` or `others` | [`MailboxKind::User`], `Shared`, `Others` |
//! | `userPurpose`, a user without an Exchange mailbox | `404`, `MailboxNotEnabledForRESTAPI` | [`MailboxKind::NoMailbox`] |
//!
//! `linked`, `room` and `equipment` are documented values this tenant had none of. Any other
//! value reads as [`MailboxKind::Unknown`]. Every other failure of a kind lookup, a throttle or a
//! refused credential included, ends the listing with its own class: a listing that guessed a
//! kind would be one an operator picks sources from.
//!
//! `/users` is not read as the optional source `contact.rs` treats it as: there a bare `401`
//! means "this account has no directory", while here the directory is what was asked for, so a
//! refusal is an error.

use engine_provider::{ProviderError, ProviderResult};
use futures_util::{StreamExt as _, stream};
use serde_json::Value;

use crate::{
    error::GraphError,
    principal::{MailboxAddress, encode_segment},
    transport::GraphClient,
};

/// The directory read: what a listing shows, and `id` to ask the kind with.
const USERS: &str = "/users?$select=id,mail,displayName,userPrincipalName&$top=999";

/// Kind lookups in flight at once: enough to list a large tenant in reasonable time without
/// asking Exchange for more than it answers concurrently.
const LOOKUPS_IN_FLIGHT: usize = 8;

/// The code Graph gives a user who has no Exchange Online mailbox.
const NOT_ENABLED: &str = "MailboxNotEnabledForRESTAPI";

/// What a directory entry's mailbox is, from Graph's `userPurpose`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MailboxKind {
    /// A person's mailbox (`user`).
    User,
    /// A linked mailbox, one that belongs to a user in another forest (`linked`).
    Linked,
    /// A shared mailbox (`shared`): nobody signs in to it.
    Shared,
    /// A room (`room`).
    Room,
    /// A piece of equipment (`equipment`).
    Equipment,
    /// Another kind of mailbox Graph names (`others`).
    Others,
    /// A directory user with an address but no Exchange Online mailbox, which has nothing to
    /// read.
    NoMailbox,
    /// A kind this adapter does not know (`unknownFutureValue`, or one added since).
    Unknown,
}

impl MailboxKind {
    fn of_purpose(purpose: &str) -> Self {
        match purpose {
            "user" => Self::User,
            "linked" => Self::Linked,
            "shared" => Self::Shared,
            "room" => Self::Room,
            "equipment" => Self::Equipment,
            "others" => Self::Others,
            _ => Self::Unknown,
        }
    }
}

/// One mailbox in a tenant's directory.
///
/// `Debug` shows the display name and the address only where
/// [`engine_core::redact::SHOWS_VALUES`] holds.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DirectoryMailbox {
    /// The mailbox's SMTP address, which [`MailboxPrincipal::user`](crate::MailboxPrincipal::user)
    /// takes to bind a client to it.
    pub address: MailboxAddress,
    /// The directory's display name, when it has one.
    pub display_name: Option<String>,
    /// What kind of mailbox it is.
    pub kind: MailboxKind,
}

impl DirectoryMailbox {
    /// An entry, for a host that builds one (a test double of the directory).
    #[must_use]
    pub fn new(address: MailboxAddress, display_name: Option<String>, kind: MailboxKind) -> Self {
        Self {
            address,
            display_name,
            kind,
        }
    }
}

impl core::fmt::Debug for DirectoryMailbox {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DirectoryMailbox")
            .field("address", &self.address)
            .field(
                "display_name",
                &self
                    .display_name
                    .as_deref()
                    .map(engine_core::redact::Content),
            )
            .field("kind", &self.kind)
            .finish()
    }
}

impl GraphClient {
    /// Lists the tenant's mailboxes, in the directory's order, each with its kind.
    ///
    /// Needs an application token holding `User.Read.All` and `MailboxSettings.Read`. Users
    /// without a usable `mail` address are left out. The client's principal does not matter: the
    /// read is of the whole directory.
    ///
    /// # Errors
    ///
    /// The class of the first failed request: a refused credential or missing permission is
    /// `Authentication`, a throttle `RateLimited`, an outage `Retryable`. A user without an
    /// Exchange mailbox is not a failure ([`MailboxKind::NoMailbox`]).
    pub async fn list_mailboxes(&self) -> ProviderResult<Vec<DirectoryMailbox>> {
        let entries = self.directory_entries().await.map_err(refused)?;
        let listed: Vec<Result<DirectoryMailbox, GraphError>> = stream::iter(entries)
            .map(|entry| async move {
                let kind = self.kind_of(&entry.id).await?;
                Ok(DirectoryMailbox::new(
                    entry.address,
                    entry.display_name,
                    kind,
                ))
            })
            .buffered(LOOKUPS_IN_FLIGHT)
            .collect()
            .await;
        listed
            .into_iter()
            .collect::<Result<_, _>>()
            .map_err(refused)
    }

    /// The directory's users that have an address, across its pages.
    async fn directory_entries(&self) -> Result<Vec<Entry>, GraphError> {
        let mut entries = Vec::new();
        let mut url = self.global_url(USERS);
        loop {
            let page = self.get(&url).await?;
            let users = page
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| GraphError::protocol("user list missing value array"))?;
            entries.extend(users.iter().filter_map(Entry::of));
            match page.get("@odata.nextLink").and_then(Value::as_str) {
                Some(next) => next.clone_into(&mut url),
                None => return Ok(entries),
            }
        }
    }

    async fn kind_of(&self, id: &str) -> Result<MailboxKind, GraphError> {
        let url = self.global_url(&format!(
            "/users/{}/mailboxSettings/userPurpose",
            encode_segment(id)
        ));
        match self.get(&url).await {
            Ok(answer) => Ok(answer
                .get("value")
                .and_then(Value::as_str)
                .map_or(MailboxKind::Unknown, MailboxKind::of_purpose)),
            Err(GraphError::Status {
                status: 404,
                code: Some(code),
                ..
            }) if code == NOT_ENABLED => Ok(MailboxKind::NoMailbox),
            Err(error) => Err(error),
        }
    }
}

/// A `403` is the credential's grant falling short of the route, which consent repairs, so it
/// is `Authentication` as in `crate::shared`; anything else keeps its own class.
fn refused(error: GraphError) -> ProviderError {
    match error {
        GraphError::Status { status: 403, .. } => ProviderError::authentication(
            "this credential's grant does not cover the directory read \
             (User.Read.All and MailboxSettings.Read, application)",
        )
        .with_source(error),
        error => error.into(),
    }
}

/// A directory user worth a kind lookup.
struct Entry {
    id: String,
    address: MailboxAddress,
    display_name: Option<String>,
}

impl Entry {
    /// `None` for a user without an `id` or a usable `mail`.
    fn of(user: &Value) -> Option<Self> {
        let text = |key: &str| user.get(key).and_then(Value::as_str);
        Some(Self {
            id: text("id")?.to_owned(),
            address: MailboxAddress::new(text("mail")?).ok()?,
            display_name: text("displayName")
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
        })
    }
}

#[cfg(test)]
#[path = "directory_tests.rs"]
mod tests;
