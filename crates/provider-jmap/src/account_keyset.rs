//! A mailbox's list from a place in it on (RFC 8621 §4.4): what a list paged by its own order is
//! read with.
//!
//! The place is a date and an id, and no `anchor`: an anchor is an id the server has to still
//! find in the list, and the message may be gone or filed elsewhere by the next page. `before`
//! and `after` on `receivedAt` need nothing to be there (§4.4.1: `before` excludes its instant,
//! `after` includes it).
//!
//! `receivedAt` sorts to the second at best, and the order of equal dates is the server's own
//! (RFC 8620 §5.5). So the messages of one second are read whole and ordered here by id. A page
//! is one request: the rest of the second the last one ended in, the mail before it and the
//! mailbox. Where the page's own end falls among messages of one second, a further request reads
//! that second whole.

use core::{num::NonZeroU32, time::Duration};

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{MailListRow, MailPosition},
    time::UtcDateTime,
};
use engine_provider::{Account, ProviderResult, TieBound};
use engine_search::{Reach, SourceAnswer, SourceEntry, SourceRows, Unavailable};
use serde_json::{Map, Value, json};

use crate::{
    JmapAccount,
    error::JmapError,
    json::received_at,
    mail::IMPORTANCE_PROPERTIES,
    readable::{Readable, readable_message},
    request::{CallId, Request, ResultRef, capability, with_back_reference},
    response::Response,
    sync_ops::{keys, objects},
};

/// What a row holds of its message ([`MailListRow`]), so that a row read here is the one a store
/// has of the same message.
const ROW: &[&str] = &[
    "id",
    "threadId",
    "mailboxIds",
    "keywords",
    "size",
    "receivedAt",
    "messageId",
    "from",
    "subject",
    "preview",
    "hasAttachment",
    IMPORTANCE_PROPERTIES[0],
    IMPORTANCE_PROPERTIES[1],
    IMPORTANCE_PROPERTIES[2],
];

const SECOND: Duration = Duration::from_secs(1);

impl JmapAccount {
    /// What [`MailQueries::page_after`](engine_provider::MailQueries::page_after) answers.
    pub(crate) async fn list_after(
        &self,
        mailbox: &MailboxId,
        after: Option<&MailPosition>,
        limit: NonZeroU32,
        TieBound(bound): TieBound,
    ) -> ProviderResult<SourceAnswer> {
        let here = match after {
            None => None,
            // Among the undated mail of a copy, which is after every message a server dates.
            Some(MailPosition { date: None, .. }) => return Ok(ended()),
            Some(MailPosition { date: Some(at), .. }) => Some(second_of(*at)?),
        };
        let account = self.provider.mail_account()?;
        let executor = self.provider.executor.as_ref();
        // One more than is wanted of each says whether there are others. The messages are read by
        // back-reference in the same request, so a query names no more than one `Email/get` gives.
        let most = executor.session().limits().max_objects_in_get.max(2);
        let one_more = |wanted: NonZeroU32| {
            let wanted = usize::try_from(wanted.get()).unwrap_or(most);
            wanted.saturating_add(1).min(most)
        };
        let (rows, a_second) = (one_more(limit), one_more(bound));

        let mut request = Request::new([capability::CORE, capability::MAIL]);
        let ask = Ask {
            account: &account,
            mailbox,
        };
        let folder = request.invoke(
            "Mailbox/get",
            json!({
                "accountId": account,
                "ids": [mailbox.as_str()],
                "properties": ["id", "totalEmails"],
            }),
        );
        let tied = match here {
            Some(second) => Some(ask.list(&mut request, Span::within(second)?, a_second)),
            None => None,
        };
        let older = Span {
            from: None,
            before: here,
        };
        let older = ask.list(&mut request, older, rows);
        let response = executor.execute(&request).await?;

        // Read first: a server may refuse to query a mailbox it does not have.
        let folder = response.result(&folder)?;
        let Some(folder) = objects(folder, |folder| Ok(folder.clone()))?.pop() else {
            return Ok(SourceAnswer::Unavailable(Unavailable::NoSuchMailbox));
        };
        let mut page = SourceRows {
            entries: Vec::new(),
            more: false,
            reach: Reach::Whole,
            total: folder.get("totalEmails").and_then(Value::as_u64),
            unplaced: Vec::new(),
        };
        if let (Some(tied), Some(second)) = (tied, here) {
            let mut tied = self.read(&response, &tied)?;
            if tied.is_cut() {
                return Ok(stop(page, second, &tied));
            }
            tied.entries
                .retain(|entry| after.is_none_or(|after| entry.position() < *after));
            add(&mut page, tied);
        }

        let mut older = self.read(&response, &older)?;
        if !older.is_cut() {
            add(&mut page, older);
            return Ok(SourceAnswer::Rows(page));
        }
        // The list goes on, perhaps within the second of the last message named: what was read of
        // that second is any part of it.
        let Some(oldest) = older.entries.last().and_then(|entry| entry.position().date) else {
            let error = JmapError::protocol("Email/get gave no receivedAt for any message");
            return Err(error.into());
        };
        let last = second_of(oldest)?;
        let next_second = Span::within(last)?.before;
        older
            .entries
            .retain(|entry| entry.position().date >= next_second);
        let wanted = (older.given - 1).max(1);
        add(&mut page, older);
        if page.entries.len() >= wanted {
            page.more = true;
            return Ok(SourceAnswer::Rows(page));
        }

        let mut request = Request::new([capability::CORE, capability::MAIL]);
        let tied = ask.list(&mut request, Span::within(last)?, a_second);
        let beyond = Span {
            from: None,
            before: Some(last),
        };
        let beyond = ask.query(&mut request, beyond, 1);
        let response = executor.execute(&request).await?;
        let tied = self.read(&response, &tied)?;
        if tied.is_cut() {
            return Ok(stop(page, last, &tied));
        }
        add(&mut page, tied);
        page.more = !keys(response.result(&beyond)?, "ids")?.is_empty();
        Ok(SourceAnswer::Rows(page))
    }

