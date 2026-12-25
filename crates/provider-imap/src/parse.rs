//! Pure IMAP response parsing (RFC 9051 §4, §7).
//!
//! The transport hands each untagged response body (the bytes after the leading
//! `* `, with any `{n}` literals already inlined — see [`crate::transport`]) to the
//! `parse_*` functions here, which interpret them into the small structs the
//! normalizer ([`crate::mail`]) maps to the domain model. Everything in this module
//! is pure and offline-tested, including against adversarial input: a malformed
//! response is an [`ImapError::Protocol`], **never** a panic (`north-star.md`
//! security).
//!
//! The shared primitive is a tokenizer over the recursive IMAP data grammar
//! (`NIL` / atom / quoted-string / `{n}` literal / parenthesized list), defined in
//! [`crate::tokenize`]; each response is then read off the resulting [`Item`] tree.

use crate::{
    bodystructure::has_downloadable_part,
    error::{ImapError, ImapResult},
    permanent::PermanentFlags,
    tokenize::{Item, items_of},
};

/// What a `SELECT`/`EXAMINE` told us about the mailbox: its UID space and message
/// count (RFC 9051 §6.3.2, §7.3.1, §7.4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectData {
    /// `UIDVALIDITY` — bumps when the server renumbers the UID space (a reset).
    pub uid_validity: u32,
    /// `UIDNEXT` — the UID the next delivered message will get, if advertised.
    pub uid_next: Option<u32>,
    /// `EXISTS`: the number of messages in the mailbox. `None` when the answer lacked the line
    /// every `SELECT` must have (RFC 9051 §6.3.2), which is not an empty mailbox.
    pub exists: Option<u32>,
    /// `HIGHESTMODSEQ` — the mailbox's current mod-sequence (RFC 7162 §3.1.2.1),
    /// present only when the mailbox is opened with CONDSTORE/QRESYNC enabled. It is
    /// the baseline a subsequent QRESYNC delta carries forward in its cursor.
    pub highest_modseq: Option<u64>,
    /// Which keywords the mailbox keeps once stored (`PERMANENTFLAGS`, RFC 9051 §7.1).
    ///
    /// This is the only probe IMAP offers for a failure that is otherwise invisible: a
    /// server that cannot keep a flag answers `UID STORE +FLAGS ($Junk)` or an `APPEND`
    /// with a plain `OK` and stores nothing, so a write would read as done and be gone on
    /// the next `FETCH`. [`PermanentFlags`] holds the one rule every write follows.
    pub permanent: PermanentFlags,
}

/// One parsed `ENVELOPE` address `(name adl mailbox host)` (RFC 9051 §7.5.2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Address {
    /// The display name, if present.
    pub name: Option<String>,
    /// The local part (before `@`).
    pub mailbox: Option<String>,
    /// The domain (after `@`).
    pub host: Option<String>,
}

/// The parsed `ENVELOPE` fields the normalizer reads (RFC 9051 §7.5.2). `References`
/// is not an envelope field; it is left to a later threading slice.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Envelope {
    /// The `Date` header as the message gave it.
    pub date: Option<String>,
    /// The `Subject`.
    pub subject: Option<String>,
    /// The `From` addresses.
    pub from: Vec<Address>,
    /// The `Sender` addresses.
    pub sender: Vec<Address>,
    /// The `Reply-To` addresses.
    pub reply_to: Vec<Address>,
    /// The `To` recipients.
    pub to: Vec<Address>,
    /// The `Cc` recipients.
    pub cc: Vec<Address>,
    /// The `Bcc` recipients.
    pub bcc: Vec<Address>,
    /// The raw `In-Reply-To` value (with angle brackets), if present.
    pub in_reply_to: Option<String>,
    /// The raw `Message-ID` value (with angle brackets), if present.
    pub message_id: Option<String>,
}

