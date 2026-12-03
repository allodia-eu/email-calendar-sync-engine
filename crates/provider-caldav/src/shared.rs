//! Finding the calendar homes and address-book homes of other principals that the credential may
//! read: a CalDAV or CardDAV store shared with the user (`engine_provider::shared`).
//!
//! Neither protocol names another principal's home in the user's own `calendar-home-set` or
//! `addressbook-home-set`. Two routes lead to one, both starting at the user's principal
//! ([`DELEGATION_PROPFIND`]):
//!
//! 1. the CalendarServer proxy sets, `calendar-proxy-read-for` and `calendar-proxy-write-for`,
//!    which name the principals that made the user their calendar proxy (SabreDAV and Nextcloud
//!    answer them; Stalwart answers `404`);
//! 2. RFC 3744 §5.8's `principal-collection-set`, a collection a Depth-1 `PROPFIND` lists the
//!    principals of (Stalwart and SabreDAV list it; Nextcloud refuses the listing `405`).
//!
//! Neither says which homes the credential may read. Stalwart's principal collection lists
//! every principal the user holds *any* share from (bob, for his INBOX), and bob's home then
//! answers `403`; SabreDAV's answers bob's home `207` with every property `403` inside. So a
//! principal is offered only when its home lists at least one collection of the domain asked
//! (a calendar holding events, or an address book) that the credential is granted properties on
//! (`provider-caldav/tests/live_sabredav_delegation.rs`,
//! `stalwart-harness/tests/smoke_shared_stores.rs`). Each provider asks for the domain it serves:
//! the CalDAV provider for calendars, the CardDAV provider for address books, so one principal can
//! be listed by both under one handle.
//!
//! The handle is the principal's URL; binding starts discovery there
//! (`discovery::discover_shared_home`, `carddav_ops::discover_shared_home`). Every principal and
//! home followed here goes through the same credential-scope check as discovery ([`follow`]), so
//! the credential never reaches an origin the user did not approve.

use std::collections::BTreeMap;

use engine_core::{
    dav_href::{DavHref, HrefContext},
    ids::SharedAccountId,
    sync::SearchDomain,
};
use engine_provider::{CalendarUserAddresses, SharedAccount, StoreDomains};

use crate::{
    dav::{MultiStatus, Props},
    dav_ids::DavShared,
    discovery::follow,
    error::CalDavError,
    request::{
        ADDRESS_BOOK_LIST_PROPFIND, CALENDAR_LIST_PROPFIND, DELEGATION_PROPFIND,
        PRINCIPAL_DESCRIPTION_PROPFIND,
    },
    target::Target,
    transport::{DavExecutor, DavMethod},
};

/// What a listing looks for in each principal's home: calendars, or address books.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holding {
    /// A calendar home listing a calendar that holds events.
    Calendars,
    /// An address-book home listing an address book.
    AddressBooks,
}

impl Holding {
    /// The principal property naming the home.
    const fn home_set(self) -> &'static str {
        match self {
            Self::Calendars => "calendar-home-set",
            Self::AddressBooks => "addressbook-home-set",
        }
    }

    /// The domain a store found this way offers.
    const fn domain(self) -> SearchDomain {
        match self {
            Self::Calendars => SearchDomain::Calendar,
            Self::AddressBooks => SearchDomain::Contacts,
        }
    }
}

/// The stores whose calendars or address books (`holding`) the credential may read, found from
/// `user_principal`.
///
/// # Errors
///
/// A transport failure, or a server error other than a refusal (`401`, `403`, `404`, `405`), which
/// says nothing about whether a store exists and so fails the listing rather than shortening
/// it.
pub(crate) async fn list(
    exec: &dyn DavExecutor,
    user_principal: &str,
    holding: Holding,
) -> Result<Vec<SharedAccount>, CalDavError> {
    let Some(routes) = propfind(exec, user_principal, "0", DELEGATION_PROPFIND).await? else {
        return Ok(Vec::new());
    };
    let props = routes
        .responses
        .first()
        .map(|response| response.props.clone())
        .unwrap_or_default();

    // Each candidate principal, by canonical href, with the URL it was named by and its
    // description once one is read.
    let mut candidates: BTreeMap<String, (String, Option<Props>)> = BTreeMap::new();
    let mut order = Vec::new();
    let mut add = |url: String, described: Option<Props>| {
        if same_principal(exec, &url, user_principal) {
            return;
        }
        let key = principal_key(exec, &url);
        let entry = candidates.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            (url, None)
        });
        if entry.1.is_none() {
            entry.1 = described;
        }
    };
    for set in ["calendar-proxy-read-for", "calendar-proxy-write-for"] {
        for href in props.hrefs(set).unwrap_or_default() {
            if let Ok(url) = follow(exec, user_principal, href) {
                add(url, None);
            }
        }
    }
    for href in props.hrefs("principal-collection-set").unwrap_or_default() {
        let Ok(collection) = follow(exec, user_principal, href) else {
            continue;
        };
        let Some(listing) =
            propfind(exec, &collection, "1", PRINCIPAL_DESCRIPTION_PROPFIND).await?
        else {
            continue;
        };
        for response in &listing.responses {
            if let Ok(url) = follow(exec, &collection, response.href())
                && !same_principal(exec, &url, &collection)
            {
                add(url, Some(response.props.clone()));
            }
        }
    }

    let mut stores = Vec::new();
    for key in order {
        let Some((principal, described)) = candidates.remove(&key) else {
            continue;
        };
        let described = match described {
            Some(props) => Some(props),
            None => describe(exec, &principal).await?,
        };
        let Some(props) = described else {
            continue;
        };
        let Some(home) = props
            .get(holding.home_set())
            .and_then(|home| follow(exec, &principal, home).ok())
        else {
            continue;
        };
        if reads_a_collection(exec, &home, holding).await? {
            stores.push(project(exec, &principal, &props, holding)?);
        }
    }
    Ok(stores)
}

