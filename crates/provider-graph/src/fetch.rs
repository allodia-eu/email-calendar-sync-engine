//! Folder-list and message snapshot/delta fetch + paging for the Graph provider.
//!
//! Two passes read [`listed_page`]:
//! - **snapshot** (`cursor` `None`): the initial `messages/delta` enumeration returns *full*
//!   objects; each becomes a `changed` + `present` entry, and the pass ends at the
//!   `@odata.deltaLink` (the cursor to persist).
//! - **incremental delta** (`cursor` `Some`): a changed entry is normally a *full* object (it
//!   carries `@odata.etag`) and is used directly; a *lightweight* change (e.g. `isRead`) returns an
//!   etag-less *partial*, which is resolved as a **state change** through the narrow
//!   [`MESSAGE_STATE_SELECT`] rather than re-fetched whole. `@removed` tombstones apply inline.
//!   Multi-page passes follow `@odata.nextLink`.

use std::collections::{HashSet, VecDeque};

use engine_core::{
    ids::{MailboxId, MessageId, ProviderKey},
    mail::{MailState, MailStateChange, Mailbox, Message},
    raw::RawMime,
    sync::SyncState,
    time::CalendarDate,
};
use engine_provider::{KeywordName, MessageDetail, PageToken, SyncKind, SyncPage};
use serde_json::Value;

use crate::{
    error::GraphError,
    mail_cursor,
    mail_pass::Asked,
    normalize::{
        FOLDER_EXPAND, MESSAGE_EXPAND, RECORD_ROLES, WELL_KNOWN_ROLES, apply_roles,
        folder_from_json, message_select, well_known_folder_id,
    },
    normalize_state::{MESSAGE_STATE_SELECT, names_only_state, state_from_json},
    readable::{Reading, entry_key},
    transport::GraphClient,
};

/// The cursor of a snapshot page without an `@odata.deltaLink`. The pass takes the last page's, so
/// this is stored when Graph ends a snapshot without a link, and [`delta_link`](crate::delta_link)
/// reads it as no cursor: the next pass is a snapshot again.
const PENDING_CURSOR: &str = "graph-pending";

/// Fetches the account's mail folders as a snapshot, with roles resolved from the
/// well-known aliases (display names are localized, so a role can't be read off
/// them).
pub(crate) async fn folders(client: &GraphClient) -> Result<Vec<Mailbox>, GraphError> {
    let root = well_known_id(client, "msgfolderroot").await?;
    let mut resolved = Vec::with_capacity(WELL_KNOWN_ROLES.len() + RECORD_ROLES.len());
    // A well-known folder the account never provisioned 404s; skip its role rather than
    // failing the whole folder list. A records folder may also be refused to the caller.
    let lookups = (WELL_KNOWN_ROLES
        .iter()
        .map(|known| (known, GraphError::is_not_found as Absent)))
    .chain(
        RECORD_ROLES
            .iter()
            .map(|known| (known, absent_or_withheld as Absent)),
    );
    for ((alias, role), absent) in lookups {
        if let Some(id) = optional_well_known_id(client, alias, absent).await? {
            resolved.push((id, role.clone()));
        }
    }
    let mut mailboxes = folder_tree(client, &root).await?;
    apply_roles(&mut mailboxes, &resolved);
    Ok(mailboxes)
}