/// One row of a metadata `UID FETCH` (`crate::metadata_fetch`), or of any narrower one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FetchRow {
    /// The mailbox-unique UID (RFC 9051 §2.3.1.1) — the identity component.
    pub uid: u32,
    /// The IMAP flags (`\Seen`, `\Flagged`, custom keywords).
    pub flags: Vec<String>,
    /// The raw `INTERNALDATE` string (`"dd-Mon-yyyy hh:mm:ss +zzzz"`).
    pub internal_date: Option<String>,
    /// `RFC822.SIZE` in octets.
    pub size: Option<u64>,
    /// The parsed `ENVELOPE`, if requested and present.
    pub envelope: Option<Envelope>,
    /// Whether the message carries a downloadable, non-inline attachment: read from
    /// `BODYSTRUCTURE`, or `false` when the header section shows one text body
    /// ([`engine_mime::is_single_text_body`]). `None` when neither settled it.
    pub has_attachment: Option<bool>,
    /// The raw header section from `BODY[HEADER.FIELDS (…)]` (e.g.
    /// `"References: <a@x>\r\nContent-Type: text/plain\r\n\r\n"`), if requested.
    pub header_fields: Option<String>,
    /// The message's mod-sequence (`MODSEQ`, RFC 7162 §3.1.4.1), if requested.
    pub modseq: Option<u64>,
    /// Gmail's `X-GM-EXT-1` items, when any was requested.
    pub gmail: crate::parse_gmail::GmailItems,
}

impl FetchRow {
    /// Whether this is a solicited metadata row, a message, and not an unsolicited flag-only
    /// update the server interleaved (RFC 7162 §3.2). Every metadata item list asks for
    /// `INTERNALDATE`, size and a header section, and `ENVELOPE` where it asks for that; a flag
    /// update carries none of them. A message whose date alone is missing is still one.
    pub(crate) fn is_message(&self) -> bool {
        self.envelope.is_some()
            || self.internal_date.is_some()
            || (self.size.is_some() && self.header_fields.is_some())
    }
}

/// One `LIST` row: a mailbox's attributes, hierarchy delimiter, and name
/// (RFC 9051 §7.3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListRow {
    /// The name attributes (`\HasNoChildren`, `\Sent`, `\Noselect`, …).
    pub attributes: Vec<String>,
    /// The hierarchy delimiter, or `None` for a flat namespace (`NIL`).
    pub delimiter: Option<String>,
    /// The mailbox name/path.
    pub name: String,
}

/// Scans a response line for a bracketed response-code number like
/// `[UIDVALIDITY 12345]` or `[HIGHESTMODSEQ 42]` (RFC 9051 §7.1, RFC 7162), parsed
/// into the requested integer width (`u32` for UID-space codes, `u64` for a MODSEQ).
fn response_code<T: std::str::FromStr>(line: &[u8], code: &str) -> Option<T> {
    let text = String::from_utf8_lossy(line);
    let needle = format!("[{code} ");
    let start = text.find(&needle)? + needle.len();
    let rest = &text[start..];
    let end = rest.find(']')?;
    rest[..end].trim().parse().ok()
}

/// The message count from a `* <n> EXISTS` line, if that is what this line is.
pub(crate) fn exists_count(line: &[u8]) -> Option<u32> {
    let items = items_of(line).ok()?;
    let [first, second, ..] = items.as_slice() else {
        return None;
    };
    if !second
        .as_atom()
        .is_some_and(|a| a.eq_ignore_ascii_case("EXISTS"))
    {
        return None;
    }
    first.as_atom().and_then(|a| a.parse().ok())
}

/// Reads `SELECT`/`EXAMINE` untagged responses into a [`SelectData`]. A missing
/// `UIDVALIDITY` is an [`ImapError::Protocol`]: the sync layer cannot key identity
/// without it. A `UIDNEXT` of 1 beside messages is none, as every one has a UID below it
/// (RFC 9051 §2.3.1.1), and reads as left out.
pub(crate) fn parse_select(lines: &[Vec<u8>]) -> ImapResult<SelectData> {
    let mut uid_validity = None;
    let mut uid_next = None;
    let mut exists = None;
    let mut highest_modseq = None;
    for line in lines {
        if let Some(v) = response_code(line, "UIDVALIDITY") {
            uid_validity = Some(v);
        }
        if let Some(v) = response_code(line, "UIDNEXT") {
            uid_next = Some(v);
        }
        if let Some(m) = response_code(line, "HIGHESTMODSEQ") {
            highest_modseq = Some(m);
        }
        if let Some(n) = exists_count(line) {
            exists = Some(n);
        }
    }
    let uid_validity = uid_validity
        .ok_or_else(|| ImapError::protocol("SELECT response carried no UIDVALIDITY"))?;
    Ok(SelectData {
        uid_validity,
        uid_next: uid_next.filter(|&next| next > 1 || exists.is_none_or(|count| count == 0)),
        exists,
        highest_modseq,
        permanent: PermanentFlags::from_select(lines),
    })
}

