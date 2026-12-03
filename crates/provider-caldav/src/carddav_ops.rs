//! CardDAV discovery, multistatus normalization, and small wire helpers.

use std::collections::BTreeSet;

use engine_core::{
    contact::{AddressBook, ContactCard, ContactDraft, ContactFieldSet, ContactSourceClass},
    dav_href::{DavHref, HrefContext},
    ids::{AddressBookId, ContactId, Uid},
    sync::SyncUpdate,
    version::{ETag, RevisionTokens},
};
use engine_provider::{ConnectObserver, ConnectStep, ProviderResult};

use crate::{
    ctag_sync::{CtagSync, Members, ctag_sync},
    dav::{DavResponse, MultiStatus},
    dav_ids::{DavAddressBookId, DavContactId, listed_key, removed_key},
    discovery::{authenticate_before_reading, follow, trusted_start},
    error::CalDavError,
    href::{digest_name, redirect_href},
    multiget::Multigets,
    request::{
        ADDRESS_BOOK_LIST_PROPFIND, ADDRESS_BOOK_PRINCIPAL_PROPFIND, address_book_sync_report,
        addressbook_multiget_as_stored,
    },
    sync_pages::sync_report,
    target::Target,
    transport::{DavExecutor, DavMethod},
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

pub(crate) async fn principal_props(
    executor: &dyn DavExecutor,
    href: &str,
    observer: &dyn ConnectObserver,
) -> Result<(MultiStatus, String), CalDavError> {
    let mut href = href.to_owned();
    for _ in 0..4 {
        let response = executor
            .send(
                DavMethod::Propfind,
                Target::Issued(&href),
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
        let multistatus = response.into_listing(&executor.reader(&Target::Issued(&href)))?;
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
    let response = executor.send_options(Target::Issued(home)).await?;
    let mut classes: Vec<String> = response
        .dav_classes()
        .into_iter()
        .map(str::to_owned)
        .collect();
    classes.sort();
    classes.dedup();
    Ok(classes)
}

pub(crate) fn property(status: &MultiStatus, name: &str) -> Option<String> {
    status
        .responses
        .iter()
        .find_map(|response| response.props.get(name).map(str::to_owned))
}

pub(crate) async fn list_address_books(
    executor: &dyn DavExecutor,
    home: &str,
) -> Result<Vec<AddressBook>, CalDavError> {
    let target = Target::Issued(home);
    let status = executor
        .send(
            DavMethod::Propfind,
            target,
            "1",
            ADDRESS_BOOK_LIST_PROPFIND.into(),
        )
        .await?
        .into_listing(&executor.reader(&target))?;
    status
        .responses
        .iter()
        .filter(|response| response.props.is_address_book())
        .map(address_book)
        .collect()
}

pub(crate) fn address_book(response: &DavResponse) -> Result<AddressBook, CalDavError> {
    let href = response
        .collection()
        .ok_or_else(|| CalDavError::protocol("an address book is listed under no readable href"))?;
    let id = AddressBookId::from(DavAddressBookId::from(href.clone()));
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
    collection: &DavHref,
    token: &str,
) -> Result<MultiStatus, CalDavError> {
    sync_report(executor, collection, token, address_book_sync_report).await
}

pub(crate) async fn fallback_contact_sync(
    executor: &dyn DavExecutor,
    multigets: &Multigets,
    book: &DavAddressBookId,
    writable: bool,
    cursor: Option<&engine_core::sync::SyncState>,
) -> Result<engine_provider::ScopeSync<ContactCard>, CalDavError> {
    let sync = ctag_sync(
        executor,
        multigets,
        book.href(),
        cursor,
        Members::Propfind,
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
    book: &DavAddressBookId,
    writable: bool,
    snapshot: bool,
) -> SyncUpdate<ContactCard> {
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let mut present = BTreeSet::new();
    let mut stored = BTreeSet::new();
    for response in &report.responses {
        if response.is_removed() {
            removed.extend(response.listed.iter().filter_map(removed_key));
            continue;
        }
        // The address book's own entry is not a card.
        if response.is_entry_of(book.href()) {
            continue;
        }
        // The `present` set is derived from what the server *listed*, not from what
        // parsed. A snapshot's `present` is the store's "everything that exists
        // server-side", so anything missing from it is deleted locally — deriving it
        // from successfully-parsed cards would turn one unreadable vCard (or one
        // response the server sent without `address-data`) into silent data loss.
        present.extend(response.listed.iter().filter_map(listed_key));
        if let Some(card) = normalize_response(response, book, writable) {
            // One row per id: a report that lists a card under two raw spellings keeps the first.
            if stored.insert(card.id.key().clone()) {
                changed.push(card);
            }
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
    book: &DavAddressBookId,
    writable: bool,
) -> Option<ContactCard> {
    let raw = response.props.get("address-data")?;
    let id = ContactId::from(DavContactId::from(response.member()?.clone()));
    let mut card = engine_vcard::parse(raw, id, AddressBookId::from(book.clone())).ok()?;
    card.is_writable = writable;
    if let Some(etag) = response.props.get("getetag") {
        card.revisions = RevisionTokens::from_etag(ETag::new(etag));
    }
    Some(card)
}

/// The address book `value` names: an href the listing gave it, or a name inside `home`.
pub(crate) fn bind_collection(
    home: &str,
    value: &str,
    cx: &HrefContext,
) -> Result<DavAddressBookId, CalDavError> {
    let raw = if value.starts_with('/') || value.contains("://") {
        value.to_owned()
    } else {
        format!("{}/{}", home.trim_end_matches('/'), value.trim_matches('/'))
    };
    DavHref::collection(&raw, cx)
        .map(DavAddressBookId::from)
        .map_err(|_| CalDavError::protocol("the address book is not a collection's href"))
}

/// A new card's `UID`, and the bytes its resource name is minted from (`DavHref::mint`).
///
/// A card with a `UID` is named by it, the rule every create and import uses. RFC 6352 §5.1 says
/// "vCard components in an address book collection MUST have a UID property value", so a draft
/// without one gets [`engine_provider::content_uid_of`], minted from the whole draft, and the
/// resource is named by the same SHA-256 ([`digest_name`]). The same draft therefore always mints
/// the same `UID` and name, so a retried create meets its own earlier write (`If-None-Match: *`);
/// a draft differing anywhere, even in a field the vCard leaves out, mints others. The mint is a
/// fallback, not an identity, and stable only within one engine version
/// ([`engine_provider::ContentUid`]): a host that has one sets the card's `uid`.
pub(crate) fn new_card(draft: &ContactDraft) -> (Uid, Vec<u8>) {
    if let Some(uid) = &draft.card.uid {
        return (uid.clone(), uid.as_str().as_bytes().to_vec());
    }
    let minted = engine_provider::content_uid_of(draft);
    (
        minted.uid().clone(),
        digest_name(minted.digest()).into_bytes(),
    )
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

/// Every field: a create writes the card whole and a patch rewrites any field
/// (`engine_vcard::written_fields`).
pub(crate) fn supported_fields() -> ContactFieldSet {
    engine_vcard::written_fields()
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

#[cfg(test)]
#[path = "contact_uid_tests.rs"]
mod uid_tests;
