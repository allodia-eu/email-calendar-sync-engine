//! What the tests of the feed contract share: one account, one scope, small scripts of changes.

use engine_core::{
    ids::{AccountId, MailboxId, MessageId, ProviderKey},
    mail::{Keyword, MailState, MailStateChange, Message, SystemKeyword},
    membership::Memberships,
    sync::{JmapDataType, MailboxWindows, SyncScope, SyncState, SyncWindow},
};

use crate::{Checkpoint, Collected, FeedScope, FeedTuning, MailFeed, PassFailure, RAW_STATE_FEED};

pub(crate) fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

pub(crate) fn folder(id: &str) -> MailboxId {
    MailboxId::try_from(id).unwrap()
}

pub(crate) fn key(id: &str) -> ProviderKey {
    ProviderKey::new(id).unwrap()
}

pub(crate) fn message(id: &str) -> Message {
    Message::new(
        MessageId::try_from(id).unwrap(),
        Memberships::of_one(folder("inbox")),
    )
}

/// `id`, flagged where it lies.
pub(crate) fn flagged(id: &str) -> MailStateChange {
    let flags = [Keyword::system(SystemKeyword::Flagged)];
    MailStateChange::keywords(key(id), flags.into_iter().collect())
}

/// `id`, now filed in `to` alone.
pub(crate) fn moved(id: &str, to: &str) -> MailStateChange {
    let state = MailState {
        mailboxes: Some(Memberships::of_one(folder(to))),
        ..MailState::default()
    };
    MailStateChange::new(key(id), state)
}

/// An account-wide scope of mail.
pub(crate) fn scope() -> FeedScope {
    let mail = SyncScope::JmapType {
        account: account(),
        data_type: JmapDataType::Email,
    };
    FeedScope::new(mail, RAW_STATE_FEED)
}

pub(crate) fn at(state: &str) -> Checkpoint {
    Checkpoint::new(scope(), SyncState::new(state))
}

/// A whole pass of `feed` over `scope`, without a window.
pub(crate) async fn read(
    feed: &dyn MailFeed,
    scope: &FeedScope,
    from: Option<&Checkpoint>,
) -> Result<Collected, PassFailure> {
    read_within(feed, scope, from, MailboxWindows::new(SyncWindow::full())).await
}

/// A whole pass of `feed` over `scope` within `window`.
pub(crate) async fn read_within(
    feed: &dyn MailFeed,
    scope: &FeedScope,
    from: Option<&Checkpoint>,
    window: MailboxWindows,
) -> Result<Collected, PassFailure> {
    Collected::read(feed, scope, from, window, FeedTuning::default())
        .await
        .map_err(|stopped| stopped.failure)
}
