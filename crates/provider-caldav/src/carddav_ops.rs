//! CardDAV discovery, multistatus normalization, and small wire helpers.

use std::collections::BTreeSet;

use engine_core::{
    contact::{
        AddressBook, ContactCard, ContactDraft, ContactField, ContactFieldSet, ContactSourceClass,
    },
    ids::{AddressBookId, ContactId, ProviderKey, Uid},
    sync::SyncUpdate,
    version::{ETag, RevisionTokens},
};
use engine_provider::{ConnectObserver, ConnectStep, ProviderResult};

use crate::{
    ctag_sync::{CtagSync, ctag_sync},
    dav::{DavResponse, MultiStatus},
    discovery::{authenticate_before_reading, follow, trusted_start},
    error::CalDavError,
    href::{digest_name, redirect_href, resource_name},
    multiget::{Multigets, same_path},
    request::{
        ADDRESS_BOOK_LIST_PROPFIND, ADDRESS_BOOK_PRINCIPAL_PROPFIND, address_book_sync_report,
        addressbook_multiget_as_stored,
    },
    transport::{DavExecutor, DavMethod},
    vcard,
};

/// What the CardDAV walk settled on: the address-book home, and the principal the server named
/// on the way, which a host stores to start the next connect from (RFC 6764 §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AddressBookHome {
    /// The address-book home, absolute when the transport has an origin.
    pub(crate) href: String,
    /// The `current-user-principal`, when the server named one.
    pub(crate) principal: Option<String>,
}

pub(crate) async fn discover_home(
    executor: &dyn DavExecutor,
    start: &str,
    observer: &dyn ConnectObserver,
) -> Result<AddressBookHome, CalDavError> {
    // The same walk as CalDAV's (`discovery::discover_home`): the start is trusted like any
    // other origin, every href resolves against the request that returned it, and each origin
    // it leads to is trusted on the way.
    let start = trusted_start(executor, start)?;
    let (first, at) = principal_props(executor, &start, observer).await?;
    let named = property(&first, "current-user-principal");
    if let Some(home) = property(&first, "addressbook-home-set") {
        // As in the CalDAV walk, a principal the credential may not go to is dropped once the
        // home is known.
        return Ok(AddressBookHome {
            href: follow(executor, &at, &home)?,
            principal: named.and_then(|principal| follow(executor, &at, &principal).ok()),
        });
    }
    let principal = named
        .map(|principal| follow(executor, &at, &principal))
        .transpose()?
        .ok_or_else(|| CalDavError::protocol("CardDAV principal missing"))?;
    let (from_principal, at) = principal_props(executor, &principal, observer).await?;
    let home = property(&from_principal, "addressbook-home-set")
        .ok_or_else(|| CalDavError::protocol("CardDAV address-book home missing"))?;
    Ok(AddressBookHome {
        href: follow(executor, &at, &home)?,
        principal: Some(principal),
    })
}

async fn principal_props(
    executor: &dyn DavExecutor,
    href: &str,
    observer: &dyn ConnectObserver,
) -> Result<(MultiStatus, String), CalDavError> {
    let mut href = href.to_owned();
    for _ in 0..4 {
        let response = executor
            .send(
                DavMethod::Propfind,
                &href,
                "0",
                ADDRESS_BOOK_PRINCIPAL_PROPFIND.into(),
            )
            .await?;
        if response.is_redirect()
            && let Some(location) = response.location
        {
            // Same rule as the CalDAV walk (`href::redirect_href`): a bare path after
            // an origin change belongs to the new origin, not to the connection base.
            let next = redirect_href(&href, &location)
                .ok_or_else(|| crate::href::redirect_refusal(&href, &location))?;
            observer.step(&ConnectStep::redirected(&href, &next));
            executor.trust_origin(&next)?;
            href = next;
            continue;
        }
        let multistatus = response.into_multistatus()?;
        // As in the CalDAV walk: an anonymous request let through is asked again once, with the
        // credential (RFC 5397 §3).
        if multistatus.names_unauthenticated() && executor.authenticate_unasked(&href) {
            continue;
        }
        return Ok((multistatus, href));
    }
    Err(CalDavError::protocol(
        "too many CardDAV discovery redirects",
    ))
}

/// The RFC 6352 §6.1 compliance class a server advertises when it supports CardDAV.
pub(crate) const ADDRESSBOOK: &str = "addressbook";

