//! Which `UID`s a collection holds, listed once and kept, so an import asks no question per object.
//!
//! An import must not store a second object with a `UID` the collection holds. Stalwart and
//! Nextcloud refuse it (RFC 4791 §5.3.2.1, RFC 6352 §6.3.2.1); SabreDAV stores the duplicate
//! (`docs/spec-deviations.md`, SABREDAV-1), and nothing a server says tells the two apart. Looking
//! the `UID` up per object (`dav_import::holder`) costs a request each, and a server rate-limits
//! requests. So the collection is listed once, with a `sync-collection` that asks for the `UID`
//! alone (RFC 4791 §9.6, RFC 6352 §10.4: a server that honours it sends a few lines, one that does
//! not sends the whole object), and the set is kept: every `UID` the provider stores or finds is
//! added, and an object whose `UID` the set does not hold is stored with no lookup.
//!
//! Where the listing cannot be trusted, the per-object lookup stays: the server refuses the
//! report, truncates it past what the report can continue, answers a member with no data (iCloud
//! answers a `sync-collection` with `getetag` only), or one whose data holds an event with no
//! readable `UID`; each would read as a `UID` nobody holds. That verdict, [`Held::Unknown`], is
//! kept for [`MAX_AGE`] like a listing, so a server that cannot list is asked once, not per object.
//!
//! A `UID` the set holds is checked with one `PROPFIND` on its address before it is answered as
//! already there: the object may have been deleted since the listing, and a dead address must not
//! be recorded as where the event is. A `UID` it does not hold costs nothing but the `PUT`.
//!
//! One slot lives as long as the provider, one per collection imported into, and holds a `UID` and
//! an address per object; each page of the listing is reduced to that as it arrives, never held
//! whole.
//!
//! The race: an object another client adds after the listing is not in the set, and on a server
//! that does not refuse a second `UID` it is stored twice. The per-object lookup has the same race
//! between its `REPORT` and the `PUT` (milliseconds); the set widens it to the listing's age, which
//! is bounded: past [`MAX_AGE`] the collection is listed again. A server that refuses a second
//! `UID` has no race either way, and its refusal is read as before.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};

use engine_core::{dav_href::DavHref, error::FailureClass};
use engine_provider::ProviderResult;
use tokio::time::Instant;

use crate::{
    error::CalDavError,
    import_limits::MAX_AGE,
    request::MEMBER_ETAGS_PROPFIND,
    sync_pages::each_page,
    target::Target,
    transport::{DavExecutor, DavMethod},
};

/// What the set says of a `UID`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// The collection holds it, in the object at this address.
    At(DavHref),
    /// The collection does not hold it.
    Free,
    /// The set cannot say: look it up.
    Unknown,
}

/// The `UID`s of one collection, each with the address of the object holding it; `None` where the
/// collection could not be listed in a way to trust.
type Uids = Option<BTreeMap<String, DavHref>>;

struct Listed {
    at: Instant,
    uids: Uids,
}

/// The listing of each collection, keyed by the collection's address.
#[derive(Default)]
pub(crate) struct Listings {
    kept: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<Option<Listed>>>>>,
    /// Answers every `UID` [`Held::Unknown`], for a test of the per-object lookup.
    #[cfg(test)]
    never: bool,
}

impl core::fmt::Debug for Listings {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("Listings")
    }
}

impl Listings {
    /// A set that never lists, so every `UID` is looked up.
    #[cfg(test)]
    pub(crate) fn never() -> Self {
        Self {
            never: true,
            ..Self::default()
        }
    }

    fn of(&self, collection: &DavHref) -> Arc<tokio::sync::Mutex<Option<Listed>>> {
        let mut all = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(all.entry(collection.as_str().to_owned()).or_default())
    }

    /// What the set says of `uid` in `collection`, listing the collection with `list` first when
    /// it was never listed or the listing is older than [`MAX_AGE`].
    ///
    /// # Errors
    ///
    /// The listing's failure, when it is one the object should be answered with (a throttle, a
    /// refused credential, a server error).
    pub(crate) async fn find<F>(
        &self,
        collection: &DavHref,
        uid: &str,
        list: impl FnOnce() -> F,
    ) -> ProviderResult<Held>
    where
        F: Future<Output = ProviderResult<Uids>>,
    {
        #[cfg(test)]
        if self.never {
            return Ok(Held::Unknown);
        }
        let slot = self.of(collection);
        let mut slot = slot.lock().await;
        if slot.as_ref().is_none_or(|kept| kept.at.elapsed() > MAX_AGE) {
            *slot = Some(Listed {
                at: Instant::now(),
                uids: list().await?,
            });
        }
        Ok(match slot.as_ref().and_then(|kept| kept.uids.as_ref()) {
            None => Held::Unknown,
            Some(uids) => uids.get(uid).map_or(Held::Free, |at| Held::At(at.clone())),
        })
    }

