//! Label-list, message page/history-delta fetch + paging, and raw-source fetch for the Gmail
//! provider. Which pages a pass asks for, and in what order, is `crate::pass`.
//!
//! Gmail's sync is **account-global** (`historyId`), not per-folder like Graph, so there
//! are two shapes rather than one unified delta:
//!
//! - **A listed page** ([`listed_page`]): `users.messages.list` enumerates `{id, threadId}` refs
//!   (paginated by `pageToken`, optionally windowed by a `q: after:<epoch>` floor); each id is
//!   fetched full (`messages.get?format=metadata`, [`MAX_CONCURRENT_GETS`] at a time) and
//!   normalized. A backfill fetches the window this way, a page a pass at a time.
//! - **Delta** ([`delta_page`], `cursor` `Some`): `users.history.list?startHistoryId=…` returns
//!   `messagesAdded`/`labelsAdded`/`labelsRemoved` (whose message objects are *partials* — id +
//!   labelIds only) and `messagesDeleted`. Deleted ids tombstone. A partial's `labelIds` is the
//!   message's **resulting** label set, and in Gmail that set is the whole of a message's mutable
//!   state — its keywords *and* its filing — so any label change (a mark-read, a star, an archive,
//!   which in Gmail is a label change like any other) is already answered by the page and becomes a
//!   state change costing no further request. Only `messagesAdded` is re-fetched full, because
//!   nothing in a history record carries a subject, a sender or a body. A `404` (the
//!   `startHistoryId` aged out of the window) becomes [`GoogleError::HistoryExpired`] → the pass
//!   backfills the window again.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    ids::ProviderKey,
    mail::{MailState, MailStateChange, Mailbox, Message},
    raw::RawMime,
    sync::SyncState,
    time::CalendarDate,
};
use engine_provider::{KeywordName, PageToken, SyncKind, SyncPage};
use futures_util::{StreamExt, stream};
use serde_json::Value;

use crate::{
    base64url,
    error::GoogleError,
    json::{opt_str, req_str},
    named_labels::NamedLabels,
    normalize::{
        METADATA_HEADERS, all_mail_mailbox, keywords_from_labels, label_from_json, memberships_of,
        message_from_json, nest_labels,
    },
    transport::{GoogleClient, encode_query_value},
    window_listing::Listing,
};

/// The Gmail user-scoped API root (`/gmail/v1/users/me`).
pub(crate) const USERS_ME: &str = "/gmail/v1/users/me";

/// How many `messages.get` calls a page keeps in flight.
///
/// `messages.list` returns only `{id, threadId}`, so every message costs its own request and
/// a page drained one at a time is as many round trips deep as it has messages — Gmail is the
/// only adapter here whose list endpoint has no companion batch-get to hide that behind, and
/// the per-request cost is Google's own service latency rather than the network's, so a fast
/// link does not shorten it.
///
/// Gmail answers `429` past **50 concurrent requests per mailbox** whatever the quota allows.
/// Measured against a live account, 20 is the widest window that stays clean: 30 draws the
/// occasional throttle and 50 throttles a tenth of its requests. Throughput scales with the
/// window because each round costs one round trip whatever its width, so this is a ceiling
/// question, not a tuning one.
///
/// The batch endpoint is deliberately not used. It is no way around the limits — Google
/// documents a batch of n as counting for n requests, and batches do throttle — and at equal
/// width it is not measurably faster either: both shapes cost one round trip per round, and
/// repeated runs hand the win to whichever side the network favoured that minute. What it
/// reliably does cost is about a quarter more bytes for the multipart envelope, and a parser:
/// a batch answers `200` while individual members carry their own `429`, so every
/// sub-response needs its status read and its retry driven separately. Concurrency gets the
/// same throughput from the HTTP/2 connection the client already pools, and can hand a
/// message on as it lands rather than after a whole envelope parses.
/// `tests/live_batch_vs_concurrent.rs` is the gated probe behind all of that.
pub(crate) const MAX_CONCURRENT_GETS: usize = 20;

