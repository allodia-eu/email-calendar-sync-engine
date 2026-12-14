//! Normalizing Gmail `label` and `message` JSON into the engine's domain model.
//!
//! Pure `serde_json::Value` → [`Mailbox`]/[`Message`] conversion, unit-tested offline
//! against captured fixtures. Gmail's shape is the multi-membership one `engine-core`
//! was built for (`modeling.md`):
//!
//! - A message's `labelIds` is its **membership** across labels (a message is in `INBOX` *and*
//!   `SENT` *and* a custom label at once — not one folder like Graph/IMAP).
//! - The **keyword-only** system labels `UNREAD`/`STARRED` are state, not a place, so they map to
//!   the keyword axis (`$seen` is the *absence* of `UNREAD`; `STARRED` → `$flagged`) and are
//!   **excluded** from membership and from the label list. `DRAFT` is both a place (the Drafts
//!   label) *and* the `$draft` state.
//! - The system labels that mark a message without filing it ([`is_unfiled_label`]: the inbox
//!   categories, `CHAT`, the superstars) are excluded the same way, and carry no state either.
//! - `threadId` is the provider-assigned thread ([`ThreadProvenance::ProviderAssigned`]), never
//!   re-grouped by local derivation.
//! - The `Message-Id` header is preserved (bracket-stripped) as a threading hint, never identity —
//!   the Gmail message `id` is identity.
//!
//! Gmail returns header values as raw RFC 5322 strings (`From: Name <addr>`), unlike
//! Graph's structured `{name,address}`, so [`parse_addresses`] does a pragmatic
//! address-list parse. `internalDate` is epoch-millis (→ `received_at`); the `Date`
//! header is RFC 5322 (→ `sent_at`, through `engine_mime::date`, the parser IMAP reads it with).
//!
//! [`ThreadProvenance::ProviderAssigned`]: engine_core::mail::ThreadProvenance::ProviderAssigned

use std::collections::{BTreeSet, HashMap};

use engine_core::{
    ids::{MailboxId, MessageId, MessageIdHeader, ThreadId},
    mail::{
        EmailAddress, Importance, ImportanceHeaders, Keyword, Mailbox, MailboxKind, MailboxRole,
        Message, SystemKeyword, ThreadRef,
    },
    membership::Memberships,
    time::UtcDateTime,
    version::RevisionTokens,
};
use engine_provider::MessageDetail;
use serde_json::Value;

use crate::{
    error::GoogleError,
    json::{opt_str, req_str, wrap_id},
};

/// The Gmail system labels that are **keyword state**, not a membership place: they map
/// onto the message's keyword axis and are never emitted as mailboxes.
pub(crate) const KEYWORD_LABELS: &[&str] = &["UNREAD", "STARRED"];

/// The Gmail system labels besides the inbox categories (`CATEGORY_*`) that mark a message
/// without filing it: chat history, and the superstars, which Gmail lists in a message's
/// `labelIds` when the user has turned them on.
const UNFILED_LABELS: &[&str] = &[
    "CHAT",
    "YELLOW_STAR",
    "ORANGE_STAR",
    "RED_STAR",
    "PURPLE_STAR",
    "BLUE_STAR",
    "GREEN_STAR",
    "RED_BANG",
    "ORANGE_GUILLEMET",
    "YELLOW_BANG",
    "GREEN_CHECK",
    "BLUE_INFO",
    "PURPLE_QUESTION",
];

/// Whether `id` is a Gmail system label that is not a place a user files mail in: an inbox
/// category, `CHAT` or a superstar. It is neither a mailbox nor a membership, so a message
/// carrying only such labels is archived. `IMPORTANT` is not one: it
/// has a role of its own.
pub(crate) fn is_unfiled_label(id: &str) -> bool {
    id.starts_with("CATEGORY_") || UNFILED_LABELS.contains(&id)
}

