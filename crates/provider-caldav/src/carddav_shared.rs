//! Address books in a store the credential may open besides its own (`engine_provider::shared`):
//! listing the principals whose address-book home it may read, and binding to one.
//!
//! Split from [`crate::carddav`], the adapter, which sits near the size limit. The listing is
//! the one `crate::shared` runs for calendars, asked about address-book homes instead; binding
//! starts discovery at the store's principal, and **only** there.

use engine_provider::{ConnectObserver, ProviderError, ProviderResult, SharedAccount};

use crate::{
    carddav::CardDavProvider,
    carddav_ops::{AddressBookHome, principal_props, property},
    discovery::{follow, trusted_start},
    error::CalDavError,
    shared::{Holding, list},
    transport::DavExecutor,
};

impl CardDavProvider {
    /// Builds a provider bound to the shared store whose principal is `principal`
    /// (`CardDavConfig::with_shared_account`), binding `address_book` in that store's home.
    pub(crate) async fn bound_to(
        executor: Box<dyn DavExecutor>,
        principal: &str,
        address_book: &str,
        observer: &dyn ConnectObserver,
    ) -> Result<Self, CalDavError> {
        let home = discover_shared_home(executor.as_ref(), principal, observer).await?;
        Self::over_home(executor, home, address_book, observer).await
    }
}

/// Discovers the address-book home of the shared store whose principal is `principal`.
///
/// The principal is asked directly. Its `addressbook-home-set` is the store's home; the
/// `current-user-principal` the same answer carries is the credential's own, kept so the bound
/// provider can still list the stores the credential reaches.
///
/// Unlike a connect to the credential's own home, nothing falls back to the
/// `current-user-principal`: that is the credential's home, and binding it as the store would
/// file the store's contacts in the credential's own book.
///
/// # Errors
///
/// Returns [`CalDavError`] on a transport/HTTP failure, a principal on an origin the credential
/// may not go to, or one that names no address-book home: a share since withdrawn fails the
/// connect, not every call after it.
pub(crate) async fn discover_shared_home(
    executor: &dyn DavExecutor,
    principal: &str,
    observer: &dyn ConnectObserver,
) -> Result<AddressBookHome, CalDavError> {
    let start = trusted_start(executor, principal)?;
    let (answer, at) = principal_props(executor, &start, observer).await?;
    let home = property(&answer, "addressbook-home-set").ok_or_else(|| {
        CalDavError::protocol(
            "the shared principal names no addressbook-home-set; the credential may have lost \
             access",
        )
    })?;
    Ok(AddressBookHome {
        href: follow(executor, &at, &home)?,
        principal: property(&answer, "current-user-principal")
            .and_then(|user| follow(executor, &at, &user).ok()),
    })
}

/// The other principals whose address books the credential may read, found from the
/// credential's own principal `user`: the same answer whichever store the provider asking is
/// bound to.
///
/// # Errors
///
/// `InvalidState` when discovery named no principal to start from; otherwise as [`list`]: a
/// transport failure, or a server error other than a refusal.
pub(crate) async fn list_shared(
    executor: &dyn DavExecutor,
    user: Option<&str>,
) -> ProviderResult<Vec<SharedAccount>> {
    let Some(user) = user else {
        return Err(ProviderError::invalid_state(
            "the server named no principal to look for shared address books from",
        ));
    };
    Ok(list(executor, user, Holding::AddressBooks).await?)
}

#[cfg(test)]
#[path = "carddav_shared_tests.rs"]
mod tests;