/// Every folder in the mailbox, not only the ones the root holds directly.
///
/// `/mailFolders` answers with **one level**. A folder nested under another is reachable
/// only through its parent's `childFolders`, so without the walk a host sees neither the
/// folder nor a single message in it. Each level drains its own `@odata.nextLink` — a page
/// dropped here loses folders, and then their mail, since this set becomes the snapshot's
/// `present` set. A folder is asked for children unless it says it has none, so a mailbox
/// of leaf folders still costs one request. Contact folders list the same way, and
/// `contact::discover_folders` already walks them.
///
/// ⚠️ **`$expand=childFolders` is not a shortcut for this.** It returns **ten** children
/// unless the expand carries a `$top` of its own, offers no `@odata.nextLink` to page past
/// whatever limit it does have, and silently ignores a nested `$expand`. Each of those
/// answers `200` with a short tree, which is the failure this walk exists to prevent.
///
/// A count of children is not a promise of any: `childFolderCount` counts **hidden**
/// folders, which `childFolders` does not return (Conversation History has one), so an
/// empty page here is ordinary.
async fn folder_tree(client: &GraphClient, root: &MailboxId) -> Result<Vec<Mailbox>, GraphError> {
    let mut mailboxes = Vec::new();
    let mut queue =
        VecDeque::from([client.url(&format!("/mailFolders?$top=100&$expand={FOLDER_EXPAND}"))]);
    while let Some(mut url) = queue.pop_front() {
        loop {
            let doc = client.get(&url).await?;
            for folder in value_array(&doc, "mailFolders")? {
                let mailbox = folder_from_json(folder, Some(root))?;
                if folder.get("childFolderCount").and_then(Value::as_u64) != Some(0) {
                    queue.push_back(client.url(&format!(
                        "/mailFolders/{}/childFolders?$top=100&$expand={FOLDER_EXPAND}",
                        mailbox.id.as_str()
                    )));
                }
                mailboxes.push(mailbox);
            }
            match odata_link(&doc, "@odata.nextLink") {
                Some(next) => url = next,
                None => break,
            }
        }
    }
    Ok(mailboxes)
}

/// Resolves a well-known folder alias (`inbox`, `msgfolderroot`, …) to its id.
pub(crate) async fn well_known_id(
    client: &GraphClient,
    alias: &str,
) -> Result<MailboxId, GraphError> {
    let doc = client
        .get(&client.url(&format!("/mailFolders/{alias}?$select=id")))
        .await?;
    well_known_folder_id(&doc)
}

/// Whether a well-known alias's failure means only that the folder is not there for the caller.
type Absent = fn(&GraphError) -> bool;

/// Absent, or there and not the caller's to see (`403 ErrorAccessDenied`). Only for the
/// [`RECORD_ROLES`]: a standard role's `403` is the caller's grant falling short of the
/// mailbox, which the listing reports rather than hides.
fn absent_or_withheld(err: &GraphError) -> bool {
    err.is_not_found()
        || matches!(err, GraphError::Status { status: 403, .. })
        || matches!(err, GraphError::Status { code: Some(code), .. } if code == "ErrorAccessDenied")
}

/// Resolves a well-known alias to its folder id, returning `None` when `absent` says the
/// account has no such folder for the caller and propagating any other failure.
async fn optional_well_known_id(
    client: &GraphClient,
    alias: &str,
    absent: Absent,
) -> Result<Option<MailboxId>, GraphError> {
    match well_known_id(client, alias).await {
        Ok(id) => Ok(Some(id)),
        Err(err) if absent(&err) => Ok(None),
        Err(other) => Err(other),
    }
}

/// Re-fetches one message by id, at the listing's detail (the delta changed-id re-fetch).
async fn message(
    client: &GraphClient,
    id: &MessageId,
    detail: MessageDetail,
) -> Result<Value, GraphError> {
    let select = message_select(detail);
    let url = client.url(&format!(
        "/messages/{}?$select={select}&$expand={MESSAGE_EXPAND}",
        id.as_str()
    ));
    client.get(&url).await
}

/// Fetches one message's raw RFC 822 MIME via the `$value` endpoint — the source the
/// reading view renders. Graph accepts the message id verbatim in the path, exactly as
/// the changed-id re-fetch in [`message`] does.
pub(crate) async fn message_source(
    client: &GraphClient,
    key: &ProviderKey,
) -> Result<RawMime, GraphError> {
    let bytes = client
        .get_bytes(&client.url(&format!("/messages/{}/$value", key.as_str())))
        .await?;
    Ok(RawMime::new(bytes))
}

