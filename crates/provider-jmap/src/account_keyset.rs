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
//! is one request, for all of the account's mailboxes it lists: of each the rest of the second the
//! last one ended in and the mail before it, and the mailboxes themselves. Where what is read of
//! some ends among messages of one second, a further request reads those seconds whole. Only an
//! account with more mailboxes in one list than the server takes calls for
//! (`maxCallsInRequest`) is asked in several.

use core::{num::NonZeroU32, time::Duration};

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{MailListRow, MailPosition},
    time::UtcDateTime,
};
use engine_provider::{Account, ListPlace, ListStart, ProviderError, ProviderResult, TieBound};
use engine_search::{AnsweredBy, Reach, Rest, SourceAnswer, SourceEntry, SourceRows, Unavailable};
use futures_util::future::join_all;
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

/// The most calls one place takes: a query and a get for the second it is in, and for what is
/// older.
const CALLS: usize = 4;

/// How many messages a query names.
#[derive(Clone, Copy)]
struct Most {
    /// Of a page.
    rows: usize,
    /// Of a second read whole.
    a_second: usize,
    /// Whether the server's own limit is below what was asked for a second.
    is_capped: bool,
}

impl JmapAccount {
    /// What [`MailQueries::page_after`](engine_provider::MailQueries::page_after) answers.
    pub(crate) async fn list_after(
        &self,
        places: &[ListPlace],
        limit: NonZeroU32,
        TieBound(bound): TieBound,
    ) -> Vec<ProviderResult<SourceAnswer>> {
        let limits = self.provider.executor.session().limits();
        // One more than is wanted of each says whether there are others. The messages are read by
        // back-reference in the same request, so a query names no more than one `Email/get` gives.
        let most = limits.max_objects_in_get.max(2);
        let one_more = |wanted: NonZeroU32| {
            let wanted = usize::try_from(wanted.get()).unwrap_or(usize::MAX);
            wanted.saturating_add(1)
        };
        let most = Most {
            rows: one_more(limit).min(most),
            a_second: one_more(bound).min(most),
            is_capped: one_more(bound) > most,
        };
        // Beside the one call for the mailboxes.
        let at_once = limits.max_calls_in_request.saturating_sub(1) / CALLS;
        let batches = places.chunks(at_once.max(1));
        let read = batches.map(|places| async move {
            self.list_batch(places, most)
                .await
                .unwrap_or_else(|error| for_each_of(places, &error))
        });
        join_all(read).await.into_iter().flatten().collect()
    }

    /// The rows of `places`, by one request, and another where some end inside a second.
    async fn list_batch(
        &self,
        places: &[ListPlace],
        most: Most,
    ) -> ProviderResult<Vec<ProviderResult<SourceAnswer>>> {
        let account = self.provider.mail_account()?;
        let executor = self.provider.executor.as_ref();
        let ask = |mailbox| Ask {
            account: &account,
            mailbox,
        };
        let mut request = Request::new([capability::CORE, capability::MAIL]);
        let ids: Vec<&str> = places.iter().map(|place| place.mailbox.as_str()).collect();
        let folders = request.invoke(
            "Mailbox/get",
            json!({
                "accountId": account,
                "ids": ids,
                "properties": ["id", "totalEmails"],
            }),
        );
        let mut asked = Vec::with_capacity(places.len());
        for place in places {
            asked.push(ask(&place.mailbox).from(&mut request, &place.start, most));
        }
        let response = executor.execute(&request).await?;

        let mut seconds = Request::new([capability::CORE, capability::MAIL]);
        let mut read = Vec::with_capacity(places.len());
        for (place, asked) in places.iter().zip(asked) {
            let first = asked
                .and_then(|asked| self.first_read(&response, &folders, place, &asked, most))
                .map(|first| match first {
                    First::Whole(answer) => (answer, None),
                    First::UpTo(second, rows) => {
                        let ask = ask(&place.mailbox);
                        let tied = ask.list(&mut seconds, second.span(), most.a_second);
                        (SourceAnswer::Rows(rows), Some((second, tied)))
                    }
                });
            read.push(first);
        }
        let ends_inside = |read: &Result<_, _>| matches!(read, Ok((_, Some(_))));
        let response = if read.iter().any(ends_inside) {
            executor
                .execute(&seconds)
                .await
                .map_err(ProviderError::from)
        } else {
            Ok(response)
        };
        let whole = read.into_iter().map(|read| match read? {
            (SourceAnswer::Rows(rows), Some((second, tied))) => {
                let response = response.as_ref();
                let response = response.map_err(|error| error.reworded(error.detail()))?;
                Ok(with_second(rows, second, self.read(response, &tied)?, most))
            }
            (answer, _) => Ok(answer),
        });
        Ok(whole.collect())
    }

