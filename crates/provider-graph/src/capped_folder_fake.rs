//! A folder held in memory, served as Microsoft documents it: a filtered `messages/delta` that ends
//! after [`CAP`] messages without saying so, and a plain `/messages` listing and count.
//!
//! ⚠️ Its delta link reports every later change, to messages the cut answer left out as well.
//! Whether Graph's does is not known, so no test here speaks for that.
//!
//! It answers the request it is sent, not canned pages: the filter's bounds, `$top`, the page size
//! and `$orderby` are read from the URL, and a request without the order is answered in another.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use engine_core::time::UtcDateTime;
use serde_json::{Value, json};

use crate::{error::GraphError, test_support::folder_routes, transport::GraphTransport};

/// Where a delta under a `$filter` ends, scaled down from the 5,000 messages Microsoft documents.
pub(crate) const CAP: usize = 50;

const DELTA: &str = "https://graph.test/me/mailFolders/folder-inbox/messages/delta?";
const NEWEST_FIRST: &str = "&$orderby=receivedDateTime%20desc";

/// How the server orders an answer that was asked for newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Order {
    NewestFirst,
    /// Oldest first, which stands for any order the server likes.
    Any,
}

/// What happens to the folder while a pass reads it.
#[derive(Debug, Clone)]
pub(crate) enum Change {
    Arrives(&'static str, i64),
    Leaves(&'static str),
}

pub(crate) struct Folder {
    /// Each message's id and arrival, in milliseconds since the epoch: Exchange compares the
    /// fraction, and writes whole seconds.
    pub(crate) messages: Vec<(String, i64)>,
    /// Where a delta under a `$filter` ends, [`CAP`] unless a test moves it.
    pub(crate) cap: usize,
    pub(crate) delta_order: Order,
    pub(crate) list_order: Order,
    /// The status every page of the plain listing is refused with, if any.
    pub(crate) fail_lists: Option<u16>,
    /// The same for the count.
    pub(crate) fail_counts: Option<u16>,
    /// The statuses the next requests by the listing's own link (`$skip`) are refused with, one
    /// each.
    pub(crate) link_faults: Vec<u16>,
    /// Destroys the newest message after each page of the plain listing.
    pub(crate) delete_newest_per_list_page: bool,
    /// Happen once, after the first page of a delta, whose next page reports them.
    pub(crate) before_second_round: Vec<Change>,
    /// Happen once, after the delta ended and before the count.
    pub(crate) before_count: Vec<Change>,
    /// Happen once, before the first page of the plain listing.
    pub(crate) before_listing: Vec<Change>,
    /// What the link now in force has to report: arrivals and what was destroyed.
    changes: Vec<Value>,
    /// The delta token in force; a link of an earlier one is answered `410`.
    generation: usize,
    /// What the delta now being paged answers with.
    listing: Vec<(String, i64)>,
    lists: usize,
}

impl Folder {
    pub(crate) fn new(messages: Vec<(String, i64)>) -> Self {
        Self {
            messages,
            cap: CAP,
            delta_order: Order::NewestFirst,
            list_order: Order::NewestFirst,
            fail_lists: None,
            fail_counts: None,
            link_faults: Vec::new(),
            delete_newest_per_list_page: false,
            before_second_round: Vec::new(),
            before_count: Vec::new(),
            before_listing: Vec::new(),
            changes: Vec::new(),
            generation: 0,
            listing: Vec::new(),
            lists: 0,
        }
    }

    pub(crate) fn keys(&self) -> BTreeSet<String> {
        self.messages.iter().map(|(id, _)| id.clone()).collect()
    }

    pub(crate) fn delete(&mut self, id: &str) {
        self.messages.retain(|(held, _)| held != id);
        let removed = json!({ "id": id, "@removed": { "reason": "deleted" } });
        self.changes.push(removed);
    }

    fn apply(&mut self, change: &Change) {
        match change {
            Change::Arrives(id, at) => {
                let message = ((*id).to_owned(), *at);
                self.changes
                    .extend(entries(core::slice::from_ref(&message)));
                self.messages.push(message);
            }
            Change::Leaves(id) => self.delete(id),
        }
    }

    /// Forgets every link handed out so far, and with them what they had to report.
    pub(crate) fn expire(&mut self) {
        self.generation += 1;
        self.changes.clear();
    }

    /// How many pages of the plain listing were asked for.
    pub(crate) fn list_requests(&self) -> usize {
        self.lists
    }

    /// The link a delta ends with.
    pub(crate) fn link(&self) -> String {
        format!("{DELTA}$deltatoken={}", self.generation)
    }

    /// The messages from `since` on and before `before`, newest first where the request asks for
    /// it and the server obeys.
    fn within(&self, url: &str, since: i64, before: i64, order: Order) -> Vec<(String, i64)> {
        let mut found: Vec<_> = (self.messages.iter())
            .filter(|(_, at)| (since..before).contains(at))
            .cloned()
            .collect();
        found.sort_by_key(|(_, at)| *at);
        if order == Order::NewestFirst && url.contains(NEWEST_FIRST) {
            found.reverse();
        }
        found
    }

    fn delta(&mut self, url: &str, size: usize) -> Result<Value, GraphError> {
        if let Some(token) = after(url, "$deltatoken=") {
            if token != self.generation.to_string() {
                let gone = include_str!("../tests/fixtures/error/sync_state_invalid.json");
                return Err(GraphError::status(410, gone.to_owned()));
            }
            let changes = core::mem::take(&mut self.changes);
            return Ok(json!({ "value": changes, "@odata.deltaLink": self.link() }));
        }
        let mut reported = Vec::new();
        let from = if let Some(from) = after(url, "$skiptoken=") {
            for change in core::mem::take(&mut self.before_second_round) {
                self.apply(&change);
                reported.append(&mut self.changes);
            }
            from.parse().unwrap()
        } else {
            self.changes.clear();
            let since = instant(url, "receivedDateTime%20ge%20");
            let order = self.delta_order;
            self.listing = self.within(url, since.unwrap_or(i64::MIN), i64::MAX, order);
            if since.is_some() {
                self.listing.truncate(self.cap);
            }
            0
        };
        let to = (from + size).min(self.listing.len());
        let (link, next) = if to < self.listing.len() {
            ("@odata.nextLink", format!("{DELTA}$skiptoken={to}"))
        } else {
            ("@odata.deltaLink", self.link())
        };
        let mut value = entries(&self.listing[from..to]);
        value.append(&mut reported);
        Ok(json!({ "value": value, link: next }))
    }

    fn list(&mut self, url: &str) -> Result<Value, GraphError> {
        let since = instant(url, "receivedDateTime%20ge%20").unwrap();
        if url.contains("$count=true") {
            if let Some(status) = self.fail_counts {
                return Err(GraphError::status(status, String::new()));
            }
            for change in core::mem::take(&mut self.before_count) {
                self.apply(&change);
            }
            let count = self.within(url, since, i64::MAX, Order::Any);
            let count = count.iter().filter(|(id, _)| is_mail(id)).count();
            return Ok(json!({ "value": [], "@odata.count": count }));
        }
        self.lists += 1;
        if let Some(status) = self.fail_lists {
            return Err(GraphError::status(status, String::new()));
        }
        if url.contains("&$skip=") && !self.link_faults.is_empty() {
            return Err(GraphError::status(
                self.link_faults.remove(0),
                String::new(),
            ));
        }
        for change in core::mem::take(&mut self.before_listing) {
            self.apply(&change);
        }
        let before = instant(url, "receivedDateTime%20lt%20").unwrap_or(i64::MAX);
        let mut found = self.within(url, since, before, self.list_order);
        found.retain(|(id, _)| is_mail(id));
        let (first, skip) = url.split_once("&$skip=").unwrap_or((url, "0"));
        let from = skip.parse::<usize>().unwrap().min(found.len());
        let top: usize = after(url, "$top=").unwrap().parse().unwrap();
        assert!(top <= 1_000, "Graph refuses a larger page");
        let to = (from + top).min(found.len());
        let mut page = json!({ "value": entries(&found[from..to]) });
        if found.len() > to {
            page["@odata.nextLink"] = json!(format!("{first}&$skip={to}"));
        }
        if self.delete_newest_per_list_page {
            let newest = self.messages.iter().max_by_key(|(_, at)| *at).unwrap();
            self.delete(&newest.0.clone());
        }
        Ok(page)
    }
}

fn entries(messages: &[(String, i64)]) -> Vec<Value> {
    (messages.iter())
        .map(|(id, at)| {
            let at = time::OffsetDateTime::from_unix_timestamp(at.div_euclid(1000)).unwrap();
            let (year, month) = (at.year(), at.month().into());
            let at = UtcDateTime::new(year, month, at.day(), at.hour(), at.minute(), at.second());
            let mut entry = json!({
                "id": id,
                "@odata.etag": "e",
                "parentFolderId": "folder-inbox",
                "receivedDateTime": at.unwrap().to_string(),
            });
            if id.starts_with("bad") {
                entry["parentFolderId"] = json!("");
            }
            if id.starts_with("bare") {
                entry["internetMessageId"] = json!("<>");
            } else if is_mail(id) && !id.starts_with("noid") {
                entry["internetMessageId"] = json!(format!("<{id}@example.com>"));
            }
            entry
        })
        .collect()
}

/// Whether `id` is a message; a `bad` one names no folder, so it cannot be read, a `bare` one has
/// an empty `Message-ID`, a `noid` one none. An `item` is a calendar item or a contact: the delta
/// names it, with no `Message-ID`, and the plain listing and the count leave it out.
fn is_mail(id: &str) -> bool {
    !id.starts_with("item")
}

/// What follows `name` in `url`, up to the next parameter or operator.
fn after<'a>(url: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = url.split_once(name)?;
    rest.split(['&', '%']).next()
}

/// The instant after `operator` in the filter of `url`, in milliseconds since the epoch.
fn instant(url: &str, operator: &str) -> Option<i64> {
    let at: UtcDateTime = after(url, operator)?.parse().unwrap();
    let month = at.month().try_into().unwrap();
    let at = time::Date::from_calendar_date(at.year(), month, at.day())
        .unwrap()
        .with_hms(at.hour(), at.minute(), at.second())
        .unwrap();
    Some(at.assume_utc().unix_timestamp() * 1000)
}

/// The transport that serves one [`Folder`], and the folder list of the captured account.
pub(crate) struct Capped(pub(crate) Arc<Mutex<Folder>>);

#[async_trait]
impl GraphTransport for Capped {
    async fn get_with_prefer(&self, url: &str, prefer: Option<&str>) -> Result<Value, GraphError> {
        let size = prefer.and_then(|prefer| prefer.strip_prefix("odata.maxpagesize="));
        let size = size.expect("a delta page asks for its size");
        assert!(url.starts_with(DELTA), "{url}");
        self.0.lock().unwrap().delta(url, size.parse().unwrap())
    }

