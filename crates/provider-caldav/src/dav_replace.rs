//! Storing an imported object's new version over the copy, for events and cards alike.
//!
//! One `PUT` with `If-Match` on the entity tag the host last saw, sent once. The harness servers
//! answer a stored replacement `204`, and Stalwart leaves the `ETag` out where the bytes are the
//! ones it holds. All three answer a stale tag and a missing object with the same `412`, so the
//! address is asked after one: an object there has changed, none is gone.
//!
//! **A replacement tells nobody only over a copy the server does not schedule.** A server that
//! schedules compares the two versions: a party it scheduled in the stored one and finds
//! `SCHEDULE-AGENT=CLIENT` in the new one is sent a `CANCEL` (RFC 6638 §3.2.1.2; observed on
//! Stalwart). So marking the new object is not enough, and an event's stored copy is read first
//! ([`would_notify`]). The `If-Match` then holds the write to the version that was read.

use engine_core::{
    dav_href::DavHref,
    error::FailureClass,
    ids::Uid,
    version::{ETag, RevisionTokens},
};
use engine_ical::import_object;
use engine_provider::{ProviderError, ProviderResult, import::ReplaceOutcome};

use crate::{
    error::CalDavError,
    response::HttpResponse,
    target::Target,
    transport::{DavExecutor, DavMethod, Precondition, WriteRequest},
    uid_listing::is_there,
};

/// Stores `body` over the object at `href` while it is at `last_seen`.
///
/// # Errors
///
/// A classified [`ProviderError`]: one that requires confirmation where the answer was lost, and
/// otherwise one that says nothing was written, a `last_seen` without an entity tag included.
pub(crate) async fn replace(
    exec: &dyn DavExecutor,
    href: DavHref,
    last_seen: &RevisionTokens,
    content_type: &'static str,
    body: String,
) -> ProviderResult<ReplaceOutcome> {
    let Some(etag) = &last_seen.etag else {
        return Err(ProviderError::invalid_state(
            "replacing an imported object: no ETag of the copy was given to guard the write",
        ));
    };
    let answered = exec
        .send_write(WriteRequest {
            method: DavMethod::Put,
            href: href.clone().into(),
            content_type: Some(content_type),
            precondition: Precondition::IfMatch(etag.as_str().to_owned()),
            body,
        })
        .await
        .and_then(HttpResponse::into_write_etag);
    match answered {
        Ok(etag) => Ok(ReplaceOutcome::Replaced(
            etag.map_or_else(RevisionTokens::none, |etag| {
                RevisionTokens::from_etag(ETag::new(etag))
            }),
        )),
        Err(CalDavError::Status {
            status: 404 | 410, ..
        }) => Ok(ReplaceOutcome::Gone),
        Err(err @ CalDavError::Status { status: 412, .. })
            if err.failure_class() == FailureClass::Conflict =>
        {
            Ok(if is_there(exec, &href).await? {
                ReplaceOutcome::Changed
            } else {
                ReplaceOutcome::Gone
            })
        }
        Err(err) => Err(err.refused_write("replacing an imported object")),
    }
}

/// Why the event at `href` may not be written over, read from the copy: it is
/// [gone](ReplaceOutcome::Gone), or the server schedules one of its parties
/// ([`WouldNotify`](ReplaceOutcome::WouldNotify)), which is every copy an import would have had to
/// mark, or could not read. `None` where storing over it tells nobody.
///
/// # Errors
///
/// A classified [`ProviderError`] when the copy cannot be read, and [`FailureClass::Conflict`]
/// when it is another event than `uid`: SabreDAV and Nextcloud would store the one over the other.
pub(crate) async fn would_notify(
    exec: &dyn DavExecutor,
    href: &DavHref,
    uid: &Uid,
) -> ProviderResult<Option<ReplaceOutcome>> {
    const WHAT: &str = "reading the copy a replacement would store over";
    let response = exec
        .send(DavMethod::Get, Target::Href(href), "0", String::new())
        .await
        .map_err(|err| err.content_free(WHAT))?;
    match response.status {
        200..=299 => {
            let copy = import_object(&response.body).ok();
            // Stalwart stores a `UID`'s `,` and `;` escaped, so escapes are left out of the match.
            let bare = |uid: &Uid| uid.as_str().replace('\\', "");
            if copy
                .as_ref()
                .is_some_and(|held| bare(&held.uid) != bare(uid))
            {
                return Err(ProviderError::conflict(
                    "replacing an imported event: the copy named holds an event with another UID",
                ));
            }
            let silent = copy.is_some_and(|marked| marked.ical.as_str() == response.body);
            Ok((!silent).then_some(ReplaceOutcome::WouldNotify))
        }
        404 | 410 => Ok(Some(ReplaceOutcome::Gone)),
        _ => Err(CalDavError::status(response.status, response.body)
            .with_retry_after(response.retry_after)
            .content_free(WHAT)),
    }
}