/// Reads `LIST` untagged responses into [`ListRow`]s, skipping any that are not a
/// `LIST` (the transport may collect interleaved untagged data).
pub(crate) fn parse_list(lines: &[Vec<u8>]) -> ImapResult<Vec<ListRow>> {
    let mut rows = Vec::new();
    for line in lines {
        let items = items_of(line)?;
        // `LIST (attrs) delim name`
        let [keyword, attrs, delim, name, ..] = items.as_slice() else {
            continue;
        };
        if !keyword
            .as_atom()
            .is_some_and(|a| a.eq_ignore_ascii_case("LIST"))
        {
            continue;
        }
        // The attribute list's parentheses are mandatory (RFC 9051 §7.3.1), so a second
        // item that is not a list means this line is not a `LIST` row however much its
        // first word looks like one — which is what a completion line's prose looks like.
        let Some(attrs) = attrs.as_list() else {
            continue;
        };
        let attributes = attrs
            .iter()
            .filter_map(|i| i.as_atom().map(str::to_owned))
            .collect();
        let delimiter = delim.as_nstring();
        let Some(name) = name.as_nstring() else {
            continue;
        };
        rows.push(ListRow {
            attributes,
            delimiter,
            name,
        });
    }
    Ok(rows)
}

/// Reads `UID FETCH` untagged responses into [`FetchRow`]s. Other responses are skipped, whatever
/// they hold, and so are rows without a `UID` (an unsolicited flag-only `FETCH`).
///
/// Once UIDONLY is enabled the server answers `<uid> UIDFETCH (…)` instead (RFC 9586), and
/// the number in front is the UID whether or not the body repeats it.
///
/// # Errors
///
/// [`ImapError::Protocol`], naming the message, for a row that is there and cannot be read
/// ([`fetch_row`]). It is never left out: a row that is not there reads as a message the server did
/// not give, which a pass goes on past ([`crate::unanswered`]).
pub(crate) fn parse_fetch(lines: &[Vec<u8>]) -> ImapResult<Vec<FetchRow>> {
    let mut rows = Vec::new();
    for line in lines {
        let Some((number, numbered_by_uid)) = fetch_number(line) else {
            continue;
        };
        let by_number = |fault: &str| {
            let kind = if numbered_by_uid { "UID" } else { "number" };
            unreadable(kind, number, fault)
        };
        let items = match items_of(line) {
            Ok(items) => items,
            Err(ImapError::Protocol(fault)) => return Err(by_number(&fault)),
            Err(other) => return Err(other),
        };
        // `<seq> FETCH (k v k v ...)` or `<uid> UIDFETCH (k v k v ...)`
        let Some(pairs) = items.get(2).and_then(Item::as_list) else {
            return Err(by_number("it is no list of items"));
        };
        let leading_uid = match numbered_by_uid.then(|| uid_of(&items[0])) {
            Some(None) => return Err(by_number("its UID is no number")),
            Some(uid) => uid,
            None => None,
        };
        match fetch_row(pairs, leading_uid) {
            Ok(row) => rows.extend(row),
            Err((Some(uid), fault)) => return Err(unreadable("UID", uid, fault)),
            Err((None, fault)) => return Err(by_number(fault)),
        }
    }
    Ok(rows)
}

