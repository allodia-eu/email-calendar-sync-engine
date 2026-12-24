//! The listing of the ids that ends a walk of more than one page, or one that stopped short.

use std::collections::BTreeSet;

use engine_core::{ids::ProviderKey, sync::Keyed};
use serde_json::Value;

use super::{End, Order, Walk, WalkPage};
use crate::{error::JmapError, fetch::get_ids};

/// How many times [`Walk::settle`] lists the ids again before the pass fails as unsettled.
const LISTINGS: usize = 3;
/// How many ids one page of the closing listing asks for. It fetches no objects, so
/// `maxObjectsInGet` does not bound it; a server caps it as it likes and says so in `limit`, and
/// a listing answered in one page is answered at once.
const LISTING_PAGE: usize = 5_000;

impl Walk<'_, '_> {
    /// What the walk may have missed, once it is done: nothing for a walk of one page that listed
    /// all the server counted, whose query was answered at once; otherwise the objects a closing
    /// listing names that the walk did not see.
    ///
    /// A server may count more than it lists, once or on every call. A listing that ends short of
    /// the count is taken when it gives the same ids as the one before it, the walk's own pages
    /// being the first; otherwise the ids are listed again. Two things are never taken from it:
    ///
    /// - That an id named by the walk or an earlier listing is gone. Every id any listing named is
    ///   fetched, and the server answers for each.
    /// - That there is nothing, once this walk was named something. The other way round, a walk
    ///   that was listed nothing is over when a listing names anything: the next pass pages through
    ///   it.
    ///
    /// # Errors
    ///
    /// The requests' own errors, and [`JmapError::Unsettled`] when no listing of a server-ordered
    /// query holds still, when none that stops short gives the same ids as the one before it, or
    /// when a listing names something after the walk was listed nothing.
    pub(crate) async fn settle<T: Keyed>(
        &mut self,
        normalize: impl Fn(&Value) -> Result<T, JmapError> + Copy,
    ) -> Result<WalkPage<T>, JmapError> {
        let short_walk = self.end == Some(End::Short);
        if self.pages <= 1 && self.resumed.is_empty() && !short_walk {
            return Ok(WalkPage {
                changed: Vec::new(),
                present: Vec::new(),
                total: self.total,
            });
        }
        let mut unsettled = self.unsettled("its ids were never listed");
        let mut short: Option<BTreeSet<ProviderKey>> = None;
        let mut missed: BTreeSet<ProviderKey> = BTreeSet::new();
        for _ in 0..LISTINGS {
            let mut listing = Walk {
                with_objects: false,
                ..Walk::new(
                    self.fetch,
                    self.sort.clone(),
                    self.filter.clone(),
                    self.order,
                    LISTING_PAGE.max(self.limit),
                )
            };
            let mut listed = Ok(());
            while listed.is_ok() && !listing.is_done() {
                listed = listing.next(normalize).await.map(drop);
            }
            // A resumed walk read everything up to where it resumed before it was interrupted:
            // only what the listing places after that is still to be fetched.
            // A listing that names none of the ids it resumed after says so only when it is taken,
            // for they may be gone; one listed again may have stopped before them.
            let resumed_at = listing
                .trail
                .iter()
                .rposition(|id| self.resumed.contains(id));
            let unseen: Vec<ProviderKey> = listing.trail[resumed_at.map_or(0, |at| at + 1)..]
                .iter()
                .filter(|id| !self.seen.contains(*id))
                .cloned()
                .collect();
            if self.resumed.is_empty() || resumed_at.is_some() {
                missed.extend(unseen.iter().cloned());
            }
            if short_walk && self.seen.is_empty() && !missed.is_empty() {
                let counted = self.total.unwrap_or(0);
                let why = format!("it counted {counted} and listed none, and then listed some");
                return Err(self.unsettled(why));
            }
            match listed {
                // A listing that lost its place moved under it: list again.
                Err(error @ JmapError::Unsettled { .. }) => {
                    unsettled = error;
                    continue;
                }
                other => other?,
            }
            if self.order == Order::Server && !listing.steady {
                unsettled = self.unsettled("it changed during every listing of its ids");
                continue;
            }
            if listing.end == Some(End::Short) {
                // What a resumed walk was told of before the interruption may be gone since.
                let named_some = self.seen.len() > self.resumed.len();
                let emptied = listing.seen.is_empty() && named_some;
                let agrees = *short.as_ref().unwrap_or(&self.seen) == listing.seen;
                if emptied || !agrees {
                    let why = if emptied {
                        "it listed ids, and then none while it still counted some"
                    } else {
                        "it counted more than it listed, and no two listings gave the same ids"
                    };
                    unsettled = self.unsettled(why);
                    short = Some(listing.seen);
                    continue;
                }
            }
            missed.extend(unseen);
            let missed: Vec<ProviderKey> = missed.into_iter().collect();
            let mut changed = Vec::new();
            for chunk in missed.chunks(self.limit) {
                changed.extend(get_ids(self.fetch, chunk, normalize).await?);
            }
            // An id destroyed between the listing and its `/get` is answered as `notFound`, and
            // is not present.
            let fetched: BTreeSet<&ProviderKey> = changed.iter().map(Keyed::provider_key).collect();
            let present: Vec<ProviderKey> = missed
                .into_iter()
                .filter(|id| fetched.contains(id))
                .collect();
            self.seen.extend(present.iter().cloned());
            return Ok(WalkPage {
                changed,
                present,
                total: listing.total.or(self.total),
            });
        }
        Err(unsettled)
    }
}
