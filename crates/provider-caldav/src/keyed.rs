//! Keeping a request to a canonical href honest: what a `404` to a keyed write means, and what a
//! read does when its target is not found.
//!
//! Every id the adapter sends is canonical (`engine_core::dav_href`), and every server probed
//! takes that spelling. A server that does not would answer a keyed write `404` for an object it
//! lists, and a `DELETE` would "succeed" with the object still there. So a [`Keyed`] executor
//! wraps the live one and checks, for a `DELETE` or a guarded `PUT` that answers `404` or `410`
//! to `T`:
//!
//! 1. the collection is listed once ([`TTL`]), cached, and the answer must be a clean, complete
//!    `207`: any other status, a refused listing or a truncated one makes the write an error;
//! 2. a listing that lacks the member means the object is gone, and the `404` stands;
//! 3. a listing with a member whose canonical id is `T` means the server did not take the spelling.
//!    A write that carried a guard is sent once more, to the spelling the member was listed under,
//!    with `If-Match` set to the ETag the listing gave. A write with no guard is an error, never
//!    repeated: it cannot tell the object it meant from one another client has created since;
//! 4. a second `404` is an error.
//!
//! A read (`GET`, or a `PROPFIND` of one member) that answers `404` or `400` is asked again, at
//! most twice, in the strict and then the literal spelling ([`crate::spelling`]). A read changes
//! nothing, so the ladder hides nothing.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use engine_core::dav_href::{DavHref, HrefContext};
use engine_provider::{HttpVersion, TlsVersion};

use crate::{
    dav_ids::collection_of,
    delete_guard::opaque,
    error::CalDavError,
    request::MEMBER_ETAGS_PROPFIND,
    response::HttpResponse,
    spelling,
    target::Target,
    transport::{DavExecutor, DavMethod, Precondition, WriteRequest, WriteTarget},
};

/// How long a collection's listing is trusted: long enough that a sweep of deletes costs one
/// listing, short enough that a member another client has since created is not missed. A write
/// of this adapter's own that lands drops the listing at once.
const TTL: Duration = Duration::from_secs(10);

/// One listed member: the spelling the server listed it under, and its ETag.
#[derive(Debug, Clone)]
struct Member {
    listed: String,
    etag: Option<String>,
}

/// A collection's listing, as of `at`.
struct Listing {
    at: Instant,
    members: HashMap<DavHref, Member>,
}

/// An executor that verifies a `404` to a keyed write and climbs the read ladder.
pub(crate) struct Keyed {
    inner: Box<dyn DavExecutor>,
    listings: Mutex<HashMap<DavHref, Listing>>,
    ttl: Duration,
}

impl Keyed {
    /// Wraps `inner`.
    pub(crate) fn new(inner: Box<dyn DavExecutor>) -> Self {
        Self {
            inner,
            listings: Mutex::new(HashMap::new()),
            ttl: TTL,
        }
    }

    /// Whether `request` is a write whose `404` is verified: a `DELETE`, or a `PUT` that carried
    /// a guard.
    fn is_keyed(request: &WriteRequest) -> bool {
        match request.method {
            DavMethod::Delete => true,
            DavMethod::Put => matches!(
                request.precondition,
                Precondition::IfMatch(_) | Precondition::IfScheduleTagMatch(_)
            ),
            _ => false,
        }
    }

    /// The members of `collection`, listed now or within [`TTL`].
    async fn members(&self, collection: &DavHref) -> Result<HashMap<DavHref, Member>, CalDavError> {
        {
            let listings = self.listings.lock().expect("listings lock");
            if let Some(listing) = listings.get(collection)
                && listing.at.elapsed() < self.ttl
            {
                return Ok(listing.members.clone());
            }
        }
        let target = Target::Href(collection);
        let listed = self
            .inner
            .send(
                DavMethod::Propfind,
                target,
                "1",
                MEMBER_ETAGS_PROPFIND.to_owned(),
            )
            .await?
            .into_listing(&self.inner.reader(&target))?;
        // A short listing would read as "gone" for every member it lacks.
        listed.ensure_complete(collection)?;
        let mut members = HashMap::new();
        for response in &listed.responses {
            let Some(member) = response.member() else {
                continue;
            };
            let Some(first) = response.listed.first() else {
                continue;
            };
            members.entry(member.clone()).or_insert_with(|| Member {
                listed: first.resolved.clone().unwrap_or_else(|| first.raw.clone()),
                etag: response.props.get("getetag").map(str::to_owned),
            });
        }
        self.listings.lock().expect("listings lock").insert(
            collection.clone(),
            Listing {
                at: Instant::now(),
                members: members.clone(),
            },
        );
        Ok(members)
    }

