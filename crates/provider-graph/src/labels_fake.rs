//! A stateful in-memory Graph for the label tests: one master list and items in collections,
//! answering the requests `crate::labels` makes the way a live mailbox does (filtered, paged,
//! `If-Match` honoured), and recording every request.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use engine_core::ids::MailboxId;
use serde_json::{Value, json};

use crate::{
    error::GraphError,
    provider::GraphProvider,
    transport::{GraphClient, GraphTransport},
};

/// Items a filtered page holds, small so that two pages show paging.
const PAGE: usize = 2;

#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub collection: &'static str,
    pub id: String,
    pub categories: Vec<String>,
    pub etag: u32,
}

#[derive(Debug, Default)]
pub(crate) struct State {
    /// `(id, displayName, color)`.
    pub master: Vec<(String, String, String)>,
    pub items: Vec<Item>,
    /// Item ids whose next `PATCH` is answered `412`, after changing the item as another client
    /// would.
    pub stale_once: Vec<String>,
    /// Item ids whose `PATCH` is answered `404`.
    pub vanished: Vec<String>,
    /// Answers `409` to every create, whatever the list holds.
    pub refuse_create: bool,
    /// Leaves the `@odata.etag` out of every item answer.
    pub no_etag: bool,
    /// Collection lists answer this status.
    pub list_status: Option<u16>,
    pub log: Vec<(&'static str, String, Option<Value>)>,
}

#[derive(Clone, Default)]
pub(crate) struct Shared(pub Arc<Mutex<State>>);

impl Shared {
    pub(crate) fn with(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.0.lock().unwrap());
    }

    pub(crate) fn master(&self) -> Vec<(String, String, String)> {
        self.0.lock().unwrap().master.clone()
    }

    pub(crate) fn categories(&self, id: &str) -> Vec<String> {
        let state = self.0.lock().unwrap();
        state
            .items
            .iter()
            .find(|item| item.id == id)
            .unwrap()
            .categories
            .clone()
    }

    pub(crate) fn requests(&self, method: &str) -> Vec<(String, Option<Value>)> {
        let state = self.0.lock().unwrap();
        state
            .log
            .iter()
            .filter(|(m, ..)| *m == method)
            .map(|(_, url, body)| (url.clone(), body.clone()))
            .collect()
    }

    pub(crate) fn request_count(&self) -> usize {
        self.0.lock().unwrap().log.len()
    }
}

pub(crate) fn item(collection: &'static str, id: &str, categories: &[&str]) -> Item {
    Item {
        collection,
        id: id.to_owned(),
        categories: categories.iter().map(|name| (*name).to_owned()).collect(),
        etag: 1,
    }
}

/// A provider over a fake mailbox holding `master` entries and `items`.
pub(crate) fn mailbox(master: &[(&str, &str, &str)], items: Vec<Item>) -> (GraphProvider, Shared) {
    let shared = Shared::default();
    shared.with(|state| {
        state.master = master
            .iter()
            .map(|(id, name, color)| ((*id).to_owned(), (*name).to_owned(), (*color).to_owned()))
            .collect();
        state.items = items;
    });
    let client = GraphClient::with_transport(
        Box::new(Fake(shared.clone())),
        "https://graph.test".to_owned(),
    );
    let provider = GraphProvider::new(client, MailboxId::try_from("inbox").unwrap());
    (provider, shared)
}

struct Fake(Shared);

