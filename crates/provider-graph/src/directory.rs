//! Listing a tenant's mailboxes and what kind each is: [`GraphClient::list_directory_mailboxes`].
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
//! | `userPurpose`, a user without an Exchange mailbox (two guests did) | `404`, `MailboxNotEnabledForRESTAPI` | [`MailboxKind::NoMailbox`] |
//!
//! `linked`, `room` and `equipment` are documented values this tenant had none of. Any other
//! value reads as [`MailboxKind::Unknown`]. Any `404` on a lookup is `NoMailbox`: it also covers a
//! user deleted since the page was read. A `403 ErrorAccessDenied` is [`MailboxKind::NoAccess`]:
//! an application scoped to a group by an application access policy or RBAC for Applications is
//! refused the mailboxes outside it. That answer was not observed (the tenant has no such scope);
//! its test uses the body of a captured `ErrorAccessDenied`. The same code answers a grant that
//! lacks `MailboxSettings.Read`, so a listing in which no lookup succeeded and one was denied
//! (guests answer `404` whatever the grant is, so they do not count) fails as
//! `Authentication`. Trade-off: that setup mistake costs one fast `403` per user before the error
//! (the deploy guide prevents it, and a `$batch` read would cut the cost), where giving up early
//! would fail a tenant that scopes the application to a pilot group. Every other failure of a
//! lookup, a throttle included, ends the listing at once with its own class: a listing that
//! guessed a kind would be one an operator picks sources from.
//!
//! `/users` is not read as the optional source `contact.rs` treats it as: there a bare `401`
//! means "this account has no directory", while here the directory is what was asked for, so a
//! refusal is an error.

use engine_provider::{ProviderError, ProviderResult};
use futures_util::{TryStreamExt as _, stream};
use serde_json::Value;

use crate::{
    error::GraphError,
    principal::{MailboxAddress, encode_segment},
    provider::MAX_CONCURRENT_SOURCE_FETCHES,
    transport::GraphClient,
};

/// The directory read: what a listing shows, and `id` to ask the kind with.
const USERS: &str = "/users?$select=id,mail,displayName&$top=999";

/// Kind lookups the listing keeps in flight. The transport's gate for the account
/// ([`MAX_CONCURRENT_SOURCE_FETCHES`]) is what really bounds them: a higher number would only
/// queue behind it.
const LOOKUPS_IN_FLIGHT: usize = MAX_CONCURRENT_SOURCE_FETCHES;

/// The code of a `403` that scopes the application out of one mailbox.
const ACCESS_DENIED: &str = "ErrorAccessDenied";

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
    /// A directory user with an address but no Exchange Online mailbox (a guest, for one), which
    /// has nothing to read.
    NoMailbox,
    /// A mailbox this application may not read: an access policy scopes it to others. It cannot
    /// be migrated with this credential either.
    NoAccess,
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
    /// read is of the whole directory. The first failure ends the listing: no lookup is started
    /// after it.
    ///
    /// # Errors
    ///
    /// The class of the first failed request: a refused credential or missing permission is
    /// `Authentication` (so is a listing in which none succeeded and one was denied, module docs),
    /// a throttle `RateLimited`, an outage `Retryable`. A user without an Exchange mailbox or
    /// one the application may not read is not a failure ([`MailboxKind::NoMailbox`],
    /// [`MailboxKind::NoAccess`]).
    pub async fn list_directory_mailboxes(&self) -> ProviderResult<Vec<DirectoryMailbox>> {
        let entries = self.directory_entries().await.map_err(refused)?;
        let mut lookups = stream::iter(entries.into_iter().map(Ok::<_, GraphError>))
            .map_ok(|entry| async move {
                let kind = self.kind_of(&entry.id).await?;
                Ok(DirectoryMailbox::new(
                    entry.address,
                    entry.display_name,
                    kind,
                ))
            })
            .try_buffered(LOOKUPS_IN_FLIGHT);
        let mut listed = Vec::new();
        while let Some(mailbox) = lookups.try_next().await.map_err(refused)? {
            listed.push(mailbox);
        }
        // No lookup succeeded and one was denied: the grant falls short, which a scoped tenant
        // never looks like (its group holds a readable mailbox). Guests answer `404` whatever the
        // grant is, so they do not count as a success.
        let read = |m: &DirectoryMailbox| {
            !matches!(m.kind, MailboxKind::NoAccess | MailboxKind::NoMailbox)
        };
        if listed.iter().any(|m| m.kind == MailboxKind::NoAccess) && !listed.iter().any(read) {
            return Err(not_covered());
        }
        Ok(listed)
    }

    /// The directory's users that have an address, across its pages.
    async fn directory_entries(&self) -> Result<Vec<Entry>, GraphError> {
        let users = self
            .all_values(&self.global_url(USERS), "user list")
            .await?;
        Ok(users.iter().filter_map(Entry::of).collect())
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
            Err(GraphError::Status { status: 404, .. }) => Ok(MailboxKind::NoMailbox),
            Err(GraphError::Status {
                status: 403,
                code: Some(code),
                ..
            }) if code == ACCESS_DENIED => Ok(MailboxKind::NoAccess),
            Err(error) => Err(error),
        }
    }
}

/// The grant falls short of the route: consent repairs it.
fn not_covered() -> ProviderError {
    ProviderError::authentication(
        "this credential's grant does not cover the directory read \
         (User.Read.All and MailboxSettings.Read, application)",
    )
}

/// A `403` is the credential's grant falling short of the route, which consent repairs, so it
/// is `Authentication` as in `crate::shared`; anything else keeps its own class.
fn refused(error: GraphError) -> ProviderError {
    match error {
        GraphError::Status { status: 403, .. } => not_covered().with_source(error),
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