/// The first address in a principal's `calendar-user-address-set`, if it names one.
pub(crate) fn principal_address(props: &Props) -> Option<String> {
    let set = CalendarUserAddresses::from_uris(
        props
            .hrefs("calendar-user-address-set")
            .unwrap_or_default()
            .iter()
            .map(String::as_str),
    );
    set.addresses().first().cloned()
}

/// Reads one principal's description, or `None` when the credential may not.
pub(crate) async fn describe(
    exec: &dyn DavExecutor,
    principal: &str,
) -> Result<Option<Props>, CalDavError> {
    Ok(
        propfind(exec, principal, "0", PRINCIPAL_DESCRIPTION_PROPFIND)
            .await?
            .and_then(|answer| answer.responses.into_iter().next())
            .map(|response| response.props),
    )
}

/// Whether `home` lists a collection of the kind `holding` names that the credential is granted
/// properties on.
async fn reads_a_collection(
    exec: &dyn DavExecutor,
    home: &str,
    holding: Holding,
) -> Result<bool, CalDavError> {
    let body = match holding {
        Holding::Calendars => CALENDAR_LIST_PROPFIND,
        Holding::AddressBooks => ADDRESS_BOOK_LIST_PROPFIND,
    };
    Ok(propfind(exec, home, "1", body)
        .await?
        .is_some_and(|listing| {
            listing.responses.iter().any(|response| match holding {
                Holding::Calendars => response.props.is_calendar() && response.props.holds_events(),
                Holding::AddressBooks => response.props.is_address_book(),
            })
        }))
}

/// A `PROPFIND`, with a refusal read as "not for this credential": `401`, `403` or `404`, and
/// `405`, which is how Nextcloud refuses to list a principal collection ("Listing members of
/// this collection is disabled"), leaving the proxy sets as its only route.
async fn propfind(
    exec: &dyn DavExecutor,
    href: &str,
    depth: &str,
    body: &str,
) -> Result<Option<MultiStatus>, CalDavError> {
    let response = exec
        .send(
            DavMethod::Propfind,
            Target::Issued(href),
            depth,
            body.to_owned(),
        )
        .await?;
    if matches!(response.status, 401 | 403 | 404 | 405) {
        return Ok(None);
    }
    response.into_multistatus().map(Some)
}

fn project(
    exec: &dyn DavExecutor,
    principal: &str,
    props: &Props,
    holding: Holding,
) -> Result<SharedAccount, CalDavError> {
    // The handle keeps its origin whatever the home's: binding starts discovery there, on a
    // connection that has not settled anywhere yet.
    let handle = DavHref::collection(&exec.absolute(principal), &HrefContext::unbound())
        .map(|href| SharedAccountId::from(DavShared::from(href)))
        .map_err(|_| CalDavError::protocol("a shared principal is not a collection's href"))?;
    let address = principal_address(props);
    let name = props
        .get("displayname")
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| address.clone())
        .unwrap_or_else(|| principal.to_owned());
    let store = SharedAccount::new(handle, name, StoreDomains::of(holding.domain()));
    Ok(match address {
        Some(address) => store.with_address(address),
        None => store,
    })
}

/// The canonical href of the principal `url` names, with the origin it was named on: what two
/// spellings of one principal share. A URL that does not read stands for itself.
pub(crate) fn principal_key(exec: &dyn DavExecutor, url: &str) -> String {
    DavHref::collection(&exec.absolute(url), &HrefContext::unbound())
        .map_or_else(|_| url.to_owned(), |href| href.as_str().to_owned())
}

/// Whether two URLs name the same principal: whatever the spelling of its `@` (Stalwart writes
/// `%40`, SabreDAV a bare `@`) and with or without a trailing slash, as one canonical href.
pub(crate) fn same_principal(exec: &dyn DavExecutor, a: &str, b: &str) -> bool {
    principal_key(exec, a) == principal_key(exec, b)
}

#[cfg(test)]
#[path = "shared_tests.rs"]
mod tests;