    /// The messages one query named, in the list's order.
    fn read(&self, response: &Response, listed: &Listed) -> Result<Messages, JmapError> {
        let query = response.result(&listed.query)?;
        let cap = query.get("limit").and_then(Value::as_u64);
        let cap = cap.and_then(|cap| usize::try_from(cap).ok());
        let account = &self.info().account;
        let mut messages = Messages {
            entries: Vec::new(),
            unplaced: Vec::new(),
            named: keys(query, "ids")?.len(),
            given: cap.map_or(listed.asked, |cap| cap.min(listed.asked)).max(1),
        };
        let read = objects(response.result(&listed.get)?, |value| {
            Ok((readable_message(value)?, received_at(value)))
        })?;
        for message in read {
            match message {
                (Readable::Read(message), Some(_)) => {
                    let row = Box::new(MailListRow::project(account, &message));
                    messages.entries.push(SourceEntry::Row(row));
                }
                (Readable::Unreadable(key), Some(date)) => {
                    let date = Some(date);
                    let entry = SourceEntry::Unreadable(MailPosition { date, key });
                    messages.entries.push(entry);
                }
                (Readable::Read(message), None) => messages.unplaced.push(message.id.key().clone()),
                (Readable::Unreadable(key), None) => messages.unplaced.push(key),
            }
        }
        messages
            .entries
            .sort_by_key(|entry| core::cmp::Reverse(entry.position()));
        Ok(messages)
    }
}

/// The dates a query is held to: from an instant on, and before another.
#[derive(Clone, Copy)]
struct Span {
    from: Option<UtcDateTime>,
    before: Option<UtcDateTime>,
}

impl Span {
    /// The second that begins at `second`.
    fn within(second: UtcDateTime) -> Result<Self, JmapError> {
        let next = second.checked_add(SECOND).ok_or_else(out_of_range)?;
        Ok(Self {
            from: Some(second),
            before: Some(next),
        })
    }
}

/// The mailbox the queries of a page are about.
struct Ask<'a> {
    account: &'a str,
    mailbox: &'a MailboxId,
}

/// A query and the reading of what it named.
struct Listed {
    query: CallId,
    get: CallId,
    asked: usize,
}

impl Ask<'_> {
    /// The newest `limit` messages of `span`, by id.
    fn query(&self, request: &mut Request, span: Span, limit: usize) -> CallId {
        let mut filter = Map::new();
        filter.insert("inMailbox".to_owned(), json!(self.mailbox.as_str()));
        for (name, instant) in [("after", span.from), ("before", span.before)] {
            if let Some(instant) = instant {
                filter.insert(name.to_owned(), json!(instant.to_string()));
            }
        }
        request.invoke(
            "Email/query",
            json!({
                "accountId": self.account,
                "filter": filter,
                "sort": [{ "property": "receivedAt", "isAscending": false }],
                "limit": limit,
            }),
        )
    }

    /// The newest `limit` messages of `span`.
    fn list(&self, request: &mut Request, span: Span, limit: usize) -> Listed {
        let query = self.query(request, span, limit);
        let arguments = Map::from_iter([
            ("accountId".to_owned(), json!(self.account)),
            ("properties".to_owned(), json!(ROW)),
        ]);
        let ids = ResultRef::new(&query, "Email/query", "/ids");
        let get = request.invoke("Email/get", with_back_reference(arguments, "ids", &ids));
        Listed {
            query,
            get,
            asked: limit,
        }
    }
}

/// The messages of one query.
struct Messages {
    entries: Vec<SourceEntry>,
    unplaced: Vec<ProviderKey>,
    /// How many the server named.
    named: usize,
    /// How many it would name at most: what was asked for, or its own lower limit.
    given: usize,
}

impl Messages {
    /// Whether there may be others that were not named.
    fn is_cut(&self) -> bool {
        self.named >= self.given
    }
}

/// Adds `messages`, which come after everything in `page`.
fn add(page: &mut SourceRows, messages: Messages) {
    page.entries.extend(messages.entries);
    page.unplaced.extend(messages.unplaced);
}

/// `page`, ending above `second`, of which `tied` is only a part.
fn stop(mut page: SourceRows, second: UtcDateTime, tied: &Messages) -> SourceAnswer {
    page.more = false;
    page.reach = Reach::Above {
        at: second,
        bound: u32::try_from(tied.given - 1).unwrap_or(u32::MAX),
    };
    SourceAnswer::Rows(page)
}

/// A mailbox read to its end.
fn ended() -> SourceAnswer {
    SourceAnswer::Rows(SourceRows {
        entries: Vec::new(),
        more: false,
        reach: Reach::Whole,
        total: None,
        unplaced: Vec::new(),
    })
}

/// The first instant of the second `at` is in.
fn second_of(at: UtcDateTime) -> Result<UtcDateTime, JmapError> {
    let nanoseconds = Duration::from_nanos(u64::from(at.nanosecond()));
    at.checked_sub(nanoseconds).ok_or_else(out_of_range)
}

fn out_of_range() -> JmapError {
    JmapError::protocol("a receivedAt at the end of the calendar")
}

#[cfg(test)]
#[path = "account_keyset_tests.rs"]
mod tests;
