//! The message counts of the account's labels.
//!
//! `users.labels.list` carries no counts; `users.labels.get` carries `messagesTotal` and
//! `messagesUnread` (and the thread forms, which a [`Mailbox`] does not hold). So the counts cost
//! one `GET` per label on every folder-list pass. They are fanned out at the width every other
//! Gmail fan-out uses ([`MAX_CONCURRENT_GETS`]) rather than sent as a batch, for the reasons
//! `fetch.rs` gives for the batch endpoint, and each costs one quota unit (`quota.rs`), so an
//! account of 60 labels spends 60 of its 6,000 per minute, in three rounds of round trips.
//!
//! A count is a convenience beside the list, so no ordinary failure here fails it: a label whose
//! `GET` fails keeps `None`, which a host reads as "not reported" and never as zero. The one
//! exception is a failure of the credential (`401`, a source that cannot give a token), which fails
//! the list as `labels.list` would. Gmail has no cancellation class to carry the same way.

use engine_core::{error::FailureClass, mail::Mailbox};
use futures_util::{StreamExt, TryStreamExt, stream};

use crate::{
    error::GoogleError,
    fetch::{MAX_CONCURRENT_GETS, USERS_ME},
    normalize::label_count,
    transport::{GoogleClient, encode_query_value},
};

/// Fills `total_count` and `unread_count` on each of `mailboxes` from its label.
///
/// Every mailbox here is a label, so each is asked; the synthetic archive home is appended by the
/// caller afterwards and has no label to ask (and no count that would mean anything: it is "all
/// mail" less what is filed, which no single `labels.get` reports).
pub(crate) async fn fill(
    client: &GoogleClient,
    mailboxes: &mut [Mailbox],
) -> Result<(), GoogleError> {
    let ids: Vec<String> = mailboxes.iter().map(|m| m.id.as_str().to_owned()).collect();
    let counted: Vec<(Option<u32>, Option<u32>)> = stream::iter(
        ids.into_iter()
            .map(|id| async move { counts(client, &id).await }),
    )
    .buffered(MAX_CONCURRENT_GETS)
    .try_collect()
    .await?;
    for (mailbox, (total, unread)) in mailboxes.iter_mut().zip(counted) {
        mailbox.total_count = total;
        mailbox.unread_count = unread;
    }
    Ok(())
}

/// One label's `(messagesTotal, messagesUnread)`. A failure of the credential fails the list,
/// as `labels.list` failing the same way would; any other failure is `(None, None)`.
async fn counts(
    client: &GoogleClient,
    label: &str,
) -> Result<(Option<u32>, Option<u32>), GoogleError> {
    let url = client.url(&format!(
        "{USERS_ME}/labels/{}?fields=messagesTotal,messagesUnread",
        encode_query_value(label)
    ));
    match client.get(&url).await {
        Ok(doc) => Ok((
            label_count(&doc, "messagesTotal"),
            label_count(&doc, "messagesUnread"),
        )),
        Err(err) if err.failure_class() == FailureClass::Authentication => Err(err),
        Err(_) => Ok((None, None)),
    }
}

#[cfg(test)]
#[path = "label_counts_tests.rs"]
mod tests;