    /// Drops `uid` from the set of `collection`: the object it named is gone.
    pub(crate) async fn forget(&self, collection: &DavHref, uid: &str) {
        let slot = self.of(collection);
        if let Some(Listed {
            uids: Some(uids), ..
        }) = slot.lock().await.as_mut()
        {
            uids.remove(uid);
        }
    }

    /// Adds `uid`, held by the object at `at`, to the set of `collection` if it has one.
    pub(crate) async fn add(&self, collection: &DavHref, uid: &str, at: &DavHref) {
        let slot = self.of(collection);
        if let Some(Listed {
            uids: Some(uids), ..
        }) = slot.lock().await.as_mut()
        {
            uids.insert(uid.to_owned(), at.clone());
        }
    }
}

/// What a listed member's data says of its `UID`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MemberUid {
    /// The `UID` it holds.
    Held(String),
    /// It holds none to conflict with (a task in a calendar, a card without one).
    Nobody,
    /// It holds an event whose `UID` cannot be read: the set cannot say what it holds.
    Unreadable,
}

/// Whether the object at `at` is still there, by a `PROPFIND` for its `getetag`.
///
/// # Errors
///
/// A throttle, a refused credential or a server error, which answer the object.
pub(crate) async fn is_there(exec: &dyn DavExecutor, at: &DavHref) -> ProviderResult<bool> {
    let response = exec
        .send(
            DavMethod::Propfind,
            Target::Href(at),
            "0",
            MEMBER_ETAGS_PROPFIND.to_owned(),
        )
        .await
        .map_err(|err| err.content_free("checking whether an object is still there"))?;
    match response.status {
        200..=299 => Ok(true),
        404 | 410 => Ok(false),
        _ => Err(CalDavError::status(response.status, response.body)
            .with_retry_after(response.retry_after)
            .content_free("checking whether an object is still there")),
    }
}

/// Lists `collection` with the `sync-collection` that `report` builds, reading each member's `UID`
/// from its `data` property with `uid_of`. Each page is reduced to what the set keeps as it
/// arrives.
///
/// `Ok(None)` where the listing is not to be trusted (see the module).
///
/// # Errors
///
/// A throttle, a refused credential or a server error, which answer the object as a failed lookup
/// does.
pub(crate) async fn list_uids(
    exec: &dyn DavExecutor,
    collection: &DavHref,
    report: fn(&str) -> String,
    data: &str,
    uid_of: impl Fn(&str) -> MemberUid,
) -> ProviderResult<Uids> {
    let mut members: BTreeMap<String, (DavHref, String)> = BTreeMap::new();
    let mut trusted = true;
    let listed = each_page(exec, collection, "", report, |page| {
        for response in page.drain(..) {
            let Some(member) = response.member() else {
                continue;
            };
            let key = member.as_str().to_owned();
            if response.status == Some(404) {
                members.remove(&key);
                continue;
            }
            let read = response
                .props
                .get(data)
                .filter(|text| !text.is_empty())
                .map(&uid_of);
            match read {
                Some(MemberUid::Held(uid)) => {
                    members.insert(key, (member.clone(), uid));
                }
                Some(MemberUid::Nobody) => {
                    members.remove(&key);
                }
                Some(MemberUid::Unreadable) | None => trusted = false,
            }
        }
    })
    .await;
    match listed {
        Ok(_) if trusted => {}
        Ok(_) => return Ok(None),
        Err(err) if err.failure_class() == FailureClass::Permanent => return Ok(None),
        Err(err) => return Err(err.content_free("listing the UIDs a collection holds")),
    }
    let mut uids = BTreeMap::new();
    for (at, uid) in members.into_values() {
        uids.entry(uid).or_insert(at);
    }
    Ok(Some(uids))
}
