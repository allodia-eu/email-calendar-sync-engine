//! A delta page that names one message several times, brought to what its entries say in order.
//!
//! Microsoft documents that an answer may
//! (<https://learn.microsoft.com/en-us/graph/delta-query-overview>), and not in what order. The
//! entries are read in the order they came.
//!
//! A page's removals and state changes ride on its first chunk, and a store applies a chunk's whole
//! messages before both. So two entries of one message, handed on as they came, would end by where
//! the page is split.

use std::collections::HashSet;

use engine_core::{
    ids::ProviderKey,
    mail::{MailState, MailStateChange, Message},
};
use engine_provider::SyncPage;

/// Reads a state change into the last whole message of its key in `changed`, where there is one.
///
/// The change stays among the page's state changes too: a sync window may drop the whole message
/// as too old, and a copy the store holds still takes the state.
pub(super) fn read_into_whole(changed: &mut [Message], change: &MailStateChange) {
    let whole = (changed.iter_mut()).rfind(|whole| *whole.id.key() == change.key);
    if let Some(whole) = whole {
        set_state(whole, change.state.clone());
    }
}

/// Gives `whole` the state as a store applies one to a row it holds: what `state` is silent about
/// stays.
fn set_state(whole: &mut Message, state: MailState) {
    let MailState {
        keywords,
        mailboxes,
        categories,
        revisions,
        last_modified,
    } = state;
    whole.keywords = keywords;
    if let Some(mailboxes) = mailboxes {
        whole.mailboxes = mailboxes;
    }
    if let Some(categories) = categories {
        whole.categories = categories;
    }
    whole.revisions = revisions.or(&whole.revisions);
    whole.last_modified = last_modified.or(whole.last_modified);
}

/// `page` with each message either removed or not, and whole at most once, as last named.
/// `standing` are the messages whose last entry is no `@removed`.
///
/// The page's chunks then come to the same in any split. Across pages that takes a caller that
/// applies them one after the other, as the sync does. `Provider::sync_email` merges a pass into
/// one update, in which a message removed on one page and whole on a later one is still both.
pub(super) fn as_last_named(
    mut page: SyncPage<Message>,
    standing: &HashSet<ProviderKey>,
) -> SyncPage<Message> {
    let mut named = HashSet::new();
    page.changed.reverse();
    (page.changed).retain(|whole| named.insert(whole.id.key().clone()));
    page.changed.reverse();

    page.removed.retain(|key| !standing.contains(key));
    if page.removed.is_empty() {
        return page;
    }
    let gone: HashSet<_> = page.removed.iter().collect();
    page.changed.retain(|whole| !gone.contains(whole.id.key()));
    page.patched.retain(|change| !gone.contains(&change.key));
    page.present.retain(|key| !gone.contains(key));
    page
}
