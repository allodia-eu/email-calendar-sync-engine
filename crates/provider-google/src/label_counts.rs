//! The message counts of the account's labels.
//!
//! `users.labels.list` carries no counts; `users.labels.get` carries `messagesTotal` and
//! `messagesUnread` (and the thread forms, which a [`Mailbox`] does not hold). So the counts cost
//! one `GET` per label on every folder-list pass. They are fanned out at the width every other
//! Gmail fan-out uses ([`MAX_CONCURRENT_GETS`]) rather than sent as a batch, for the reasons
//! `fetch.rs` gives for the batch endpoint, and each costs one quota unit (`quota.rs`), so an
//! account of 60 labels spends 60 of its 6,000 per minute, in three rounds of round trips.
//!
//! A count is a convenience beside the list, so no failure here fails it: a label whose `GET`
//! fails keeps `None`, which a host reads as "not reported" and never as zero.

use engine_core::mail::Mailbox;
use futures_util::{StreamExt, stream};

use crate::{
    fetch::{MAX_CONCURRENT_GETS, USERS_ME},
    normalize::label_count,
    transport::GoogleClient,
};

/// Fills `total_count` and `unread_count` on each of `mailboxes` from its label.
///
/// Every mailbox here is a label, so each is asked; the synthetic archive home is appended by the
/// caller afterwards and has no label to ask (and no count that would mean anything: it is "all
/// mail" less what is filed, which no single `labels.get` reports).
pub(crate) async fn fill(client: &GoogleClient, mailboxes: &mut [Mailbox]) {
    let ids: Vec<String> = mailboxes.iter().map(|m| m.id.as_str().to_owned()).collect();
    let counted: Vec<(Option<u32>, Option<u32>)> = stream::iter(
        ids.into_iter()
            .map(|id| async move { counts(client, &id).await }),
    )
    .buffered(MAX_CONCURRENT_GETS)
    .collect()
    .await;
    for (mailbox, (total, unread)) in mailboxes.iter_mut().zip(counted) {
        mailbox.total_count = total;
        mailbox.unread_count = unread;
    }
}

/// One label's `(messagesTotal, messagesUnread)`; `None` for a count not answered.
async fn counts(client: &GoogleClient, label: &str) -> (Option<u32>, Option<u32>) {
    let url = client.url(&format!(
        "{USERS_ME}/labels/{label}?fields=messagesTotal,messagesUnread"
    ));
    match client.get(&url).await {
        Ok(doc) => (
            label_count(&doc, "messagesTotal"),
            label_count(&doc, "messagesUnread"),
        ),
        Err(_) => (None, None),
    }
}

#[cfg(test)]
#[path = "label_counts_tests.rs"]
mod tests;
