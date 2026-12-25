//! A delta page that names one message several times, brought to what its entries say in order.
//!
//! Microsoft documents that an answer may name an item several times
//! (<https://learn.microsoft.com/en-us/graph/delta-query-overview>), and promises no order. The
//! entries are read in the order they came.
//!
//! Handed on as they came, two entries of one message would not end as the later one says:
//!
//! - A page's removals ride on its first chunk, and a store applies a chunk's whole messages before
//!   its removals. So whether a removal or a whole entry wins would depend on where the page is
//!   split.
//! - A state change is dropped when its message is whole in the same chunk, and overwritten when
//!   the whole entry comes in a later one. So a state change after a whole entry would be lost at
//!   every split, which is why it is read into the whole entry here.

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
/// Of the messages it removes, those not in `gone` were named again after.
///
/// The page's chunks then come to the same in any split. Across pages that takes a caller that
/// applies them one after the other, as the sync does. `Provider::sync_email` merges a pass into
/// one update, in which a message removed on one page and whole on a later one is still both.
pub(super) fn as_last_named(
    mut page: SyncPage<Message>,
    gone: &HashSet<ProviderKey>,
) -> SyncPage<Message> {
    let mut named = HashSet::new();
    page.changed.reverse();
    (page.changed).retain(|whole| named.insert(whole.id.key().clone()));
    page.changed.reverse();

    page.removed.retain(|key| gone.contains(key));
    if page.removed.is_empty() {
        return page;
    }
    let gone: HashSet<_> = page.removed.iter().collect();
    page.changed.retain(|whole| !gone.contains(whole.id.key()));
    page.patched.retain(|change| !gone.contains(&change.key));
    page.present.retain(|key| !gone.contains(key));
    page
}