    /// What the first request read of `place`.
    fn first_read(
        &self,
        response: &Response,
        folders: &CallId,
        place: &ListPlace,
        asked: &Asked,
        most: Most,
    ) -> Result<First, JmapError> {
        // Read first: a server may refuse to query a mailbox it does not have.
        let folders = objects(response.result(folders)?, |folder| Ok(folder.clone()))?;
        let id = place.mailbox.as_str();
        let Some(folder) = folders.iter().find(|folder| folder["id"] == *id) else {
            let none = SourceAnswer::Unavailable(Unavailable::NoSuchMailbox);
            return Ok(First::Whole(none));
        };
        let mut page = SourceRows {
            entries: Vec::new(),
            more: false,
            reach: Reach::Whole,
            by: AnsweredBy::Server,
            total: folder.get("totalEmails").and_then(Value::as_u64),
            unplaced: Vec::new(),
        };
        let Some(older) = &asked.older else {
            return Ok(First::Whole(SourceAnswer::Rows(page)));
        };
        if let (Some((second, tied)), ListStart::After(after)) = (&asked.tied, &place.start) {
            let mut tied = self.read(response, tied)?;
            if tied.is_cut() {
                return Ok(First::Whole(stop(page, second.first, &tied, most)));
            }
            tied.entries.retain(|entry| entry.position() < *after);
            add(&mut page, tied);
        }

        let mut older = self.read(response, older)?;
        if !older.is_cut() {
            add(&mut page, older);
            return Ok(First::Whole(SourceAnswer::Rows(page)));
        }
        // The list goes on, perhaps within the second of the last message named: what was read of
        // that second is any part of it.
        let Some(oldest) = older.entries.last().and_then(|entry| entry.position().date) else {
            let error = "Email/get gave no receivedAt for any message";
            return Err(JmapError::protocol(error));
        };
        let last = Second::of(oldest)?;
        older
            .entries
            .retain(|entry| entry.position().date >= Some(last.next));
        let wanted = (older.given - 1).max(1);
        add(&mut page, older);
        page.more = true;
        Ok(if page.entries.len() >= wanted {
            First::Whole(SourceAnswer::Rows(page))
        } else {
            First::UpTo(last, page)
        })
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

/// One second of arrivals.
#[derive(Clone, Copy)]
struct Second {
    /// Its first instant.
    first: UtcDateTime,
    /// The first instant after it.
    next: UtcDateTime,
}

impl Second {
    /// The second `at` is in.
    fn of(at: UtcDateTime) -> Result<Self, JmapError> {
        let out_of_range = || JmapError::protocol("a receivedAt at the end of the calendar");
        let nanoseconds = Duration::from_nanos(u64::from(at.nanosecond()));
        let first = at.checked_sub(nanoseconds).ok_or_else(out_of_range)?;
        let next = first.checked_add(SECOND).ok_or_else(out_of_range)?;
        Ok(Self { first, next })
    }

    fn span(self) -> Span {
        Span {
            from: Some(self.first),
            before: Some(self.next),
        }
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

/// What was asked for one place.
struct Asked {
    /// The second it is in, and the messages of it.
    tied: Option<(Second, Listed)>,
    /// The messages older than that. `None` where there are none by the place itself.
    older: Option<Listed>,
}

/// What a first request read of a place.
enum First {
    /// All a page needs.
    Whole(SourceAnswer),
    /// The rows above a second, which is still to be read whole.
    UpTo(Second, SourceRows),
}

impl Ask<'_> {
    /// The messages from `start` on.
    fn from(
        &self,
        request: &mut Request,
        start: &ListStart,
        most: Most,
    ) -> Result<Asked, JmapError> {
        let (tied, before) = match start {
            ListStart::Top => (None, None),
            ListStart::Before(instant) => (None, Some(*instant)),
            // Among the undated mail of a copy, which is after every message a server dates.
            ListStart::After(MailPosition { date: None, .. }) => {
                return Ok(Asked {
                    tied: None,
                    older: None,
                });
            }
            ListStart::After(MailPosition { date: Some(at), .. }) => {
                let second = Second::of(*at)?;
                let tied = self.list(request, second.span(), most.a_second);
                (Some((second, tied)), Some(second.first))
            }
        };
        let older = Span { from: None, before };
        let older = Some(self.list(request, older, most.rows));
        Ok(Asked { tied, older })
    }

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

/// `page`, which ends above `second`, with what was read of that second. It goes on past the page,
/// or it would not have been read; should its messages have gone in between, the next page says
/// whether that was the end.
fn with_second(mut page: SourceRows, second: Second, tied: Messages, most: Most) -> SourceAnswer {
    if tied.is_cut() {
        return stop(page, second.first, &tied, most);
    }
    add(&mut page, tied);
    SourceAnswer::Rows(page)
}

/// `page`, ending above `second`, of which `tied` is only a part. Whether a larger bound would read
/// the rest is what the server's own limits say.
fn stop(mut page: SourceRows, second: UtcDateTime, tied: &Messages, most: Most) -> SourceAnswer {
    let is_the_servers = most.is_capped || tied.given < most.a_second;
    page.more = false;
    page.reach = Reach::Above {
        at: second,
        bound: u32::try_from(tied.given - 1).unwrap_or(u32::MAX),
        rest: if is_the_servers {
            Rest::Nowhere
        } else {
            Rest::Elsewhere
        },
    };
    SourceAnswer::Rows(page)
}

/// The failure of a whole request, for each place it was about.
fn for_each_of(places: &[ListPlace], error: &ProviderError) -> Vec<ProviderResult<SourceAnswer>> {
    let same = |_| Err(error.reworded(error.detail()));
    places.iter().map(same).collect()
}

#[cfg(test)]
#[path = "account_keyset_tests.rs"]
mod tests;
