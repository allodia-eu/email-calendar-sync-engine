//! A boxed adapter hands on its own mail feed: the default behind the box would answer that it
//! has none, and its mail would be synced another way without a word.

use engine_core::ids::{AccountId, MailboxId};

use crate::{
    CalendarSync, CalendarWrites, Capabilities, Checkpoint, ConnectionInfo, FeedGuarantee,
    FeedPass, FeedScope, FeedTuning, MailFeed, MailboxWrites, PassFailure, Provider,
    RAW_STATE_FEED,
    feed_test_support::{account, folder},
};

/// An adapter whose feed lists one scope, or which has none.
struct Adapter {
    feeds: bool,
}

struct Feed(FeedScope);

impl MailFeed for Feed {
    fn scopes(&self) -> Vec<FeedScope> {
        vec![self.0.clone()]
    }

    fn scope_for(&self, _: &MailboxId) -> Option<FeedScope> {
        Some(self.0.clone())
    }

    fn guarantee(&self) -> FeedGuarantee {
        FeedGuarantee::EndsExplicitly
    }

    fn pass<'a>(
        &'a self,
        _: &'a FeedScope,
        _: Option<&'a Checkpoint>,
        _: engine_core::sync::MailboxWindows,
        _: FeedTuning,
    ) -> FeedPass<'a> {
        FeedPass::refused(PassFailure::InvalidCursor)
    }
}

impl Provider for Adapter {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(Capabilities::none().with_mail())
    }

    fn mail_feed(&self, account: &AccountId) -> Option<Box<dyn MailFeed + '_>> {
        let scope = FeedScope::new(self.email_scope(account), RAW_STATE_FEED);
        self.feeds
            .then(|| Box::new(Feed(scope)) as Box<dyn MailFeed>)
    }
}
impl CalendarSync for Adapter {}
impl CalendarWrites for Adapter {}
impl MailboxWrites for Adapter {}

#[test]
fn a_box_offers_the_feed_of_what_it_holds() {
    let boxed: Box<dyn Provider> = Box::new(Adapter { feeds: true });
    let feed = Provider::mail_feed(&boxed, &account()).expect("the adapter's own");
    let stored = FeedScope::new(boxed.email_scope(&account()), RAW_STATE_FEED);
    assert_eq!(feed.scopes(), [stored]);
    assert_eq!(feed.scope_for(&folder("inbox")), feed.scopes().pop());

    let without: Box<dyn Provider> = Box::new(Adapter { feeds: false });
    assert!(Provider::mail_feed(&without, &account()).is_none());
}