/// Fetches the account's labels as mailboxes, dropping the keyword-only labels
/// (`UNREAD`/`STARRED`) and the labels standing for a keyword under one of `names`
/// ([`NamedLabels`], returned beside them), and appending the synthetic archive home.
///
/// Nesting is resolved over the whole list ([`nest_labels`]) rather than per label, because
/// Gmail spells a nested label by its path and only the rest of the list says which prefixes of
/// that path are labels. The archive home is appended afterwards: it is ours, not the account's, so
/// no label of theirs may adopt it and it may adopt none of theirs.
pub(crate) async fn labels(
    client: &GoogleClient,
    names: &[KeywordName],
) -> Result<(Vec<Mailbox>, NamedLabels), GoogleError> {
    let doc = client
        .get(&client.url(&format!("{USERS_ME}/labels")))
        .await?;
    let list = array(&doc, "labels", "labels")?;
    let keyword_labels = NamedLabels::from_list(list, names);
    let mut mailboxes = Vec::new();
    for label in list {
        if let Some(mailbox) = label_from_json(label)?
            && !keyword_labels.contains(mailbox.id.as_str())
        {
            mailboxes.push(mailbox);
        }
    }
    nest_labels(&mut mailboxes);
    crate::label_counts::fill(client, &mut mailboxes).await?;
    mailboxes.push(all_mail_mailbox());
    Ok((mailboxes, keyword_labels))
}

/// Fetches the current account-global `historyId` (the snapshot's delta cursor).
pub(crate) async fn current_history_id(client: &GoogleClient) -> Result<SyncState, GoogleError> {
    let doc = client
        .get(&client.url(&format!("{USERS_ME}/profile")))
        .await?;
    Ok(SyncState::new(req_str(&doc, "historyId")?))
}

/// Fetches one message's raw RFC 5322 source (`messages.get?format=raw`), decoding the
/// base64url `raw` field. `key` is the Gmail message id.
pub(crate) async fn message_source(
    client: &GoogleClient,
    key: &ProviderKey,
) -> Result<RawMime, GoogleError> {
    let doc = client
        .get(&client.url(&format!("{USERS_ME}/messages/{}?format=raw", key.as_str())))
        .await?;
    let raw = req_str(&doc, "raw")?;
    let bytes = base64url::decode(raw)
        .ok_or_else(|| GoogleError::protocol("messages.get raw was not valid base64url"))?;
    Ok(RawMime::new(bytes))
}

