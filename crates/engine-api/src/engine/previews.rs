//! Message previews read from the bodies the store has already cached.

use std::collections::HashMap;

use engine_core::ids::{AccountId, ProviderKey};
use engine_store::MessageBodyStore;

use crate::{ApiError, Engine};

impl Engine {
    /// Short text previews for `keys`, read from the body text already cached in the store: no
    /// provider and no network, so it works offline and needs no connected account.
    ///
    /// Each preview is the start of the message's plain-text body with runs of whitespace
    /// collapsed to one space, cut to at most `max_chars` **characters** (not bytes) on a
    /// character boundary, and never ending in a space. A key with no cached body, or whose body
    /// has no text, is **absent** from the map, so a host can tell "blank" from "not warmed yet"
    /// and warm the latter ([`mail_missing_body`](Self::mail_missing_body) lists them). A
    /// `max_chars` of `0` yields an empty map.
    ///
    /// This is the on-demand, caller-sized counterpart of the list snippet, not a second source
    /// of it. A row's own preview ([`MailListRow`](crate::MailListRow)) is what the provider
    /// sent (JMAP, Graph, Gmail) or, for a provider that sends none (IMAP), what the engine
    /// derived and stored when the body was first cached, at 200 characters; use that for a list
    /// row, and this when a view wants another length or a preview for a message whose row has
    /// none. Both come from the same rule (`engine_mime::preview_from_body_capped`).
    ///
    /// One cached-body read per key, on the store's read connections; ask for the keys on
    /// screen, not for the account.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn message_previews(
        &self,
        account: &AccountId,
        keys: &[ProviderKey],
        max_chars: usize,
    ) -> Result<HashMap<ProviderKey, String>, ApiError> {
        let mut previews = HashMap::new();
        if max_chars == 0 {
            return Ok(previews);
        }
        for key in keys {
            if previews.contains_key(key) {
                continue;
            }
            if let Some(body) = self.store.get_message_body(account, key).await?
                && let Some(preview) = engine_mime::preview_from_body_capped(&body, max_chars)
            {
                previews.insert(key.clone(), preview);
            }
        }
        Ok(previews)
    }
}