    async fn get(&self, url: &str) -> Result<Value, GraphError> {
        if url.contains("/mailFolders/folder-inbox/messages?") {
            return self.0.lock().unwrap().list(url);
        }
        if url.contains("/outlook/masterCategories") {
            return Ok(json!({ "value": [] }));
        }
        let mut routes = folder_routes().into_iter();
        match routes.find(|(key, _)| url.contains(key)) {
            Some((_, Ok(doc))) => Ok(doc),
            Some((_, Err((status, body)))) => Err(GraphError::status(status, body.to_string())),
            None => panic!("a request the folder does not serve: {url}"),
        }
    }

    async fn get_bytes(&self, url: &str) -> Result<Vec<u8>, GraphError> {
        panic!("no read of {url}")
    }

    async fn get_bytes_unauthenticated(&self, url: &str) -> Result<Vec<u8>, GraphError> {
        panic!("no read of {url}")
    }

    async fn post(&self, url: &str, _: &str, _: Vec<u8>) -> Result<Option<Value>, GraphError> {
        panic!("no write to {url}")
    }

    async fn patch(
        &self,
        url: &str,
        _: &str,
        _: Option<&str>,
        _: Vec<u8>,
    ) -> Result<Option<Value>, GraphError> {
        panic!("no write to {url}")
    }

    async fn delete(&self, url: &str, _: Option<&str>) -> Result<(), GraphError> {
        panic!("no write to {url}")
    }
}