/// Whether a `$value` answer is a vCard or iCalendar object, not a message: Exchange lists a
/// contact or a calendar item among a mail folder's messages, with no `Message-ID`, and answers
/// the object. A leading UTF-8 byte order mark is skipped and the keywords match in any case
/// (RFC 6350 §3.3, RFC 5545 §3.1). No mail starts `BEGIN:VCARD` or `BEGIN:VCALENDAR`.
pub(crate) fn is_not_mail(source: &[u8]) -> bool {
    let source = source.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(source);
    let source = source.trim_ascii_start();
    [&b"BEGIN:VCARD"[..], b"BEGIN:VCALENDAR"]
        .iter()
        .any(|keyword| {
            source
                .get(..keyword.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(keyword))
        })
}

/// Reads one message's **state** through the narrow `$select` — what an etag-less delta
/// entry costs to resolve, in place of [`message`]'s whole object.
async fn message_state(
    client: &GraphClient,
    key: &ProviderKey,
    names: &[KeywordName],
) -> Result<MailState, GraphError> {
    let select = MESSAGE_STATE_SELECT.join(",");
    let doc = client
        .get(&client.url(&format!("/messages/{}?$select={select}", key.as_str())))
        .await?;
    Ok(state_from_json(&doc, names))
}

/// One page of a folder's delta, and what its [`SyncPage`] does not say.
#[derive(Debug)]
pub(crate) struct ListedPage {
    pub(crate) page: SyncPage<Message>,
    /// The keys of a snapshot's messages that came without an `internetMessageId`, for
    /// [`window::Listed`].
    pub(crate) without_id: Vec<ProviderKey>,
    /// The messages that could not be read
    /// ([`Unreadable::Named`](crate::readable::Unreadable::Named)).
    pub(crate) unreadable: Vec<ProviderKey>,
    /// How many entries the answer held.
    pub(crate) entries: usize,
    /// Whether it named an `@odata.deltaLink`, which Graph documents as the end of a round.
    pub(crate) linked: bool,
}