/// Fetches just a message's current `labelIds` (`format=minimal`) — the current place
/// set a `MoveTo` replacement needs to compute what to remove.
pub(crate) async fn message_labels(
    client: &GoogleClient,
    key: &ProviderKey,
) -> Result<Vec<String>, GoogleError> {
    let doc = client
        .get(&client.url(&format!(
            "{USERS_ME}/messages/{}?format=minimal",
            key.as_str()
        )))
        .await?;
    Ok(doc
        .get("labelIds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}

/// Fetches one message full (`format=metadata`, the envelope headers this adapter reads)
/// and normalizes it.
async fn get_message(client: &GoogleClient, id: &str) -> Result<Message, GoogleError> {
    use std::fmt::Write as _;
    let mut path = format!("{USERS_ME}/messages/{id}?format=metadata");
    for header in METADATA_HEADERS {
        let _ = write!(path, "&metadataHeaders={header}");
    }
    let doc = client.get(&client.url(&path)).await?;
    message_from_json(&doc)
}

/// What a page's fan-out fetched, and what stopped it early if anything did.
pub(crate) struct Fetched {
    /// Every message listed ahead of the failure, in list order.
    pub(crate) messages: Vec<Message>,
    /// The failure that ended the fan-out, typically Gmail's per-minute quota refusal.
    pub(crate) stopped: Option<GoogleError>,
}

/// Fetches every id full, up to [`MAX_CONCURRENT_GETS`] at a time, in the order `ids` gave.
///
/// A `404` is a message deleted in the race between the enumeration and its fetch: it drops
/// out of the result rather than failing the page, and a later delta reports the removal.
/// Ordered rather than completion-ordered so a page's rows land in the order the server
/// listed them however the individual fetches interleave.
///
/// Any other failure ends the fan-out and keeps what came before it, so the messages a page
/// fetched ahead of a refusal reach the store now rather than only once the page is fetched
/// again. They are paid for again then: Gmail's position in a listing is a page, not a message.
async fn get_messages(client: &GoogleClient, ids: Vec<String>) -> Fetched {
    let mut gets = stream::iter(ids)
        .map(|id| async move { get_message(client, &id).await })
        .buffered(MAX_CONCURRENT_GETS);
    let mut messages = Vec::new();
    while let Some(result) = gets.next().await {
        match result {
            Ok(message) => messages.push(message),
            Err(GoogleError::Status { status: 404, .. }) => {}
            Err(err) => {
                return Fetched {
                    messages,
                    stopped: Some(err),
                };
            }
        }
    }
    Fetched {
        messages,
        stopped: None,
    }
}

/// One listed page of the window, its messages fetched full.
pub(crate) struct ListedPage {
    /// The page's messages in list order, short of any the fan-out did not reach.
    pub(crate) messages: Vec<Message>,
    /// The token of the next page; `None` on the last.
    pub(crate) next_page: Option<PageToken>,
    /// What ended the fan-out early, for the caller to raise once the page is passed on.
    pub(crate) stopped: Option<GoogleError>,
}

/// Fetches one listed page: a `messages.list` page of `listing` whose ids are fetched full,
/// concurrently.
///
/// A get that fails partway leaves the page short rather than empty: it holds what was fetched
/// ahead of the failure, which comes back beside it in [`ListedPage::stopped`].
pub(crate) async fn listed_page(
    client: &GoogleClient,
    page: Option<&PageToken>,
    listing: &Listing,
    named: &NamedLabels,
) -> Result<ListedPage, GoogleError> {
    let doc = client.get(&list_url(client, page, listing, 100)).await?;

    // `messages` is absent on an empty mailbox / final empty page — treat as no rows.
    let entries = doc.get("messages").and_then(Value::as_array);
    let mut ids = Vec::new();
    for entry in entries.into_iter().flatten() {
        ids.push(req_str(entry, "id")?.to_owned());
    }
    let Fetched {
        mut messages,
        stopped,
    } = get_messages(client, ids).await;
    for message in &mut messages {
        named.apply(message);
    }
    Ok(ListedPage {
        messages,
        next_page: opt_str(&doc, "nextPageToken").map(PageToken::new),
        stopped,
    })
}

/// Fetches one history-delta page from `cursor` (a `historyId`): re-fetches each message
/// whose content this page could not already know, turns the label-only changes into
/// state changes, and tombstones each deleted one. A `404` (aged-out cursor) becomes
/// [`GoogleError::HistoryExpired`].
pub(crate) async fn delta_page(
    client: &GoogleClient,
    cursor: &SyncState,
    page: Option<&PageToken>,
    named: &NamedLabels,
) -> Result<SyncPage<Message>, GoogleError> {
    let doc = match client.get(&history_url(client, cursor, page)).await {
        Ok(doc) => doc,
        Err(GoogleError::Status {
            status: 404, body, ..
        }) => {
            return Err(GoogleError::history_expired(body.as_str()));
        }
        Err(other) => return Err(other),
    };

    let history = collect_history(&doc)?;
    // A message changed then deleted inside the same window 404s here and drops out; the
    // page's own tombstone covers it.
    // A delta pass replays from its stored cursor whatever it applied, so a short page buys
    // nothing and the page fails whole.
    let Fetched {
        messages: mut changed,
        stopped,
    } = get_messages(client, history.refetch).await;
    if let Some(err) = stopped {
        return Err(err);
    }
    for message in &mut changed {
        named.apply(message);
    }
    let mut patched = history.patched;
    for change in &mut patched {
        named.apply_state(&mut change.state);
    }

    // Gmail returns the latest historyId even when nothing changed, so the cursor always
    // advances; fall back to the prior cursor only if the field is somehow absent.
    let next_cursor = opt_str(&doc, "historyId").map_or_else(|| cursor.clone(), SyncState::new);
    Ok(SyncPage {
        kind: SyncKind::Delta,
        changed,
        patched,
        removed: history.removed,
        present: Vec::new(),
        next_page: opt_str(&doc, "nextPageToken").map(PageToken::new),
        next_cursor,
        total: None,
    })
}

/// What one history page asks of the adapter.
struct HistoryPage {
    /// Ids whose whole object must be re-fetched — a new arrival, or a message whose
    /// *filing* moved. Strings, because they address the re-fetch `get`.
    refetch: Vec<String>,
    /// Label-only changes, which the page has already answered in full.
    patched: Vec<MailStateChange>,
    /// Tombstones.
    removed: Vec<ProviderKey>,
}

/// Sorts a history page into the three.
///
/// A `labelsAdded`/`labelsRemoved` record carries the message's **resulting** `labelIds` in
/// full, and in Gmail that set is the whole of a message's mutable state: labels are both its
/// keywords (`UNREAD`, `STARRED`) and its filing (`INBOX`, and every folder-like label). So any
/// label change — a mark-read, a star, an archive — is answered by the page itself, with no
/// further request. Only `messagesAdded` needs a fetch, because nothing here carries a subject,
/// a sender or a body.
///
/// A message added-then-deleted in the same window is only tombstoned.
fn collect_history(doc: &Value) -> Result<HistoryPage, GoogleError> {
    let records = doc.get("history").and_then(Value::as_array);

    // Deletions win, so gather them before deciding anything else.
    let mut removed = Vec::new();
    let mut deleted = BTreeSet::new();
    for record in records.into_iter().flatten() {
        for id in message_ids(record, "messagesDeleted") {
            if deleted.insert(id.clone()) {
                removed.push(
                    ProviderKey::new(&id)
                        .map_err(|e| GoogleError::protocol(format!("bad deleted id: {e}")))?,
                );
            }
        }
    }

    let mut order: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut whole: BTreeSet<String> = BTreeSet::new();
    let mut resulting: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for record in records.into_iter().flatten() {
        for group in ["messagesAdded", "labelsAdded", "labelsRemoved"] {
            for entry in group_entries(record, group) {
                let Some(id) = entry.get("message").and_then(|m| opt_str(m, "id")) else {
                    continue;
                };
                let id = id.to_owned();
                if deleted.contains(&id) {
                    continue;
                }
                if seen.insert(id.clone()) {
                    order.push(id.clone());
                }
                if group == "messagesAdded" {
                    // New to us: nothing here carries a subject, sender or body.
                    whole.insert(id);
                    continue;
                }
                // The set the change left behind. Absent means the page cannot answer the
                // change on its own.
                let Some(result) = resulting_labels(entry) else {
                    whole.insert(id);
                    continue;
                };
                // Records arrive in ascending historyId order, so a later one is the
                // more recent word on the same message.
                resulting.insert(id, result);
            }
        }
    }

    let mut page = HistoryPage {
        refetch: Vec::new(),
        patched: Vec::new(),
        removed,
    };
    for id in order {
        match resulting.get(&id) {
            Some(labels) if !whole.contains(&id) => {
                let key = ProviderKey::new(&id)
                    .map_err(|e| GoogleError::protocol(format!("bad changed id: {e}")))?;
                let state = MailState::with_keywords(keywords_from_labels(labels))
                    .filed_in(memberships_of(labels)?);
                page.patched.push(MailStateChange::new(key, state));
            }
            _ => page.refetch.push(id),
        }
    }
    Ok(page)
}

/// The entries of a history record's `group` array (e.g. `messagesAdded`).
fn group_entries<'a>(record: &'a Value, group: &str) -> impl Iterator<Item = &'a Value> {
    record
        .get(group)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The `message.id`s inside a history record's `group` array.
fn message_ids(record: &Value, group: &str) -> Vec<String> {
    group_entries(record, group)
        .filter_map(|entry| entry.get("message").and_then(|m| opt_str(m, "id")))
        .map(str::to_owned)
        .collect()
}

/// The resulting label set carried on the entry's `message`.
///
/// `None` when the field is **absent**, which is not the same as empty: an empty set is a
/// read, archived, unstarred message, and [`keywords_from_labels`] reads the absence of
/// `UNREAD` as `$seen`. Treating a missing field as empty would mark unread mail read.
fn resulting_labels(entry: &Value) -> Option<Vec<String>> {
    string_array(entry.get("message").and_then(|m| m.get("labelIds")))
}

/// A JSON array of strings as owned values; `None` when the field is absent or not an
/// array.
fn string_array(value: Option<&Value>) -> Option<Vec<String>> {
    Some(
        value?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

/// The `messages.list` URL for `size` ids a page of `listing`: a continuation `pageToken`, else
/// the first page, one label alone (`labelIds`) where the listing names one, and its days as
/// `after:<epoch>` and `before:<epoch>`.
///
/// `includeSpamTrash` is not optional here. `messages.list` omits both by default while
/// `history.list` reports their label changes regardless — it takes no such flag — so
/// without it a delta files a message into Junk and the next snapshot, seeing it in no
/// page, tombstones it. Which one the store believes would depend on whether the last
/// pass happened to be a snapshot.
pub(crate) fn list_url(
    client: &GoogleClient,
    page: Option<&PageToken>,
    listing: &Listing,
    size: u16,
) -> String {
    use std::fmt::Write as _;
    let mut url = format!("{USERS_ME}/messages?maxResults={size}&includeSpamTrash=true");
    if let Some(page) = page {
        let _ = write!(url, "&pageToken={}", encode_query_value(page.as_str()));
    }
    if let Some(label) = &listing.label {
        let _ = write!(url, "&labelIds={}", encode_query_value(label));
    }
    let days: Vec<String> = [("after", listing.after), ("before", listing.before)]
        .into_iter()
        .filter_map(|(bound, day)| Some(format!("{bound}:{}", midnight_epoch(day?)?)))
        .collect();
    if !days.is_empty() {
        let _ = write!(url, "&q={}", days.join("%20"));
    }
    client.url(&url)
}

/// The `history.list` URL from `cursor` (a `startHistoryId`), optionally continued.
fn history_url(client: &GoogleClient, cursor: &SyncState, page: Option<&PageToken>) -> String {
    use std::fmt::Write as _;
    let mut url = format!(
        "{USERS_ME}/history?startHistoryId={}",
        encode_query_value(cursor.as_str())
    );
    if let Some(page) = page {
        let _ = write!(url, "&pageToken={}", encode_query_value(page.as_str()));
    }
    client.url(&url)
}

/// The Unix-epoch seconds for `date` at 00:00:00 UTC (a `q: after:` or `before:` bound).
fn midnight_epoch(date: CalendarDate) -> Option<i64> {
    let month = time::Month::try_from(date.month()).ok()?;
    let day = time::Date::from_calendar_date(date.year(), month, date.day()).ok()?;
    Some(day.midnight().assume_utc().unix_timestamp())
}

/// The named array field of a response, or a protocol error.
fn array<'a>(doc: &'a Value, key: &str, what: &str) -> Result<&'a Vec<Value>, GoogleError> {
    doc.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| GoogleError::protocol(format!("{what} response had no {key} array")))
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
