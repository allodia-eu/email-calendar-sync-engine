//! What a guarded create (`PUT` with `If-None-Match: *`) stored, read once for every create: an
//! event's, a card's and an import's.
//!
//! - A `201` names the object created (RFC 9110 §9.3.4). Where it carries a `Location` naming a
//!   member of the same collection, the server named the object itself, and that member is its id:
//!   Google's CardDAV names a card by an id of its own (GOOGLE-4).
//! - Any other `2xx` says the body went onto something that already existed, which the guard admits
//!   only when the server ignored it. Google answers a retried create so, on the address of the
//!   card the first attempt made; Yahoo's CardDAV answers so when it folded the card into another
//!   of the same name and stored nothing (YAHOO-19). The address is read with a `GET` (a `HEAD` is
//!   not taken everywhere): an object there is stored, none is [`CalDavError::NotStored`], and a
//!   read the server refuses leaves the create unconfirmed.

use engine_core::dav_href::DavHref;

use crate::{
    error::CalDavError,
    response::HttpResponse,
    target::Target,
    transport::{DavExecutor, DavMethod},
};

/// A create the server stored.
#[derive(Debug)]
pub(crate) struct Created {
    /// The object's id: the member a `Location` named, or the address the create was sent to.
    pub(crate) at: DavHref,
    /// The entity tag the answer carried.
    pub(crate) etag: Option<String>,
}

/// Reads `response`, the answer to a `PUT` with `If-None-Match: *` sent to `requested`.
///
/// # Errors
///
/// A non-`2xx` answer as [`HttpResponse::into_write_etag`] classifies it; a `2xx` other than `201`
/// whose address then holds nothing is [`CalDavError::NotStored`]; a failed read of that address is
/// its own error, marked unconfirmed, since the create may have landed.
pub(crate) async fn created(
    exec: &dyn DavExecutor,
    requested: &DavHref,
    response: HttpResponse,
) -> Result<Created, CalDavError> {
    let at = response
        .location
        .as_deref()
        .and_then(|location| named_member(exec, requested, location))
        .unwrap_or_else(|| requested.clone());
    let status = response.status;
    let etag = response.into_write_etag()?;
    if status == 201 {
        return Ok(Created { at, etag });
    }
    let unconfirmed = |err| CalDavError::Unconfirmed(Box::new(err));
    for attempt in 0..READS {
        if attempt > 0 {
            tokio::time::sleep(REREAD_AFTER).await;
        }
        let read = exec
            .send(DavMethod::Get, Target::Href(&at), "0", String::new())
            .await
            .map_err(unconfirmed)?;
        match read.status {
            200..=299 => {
                return Ok(Created {
                    at,
                    etag: etag.or(read.etag),
                });
            }
            404 | 410 => {}
            _ => return Err(unconfirmed(CalDavError::status(read.status, read.body))),
        }
    }
    Err(CalDavError::NotStored(status))
}

/// How many times the address is read before an object found at none of them is
/// [`CalDavError::NotStored`]: a server that stores late, or answers a read from a replica that
/// has not caught up, is given a second look.
const READS: usize = 2;

/// The pause before reading the address again.
const REREAD_AFTER: core::time::Duration = core::time::Duration::from_secs(1);

/// The member `location` names, when it is a member of the collection `requested` was sent into
/// (not of one below it).
fn named_member(exec: &dyn DavExecutor, requested: &DavHref, location: &str) -> Option<DavHref> {
    let (parent, _) = requested.as_str().rsplit_once('/')?;
    let collection = DavHref::collection(parent, &exec.href_context()).ok()?;
    exec.reader(&Target::Href(requested))
        .member(location)
        .filter(|member| {
            member.is_inside(&collection)
                && !member.as_str()[collection.as_str().len()..].contains('/')
        })
}

#[cfg(test)]
#[path = "created_tests.rs"]
mod tests;
