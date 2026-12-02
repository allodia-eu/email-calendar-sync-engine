//! Fetching the bodies a `sync-collection` answer left out.
//!
//! RFC 6578 §3.2 lets a server answer a sync with fewer properties than were asked for, and
//! iCloud does so for every member: each changed resource arrives with its `getetag` and without
//! its `calendar-data` or `address-data`. Such a member is fetched again with a multiget
//! (RFC 4791 §7.9, RFC 6352 §8.7), and its answer takes the bodiless one's place, so what follows
//! reads every changed member the same way whichever server sent it.

use std::collections::HashMap;

use futures_util::{StreamExt, stream};
use tokio::sync::Semaphore;

use crate::{
    dav::MultiStatus,
    error::CalDavError,
    transport::{DavExecutor, DavMethod},
};

/// How many members one multiget names: enough that a collection of thousands costs tens of
/// requests on its first sync, few enough that no answer is unreasonably large.
const BATCH: usize = 100;

/// How many multigets are in flight at once, across every collection one provider syncs. They
/// are independent, and each answer is put back by href, so the order they land in does not
/// matter. Sent one after another, a first sync of six thousand iCloud events waited out sixty
/// round trips of most of a second each.
const IN_FLIGHT: usize = 4;

/// The bound on one provider's multigets in flight: [`IN_FLIGHT`], shared by every collection
/// it syncs. The engine syncs several calendars at once, and a bound per collection would let
/// each send its own four.
#[derive(Debug)]
pub(crate) struct Multigets(Semaphore);

impl Default for Multigets {
    fn default() -> Self {
        Self(Semaphore::new(IN_FLIGHT))
    }
}

/// Fetches, with `multiget`, the body of every changed member of `report` that arrived without
/// its `data` property, and puts each answer in place of the member it fetched.
///
/// The collection's own entry is not a member and is left as it is. A member the multiget answers
/// with a `404` was removed after the sync listed it, and becomes a removal. Any other member the
/// multiget does not return with a body is left as it came, which is what the caller already
/// makes of a body it cannot read.
///
/// # Errors
///
/// Returns [`CalDavError`] when a multiget fails.
pub(crate) async fn fill_bodies(
    exec: &dyn DavExecutor,
    multigets: &Multigets,
    collection: &str,
    report: &mut MultiStatus,
    data: &str,
    multiget: fn(&[String]) -> String,
) -> Result<(), CalDavError> {
    let missing: Vec<String> = report
        .responses
        .iter()
        .filter(|response| {
            !response.is_removed()
                && response.props.get(data).is_none()
                && !same_path(response.href(), collection)
        })
        .map(|response| response.href().to_owned())
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    // Only listed entries take a body: a report can name one href as removed and as listed
    // (STALWART-12), and the body belongs on the listed entry whichever comes first.
    let slots: HashMap<String, usize> = report
        .responses
        .iter()
        .enumerate()
        .filter(|(_, response)| !response.is_removed())
        .map(|(at, response)| (path_key(response.href()), at))
        .collect();
    let requests: Vec<_> = missing
        .chunks(BATCH)
        .map(|batch| fetch(exec, multigets, collection, multiget(batch)))
        .collect();
    let mut answers = stream::iter(requests).buffer_unordered(IN_FLIGHT);
    while let Some(fetched) = answers.next().await {
        for found in fetched?.responses {
            if found.is_removed() {
                for href in &found.hrefs {
                    if let Some(&at) = slots.get(&path_key(href)) {
                        report.responses[at].status = Some(404);
                    }
                }
                continue;
            }
            if found.props.get(data).is_none() {
                continue;
            }
            // The member keeps the href the sync named it by, which is the key the store
            // holds it under; a multiget may spell the same resource another way.
            if let Some(&at) = slots.get(&path_key(found.href())) {
                report.responses[at].props = found.props;
            }
        }
    }
    Ok(())
}

/// One multiget. A named function rather than an `async` closure: a closure over the executor
/// is not `Send` for every lifetime the trait's boxed future would need.
async fn fetch(
    exec: &dyn DavExecutor,
    multigets: &Multigets,
    collection: &str,
    body: String,
) -> Result<MultiStatus, CalDavError> {
    let _permit = multigets
        .0
        .acquire()
        .await
        .expect("the multiget semaphore is never closed");
    let answer = exec
        .send(DavMethod::Report, collection, "1", body)
        .await?
        .into_multistatus()?;
    // A batch holds far fewer hrefs than any limit; one the server cut short would leave members
    // without a body.
    answer.ensure_complete(collection)?;
    Ok(answer)
}

/// Whether two hrefs name the same resource: compared by path, since a server may answer with a
/// path where it was asked about an absolute URL, with or without a trailing slash, and spelling
/// `@` as `%40` or the reverse.
pub(crate) fn same_path(a: &str, b: &str) -> bool {
    path_key(a) == path_key(b)
}

/// Whether `href` names something inside `collection`, compared as [`same_path`] does.
pub(crate) fn is_inside(href: &str, collection: &str) -> bool {
    path_key(href)
        .strip_prefix(&path_key(collection))
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The path of `href` without a trailing slash and with its percent-encoding decoded once, the
/// key two spellings of one resource share.
pub(crate) fn path_key(href: &str) -> String {
    let path = path_of(href).trim_end_matches('/');
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| core::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (bytes[at], hex) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                at += 3;
            }
            (byte, _) => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn path_of(href: &str) -> &str {
    match href.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/", |at| &rest[at..]),
        None => href,
    }
}

#[cfg(test)]
#[path = "multiget_tests.rs"]
mod tests;
