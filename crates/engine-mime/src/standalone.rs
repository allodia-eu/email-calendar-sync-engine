//! Reading a message a host holds on its own: the bytes of a saved `.eml`, with no account,
//! mailbox or server behind them.
//!
//! Every adapter builds a message's [`Envelope`] from its protocol's own answer (IMAP's
//! `ENVELOPE`, Gmail's `payload.headers`, JMAP's and Graph's parsed JSON), so none of them reads
//! a raw header section. A standalone message has nothing but that section, so it is read here,
//! beside the body and attachment reads it is shown with. The subject and the date take the
//! engine's own decoders ([`encoded_word`](crate::encoded_word), [`date`](crate::date)), so they
//! agree with the same message read over IMAP or Gmail; addresses and message ids are
//! mail-parser's, the parser every other read here runs on.

use engine_core::{
    ids::MessageIdHeader,
    mail::{
        EmailAddress, Envelope, Importance, ImportanceHeaders, InlinePart, MessageAttachment,
        MessageBody,
    },
    raw::RawMime,
    time::UtcDateTime,
};
use mail_parser::{AddressList, Headers, MessageParser};

use crate::{date, encoded_word, extract_attachments, extract_body, extract_inline_parts};

/// A message read from its raw RFC 5322 bytes alone: what a host shows for a message that is
/// not in any mailbox.
///
/// The parts are the same reads a stored message gets ([`extract_body`], [`extract_attachments`],
/// [`extract_inline_parts`]), so a host renders both through one path. The body is
/// **unsanitized**, as [`extract_body`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneMessage {
    /// The header fields: addresses, subject, message ids, importance.
    pub envelope: Envelope,
    /// The `Date` header as a UTC instant; `None` when it is missing or does not parse.
    pub sent_at: Option<UtcDateTime>,
    /// The displayable body.
    pub body: MessageBody,
    /// The downloadable attachments, metadata only;
    /// [`extract_attachment`](crate::extract_attachment) decodes one from the same bytes.
    pub attachments: Vec<MessageAttachment>,
    /// The parts a `cid:` URL in the HTML body can address.
    pub inline_parts: Vec<InlinePart>,
}

/// Reads `raw` as a standalone message; `None` when the bytes are not a message.
///
/// Bytes are a message when their header section carries a `From` or a `Date` field, the two
/// RFC 5322 §3.6 requires of every message. One of the two is enough, so a draft saved before it
/// was dated still opens. A picture, a PDF, an empty file or plain prose carries neither and is
/// refused, whatever the file was called.
///
/// Like every read in this crate it never panics on hostile input.
#[must_use]
pub fn read_message(raw: &RawMime) -> Option<StandaloneMessage> {
    let message = MessageParser::default().parse(raw.as_bytes())?;
    let headers = message.headers();
    if !headers.contains("From") && !headers.contains("Date") {
        return None;
    }

    let envelope = Envelope {
        message_id: message
            .message_id()
            .and_then(|id| MessageIdHeader::new(id).ok())
            .into_iter()
            .collect(),
        in_reply_to: message_ids(message.in_reply_to()),
        references: message_ids(message.references()),
        subject: text_field(&headers, "Subject").map(|text| encoded_word::decode(&text)),
        from: addresses(message.from()),
        sender: addresses(message.sender()),
        reply_to: addresses(message.reply_to()),
        to: addresses(message.to()),
        cc: addresses(message.cc()),
        bcc: addresses(message.bcc()),
        importance: importance(&headers),
    };
    let sent_at = text_field(&headers, "Date").and_then(|text| date::parse(&text));

    Some(StandaloneMessage {
        envelope,
        sent_at,
        body: extract_body(raw),
        attachments: extract_attachments(raw),
        inline_parts: extract_inline_parts(raw),
    })
}

/// The last `name` field's value as text, unfolded, with runs of whitespace as one space.
fn text_field(headers: &Headers<'_>, name: &str) -> Option<String> {
    let raw = headers.all(name).last()?.raw_value();
    let text = String::from_utf8_lossy(raw);
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The importance the headers state, by the engine's one rule, from the last occurrence of each.
fn importance(headers: &Headers<'_>) -> Importance {
    let last: Vec<(&str, Option<String>)> = Importance::HEADERS
        .iter()
        .map(|name| (*name, text_field(headers, name)))
        .collect();
    Importance::from_headers(ImportanceHeaders::from_lookup(|name| {
        last.iter()
            .find(|(header, _)| *header == name)
            .and_then(|(_, value)| value.as_deref())
    }))
}

/// Every mailbox of an address field, any group flattened into its members, as the IMAP adapter
/// does. A mailbox with no address is left out.
fn addresses(list: Option<AddressList<'_>>) -> Vec<EmailAddress> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.mailboxes()
        .filter_map(|mailbox| {
            let email = mailbox.address()?.trim();
            if email.is_empty() {
                return None;
            }
            Some(match mailbox.name().map(str::trim) {
                Some(name) if !name.is_empty() => EmailAddress::named(name, email),
                _ => EmailAddress::new(email),
            })
        })
        .collect()
}

/// The message ids of an `In-Reply-To` or `References` field, in order; one that is blank or
/// over-long is skipped.
fn message_ids(list: Option<mail_parser::TextList<'_>>) -> Vec<MessageIdHeader> {
    list.map(|ids| {
        ids.iter()
            .filter_map(|id| MessageIdHeader::new(id).ok())
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(test)]
#[path = "standalone_tests.rs"]
mod tests;