/// Fetches one page of the messages `asked` for (see the module docs). Its floor (the per-sync
/// window's date floor) windows the **initial** snapshot to messages received on or after that
/// date; later pages follow the server's links, which carry the window. Its `fetch_batch` is the
/// most messages the page is asked for ([`page_size_prefer`]).
///
/// `gone` holds what the pass has removed and not handed on whole since, and the page brings it up
/// to date. A reader that applies page by page holds those messages no more, so one that is named
/// again by a change of its state alone is read whole.
pub(crate) async fn listed_page(
    client: &GraphClient,
    asked: Asked<'_>,
    page: Option<&PageToken>,
    reading: Reading<'_>,
    gone: &mut HashSet<ProviderKey>,
) -> Result<ListedPage, GraphError> {
    let Asked {
        folder,
        cursor,
        floor,
        fetch_batch,
        ..
    } = asked;
    let names = reading.names;
    let kind = if cursor.is_none() {
        SyncKind::Snapshot
    } else {
        SyncKind::Delta
    };
    // `mail_pass` hands on only a cursor taken at its own detail.
    let link = cursor
        .map(|cursor| {
            mail_cursor::link(cursor, reading.detail)
                .ok_or_else(|| GraphError::protocol("a cursor taken at another detail"))
        })
        .transpose()?;
    let doc = client
        .get_with_prefer(
            &page_url(client, folder, link, page, floor, reading.detail),
            Some(&page_size_prefer(fetch_batch)),
        )
        .await?;

    let mut changed = Vec::new();
    let mut patched = Vec::new();
    let mut removed = Vec::new();
    let mut present = Vec::new();
    let mut without_id = Vec::new();
    let mut unreadable = Vec::new();
    let entries = value_array(&doc, "messages delta")?;
    for entry in entries {
        let key = entry_key(entry)?;
        if entry.get("@removed").is_some() {
            unreadable.retain(|named| *named != key);
            gone.insert(key.clone());
            removed.push(key);
            continue;
        }
        // Per the delta-query-messages docs a changed entry is a FULL object — and it
        // is for most edits; a full message resource carries `@odata.etag`. The
        // exception is a *lightweight* property change (notably `isRead` on consumer
        // mailboxes), which returns only the changed property + id and no etag.
        //
        // One that names nothing but state is a state change, and resolving it costs the
        // narrow `$select` rather than the whole message. One that names anything else
        // (importance, a draft's subject) changed content, and is read whole below
        // (`names_only_state`). A **snapshot** never takes this branch: its entries are
        // always full, and a state change carries no key into `present`, so one here would
        // be tombstoned at the end of the pass. Nor does a message in `gone`.
        if kind == SyncKind::Delta
            && entry.get("@odata.etag").is_none()
            && names_only_state(entry)
            && !gone.contains(&key)
        {
            match message_state(client, &key, names).await {
                Ok(state) => {
                    let change = MailStateChange::new(key, state);
                    net::read_into_whole(&mut changed, &change);
                    patched.push(change);
                }
                // Deleted/moved in the race since the delta → skip; a later delta
                // reports the removal, so the pass is not wedged.
                Err(GraphError::Status { status: 404, .. }) => {}
                Err(other) => return Err(other),
            }
            continue;
        }
        let read = if entry.get("@odata.etag").is_some() {
            reading.message(entry, entry)?
        } else {
            let id = MessageId::new(key);
            match message(client, &id, reading.detail).await {
                Ok(full) => reading.message(entry, &full)?,
                Err(GraphError::Status { status: 404, .. }) => continue,
                Err(other) => return Err(other),
            }
        };
        let key = read.as_ref().map_or_else(|key| key, |full| full.id.key());
        gone.remove(key);
        if kind == SyncKind::Snapshot {
            present.push(key.clone());
            // Read from the entry: an empty `<>` is no `Message-ID` to the message, and is one
            // here.
            if entry.get("internetMessageId").is_none_or(Value::is_null) {
                without_id.push(key.clone());
            }
        }
        match read {
            Ok(full) => {
                unreadable.retain(|named| named != full.id.key());
                changed.push(full);
            }
            // An older reading of it would pass for the message as it is.
            Err(key) => {
                changed.retain(|full| *full.id.key() != key);
                unreadable.push(key);
            }
        }
    }

    let next_page = odata_link(&doc, "@odata.nextLink").map(PageToken::new);
    let delta_link = odata_link(&doc, "@odata.deltaLink");
    let (entries, linked) = (entries.len(), delta_link.is_some());
    let next_cursor = match delta_link {
        Some(delta) => mail_cursor::taken(&delta, reading.detail),
        None => cursor
            .cloned()
            .unwrap_or_else(|| SyncState::new(PENDING_CURSOR)),
    };
    let page = SyncPage {
        kind,
        changed,
        patched,
        removed,
        present,
        next_page,
        next_cursor,
        total: None,
    };
    Ok(ListedPage {
        page: net::as_last_named(page, gone),
        without_id,
        unreadable,
        entries,
        linked,
    })
}

/// The page of a pass that removed nothing before it.
#[cfg(test)]
pub(crate) async fn one_page(
    client: &GraphClient,
    folder: &MailboxId,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    floor: Option<CalendarDate>,
    reading: Reading<'_>,
    fetch_batch: usize,
) -> Result<ListedPage, GraphError> {
    let asked = Asked {
        folder,
        cursor,
        floor,
        fetch_batch,
        unreadable: reading.unreadable,
    };
    listed_page(client, asked, page, reading, &mut HashSet::new()).await
}

/// Its messages alone.
#[cfg(test)]
pub(crate) async fn messages_page(
    client: &GraphClient,
    folder: &MailboxId,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    floor: Option<CalendarDate>,
    reading: Reading<'_>,
    fetch_batch: usize,
) -> Result<SyncPage<Message>, GraphError> {
    let listed = one_page(client, folder, cursor, page, floor, reading, fetch_batch).await?;
    Ok(listed.page)
}

/// The most messages one delta page is asked for, and what a `fetch_batch` of `0` asks for.
///
/// Exchange Online's own ceiling, measured: asked for 1,000 it answers 512 a page and says
/// nothing, so a larger value would only claim a size the server never serves (`graph.md`).
pub(crate) const MAX_DELTA_PAGE: usize = 512;

