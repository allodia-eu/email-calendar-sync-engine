//! A pass over the bound folder on a pooled session: the plumbing `Provider::stream_email` and
//! `Provider::widen_email` share, kept beside the trait implementation rather than in it.

use engine_core::sync::{MailboxWindows, SyncState, SyncWindow};
use engine_provider::{EmailStream, MessageDetail, Provider, ProviderResult};
use futures_util::StreamExt;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{pool::PooledConnection, provider::ImapProvider, unanswered::Unread};

impl<S> ImapProvider<S> {
    /// Sets how much of each message a listing reads (builder-style). With
    /// [`MessageDetail::Identity`] the `FETCH` asks for the flags, arrival time, size and
    /// `Message-ID` header only: no `ENVELOPE`, no `BODYSTRUCTURE`. Applies to every pass and
    /// delta of this provider; keep it for as long as the cursors it hands out.
    #[must_use]
    pub fn with_message_detail(mut self, detail: MessageDetail) -> Self {
        self.detail = detail;
        self
    }
}

impl<S> ImapProvider<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    /// The window the bound folder fetches under: its own in `window`, or the construction cutoff
    /// (`with_since`) where that is unbounded, so a provider built with a depth still bounds its
    /// backfill while an explicit window overrides it.
    pub(crate) fn own_window(&self, window: &MailboxWindows) -> SyncWindow {
        let own = window.window_for(&self.mailbox);
        if own.is_bounded() {
            own
        } else {
            self.default_sync_window()
        }
    }

    /// A pooled session for a pass over the bound folder.
    ///
    /// A provider scoped to a shared store syncs that store's folders only. Binding any other
    /// folder to it would put that folder's mail in the shared mailbox's account — refused, not
    /// synced.
    pub(crate) async fn folder_session(&self) -> ProviderResult<PooledConnection<S>> {
        let mut connection = self.session().await?;
        if self.shared_account.is_some()
            && let Err(refusal) = self.check_in_store(&mut connection, &self.mailbox).await
        {
            connection.end_failed(&refusal);
            return Err(refusal);
        }
        Ok(connection)
    }

    /// [`crate::stream::stream_email`] over a pooled session on the bound folder, under
    /// `window`, the folder's own.
    pub(crate) fn folder_stream<'a>(
        &'a self,
        cursor: Option<&'a SyncState>,
        window: SyncWindow,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        Box::pin(async_stream::stream! {
            let mut connection = match self.folder_session().await {
                Ok(connection) => connection,
                Err(err) => {
                    yield Err(err);
                    return;
                }
            };
            // The stream holds its connection for as long as it lives. A pass that failed parks it
            // only after a refusal, which leaves the session usable
            // (`PooledConnection::end_failed`), and ends its borrow before it yields the error,
            // since whoever reads the stream may drop it there. A stream dropped at an item parks
            // its connection, and the next command reads what is left of the response first; one
            // dropped inside a row closes it (`Connection::mid_exchange`).
            let mut failed = None;
            {
                let pass = crate::stream::stream_email(
                    &mut connection,
                    Some(&self.pool),
                    &self.mailbox,
                    cursor,
                    window,
                    fetch_batch,
                    chunk_size,
                    self.detail,
                    Unread::PassedOver,
                );
                futures_util::pin_mut!(pass);
                while let Some(item) = pass.next().await {
                    match item {
                        Ok(chunk) => yield Ok(chunk),
                        Err(err) => {
                            failed = Some(err);
                            break;
                        }
                    }
                }
            }
            if let Some(err) = failed {
                connection.end_failed(&err);
                yield Err(err);
            }
        })
    }
}
