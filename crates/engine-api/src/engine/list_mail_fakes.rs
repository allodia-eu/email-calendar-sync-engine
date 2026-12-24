//! A store and servers for lists of a few days' mail, as simple as what they stand for allows, and
//! the engine's own store holding the same.

use std::collections::BTreeSet;

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::{MailListRow, MailPosition, Message},
    membership::Memberships,
    sync::{JmapDataType, MailboxWindows, StampedCursor, SyncScope, SyncState, SyncWindow},
    time::{CalendarDate, UtcDateTime},
};
use engine_provider::{
    AccountInfo, ListPage, ListPlace, MailList, MailQueries, ProviderError, ProviderResult,
};
use engine_search::{MailSource, SourceEntry};
use engine_store::{LeaseRequest, MailPlace, Store as _, WorkerId, contract::commit_mail};

use super::super::*;

#[derive(Clone)]
pub(super) struct Filed {
    pub(super) account: &'static str,
    pub(super) key: String,
    /// Few enough that many messages share one. All of a day's arrive at one instant.
    pub(super) day: usize,
    pub(super) mailboxes: BTreeSet<&'static str>,
    /// Whether it has been where it is since before the list was begun.
    pub(super) is_settled: bool,
}

/// When the messages of `day` arrive: at the very instant a copy of that day begins, or later.
pub(super) fn arrival(day: usize) -> UtcDateTime {
    let hour = if day.is_multiple_of(2) { 0 } else { 9 };
    format!("2026-03-1{day}T{hour:02}:00:00Z").parse().unwrap()
}

/// The date a copy that holds everything from `day` on is held to.
fn floor(day: usize) -> CalendarDate {
    format!("2026-03-1{day}").parse().unwrap()
}

/// The instant that date begins at.
pub(super) fn start_of(day: usize) -> UtcDateTime {
    format!("2026-03-1{day}T00:00:00Z").parse().unwrap()
}

impl Filed {
    fn message(&self) -> Message {
        let mailboxes = self.mailboxes.iter().map(|id| (*id).try_into().unwrap());
        let filed = Memberships::new(mailboxes).unwrap();
        let mut message = Message::new(self.key.as_str().try_into().unwrap(), filed);
        message.received_at = Some(arrival(self.day));
        message
    }

    pub(super) fn row(&self) -> MailListRow {
        MailListRow::project(&self.account.try_into().unwrap(), &self.message())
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

/// A store that holds each mailbox from a day on, or whole.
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
            let since = self.depths[&source].map(start_of);
            let (rows, more) = cut(&self.mail, &source, limit, |at| {
                at.date >= since && place.start.admits(at)
            });
            HeldMail::Held { rows, more, since }
        };
        Ok(places.iter().map(held).collect())
    }
}

impl Copy {
    /// Puts the same in the store of `engine`, as finished passes over each account's mail. It
    /// keeps the mail of an account in one scope, so one that is unsynced is so for all of its
    /// mailboxes: where the inbox is.
    pub(super) async fn put_in(&self, engine: &Engine) {
        for account in super::events::ACCOUNTS {
            let of_it = |source: &&MailSource| source.account.as_str() == account;
            let sources: Vec<&MailSource> = self.depths.keys().filter(of_it).collect();
            let scope = SyncScope::JmapType {
                account: account.try_into().unwrap(),
                data_type: JmapDataType::Email,
            };
            let is_inbox = |source: &&MailSource| source.mailbox.as_str() == "inbox";
            if self.unsynced.iter().filter(of_it).any(|s| is_inbox(&s)) {
                let worker =
                    LeaseRequest::new(WorkerId::new("w"), core::time::Duration::from_secs(60));
                let claim = engine
                    .store
                    .claim_sync_scope(scope.account().clone(), &scope, worker);
                let lease = claim.await.unwrap().lease;
                engine.store.forget_scope(lease).await.unwrap();
                continue;
            }
            let windows = sources.iter().map(|source| {
                let window = self.depths[source]
                    .map_or_else(SyncWindow::full, |day| SyncWindow::since(floor(day)));
                (source.mailbox.clone(), window)
            });
            // The account's own window is no mailbox's of the list.
            let account = MailboxWindows::new(SyncWindow::since(floor(9)));
            let windows = windows.fold(account, |all, (mailbox, own)| all.deepen(mailbox, own));
            let cursor = StampedCursor::new(SyncState::new("s"), windows).to_state();
            let of_it = self
                .mail
                .iter()
                .filter(|m| m.account == scope.account().as_str());
            let mail = of_it.map(Filed::message).collect();
            commit_mail(&engine.store, &scope, mail, Some(&cursor)).await;
        }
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
        let count = of_it.filter(|m| arrival(m.day) == at).count();
        self.most.is_some_and(|most| count > most)
    }

    fn rows(&self, source: &MailSource, start: &ListStart, limit: usize) -> SourceRows {
        let (mut rows, mut more) = cut(&self.mail, source, limit, |at| start.admits(at));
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