/// The number that opens a `FETCH` or `UIDFETCH` response, and whether it is the UID. `None` for
/// any other response, such as an `OK` whose text no grammar binds.
fn fetch_number(line: &[u8]) -> Option<(u64, bool)> {
    let mut words = line
        .split(|byte| matches!(byte, b' ' | b'(' | b'\r' | b'\n'))
        .filter(|word| !word.is_empty());
    let number = words.next()?;
    let digits = number.iter().take_while(|byte| byte.is_ascii_digit());
    let digits: String = digits.map(|&byte| char::from(byte)).collect();
    let keyword = words.next()?;
    let by_uid = keyword.eq_ignore_ascii_case(b"UIDFETCH");
    (!digits.is_empty() && (by_uid || keyword.eq_ignore_ascii_case(b"FETCH")))
        .then(|| (digits.parse().unwrap_or(u64::MAX), by_uid))
}

fn uid_of(item: &Item) -> Option<u32> {
    item.as_atom()?.parse().ok().filter(|&uid| uid > 0)
}

fn unreadable(kind: &str, number: impl core::fmt::Display, fault: &str) -> ImapError {
    ImapError::protocol(format!(
        "the server's answer for message {kind} {number} cannot be read: {fault}"
    ))
}

/// Whether a `FETCH` line has no `UID`, so that [`parse_fetch`] leaves it out: what it reported is
/// lost, and nobody can say of which message.
pub(crate) fn names_no_uid(lines: &[Vec<u8>]) -> bool {
    lines.iter().any(|line| {
        let Ok(items) = items_of(line) else {
            return false;
        };
        let [_, keyword, body, ..] = items.as_slice() else {
            return false;
        };
        let fetch = keyword
            .as_atom()
            .is_some_and(|atom| atom.eq_ignore_ascii_case("FETCH"));
        let pairs = body.as_list().unwrap_or_default();
        let uid = pairs
            .chunks(2)
            .find(|pair| {
                let key = pair[0].as_atom();
                key.is_some_and(|key| key.eq_ignore_ascii_case("UID"))
            })
            .and_then(|pair| pair.get(1)?.as_atom()?.parse::<u32>().ok());
        fetch && uid.is_none()
    })
}

/// Interprets a `FETCH` body's `key value` pairs into a [`FetchRow`]; `None` if no
/// `UID` is present there or in `leading_uid`.
///
/// An item that is `NIL` or not there is one the server did not give. What is there and cannot be
/// read fails, with the UID where one was read: an item without a name or a value, a UID, the
/// flags, the envelope and the header section. A date or a size alone does not, since the message
/// is stored without it, unless nothing else shows the row to be a message. What stands inside an
/// envelope is the sender's, and a field of it that cannot be read is left out.
fn fetch_row(
    pairs: &[Item],
    leading_uid: Option<u32>,
) -> Result<Option<FetchRow>, (Option<u32>, &'static str)> {
    let mut uid = leading_uid;
    let mut fault = None;
    let mut undated = None;
    let mut flags = Vec::new();
    let mut internal_date = None;
    let mut size = None;
    let mut envelope = None;
    let mut structure = None;
    let mut header_fields = None;
    let mut modseq = None;
    let mut gmail = crate::parse_gmail::GmailItems::default();
    let mut iter = pairs.iter();
    while let Some(key) = iter.next() {
        let Some(key) = key.as_atom() else {
            fault = fault.or(Some("an item in it has no name"));
            continue;
        };
        // A body-section item (`BODY[HEADER.FIELDS (REFERENCES)] <value>`) does not
        // tokenize as a single atom key: the section spec's brackets, list, and
        // spaces split it into `BODY[HEADER.FIELDS` + `(REFERENCES)` + `]` before the
        // value. Recognize it structurally by the `BODY[` prefix, drain the rest of
        // the section spec up to its closing `]` atom, then read the value.
        if key.to_ascii_uppercase().starts_with("BODY[") {
            let value = drain_body_section(key, &mut iter);
            header_fields = value.and_then(Item::as_nstring);
            if header_fields.is_none() && value != Some(&Item::Nil) {
                fault = fault.or(Some("its header section is no string"));
            }
            continue;
        }
        let Some(value) = iter.next() else {
            fault = fault.or(Some("its last item has no value"));
            break;
        };
        let given = *value != Item::Nil;
        match key.to_ascii_uppercase().as_str() {
            "UID" => match uid_of(value) {
                Some(named) => uid = Some(named),
                None => fault = fault.or(Some("its UID is no number")),
            },
            "FLAGS" => {
                let listed = value.as_list().unwrap_or_default();
                let atoms = listed.iter().filter_map(Item::as_atom);
                flags = atoms.map(str::to_owned).collect();
                let is_flag = |item: &Item| matches!(item, Item::Atom(_) | Item::Nil);
                if given && !value.as_list().is_some_and(|all| all.iter().all(is_flag)) {
                    fault = fault.or(Some("its FLAGS are no list of flags"));
                }
            }
            "INTERNALDATE" => {
                internal_date = value.as_nstring();
                if given && internal_date.is_none() {
                    undated = Some("its INTERNALDATE is no string");
                }
            }
            "RFC822.SIZE" => {
                size = value.as_atom().and_then(|a| a.parse().ok());
                if given && size.is_none() {
                    undated = Some("its RFC822.SIZE is no number");
                }
            }
            "ENVELOPE" => {
                envelope = value.as_list().map(envelope_of);
                if given && envelope.is_none() {
                    fault = fault.or(Some("its ENVELOPE is no list"));
                }
            }
            "BODYSTRUCTURE" => structure = Some(has_downloadable_part(value)),
            "MODSEQ" => modseq = crate::parse_gmail::single_number(value),
            other => gmail.read(other, value),
        }
    }
    let has_attachment = structure.or_else(|| {
        header_fields
            .as_deref()
            .is_some_and(|headers| engine_mime::is_single_text_body(headers.as_bytes()))
            .then_some(false)
    });
    let row = uid.map(|uid| FetchRow {
        uid,
        flags,
        internal_date,
        size,
        envelope,
        has_attachment,
        header_fields,
        modseq,
        gmail,
    });
    let is_message = row.as_ref().is_some_and(FetchRow::is_message);
    match fault.or(undated.filter(|_| !is_message)) {
        Some(fault) => Err((uid, fault)),
        None => Ok(row),
    }
}