/// The synthetic mailbox id every message with no other label falls back into — Gmail's
/// archive (an archived message carries no folder-like label, but the engine's [`Memberships`]
/// must be non-empty). Gmail exposes no label id for it, so the adapter reserves this one and
/// emits the matching mailbox, role `Archive`, in the label list ([`crate::fetch::labels`]).
/// The id keeps the name it was stored under: renaming it would orphan every stored membership.
pub(crate) const ALL_MAIL_ID: &str = "ALL_MAIL";

/// The header set the metadata fetch requests (`metadataHeaders`) — exactly the fields
/// [`message_from_json`] reads. Keeps the captured payload minimal and deterministic.
pub(crate) const METADATA_HEADERS: &[&str] = &[
    "From",
    "Sender",
    "To",
    "Cc",
    "Bcc",
    "Subject",
    "Date",
    "Message-Id",
    "Importance",
    "X-MSMail-Priority",
    "X-Priority",
];

/// The header a [`MessageDetail::Identity`] fetch requests: the one the engine identifies a
/// message by.
const IDENTITY_HEADERS: &[&str] = &["Message-Id"];

/// The `metadataHeaders` a listing fetch at `detail` requests; the one place that decides them.
pub(crate) fn metadata_headers(detail: MessageDetail) -> &'static [&'static str] {
    match detail {
        MessageDetail::Identity => IDENTITY_HEADERS,
        _ => METADATA_HEADERS,
    }
}

/// The normalized [`MailboxRole`] for a Gmail system label id, or `None` for a user's label
/// (a roleless mailbox).
fn label_role(id: &str) -> Option<MailboxRole> {
    match id {
        "INBOX" => Some(MailboxRole::Inbox),
        "SENT" => Some(MailboxRole::Sent),
        "DRAFT" => Some(MailboxRole::Drafts),
        "TRASH" => Some(MailboxRole::Trash),
        "SPAM" => Some(MailboxRole::Junk),
        "IMPORTANT" => Some(MailboxRole::Important),
        _ => None,
    }
}

/// Normalizes one Gmail `label` into a [`Mailbox`], or `None` for a keyword-only label
/// (`UNREAD`/`STARRED`), which is state rather than a place, and for an unfiled one
/// ([`is_unfiled_label`]).
///
/// The name arrives as Gmail stores it, which for a nested label is the whole path
/// (`Work/Clients`). [`nest_labels`] is what turns that into a parent and a folder's own name,
/// and it needs the rest of the list to do it.
///
/// # Errors
///
/// Returns [`GoogleError::Protocol`] if the label lacks a usable `id`.
pub(crate) fn label_from_json(value: &Value) -> Result<Option<Mailbox>, GoogleError> {
    let id = req_str(value, "id")?;
    if KEYWORD_LABELS.contains(&id) || is_unfiled_label(id) {
        return Ok(None);
    }
    // System labels have an uppercase id as their name; custom labels carry the user's.
    let name = opt_str(value, "name").unwrap_or(id).to_owned();
    let mut mailbox = Mailbox::new(wrap_id(MailboxId::try_from(id), "label id")?, name);
    mailbox.role = label_role(id);
    // A nested label is a user label named under its parent, and a user label's name cannot
    // start with a system label's, so only a user label holds another (`labels_write`).
    let user = opt_str(value, "type") == Some("user");
    mailbox.accepts_children = user;
    // A user label is a tag beside the message's place; a system one (Inbox, Sent) is the place.
    if user {
        mailbox.kind = MailboxKind::Label;
    }
    // `users.labels.list` returns no counts, so a listed label has none here;
    // `crate::label_counts` reads them off `users.labels.get` where it asks. Read where
    // present, so the parser stays right for either object.
    mailbox.total_count = label_count(value, "messagesTotal");
    mailbox.unread_count = label_count(value, "messagesUnread");
    Ok(Some(mailbox))
}

/// A message count of a `labels` object, `None` where the field is absent.
pub(crate) fn label_count(value: &Value, field: &str) -> Option<u32> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .map(|count| u32::try_from(count).unwrap_or(u32::MAX))
}

