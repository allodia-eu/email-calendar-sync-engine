//! A store and servers for lists of a few seconds' mail, as simple as what they stand for allows.

use std::collections::BTreeSet;

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::{MailListRow, MailPosition, Message},
    membership::Memberships,
};
use engine_provider::{
    AccountInfo, ListPage, ListPlace, MailList, MailQueries, ProviderError, ProviderResult,
};
use engine_search::SourceEntry;
use engine_store::MailPlace;

use super::super::*;

#[derive(Clone)]
pub(super) struct Filed {
    pub(super) account: &'static str,
    pub(super) key: String,
    /// Few enough that many messages share one.
    pub(super) second: usize,
    pub(super) mailboxes: BTreeSet<&'static str>,
    /// Whether it has been where it is since before the list was begun.
    pub(super) is_settled: bool,
}

pub(super) fn second(second: usize) -> UtcDateTime {
    format!("2026-03-10T09:00:0{second}Z").parse().unwrap()
}

impl Filed {
    pub(super) fn row(&self) -> MailListRow {
        let mailboxes = self.mailboxes.iter().map(|id| (*id).try_into().unwrap());
        let filed = Memberships::new(mailboxes).unwrap();
        let mut message = Message::new(self.key.as_str().try_into().unwrap(), filed);
        message.received_at = Some(second(self.second));
        MailListRow::project(&self.account.try_into().unwrap(), &message)
    }

    pub(super) fn is_in(&self, source: &MailSource) -> bool {
        let mailbox = source.mailbox.key().as_str();
        self.account == source.account.as_str() && self.mailboxes.contains(mailbox)
    }
}

/// The rows of `source` in `mail` that `is_wanted`, in the list's order, and whether there are more
/// than `limit`.
fn cut(
    mail: &[Filed],
    source: &MailSource,
    limit: usize,
    is_wanted: impl Fn(&MailPosition) -> bool,
) -> (Vec<MailListRow>, bool) {
    let of_it = mail.iter().filter(|m| m.is_in(source)).map(Filed::row);
    let mut rows: Vec<MailListRow> = of_it.filter(|row| is_wanted(&row.position())).collect();
    rows.sort_by_key(|row| core::cmp::Reverse(row.position()));
    let more = rows.len() > limit;
    rows.truncate(limit);
    (rows, more)
}

/// A store that holds each mailbox from a second on, or whole.
pub(super) struct Copy {
    pub(super) mail: Vec<Filed>,
    pub(super) depths: BTreeMap<MailSource, Option<usize>>,
    pub(super) unsynced: BTreeSet<MailSource>,
}

#[async_trait]
impl MailAfter for Copy {
    async fn mail_after(
        &self,
        places: &[MailPlace],
        limit: usize,
    ) -> engine_store::Result<Vec<HeldMail>> {
        let held = |place: &MailPlace| {
            let source = MailSource::new(place.account.clone(), place.mailbox.clone());
            if self.unsynced.contains(&source) {
                return HeldMail::NotHeld;
            }
            let since = self.depths[&source].map(second);
            let (rows, more) = cut(&self.mail, &source, limit, |at| {
                at.date >= since && place.after.as_ref().is_none_or(|place| at < place)
            });
            HeldMail::Held { rows, more, since }
        };
        Ok(places.iter().map(held).collect())
    }
}

/// The server of one account.
#[derive(Clone)]
pub(super) struct Server {
    pub(super) account: AccountId,
    pub(super) mail: Vec<Filed>,
    /// The most messages of one second it gives.
    pub(super) most: Option<usize>,
    pub(super) fails: BTreeSet<MailSource>,
}

impl Account for Server {
    fn info(&self) -> AccountInfo {
        AccountInfo {
            account: self.account.clone(),
        }
    }

    fn mail_queries(&self) -> Option<&dyn MailQueries> {
        Some(self)
    }
}

impl Server {
    fn is_crowded(&self, source: &MailSource, at: UtcDateTime) -> bool {
        let of_it = self.mail.iter().filter(|m| m.is_in(source));
        let count = of_it.filter(|m| second(m.second) == at).count();
        self.most.is_some_and(|most| count > most)
    }

    fn rows(&self, source: &MailSource, start: &ListStart, limit: usize) -> SourceRows {
        let (mut rows, mut more) = cut(&self.mail, source, limit, |at| match start {
            ListStart::Top => true,
            ListStart::After(place) => at < place,
            ListStart::Before(instant) => at.date < Some(*instant),
        });
        let mut reach = Reach::Whole;
        // The second of the place is read again, to order what is left of it.
        let here = match start {
            ListStart::After(place) => place.date,
            _ => None,
        };
        let dates = rows.iter().filter_map(|row| row.mail.date_utc);
        let mut seconds = here.into_iter().chain(dates);
        if let Some(at) = seconds.find(|at| self.is_crowded(source, *at)) {
            rows.retain(|row| row.mail.date_utc > Some(at));
            more = false;
            reach = Reach::Above {
                at,
                bound: u32::try_from(self.most.unwrap()).unwrap(),
                // By the bound it was asked with. No list from both asks with a larger one.
                rest: Rest::Elsewhere,
            };
        }
        let entries = rows.into_iter().map(|row| SourceEntry::Row(Box::new(row)));
        SourceRows {
            entries: entries.collect(),
            more,
            reach,
            by: AnsweredBy::Server,
            total: None,
            unplaced: Vec::new(),
        }
    }
}

#[async_trait]
impl MailQueries for Server {
    async fn page(&self, _: &MailList, _: u32, _: u32) -> ProviderResult<ListPage> {
        unreachable!("a list is not read by position")
    }

    async fn page_after(
        &self,
        places: &[ListPlace],
        limit: NonZeroU32,
        _: TieBound,
    ) -> Vec<ProviderResult<SourceAnswer>> {
        let limit = usize::try_from(limit.get()).unwrap();
        let read = |place: &ListPlace| {
            let source = MailSource::new(self.account.clone(), place.mailbox.clone());
            if self.fails.contains(&source) {
                return Err(ProviderError::retryable("away"));
            }
            Ok(SourceAnswer::Rows(self.rows(&source, &place.start, limit)))
        };
        places.iter().map(read).collect()
    }
}