/// The compliance classes the address-book home lists in the `DAV:` header of an `OPTIONS`
/// response, sorted so two traces compare.
///
/// Asked of the home rather than the connection's root, because the header belongs to a DAV
/// resource and a site root need not be one. A response without the header, whatever its
/// status, lists nothing: a server may answer `OPTIONS` with a `405`, and failing the connect
/// over it would turn "no address books here" into an error. A transport failure still
/// propagates, like every other discovery step.
///
/// # Errors
///
/// Returns [`CalDavError`] on a transport failure.
pub(crate) async fn advertised_classes(
    executor: &dyn DavExecutor,
    home: &str,
) -> Result<Vec<String>, CalDavError> {
    authenticate_before_reading(executor, home).await;
    let response = executor.send_options(home).await?;
    let mut classes: Vec<String> = response
        .dav_classes()
        .into_iter()
        .map(str::to_owned)
        .collect();
    classes.sort();
    classes.dedup();
    Ok(classes)
}

fn property(status: &MultiStatus, name: &str) -> Option<String> {
    status
        .responses
        .iter()
        .find_map(|response| response.props.get(name).map(str::to_owned))
}

pub(crate) async fn list_address_books(
    executor: &dyn DavExecutor,
    home: &str,
) -> Result<Vec<AddressBook>, CalDavError> {
    let status = executor
        .send(
            DavMethod::Propfind,
            home,
            "1",
            ADDRESS_BOOK_LIST_PROPFIND.into(),
        )
        .await?
        .into_multistatus()?;
    status
        .responses
        .iter()
        .filter(|response| response.props.is_address_book())
        .map(address_book)
        .collect()
}

pub(crate) fn address_book(response: &DavResponse) -> Result<AddressBook, CalDavError> {
    let id = AddressBookId::try_from(response.href())
        .map_err(|error| CalDavError::protocol(error.to_string()))?;
    let mut book = AddressBook::new(
        id,
        response.props.get("displayname").unwrap_or("Address book"),
        ContactSourceClass::Personal,
    );
    book.description = response
        .props
        .get("addressbook-description")
        .map(str::to_owned);
    book.is_writable = response.props.grants_member_writes();
    if let Some(rights) = response.props.privileges() {
        book.rights.extend(rights.iter().cloned());
    }
    Ok(book)
}

pub(crate) async fn contact_report(
    executor: &dyn DavExecutor,
    collection: &str,
    token: &str,
) -> Result<MultiStatus, CalDavError> {
    executor
        .send(
            DavMethod::Report,
            collection,
            "1",
            address_book_sync_report(token),
        )
        .await?
        .into_multistatus()
}

pub(crate) async fn fallback_contact_sync(
    executor: &dyn DavExecutor,
    multigets: &Multigets,
    collection: &str,
    book: &AddressBookId,
    writable: bool,
    cursor: Option<&engine_core::sync::SyncState>,
) -> Result<engine_provider::ScopeSync<ContactCard>, CalDavError> {
    let sync = ctag_sync(
        executor,
        multigets,
        collection,
        cursor,
        "address-data",
        addressbook_multiget_as_stored,
    )
    .await?;
    Ok(match sync {
        CtagSync::Unchanged(next) => {
            engine_provider::ScopeSync::new(SyncUpdate::delta(Vec::new(), Vec::new()), next)
        }
        CtagSync::Changed { members, next } => {
            engine_provider::ScopeSync::new(contact_update(&members, book, writable, true), next)
        }
    })
}

pub(crate) fn contact_update(
    report: &MultiStatus,
    book: &AddressBookId,
    writable: bool,
    snapshot: bool,
) -> SyncUpdate<ContactCard> {
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let mut present = BTreeSet::new();
    for response in &report.responses {
        if response.is_removed() {
            removed.extend(
                response
                    .hrefs
                    .iter()
                    .filter_map(|href| ProviderKey::new(href).ok()),
            );
            continue;
        }
        // The address book's own entry is not a card.
        if same_path(response.href(), book.as_str()) {
            continue;
        }
        // The `present` set is derived from what the server *listed*, not from what
        // parsed. A snapshot's `present` is the store's "everything that exists
        // server-side", so anything missing from it is deleted locally — deriving it
        // from successfully-parsed cards would turn one unreadable vCard (or one
        // response the server sent without `address-data`) into silent data loss.
        present.extend(
            response
                .hrefs
                .iter()
                .filter_map(|href| ProviderKey::new(href).ok()),
        );
        if let Some(card) = normalize_response(response, book, writable) {
            changed.push(card);
        }
    }
    if snapshot {
        SyncUpdate::snapshot(changed, present)
    } else {
        SyncUpdate::delta(changed, crate::sync::without_listed(removed, &present))
    }
}