/// Recovers the label hierarchy Gmail reports flat.
///
/// Gmail has no parent field. A nested label is one whose **name** carries the path, and the
/// client that made it is what put the `/` there; `users.labels.list` says nothing else about
/// the shape. So the nesting is read back out of the names, and only against names the account
/// actually has: Gmail will hold `Work/Clients` with no `Work` beside it, and that is one label
/// with a slash in its name rather than a child of a label that does not exist.
///
/// The **nearest** ancestor wins, so `A/B/C` sits under `A/B` where there is one, and under `A`
/// (keeping `B/C` as its own name) where there is not.
///
/// Leaves the ids alone: a label's id is `Label_17`, never its name, so nesting moves nothing a
/// message's `labelIds` refers to.
pub(crate) fn nest_labels(labels: &mut [Mailbox]) {
    let by_name: HashMap<String, MailboxId> = labels
        .iter()
        .map(|label| (label.name.clone(), label.id.clone()))
        .collect();
    for label in labels.iter_mut() {
        if let Some((parent, own_name)) = nearest_parent(&label.name, &by_name) {
            label.parent = Some(parent);
            label.name = own_name;
        }
    }
}

/// The nearest ancestor of `name` that `by_name` holds, paired with the name the label keeps
/// under it. `None` when no ancestor is a label of its own.
fn nearest_parent(name: &str, by_name: &HashMap<String, MailboxId>) -> Option<(MailboxId, String)> {
    let mut cut = name.rfind('/')?;
    loop {
        if let Some(parent) = by_name.get(&name[..cut]) {
            return Some((parent.clone(), name[cut + 1..].to_owned()));
        }
        cut = name[..cut].rfind('/')?;
    }
}

/// The synthetic mailbox the label list appends (see [`ALL_MAIL_ID`]), presented as Gmail's
/// **archive**: the home of a message with no place label, which is what archiving leaves
/// (removing `INBOX`). It is not Gmail's own "All Mail" view, which also holds the inbox and
/// every labelled message, so it neither carries the `All` role nor that name; a host that
/// offers a whole-mailbox view under that name then shows two different rows.
pub(crate) fn all_mail_mailbox() -> Mailbox {
    let mut mailbox = Mailbox::new(
        MailboxId::try_from(ALL_MAIL_ID).expect("reserved id is valid"),
        "Archive",
    );
    mailbox.role = Some(MailboxRole::Archive);
    mailbox.accepts_children = false;
    mailbox
}

/// Normalizes one **full** Gmail `message` (a `metadata`/`full` `get`, or a re-fetched
/// changed message) into a [`Message`]. Never fed a history *partial* (id + labelIds
/// only); those are re-fetched first.
///
/// # Errors
///
/// Returns [`GoogleError::Protocol`] if `id`/`threadId` is missing or a value is
/// malformed.
pub(crate) fn message_from_json(value: &Value) -> Result<Message, GoogleError> {
    let id = wrap_id(MessageId::try_from(req_str(value, "id")?), "message id")?;
    let labels = label_ids(value);

    let memberships = memberships_of(&labels)?;
    let mut message = Message::new(id, memberships);

    message.thread = Some(ThreadRef::provider_assigned(wrap_id(
        ThreadId::try_from(req_str(value, "threadId")?),
        "thread id",
    )?));

    message.keywords = keywords_from_labels(&labels);

    message.received_at = internal_date(value)?;
    message.preview = opt_str(value, "snippet").map(snippet);
    message.has_attachment = has_attachment(value);
    // Gmail's own estimate of the raw message in octets, present on every `format`. It is
    // what a caller weighing whether a body is worth pre-fetching over a metered link reads,
    // so an adapter that has it should not drop it.
    message.size = value.get("sizeEstimate").and_then(Value::as_u64);
    // Gmail has no per-message revision token: the message id is immutable and the
    // account-global historyId is the sync cursor, not a per-object version.
    message.revisions = RevisionTokens::none();

    let headers = value.get("payload").and_then(|p| p.get("headers"));
    let envelope = &mut message.envelope;
    // Gmail returns `payload.headers` as the raw RFC 5322 values, so non-ASCII text is
    // still RFC 2047 encoded here — unlike JMAP and Graph, which decode server-side.
    envelope.subject = header(headers, "Subject").map(engine_mime::encoded_word::decode);
    envelope.from = parse_addresses(header(headers, "From"));
    envelope.sender = parse_addresses(header(headers, "Sender"));
    envelope.to = parse_addresses(header(headers, "To"));
    envelope.cc = parse_addresses(header(headers, "Cc"));
    envelope.bcc = parse_addresses(header(headers, "Bcc"));
    envelope.message_id = message_id_header(header(headers, "Message-Id"))?
        .into_iter()
        .collect();
    envelope.importance = Importance::from_headers(ImportanceHeaders::from_lookup(|name| {
        last_header(headers, name)
    }));
    message.sent_at = header(headers, "Date").and_then(engine_mime::date::parse);

    Ok(message)
}

