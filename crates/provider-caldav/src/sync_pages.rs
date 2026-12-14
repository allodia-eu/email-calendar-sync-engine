//! Reading a `sync-collection` answer whole, across the pages a server cuts it into.
//!
//! A server may stop at a limit and say so: the last `<response>` is the request-URI with
//! `507 Insufficient Storage`, and the multistatus carries a `sync-token` to ask for the rest
//! with (RFC 6578 §3.6). Stalwart does it at 2,000 resources, for a snapshot and a delta alike
//! (`docs/spec-deviations.md`, "Permitted, and easy to get wrong"). The pages together are the
//! answer and the last token is the cursor; the first page alone would tell a snapshot's reader
//! that everything past it is gone. Calendars and address books read through here.

use std::collections::BTreeSet;

use engine_core::{dav_href::DavHref, error::FailureClass};

use crate::{
    ctag_sync::refuses_sync_collection,
    dav::{DavResponse, MultiStatus},
    error::CalDavError,
    target::Target,
    transport::{DavExecutor, DavMethod},
};

impl MultiStatus {
    /// Whether the server stopped listing at a limit: the request-URI's own `<response>` carries
    /// `507 Insufficient Storage` (RFC 6578 §3.6, RFC 4918 §9.2.2). The members before it are
    /// real, and the collection holds more.
    pub(crate) fn is_truncated(&self, request_uri: &DavHref) -> bool {
        self.responses
            .iter()
            .any(|response| response.is_truncation_of(request_uri))
    }

    /// Fails with [`CalDavError::Incomplete`] when the answer is [truncated](Self::is_truncated),
    /// for a request with no way to ask for the rest.
    ///
    /// # Errors
    ///
    /// Returns [`CalDavError::Incomplete`] for a truncated answer.
    pub(crate) fn ensure_complete(&self, request_uri: &DavHref) -> Result<(), CalDavError> {
        if self.is_truncated(request_uri) {
            return Err(CalDavError::incomplete(
                "the server stopped at a limit and the request cannot be continued",
            ));
        }
        Ok(())
    }
}

impl DavResponse {
    /// Whether this is the server's `507` for `request_uri` itself, the mark of a truncated
    /// listing.
    pub(crate) fn is_truncation_of(&self, request_uri: &DavHref) -> bool {
        self.status == Some(507)
            && !self
                .member()
                .is_some_and(|href| href.is_inside(request_uri))
    }
}

/// How many pages one read follows: at Stalwart's 2,000 a page, two million resources. A server
/// still truncating after that is not making progress.
pub(crate) const MAX_PAGES: usize = 1_000;

/// Issues the `sync-collection` REPORT that `report` builds for `token`, and every one that
/// continues it, and returns the pages as one multistatus: each `<response>` in order, without
/// the `507` marks, and the last page's `sync-token`.
///
/// # Errors
///
/// Returns the first request's error as it came, so the caller can tell a server that does not do
/// the report. Returns [`CalDavError::Incomplete`] when a truncated page gives no token to go on
/// with, comes back to a token it already gave, or the pages pass [`MAX_PAGES`]; and when a page
/// after the first has no token, since the cursor would then belong to no page.
pub(crate) async fn sync_report(
    exec: &dyn DavExecutor,
    collection: &DavHref,
    token: &str,
    report: fn(&str) -> String,
) -> Result<MultiStatus, CalDavError> {
    let mut responses = Vec::new();
    let sync_token = each_page(exec, collection, token, report, |page| {
        merge(&mut responses, page);
    })
    .await?;
    Ok(MultiStatus {
        responses,
        sync_token,
    })
}

/// [`sync_report`] that hands each page's `<response>`s (without the `507` marks) to `take` as it
/// arrives, instead of holding them all, and returns the last page's `sync-token`. A caller that
/// keeps only a little of each member never holds the whole answer. A member a later page names
/// again is `take`n again, as `sync_report` merges it.
///
/// # Errors
///
/// As [`sync_report`].
pub(crate) async fn each_page(
    exec: &dyn DavExecutor,
    collection: &DavHref,
    token: &str,
    report: fn(&str) -> String,
    mut take: impl FnMut(&mut Vec<DavResponse>),
) -> Result<Option<String>, CalDavError> {
    let target = Target::Href(collection);
    let reader = exec.reader(&target);
    let mut last_token: Option<String>;
    let mut asked = token.to_owned();
    let mut seen = BTreeSet::from([asked.clone()]);
    for page_number in 0..MAX_PAGES {
        let mut page = exec
            .send(DavMethod::Report, target, "1", report(&asked))
            .await
            .and_then(|response| response.into_listing(&reader))
            .map_err(|err| after_first(err, page_number))?;
        let truncated = page.is_truncated(collection);
        page.responses
            .retain(|response| !response.is_truncation_of(collection));
        take(&mut page.responses);
        last_token = page.sync_token;
        if !truncated {
            return if page_number > 0 && last_token.is_none() {
                Err(CalDavError::incomplete(
                    "a later page carried no sync-token",
                ))
            } else {
                Ok(last_token)
            };
        }
        match &last_token {
            Some(next) if seen.insert(next.clone()) => asked.clone_from(next),
            Some(_) => {
                return Err(CalDavError::incomplete(
                    "the server's continuation came back to a token it had already given",
                ));
            }
            None => {
                return Err(CalDavError::incomplete(
                    "the server stopped at a limit and gave no sync-token to continue with",
                ));
            }
        }
    }
    Err(CalDavError::incomplete("the listing passed the page bound"))
}

/// Adds `page` to `whole`, where an href a later page names replaces what an earlier page said of
/// it: a member listed on one page and deleted before the next is removed, and the reverse. Within
/// one page the server's own entries stand as they are.
fn merge(whole: &mut Vec<DavResponse>, page: &mut Vec<DavResponse>) {
    let named: BTreeSet<&str> = page.iter().flat_map(keys).collect();
    whole.retain(|response| !keys(response).any(|key| named.contains(key)));
    whole.append(page);
}

/// What a response names, by canonical href where it reads and as the server wrote it where it
/// does not, so two spellings of one member meet and an unreadable one still meets itself.
fn keys(response: &DavResponse) -> impl Iterator<Item = &str> {
    response.listed.iter().map(|listed| {
        listed
            .member
            .as_ref()
            .or(listed.collection.as_ref())
            .map_or(listed.raw.as_str(), DavHref::as_str)
    })
}

/// An error on a page after the first. A server that answered the first page does the report, so
/// a refusal here (which the caller would read as "no `sync-collection`" and go on to read the
/// collection through its CTag) means the listing broke off: [`CalDavError::Incomplete`]. A
/// rejected token keeps its class, and so does any other failure (a throttle, a `5xx`).
fn after_first(err: CalDavError, page_number: usize) -> CalDavError {
    if page_number > 0
        && err.failure_class() != FailureClass::NeedsResync
        && refuses_sync_collection(&err, true)
    {
        return CalDavError::incomplete("the server refused a continuation of the listing");
    }
    err
}
