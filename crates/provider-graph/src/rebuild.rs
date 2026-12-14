//! A message's source put together from Graph's fields, for a message whose `$value` Exchange
//! cannot convert ([`MessageRebuilder`]).
//!
//! The original's addressing, subject, `Message-ID`, date and threading headers, its bodies, its
//! file attachments and its iCalendar part are read from the message's JSON and its attachment
//! list, and assembled by the one RFC 5322 assembler (`engine-rfc5322`). What Exchange keeps
//! beyond those (transport headers, the original structure) is not rebuilt, and a message
//! attachment or a link attachment is left out; [`RebuiltSource::left_out`] says so.
//!
//! An attachment's bytes come from its own `$value`, which answers the bytes whatever the
//! attachment's kind: `contentBytes` would need a base64 reader this adapter does not have.
//! A property list on `attachments` that names `contentId` is refused with a `400`, so the
//! listing selects only the base properties and an inline attachment's `contentId` is read from
//! the attachment itself.

use engine_core::{
    ids::{AccountId, MessageIdHeader, ProviderKey},
    mail::{Importance, Message},
    raw::RawMime,
    scheduling::ScheduleMethod,
    time::UtcDateTime,
};
use engine_provider::{
    ContentIdHeader, Draft, DraftAttachment, DraftCalendar, LeftOut, MessageRebuilder,
    ProviderError, ProviderResult, RebuiltSource,
};
use serde_json::Value;
use time::{Date, Month, OffsetDateTime, Time};

use crate::{
    error::GraphError,
    json::{bool_field, opt_str},
    normalize::{message_id_header, recipients, single_address},
    provider::GraphProvider,
    transport::GraphClient,
};

/// The properties of the message the rebuild reads.
const MESSAGE_SELECT: &str = "internetMessageId,subject,from,toRecipients,ccRecipients,\
    bccRecipients,sentDateTime,receivedDateTime,body,uniqueBody,importance,internetMessageHeaders";

/// The base properties of an attachment (`contentId` is not selectable, see the module docs).
const ATTACHMENT_SELECT: &str = "id,name,contentType,isInline";

#[async_trait::async_trait]
impl MessageRebuilder for GraphProvider {
    async fn rebuild_message_source(
        &self,
        _account: &AccountId,
        message: &Message,
    ) -> ProviderResult<RebuiltSource> {
        rebuild(self.client(), message.id.key()).await
    }
}

/// Rebuilds the source of the message `key` names.
///
/// # Errors
///
/// The classified failure of a read, or `item_unavailable` for a message with no sender or no
/// `Message-ID`, which no assembly can stand in for.
pub(crate) async fn rebuild(
    client: &GraphClient,
    key: &ProviderKey,
) -> ProviderResult<RebuiltSource> {
    let id = key.as_str();
    let doc = client
        .get(&client.url(&format!("/messages/{id}?$select={MESSAGE_SELECT}")))
        .await?;
    let mut next = Some(client.url(&format!(
        "/messages/{id}/attachments?$select={ATTACHMENT_SELECT}"
    )));
    let mut left_out = vec![LeftOut::TransportHeaders];
    let mut draft = draft_of(&doc)?;
    while let Some(url) = next {
        let listing = client.get(&url).await?;
        for attachment in listing
            .get("value")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let kind = opt_str(attachment, "@odata.type").unwrap_or_default();
            let skipped = if kind.ends_with("itemAttachment") {
                Some(LeftOut::ItemAttachment)
            } else if kind.ends_with("fileAttachment") {
                draft = with_file(client, id, attachment, draft).await?;
                None
            } else {
                Some(LeftOut::ReferenceAttachment)
            };
            if let Some(skipped) = skipped
                && !left_out.contains(&skipped)
            {
                left_out.push(skipped);
            }
        }
        next = opt_str(&listing, "@odata.nextLink").map(str::to_owned);
    }
    let date = sent_at(&doc)?;
    let mime = engine_rfc5322::assemble_filed_message(&draft, date)?;
    Ok(RebuiltSource::new(RawMime::new(mime), left_out))
}

/// The draft the message's own fields give: everything but its attachments.
fn draft_of(doc: &Value) -> ProviderResult<Draft> {
    let unusable =
        |what: &str| ProviderError::item_unavailable(format!("no {what} to rebuild from"));
    let message_id = message_id_header(doc)?.ok_or_else(|| unusable("Message-ID"))?;
    let from = single_address(doc, "from")
        .into_iter()
        .next()
        .ok_or_else(|| unusable("sender"))?;
    let headers = original_headers(doc);
    let (text, html) = bodies(doc);
    let mut draft = Draft::new(
        message_id,
        from,
        recipients(doc, "toRecipients"),
        opt_str(doc, "subject").unwrap_or_default(),
        text,
    )
    .with_cc(recipients(doc, "ccRecipients"))
    .with_bcc(recipients(doc, "bccRecipients"))
    .with_importance(
        opt_str(doc, "importance")
            .and_then(Importance::parse)
            .unwrap_or_default(),
    );
    let references = ids_in(&headers, "References");
    draft = match ids_in(&headers, "In-Reply-To").into_iter().next() {
        Some(parent) => draft.in_reply_to(parent, references),
        None => draft.with_references(references),
    };
    if let Some(html) = html {
        draft = draft.with_html_body(html);
    }
    Ok(draft)
}