/// The `Prefer` value bounding a delta page at `fetch_batch` messages (`0` is
/// [`MAX_DELTA_PAGE`]).
///
/// Without it Graph answers ten messages a page, on a personal account and on Exchange Online
/// alike, so a folder's first sync is one
/// sequential round trip per ten messages. `$top` is no substitute: consumer delta does not
/// paginate on it (`graph.md`). The value is sent on **every** page, continuations and
/// deltaLinks included, because a header is not carried in the link the server hands back.
fn page_size_prefer(fetch_batch: usize) -> String {
    format!("odata.maxpagesize={}", page_size(fetch_batch))
}

/// The messages a page is asked for at `fetch_batch`.
pub(crate) fn page_size(fetch_batch: usize) -> usize {
    match fetch_batch {
        0 => MAX_DELTA_PAGE,
        n => n.min(MAX_DELTA_PAGE),
    }
}

/// The URL for the next page: a continuation `@odata.nextLink`, else the cursor's
/// `@odata.deltaLink`, else the folder's first `messages/delta` call —
/// which, when `floor` is set, carries a `receivedDateTime` window.
fn page_url(
    client: &GraphClient,
    folder: &MailboxId,
    delta_link: Option<&str>,
    page: Option<&PageToken>,
    floor: Option<CalendarDate>,
    detail: MessageDetail,
) -> String {
    if let Some(page) = page {
        page.as_str().to_owned()
    } else if let Some(link) = delta_link {
        link.to_owned()
    } else {
        let select = message_select(detail);
        let mut path = format!(
            "/mailFolders/{}/messages/delta?$select={select}&$expand={MESSAGE_EXPAND}",
            folder.as_str()
        );
        if let Some(date) = floor {
            // Message delta accepts a `$filter` on `receivedDateTime` on the **initial**
            // request; the returned deltaLink carries the window, so later pages must not
            // re-specify it. The space around `ge` is percent-encoded for a valid query.
            // Without `$orderby` the order is not guaranteed; with it, an answer that was cut
            // (`window`) holds the newest messages.
            path.push_str(&since_filter(date));
            path.push_str(NEWEST_FIRST);
        }
        client.url(&path)
    }
}

/// The `receivedDateTime` lower-bound filter clause for the initial delta, windowing the
/// sync to `date` 00:00:00 UTC (`&$filter=receivedDateTime ge YYYY-MM-DDT00:00:00Z`, with
/// the operator spaces percent-encoded).
fn since_filter(date: CalendarDate) -> String {
    format!("&$filter=receivedDateTime%20ge%20{date}T00:00:00Z")
}

/// The one `$orderby` a message delta takes.
const NEWEST_FIRST: &str = "&$orderby=receivedDateTime%20desc";

/// The `value` array of a Graph collection response, or a protocol error.
fn value_array<'a>(doc: &'a Value, what: &str) -> Result<&'a Vec<Value>, GraphError> {
    doc.get("value")
        .and_then(Value::as_array)
        .ok_or_else(|| GraphError::protocol(format!("{what} response had no value array")))
}

/// An `@odata.*` link field as an owned absolute URL.
fn odata_link(doc: &Value, key: &str) -> Option<String> {
    doc.get(key).and_then(Value::as_str).map(str::to_owned)
}

#[path = "fetch_net.rs"]
mod net;

#[path = "fetch_window.rs"]
pub(crate) mod window;

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "fetch_folders_tests.rs"]
mod folders_tests;

#[cfg(test)]
#[path = "fetch_roles_tests.rs"]
mod roles_tests;

#[cfg(test)]
#[path = "fetch_content_tests.rs"]
mod content_tests;

#[cfg(test)]
#[path = "fetch_page_size_tests.rs"]
mod page_size_tests;

#[cfg(test)]
#[path = "fetch_detail_tests.rs"]
mod detail_tests;

#[cfg(test)]
#[path = "fetch_named_twice_tests.rs"]
mod named_twice_tests;