/// Consumes the remainder of a `BODY[...]` section spec and returns the body value
/// that follows it. The `key` atom is the leading `BODY[...` fragment; if it does
/// not already contain the closing `]` (the common `BODY[HEADER.FIELDS (REFERENCES)]`
/// case, split into `BODY[HEADER.FIELDS` + `(REFERENCES)` + `]`), `iter` is advanced
/// over the spec items up to and including the `]` atom. The next item is the value.
fn drain_body_section<'a>(key: &str, iter: &mut std::slice::Iter<'a, Item>) -> Option<&'a Item> {
    if !key.contains(']') {
        // Drain spec items until the atom that ends with `]`.
        for item in iter.by_ref() {
            if item.as_atom().is_some_and(|a| a.ends_with(']')) {
                break;
            }
        }
    }
    iter.next()
}

/// Interprets an `ENVELOPE` list's ten positional fields (RFC 9051 §7.5.2).
fn envelope_of(fields: &[Item]) -> Envelope {
    let at = |i: usize| fields.get(i);
    let addrs = |i: usize| at(i).map_or_default(addresses_of);
    Envelope {
        date: at(0).and_then(Item::as_nstring),
        subject: at(1).and_then(Item::as_nstring),
        from: addrs(2),
        sender: addrs(3),
        reply_to: addrs(4),
        to: addrs(5),
        cc: addrs(6),
        bcc: addrs(7),
        in_reply_to: at(8).and_then(Item::as_nstring),
        message_id: at(9).and_then(Item::as_nstring),
    }
}

/// Interprets an address-list item (`((name adl mailbox host) ...)` or `NIL`).
fn addresses_of(item: &Item) -> Vec<Address> {
    let Some(list) = item.as_list() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|addr| {
            let parts = addr.as_list()?;
            Some(Address {
                name: parts.first().and_then(Item::as_nstring),
                mailbox: parts.get(2).and_then(Item::as_nstring),
                host: parts.get(3).and_then(Item::as_nstring),
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "parse_tests.rs"]
mod tests;