/// The keywords a label set implies. Gmail models read/star/draft as labels; the engine
/// models them as keywords.
///
/// Shared by the whole-object normalize and the history delta's state changes
/// ([`crate::fetch`]), so the two cannot disagree about what "read" means. Note `UNREAD`
/// is *inverted*: its absence is `$seen`, which is why a state change must be built from
/// the complete label set and never from the labels that changed.
pub(crate) fn keywords_from_labels(labels: &[String]) -> BTreeSet<Keyword> {
    let has = |name: &str| labels.iter().any(|l| l == name);
    let mut keywords = BTreeSet::new();
    if !has("UNREAD") {
        keywords.insert(Keyword::system(SystemKeyword::Seen));
    }
    if has("STARRED") {
        keywords.insert(Keyword::system(SystemKeyword::Flagged));
    }
    if has("DRAFT") {
        keywords.insert(Keyword::system(SystemKeyword::Draft));
    }
    keywords
}

/// The `labelIds` array as owned strings (empty when absent).
pub(crate) fn label_ids(value: &Value) -> Vec<String> {
    value
        .get("labelIds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// The membership mailboxes for a label set: every label that is neither keyword-only nor
/// unfiled ([`is_unfiled_label`]), falling back to the synthetic archive home when none remain (an
/// archived message) so the non-empty [`Memberships`] invariant holds.
pub(crate) fn memberships_of(labels: &[String]) -> Result<Memberships<MailboxId>, GoogleError> {
    let mut ids = Vec::new();
    for label in labels {
        if KEYWORD_LABELS.contains(&label.as_str()) || is_unfiled_label(label) {
            continue;
        }
        ids.push(wrap_id(MailboxId::try_from(label.as_str()), "label id")?);
    }
    if ids.is_empty() {
        return Ok(Memberships::of_one(
            MailboxId::try_from(ALL_MAIL_ID).expect("reserved id is valid"),
        ));
    }
    Memberships::new(ids).map_err(|e| GoogleError::protocol(format!("membership: {e}")))
}

/// The first header whose name matches `key` case-insensitively (`Message-Id` vs
/// `Message-ID`), or `None`.
fn header<'a>(headers: Option<&'a Value>, key: &str) -> Option<&'a str> {
    headers_named(headers, key).next()
}

/// The last header whose name matches `key`: the one the importance rule reads
/// ([`ImportanceHeaders`]). A metadata read returns every occurrence, in the message's order.
fn last_header<'a>(headers: Option<&'a Value>, key: &str) -> Option<&'a str> {
    headers_named(headers, key).last()
}

/// The value of every header whose name matches `key` case-insensitively, in order.
fn headers_named<'a>(
    headers: Option<&'a Value>,
    key: &str,
) -> impl Iterator<Item = &'a str> + use<'a> {
    let key = key.to_owned();
    headers
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(move |h| {
            h.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name.eq_ignore_ascii_case(&key))
        })
        .filter_map(|h| h.get("value").and_then(Value::as_str))
}