fn status(code: u16) -> GraphError {
    let name = if code == 404 {
        "ErrorItemNotFound"
    } else {
        "Fake"
    };
    GraphError::status(code, json!({ "error": { "code": name } }).to_string())
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            out.push(u8::from_str_radix(&text[at + 1..at + 3], 16).unwrap());
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// The name in `categories/any(c:c eq 'Name')`, its doubled quotes undone.
fn filtered_name(query: &str) -> Option<String> {
    let filter = decode(
        query
            .split('&')
            .find_map(|part| part.strip_prefix("$filter="))?,
    );
    let literal = filter
        .strip_prefix("categories/any(c:c eq '")?
        .strip_suffix("')")?;
    Some(literal.replace("''", "'"))
}

impl Fake {
    fn answer(
        &self,
        method: &'static str,
        url: &str,
        body: &[u8],
        if_match: Option<&str>,
    ) -> Result<Option<Value>, GraphError> {
        let mut state = self.0.0.lock().unwrap();
        let parsed = (!body.is_empty()).then(|| serde_json::from_slice(body).unwrap());
        state.log.push((method, url.to_owned(), parsed.clone()));
        let rest = url.strip_prefix("https://graph.test/me").unwrap();
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        match (method, path) {
            ("GET", "/outlook/masterCategories") => Ok(Some(json!({ "value": state
                .master
                .iter()
                .map(|(id, name, color)| json!({ "id": id, "displayName": name, "color": color }))
                .collect::<Vec<_>>() }))),
            ("POST", "/outlook/masterCategories") => {
                let body = parsed.unwrap();
                let name = body["displayName"].as_str().unwrap().to_owned();
                if state.refuse_create
                    || state
                        .master
                        .iter()
                        .any(|(_, held, _)| held.eq_ignore_ascii_case(&name))
                {
                    return Err(status(409));
                }
                let id = format!("master-{}", state.master.len() + 100);
                let color = body["color"].as_str().unwrap().to_owned();
                state.master.push((id.clone(), name.clone(), color.clone()));
                Ok(Some(
                    json!({ "id": id, "displayName": name, "color": color }),
                ))
            }
            ("GET", "/calendars" | "/contactFolders") if state.list_status.is_some() => {
                Err(status(state.list_status.unwrap()))
            }
            ("GET", "/calendars") => Ok(Some(json!({ "value": [{ "id": "cal1" }] }))),
            ("GET", "/contactFolders") => Ok(Some(json!({ "value": [{ "id": "f1" }] }))),
            ("GET", "/contactFolders/f1/childFolders") => {
                Ok(Some(json!({ "value": [{ "id": "f2" }] })))
            }
            ("GET", p) if p.ends_with("/childFolders") => Ok(Some(json!({ "value": [] }))),
            _ => Self::collection(&mut state, method, path, query, parsed, if_match),
        }
    }

    fn collection(
        state: &mut State,
        method: &str,
        path: &str,
        query: &str,
        parsed: Option<Value>,
        if_match: Option<&str>,
    ) -> Result<Option<Value>, GraphError> {
        let no_etag = state.no_etag;
        if let Some(id) = path.strip_prefix("/outlook/masterCategories/") {
            let at = state
                .master
                .iter()
                .position(|(held, ..)| held == id)
                .ok_or_else(|| status(404))?;
            if method == "DELETE" {
                state.master.remove(at);
            } else if let Some(color) = parsed.as_ref().and_then(|b| b["color"].as_str()) {
                state.master[at].2 = color.to_owned();
            }
            // A `displayName` in the body is answered `200` and ignored, as Graph does.
            return Ok(Some(json!({})));
        }
        let (collection, id) = match path.rsplit_once('/') {
            Some((collection, id)) if method != "GET" || !query.contains("$filter") => {
                (collection, Some(id))
            }
            _ => (path, None),
        };
        let name = filtered_name(query);
        let known = [
            "/messages",
            "/calendars/cal1/events",
            "/contacts",
            "/contactFolders/f1/contacts",
            "/contactFolders/f2/contacts",
        ];
        match (id, known.iter().find(|k| **k == collection || **k == path)) {
            (None, Some(_)) => {
                let name = name.unwrap();
                let skip: usize = query
                    .split('&')
                    .find_map(|part| part.strip_prefix("$skip="))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let matching: Vec<&Item> = state
                    .items
                    .iter()
                    .filter(|item| item.collection == path)
                    .filter(|item| {
                        item.categories
                            .iter()
                            .any(|c| c.eq_ignore_ascii_case(&name))
                    })
                    .collect();
                let page: Vec<Value> = matching
                    .iter()
                    .skip(skip)
                    .take(PAGE)
                    .map(|item| wire(item, no_etag))
                    .collect();
                let mut doc = json!({ "value": page });
                if skip + PAGE < matching.len() {
                    doc["@odata.nextLink"] = json!(format!(
                        "https://graph.test/me{path}?$filter={}&$skip={}",
                        query
                            .split('&')
                            .find_map(|p| p.strip_prefix("$filter="))
                            .unwrap(),
                        skip + PAGE
                    ));
                }
                Ok(Some(doc))
            }
            (Some(id), Some(_)) => {
                if method == "PATCH" && state.vanished.iter().any(|v| v == id) {
                    return Err(status(404));
                }
                let injected = state.stale_once.iter().position(|s| s == id);
                let at = state
                    .items
                    .iter()
                    .position(|i| i.id == id && i.collection == collection)
                    .ok_or_else(|| status(404))?;
                if method == "GET" {
                    let item = &state.items[at];
                    return Ok(Some(wire(item, no_etag)));
                }
                if let Some(injected) = injected {
                    state.stale_once.remove(injected);
                    state.items[at].etag += 1;
                    state.items[at]
                        .categories
                        .push("Changed elsewhere".to_owned());
                    return Err(status(412));
                }
                let current = format!("W/\"{}\"", state.items[at].etag);
                if if_match.is_some_and(|sent| sent != current) {
                    return Err(status(412));
                }
                let cats = parsed.unwrap()["categories"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c.as_str().unwrap().to_owned())
                    .collect();
                state.items[at].categories = cats;
                state.items[at].etag += 1;
                Ok(Some(json!({})))
            }
            _ => Err(status(404)),
        }
    }
}

#[async_trait]
impl GraphTransport for Fake {
    async fn get(&self, url: &str) -> Result<Value, GraphError> {
        Ok(self.answer("GET", url, &[], None)?.unwrap())
    }

    async fn get_bytes(&self, _url: &str) -> Result<Vec<u8>, GraphError> {
        Err(status(404))
    }

    async fn get_bytes_unauthenticated(&self, _url: &str) -> Result<Vec<u8>, GraphError> {
        Err(status(404))
    }

    async fn post(&self, url: &str, _: &str, body: Vec<u8>) -> Result<Option<Value>, GraphError> {
        self.answer("POST", url, &body, None)
    }

    async fn patch(
        &self,
        url: &str,
        _: &str,
        if_match: Option<&str>,
        body: Vec<u8>,
    ) -> Result<Option<Value>, GraphError> {
        self.answer("PATCH", url, &body, if_match)
    }

    async fn delete(&self, url: &str, _: Option<&str>) -> Result<(), GraphError> {
        self.answer("DELETE", url, &[], None).map(|_| ())
    }
}

fn wire(item: &Item, no_etag: bool) -> Value {
    let mut doc = json!({ "id": item.id, "categories": item.categories });
    if !no_etag {
        doc["@odata.etag"] = json!(format!("W/\"{}\"", item.etag));
    }
    doc
}
