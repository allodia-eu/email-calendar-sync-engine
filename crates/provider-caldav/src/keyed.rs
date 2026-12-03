//! Keeping a request to a canonical href honest: what a `404` to a keyed write means, and what a
//! read does when its target is not found.
//!
//! Every id the adapter sends is canonical (`engine_core::dav_href`), and every server probed
//! takes that spelling. A server that does not would answer a keyed write `404` for an object it
//! has, and a `DELETE` would "succeed" with the object still there. So a [`Keyed`] executor wraps
//! the live one and checks, for a `DELETE` or a guarded `PUT` that answers `404` or `410` to `T`,
//! by asking for that one member (a Depth 0 `PROPFIND` for its ETag) in each spelling of `T` in
//! turn ([`rungs`]: as sent, lower-case hex, sub-delimiters literal, fully encoded). No listing of
//! the collection is read: a server may cut one short, and a retried `DELETE` whose answer was
//! lost must not end in an error on a big collection.
//!
//! 1. every rung answers `404` or `410`: the object is gone, and the first `404` stands;
//! 2. a rung answers `207`: the server did not take the canonical spelling. A write that carried an
//!    `If-Match` is sent once more, to the spelling that answered, only when the ETag it answered
//!    is the one the caller's guard carries, and with that ETag; a different one is the `412` the
//!    mismatch would have been. A schedule-tag guard goes to that spelling as it is. A write with
//!    no guard is a `412` too, never repeated: it cannot tell the object it meant from one another
//!    client has created since;
//! 3. any other answer (a `5xx`, a throttle, a refusal) is an error;
//! 4. a second `404` is an error.
//!
//! A read (`GET`, or a `PROPFIND` of one member) that answers `404` or `400` is asked again, at
//! most twice, in the strict and then the literal spelling ([`crate::spelling`]). A read changes
//! nothing, so the ladder hides nothing.

use async_trait::async_trait;
use engine_core::dav_href::{DavHref, HrefContext};
use engine_provider::{HttpVersion, TlsVersion};

use crate::{
    delete_guard::opaque,
    error::CalDavError,
    request::MEMBER_ETAGS_PROPFIND,
    response::HttpResponse,
    spelling,
    target::Target,
    transport::{DavExecutor, DavMethod, Precondition, WriteRequest, WriteTarget},
};

/// The spellings a member is asked for in, without repeats: as sent, lower-case hex, sub-delimiters
/// literal, fully encoded.
fn rungs(href: &DavHref) -> Vec<String> {
    let mut rungs: Vec<String> = Vec::new();
    for spelling in [
        href.as_str().to_owned(),
        lower_hex(href.as_str()),
        spelling::literal(href),
        spelling::strict(href),
    ] {
        if !rungs.contains(&spelling) {
            rungs.push(spelling);
        }
    }
    rungs
}

/// `text` with the hex digits of every `%XX` in lower case.
fn lower_hex(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' && at + 2 < bytes.len() {
            out.push('%');
            out.push_str(&text[at + 1..at + 3].to_ascii_lowercase());
            at += 3;
        } else {
            out.push(char::from(bytes[at]));
            at += 1;
        }
    }
    out
}

/// A spelling a server answered a member under. Its field is private to this module, so only the
/// verified `404` can make one: no other site can send a request in a spelling of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed(String);

impl Listed {
    /// The spelling, as it goes on the wire.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl WriteTarget {
    fn listed(spelling: String) -> Self {
        Self::Listed(Listed(spelling))
    }

    /// A listed spelling for a test to send.
    #[cfg(test)]
    pub(crate) fn listed_for_test(spelling: &str) -> Self {
        Self::listed(spelling.to_owned())
    }
}

/// An executor that verifies a `404` to a keyed write and climbs the read ladder.
pub(crate) struct Keyed {
    inner: Box<dyn DavExecutor>,
}

/// A member a rung found: the spelling that answered, and the ETag it gave.
struct Found {
    spelling: String,
    etag: Option<String>,
}

impl Keyed {
    /// Wraps `inner`.
    pub(crate) fn new(inner: Box<dyn DavExecutor>) -> Self {
        Self { inner }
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

    /// The member `href` names, asked for in each spelling until one answers; `None` when every
    /// rung says it is not there.
    async fn find(&self, href: &DavHref) -> Result<Option<Found>, CalDavError> {
        for rung in rungs(href) {
            let target = if rung == href.as_str() {
                Target::Href(href)
            } else {
                Target::Issued(&rung)
            };
            let reader = self.inner.reader(&target);
            let answer = self
                .inner
                .send(
                    DavMethod::Propfind,
                    target,
                    "0",
                    MEMBER_ETAGS_PROPFIND.to_owned(),
                )
                .await?;
            // Not here in this spelling. A `400` past the first spelling is the server refusing
            // that spelling, not an answer about the member.
            if matches!(answer.status, 404 | 410) || (answer.status == 400 && rung != href.as_str())
            {
                continue;
            }
            // Anything but a `207` is not an answer about the member: an error.
            let found = answer.into_listing(&reader)?;
            // A `207` that names nothing, or only says the member is not found, is a `404` too.
            if found
                .responses
                .iter()
                .all(|response| matches!(response.status, Some(404 | 410)))
            {
                continue;
            }
            let etag = found
                .responses
                .iter()
                .find_map(|response| response.props.get("getetag"))
                .map(str::to_owned);
            return Ok(Some(Found {
                spelling: rung,
                etag,
            }));
        }
        Ok(None)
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
        let Some(found) = self.find(href).await? else {
            // Gone: the answer stands.
            return Ok(refused);
        };
        let precondition = match (&request.precondition, found.etag.as_deref()) {
            (Precondition::IfMatch(held), Some(listed)) if opaque(held) == opaque(listed) => {
                request.precondition.clone()
            }
            (Precondition::IfScheduleTagMatch(_), _) => request.precondition.clone(),
            _ => return Err(CalDavError::status(412, "")),
        };
        let again = self
            .inner
            .send_write(WriteRequest {
                href: WriteTarget::listed(found.spelling),
                precondition,
                ..request
            })
            .await?;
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

    fn scope_snapshot(&self) -> Option<crate::credential_scope::ScopeSnapshot> {
        self.inner.scope_snapshot()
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