/// Parses the epoch-millis `internalDate` into a UTC instant (Gmail's message-received
/// time), or `None` when absent.
fn internal_date(value: &Value) -> Result<Option<UtcDateTime>, GoogleError> {
    let Some(raw) = opt_str(value, "internalDate") else {
        return Ok(None);
    };
    let millis: i64 = raw
        .parse()
        .map_err(|e| GoogleError::protocol(format!("bad internalDate: {e}")))?;
    let odt = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .map_err(|e| GoogleError::protocol(format!("internalDate out of range: {e}")))?;
    utc_from_offset(odt).map(Some)
}

/// Converts a `time::OffsetDateTime` to the engine's [`UtcDateTime`] (normalizing to
/// UTC).
fn utc_from_offset(odt: time::OffsetDateTime) -> Result<UtcDateTime, GoogleError> {
    let utc = odt.to_offset(time::UtcOffset::UTC);
    UtcDateTime::new(
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
    )
    .map_err(|e| GoogleError::protocol(format!("bad instant: {e}")))
}

/// Truncates a snippet to the model's 256-character bound.
fn snippet(text: &str) -> String {
    text.chars().take(256).collect()
}

/// Whether any `payload` part carries a non-empty `filename` (an attachment). The
/// `metadata` format omits the parts tree, so this is `false` there; the `full` format
/// exposes it.
fn has_attachment(value: &Value) -> bool {
    fn walk(part: &Value) -> bool {
        if part
            .get("filename")
            .and_then(Value::as_str)
            .is_some_and(|f| !f.is_empty())
        {
            return true;
        }
        part.get("parts")
            .and_then(Value::as_array)
            .is_some_and(|parts| parts.iter().any(walk))
    }
    value.get("payload").is_some_and(walk)
}

/// The bracket-stripped `Message-Id`, or `None` when absent/empty.
fn message_id_header(raw: Option<&str>) -> Result<Option<MessageIdHeader>, GoogleError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim().trim_start_matches('<').trim_end_matches('>');
    if trimmed.is_empty() {
        return Ok(None);
    }
    MessageIdHeader::new(trimmed)
        .map(Some)
        .map_err(|e| GoogleError::protocol(format!("bad Message-Id: {e}")))
}

/// Pragmatically parses an RFC 5322 address-list header (`Name <a@x>, b@y`) into
/// [`EmailAddress`]es. Splits on commas outside `"…"`/`<…>`, then extracts the
/// angle-addr (or the bare token) and an optional display name. `None`/empty → no
/// addresses.
fn parse_addresses(raw: Option<&str>) -> Vec<EmailAddress> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    split_addresses(raw)
        .into_iter()
        .filter_map(|part| parse_one_address(&part))
        .collect()
}

/// Splits an address list on top-level commas (not inside quotes or angle brackets).
fn split_addresses(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let (mut in_quotes, mut in_angle) = (false, false);
    for ch in raw.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '<' if !in_quotes => in_angle = true,
            '>' if !in_quotes => in_angle = false,
            ',' if !in_quotes && !in_angle => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(ch);
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

/// Parses one address token into an [`EmailAddress`]; `None` if it has no address.
fn parse_one_address(part: &str) -> Option<EmailAddress> {
    let part = part.trim();
    if part.is_empty() {
        return None;
    }
    if let (Some(open), Some(close)) = (part.find('<'), part.rfind('>'))
        && open < close
    {
        let email = part[open + 1..close].trim();
        if email.is_empty() {
            return None;
        }
        // Quotes come off before decoding: a display name wide enough to need an
        // encoded-word is often quoted around it as well.
        let name = part[..open].trim().trim_matches('"').trim();
        return Some(if name.is_empty() {
            EmailAddress::new(email)
        } else {
            EmailAddress::named(engine_mime::encoded_word::decode(name), email)
        });
    }
    // A bare addr-spec with no display name.
    (!part.is_empty()).then(|| EmailAddress::new(part))
}

#[cfg(test)]
#[path = "normalize_tests.rs"]
mod tests;