    fn forget(&self, request: &WriteRequest) {
        if let WriteTarget::Href(href) = &request.href
            && let Some(collection) = collection_of(href, &self.inner.href_context())
        {
            self.listings
                .lock()
                .expect("listings lock")
                .remove(&collection);
        }
    }

    /// The answer to `request`, which was answered `404` or `410` as `refused`.
    async fn verified(
        &self,
        request: WriteRequest,
        refused: HttpResponse,
    ) -> Result<HttpResponse, CalDavError> {
        let WriteTarget::Href(href) = &request.href else {
            return Ok(refused);
        };
        let Some(collection) = collection_of(href, &self.inner.href_context()) else {
            return Err(CalDavError::protocol("a keyed write has no collection"));
        };
        let Some(member) = self.members(&collection).await?.remove(href) else {
            // Gone: the answer stands.
            return Ok(refused);
        };
        // The caller's guard is never weakened. An `If-Match` is re-sent only when the listing
        // shows the ETag the caller read, and then with that ETag; a different one means the
        // object changed since, which is the `412` the server would have answered, and a listing
        // gone stale can only cause that, never an overwrite. A schedule tag cannot be read off a
        // listing, so that guard goes to the listed href as it is, for the server to hold. An
        // unguarded write cannot tell the object it meant from one created since: a `412` too,
        // the class that says the object has to be read again.
        let precondition = match (&request.precondition, member.etag.as_deref()) {
            (Precondition::IfMatch(held), Some(listed)) if opaque(held) == opaque(listed) => {
                request.precondition.clone()
            }
            (Precondition::IfScheduleTagMatch(_), _) => request.precondition.clone(),
            _ => return Err(CalDavError::status(412, "")),
        };
        let again = self
            .inner
            .send_write(WriteRequest {
                href: WriteTarget::Listed(member.listed),
                precondition,
                ..request.clone()
            })
            .await?;
        self.forget(&request);
        if matches!(again.status, 404 | 410) {
            return Err(CalDavError::status(again.status, again.body).after_write());
        }
        Ok(again)
    }
}

#[async_trait]
impl DavExecutor for Keyed {
    async fn send(
        &self,
        method: DavMethod,
        target: Target<'_>,
        depth: &str,
        body: String,
    ) -> Result<HttpResponse, CalDavError> {
        let response = self.inner.send(method, target, depth, body.clone()).await?;
        let Target::Href(href) = target else {
            return Ok(response);
        };
        let one_member = !href.is_collection()
            && (method == DavMethod::Get || (method == DavMethod::Propfind && depth == "0"));
        if !one_member
            || !matches!(response.status, 400 | 404)
            || crate::throttle::is_concurrency_limit(&response.body)
        {
            return Ok(response);
        }
        for spelling in [spelling::strict(href), spelling::literal(href)] {
            if spelling == href.as_str() {
                continue;
            }
            let retried = self
                .inner
                .send(method, Target::Issued(&spelling), depth, body.clone())
                .await?;
            if !matches!(retried.status, 400 | 404) {
                return Ok(retried);
            }
        }
        Ok(response)
    }

    async fn send_write(&self, request: WriteRequest) -> Result<HttpResponse, CalDavError> {
        let keyed = Self::is_keyed(&request);
        let sent = request.clone();
        let response = self.inner.send_write(request).await?;
        if (200..300).contains(&response.status) {
            self.forget(&sent);
        }
        if keyed && matches!(response.status, 404 | 410) {
            return self.verified(sent, response).await;
        }
        Ok(response)
    }

    fn href_context(&self) -> HrefContext {
        self.inner.href_context()
    }

    fn absolute(&self, href: &str) -> String {
        self.inner.absolute(href)
    }

    fn trust_origin(&self, url: &str) -> Result<(), engine_provider::CredentialFailure> {
        self.inner.trust_origin(url)
    }

    fn sends_credential_to(&self, href: &str) -> bool {
        self.inner.sends_credential_to(href)
    }

    fn authenticate_unasked(&self, href: &str) -> bool {
        self.inner.authenticate_unasked(href)
    }

    fn settle_on(&self, home: &str) -> String {
        self.inner.settle_on(home)
    }

    async fn send_options(&self, target: Target<'_>) -> Result<HttpResponse, CalDavError> {
        self.inner.send_options(target).await
    }

    async fn get_bytes(&self, target: Target<'_>) -> Result<Vec<u8>, CalDavError> {
        self.inner.get_bytes(target).await
    }

    fn http_version(&self) -> Option<HttpVersion> {
        self.inner.http_version()
    }

    fn tls_version(&self) -> Option<TlsVersion> {
        self.inner.tls_version()
    }
}
