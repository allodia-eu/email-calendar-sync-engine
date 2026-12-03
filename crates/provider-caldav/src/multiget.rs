//! Fetching the bodies a `sync-collection` answer left out.
//!
//! RFC 6578 §3.2 lets a server answer a sync with fewer properties than were asked for, and
//! iCloud does so for every member: each changed resource arrives with its `getetag` and without
//! its `calendar-data` or `address-data`. Such a member is fetched again with a multiget
//! (RFC 4791 §7.9, RFC 6352 §8.7), and its answer takes the bodiless one's place, so what follows
//! reads every changed member the same way whichever server sent it.

use std::collections::{HashMap, HashSet};

use engine_core::dav_href::DavHref;
use futures_util::{StreamExt, stream};
use tokio::sync::Semaphore;

use crate::{
    dav::MultiStatus,
    error::CalDavError,
    target::Target,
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
/// makes of a body it cannot read. Each member is asked for once, in the spelling the report listed
/// it under when that is a valid URI and in its canonical spelling otherwise
/// ([`wire_spelling`]), and an answer lands on the member whatever spelling the server answers in
/// (Stalwart answers once per spelling asked).
///
/// # Errors
///
/// Returns [`CalDavError`] when a multiget fails.
pub(crate) async fn fill_bodies(
    exec: &dyn DavExecutor,
    multigets: &Multigets,
    collection: &DavHref,
    report: &mut MultiStatus,
    data: &str,
    multiget: fn(&[String]) -> String,
) -> Result<(), CalDavError> {
    let mut asked = HashSet::new();
    // Each member is asked for once.
    let missing: Vec<String> = report
        .responses
        .iter()
        .filter(|response| {
            !response.is_removed()
                && response.props.get(data).is_none()
                && !response.is_entry_of(collection)
        })
        .filter_map(|response| {
            let member = response.member()?;
            let listed = response.listed.first()?;
            asked
                .insert(member.clone())
                .then(|| wire_spelling(&listed.raw, member))
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    // Only listed entries take a body: a report can name one href as removed and as listed
    // (STALWART-12), and the body belongs on the listed entry whichever comes first.
    let mut slots: HashMap<DavHref, usize> = HashMap::new();
    for (at, response) in report.responses.iter().enumerate() {
        if let Some(member) = response.member().filter(|_| !response.is_removed()) {
            slots.entry(member.clone()).or_insert(at);
        }
    }
    let requests: Vec<_> = missing
        .chunks(BATCH)
        .map(|batch| fetch(exec, multigets, collection, multiget(batch)))
        .collect();
    let mut answers = stream::iter(requests).buffer_unordered(IN_FLIGHT);
    while let Some(fetched) = answers.next().await {
        for found in fetched?.responses {
            if found.is_removed() {
                for listed in &found.listed {
                    if let Some(&at) = listed.member.as_ref().and_then(|href| slots.get(href)) {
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
            if let Some(&at) = found.member().and_then(|href| slots.get(href)) {
                report.responses[at].props = found.props;
            }
        }
    }
    Ok(())
}

/// The href a multiget names a member by: `listed`, the spelling the server listed it under, when
/// that is a valid URI reference, since a server may match a multiget's hrefs by string; and
/// `member`, its canonical spelling, when it is not. Yahoo's CardDAV and iCloud's list names raw
/// (a space, a non-ASCII byte, a stray `%`), and Yahoo answers a multiget naming a stray `%`
/// with `500` (YAHOO-16).
fn wire_spelling(listed: &str, member: &DavHref) -> String {
    if is_uri_reference(listed) {
        listed.to_owned()
    } else {
        member.as_str().to_owned()
    }
}

/// Whether every byte of `text` may stand in a URI reference (RFC 3986 §2): `unreserved`,
/// `reserved`, and `%` followed by two hex digits.
fn is_uri_reference(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(at, &byte)| match byte {
        b'%' => bytes
            .get(at + 1..at + 3)
            .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)),
        _ => byte.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=".contains(&byte),
    })
}

/// One multiget. A named function rather than an `async` closure: a closure over the executor
/// is not `Send` for every lifetime the trait's boxed future would need.
async fn fetch(
    exec: &dyn DavExecutor,
    multigets: &Multigets,
    collection: &DavHref,
    body: String,
) -> Result<MultiStatus, CalDavError> {
    let _permit = multigets
        .0
        .acquire()
        .await
        .expect("the multiget semaphore is never closed");
    let target = Target::Href(collection);
    let answer = exec
        .send(DavMethod::Report, target, "1", body)
        .await?
        .into_listing(&exec.reader(&target))?;
    // A batch holds far fewer hrefs than any limit; one the server cut short would leave members
    // without a body.
    answer.ensure_complete(collection)?;
    Ok(answer)
}

#[cfg(test)]
#[path = "multiget_tests.rs"]
mod tests;