pub(crate) fn normalize_response(
    response: &DavResponse,
    book: &AddressBookId,
    writable: bool,
) -> Option<ContactCard> {
    let raw = response.props.get("address-data")?;
    let id = ContactId::try_from(response.href()).ok()?;
    let mut card = vcard::parse_vcard(raw, id, book.clone(), writable).ok()?;
    if let Some(etag) = response.props.get("getetag") {
        card.revisions = RevisionTokens::from_etag(ETag::new(etag));
    }
    Some(card)
}

pub(crate) fn bind_collection(home: &str, value: &str) -> Result<AddressBookId, CalDavError> {
    let href = if value.starts_with('/') || value.contains("://") {
        value.to_owned()
    } else {
        format!("{}/{}", home.trim_end_matches('/'), value.trim_matches('/'))
    };
    let href = format!("{}/", href.trim_end_matches('/'));
    AddressBookId::try_from(href.as_str()).map_err(|error| CalDavError::protocol(error.to_string()))
}

/// A new card's `UID`, and the resource name (without `.vcf`) it is stored under.
///
/// A card with a `UID` is named by it ([`resource_name`], the rule every create and import
/// uses). RFC 6352 §5.1 says "vCard components in an address book collection MUST have a UID
/// property value", so a draft without one gets [`engine_provider::content_uid_of`], minted from
/// the whole draft, and the resource is named by the same SHA-256 ([`digest_name`]). The same
/// draft therefore always mints the same `UID` and name, so a retried create meets its own
/// earlier write (`If-None-Match: *`); a draft differing anywhere, even in a field the vCard
/// leaves out, mints others. The mint is a fallback, not an identity, and stable only within one
/// engine version ([`engine_provider::ContentUid`]): a host that has one sets the card's `uid`.
pub(crate) fn new_card(draft: &ContactDraft) -> (Uid, String) {
    if let Some(uid) = &draft.card.uid {
        return (uid.clone(), resource_name(uid.as_str()));
    }
    let minted = engine_provider::content_uid_of(draft);
    (minted.uid().clone(), digest_name(minted.digest()))
}

pub(crate) fn decode_data_uri(value: &str) -> Result<Vec<u8>, CalDavError> {
    let (_, data) = value
        .split_once(',')
        .ok_or_else(|| CalDavError::protocol("malformed vCard data URI"))?;
    decode_base64(data)
}

fn decode_base64(value: &str) -> Result<Vec<u8>, CalDavError> {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut bits = 0_u32;
    let mut count = 0_u8;
    for byte in value.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        if byte == b'=' {
            break;
        }
        let digit = alphabet
            .iter()
            .position(|candidate| *candidate == byte)
            .ok_or_else(|| CalDavError::protocol("invalid vCard photo base64"))?;
        bits = (bits << 6) | u32::try_from(digit).unwrap_or_default();
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(
                u8::try_from(bits >> count)
                    .map_err(|_| CalDavError::protocol("vCard photo base64 overflow"))?,
            );
            bits &= (1_u32 << count).saturating_sub(1);
        }
    }
    Ok(out)
}

pub(crate) fn supported_fields() -> ContactFieldSet {
    ContactFieldSet::from_fields([
        ContactField::Kind,
        ContactField::Name,
        ContactField::Emails,
        ContactField::Phones,
        ContactField::Organizations,
        ContactField::Titles,
        ContactField::Notes,
        ContactField::Urls,
        ContactField::Keywords,
    ])
}

pub(crate) fn require_writable(writable: bool) -> ProviderResult<()> {
    if writable {
        Ok(())
    } else {
        Err(engine_provider::ProviderError::invalid_state(
            "CardDAV address book is read-only",
        ))
    }
}

pub(crate) fn contact_id(value: &str) -> Result<ContactId, CalDavError> {
    ContactId::try_from(value).map_err(|error| CalDavError::protocol(error.to_string()))
}

#[cfg(test)]
#[path = "contact_uid_tests.rs"]
mod uid_tests;