/// The text and the HTML of the message: the body, or the part unique to this message where
/// the body came back empty (Exchange leaves a converted meeting message's body empty).
fn bodies(doc: &Value) -> (String, Option<String>) {
    let content = |key: &str| {
        doc.get(key)
            .filter(|body| opt_str(body, "content").is_some_and(|c| !c.trim().is_empty()))
    };
    let Some(body) = content("body").or_else(|| content("uniqueBody")) else {
        return (String::new(), None);
    };
    let text = opt_str(body, "content").unwrap_or_default();
    if opt_str(body, "contentType").is_some_and(|t| t.eq_ignore_ascii_case("html")) {
        (engine_mime::html_to_text(text), Some(text.to_owned()))
    } else {
        (text.to_owned(), None)
    }
}

/// The `name`/`value` pairs of `internetMessageHeaders`.
fn original_headers(doc: &Value) -> Vec<(&str, &str)> {
    doc.get("internetMessageHeaders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|h| Some((opt_str(h, "name")?, opt_str(h, "value")?)))
        .collect()
}

/// Every `<id>` of the header `name`, in order.
fn ids_in(headers: &[(&str, &str)], name: &str) -> Vec<MessageIdHeader> {
    headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case(name))
        .flat_map(|(_, value)| value.split('<').skip(1))
        .filter_map(|rest| MessageIdHeader::new(rest.split('>').next()?.trim()).ok())
        .collect()
}

/// `draft` with one file attachment added: the iCalendar part as the message's calendar part,
/// anything else as an attachment.
async fn with_file(
    client: &GraphClient,
    message: &str,
    attachment: &Value,
    draft: Draft,
) -> ProviderResult<Draft> {
    let id = opt_str(attachment, "id").unwrap_or_default();
    let content = client
        .get_bytes(&client.url(&format!("/messages/{message}/attachments/{id}/$value")))
        .await
        .map_err(ProviderError::from)?;
    let media_type = opt_str(attachment, "contentType").unwrap_or("application/octet-stream");
    if media_type.eq_ignore_ascii_case("text/calendar")
        && draft.calendar.is_none()
        && let Some(calendar) = calendar_part(&content)
    {
        return Ok(draft.with_calendar(calendar));
    }
    let name = opt_str(attachment, "name").unwrap_or("attachment");
    let part = if bool_field(attachment, "isInline") {
        let full = client
            .get(&client.url(&format!("/messages/{message}/attachments/{id}")))
            .await?;
        match opt_str(&full, "contentId")
            .and_then(|c| ContentIdHeader::new(c.trim_matches(['<', '>'])).ok())
        {
            Some(cid) => DraftAttachment::inline(name, media_type, cid, content),
            None => DraftAttachment::attachment(name, media_type, content),
        }
    } else {
        DraftAttachment::attachment(name, media_type, content)
    };
    Ok(draft.with_attachment(part))
}

/// The iCalendar object as a body part, with the method it declares; `None` for bytes that are
/// not UTF-8 or name no `METHOD`, which stay an attachment.
fn calendar_part(content: &[u8]) -> Option<DraftCalendar> {
    let ical = std::str::from_utf8(content).ok()?;
    let method = ical
        .lines()
        .find_map(|line| line.strip_prefix("METHOD:"))?
        .trim()
        .to_ascii_lowercase();
    Some(DraftCalendar::new(ScheduleMethod::from_wire(&method), ical))
}

/// The message's `Date`: when it was sent, else when it was received.
fn sent_at(doc: &Value) -> ProviderResult<OffsetDateTime> {
    let parsed = |key: &str| opt_str(doc, key).and_then(|s| s.parse::<UtcDateTime>().ok());
    let at = parsed("sentDateTime")
        .or_else(|| parsed("receivedDateTime"))
        .ok_or_else(|| ProviderError::item_unavailable("no date to rebuild from"))?;
    let date = Date::from_calendar_date(
        at.year(),
        Month::try_from(at.month()).map_err(bad)?,
        at.day(),
    )
    .map_err(bad)?;
    let time =
        Time::from_hms_nano(at.hour(), at.minute(), at.second(), at.nanosecond()).map_err(bad)?;
    Ok(OffsetDateTime::new_utc(date, time))
}

fn bad(_: impl std::error::Error) -> ProviderError {
    ProviderError::from(GraphError::protocol("a date outside the calendar"))
}

#[cfg(test)]
#[path = "rebuild_tests.rs"]
mod tests;
