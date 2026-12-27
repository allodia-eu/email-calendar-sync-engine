//! A folder's mail as a feed that ends explicitly ([`MailFeed`]): the adapter's own stream, with
//! the end it proves said out loud.
//!
//! [`Provider::stream_email`](engine_provider::Provider::stream_email) ends with its last chunk, so
//! a reader of chunks cannot tell a whole delta from one that stopped. Here it is known, because
//! the adapter's cursor says so: only a pass that left nothing below its position unread writes a
//! [`reconciled`](MailboxCursor::reconciled) one.
//!
//! | Pass | QRESYNC | CONDSTORE only, or neither |
//! |---|---|---|
//! | A first sync | `Complete` | `Complete` |
//! | From a cursor of a reconciled folder | `Exhausted` | `Complete`, fell back: every flag and key is read. `Exhausted` where Yahoo's `XYMHIGHESTMODSEQ` says nothing changed |
//! | From a backfill's checkpoint | `Listed` | `Listed` |
//! | The pass after that one | `Complete`, fell back: the delta and one listing of keys | `Complete`, fell back |
//! | From a cursor whose `UIDNEXT` is above the folder's | `Complete`, fell back, or `Listed` when resumed | the same |
//! | From a cursor of another `UIDVALIDITY`, of an older sync, or whose mod-sequence is above the folder's or missing | `Complete`, fell back | `Complete`, fell back (without a mod-sequence, as from any cursor) |
//! | Any that lists the folder, where what it listed does not number it ([`crate::whole`]) | `Listed` | `Listed` |
//!
//! A pass that loses its connection, or whose folder is renumbered while it is read, fails, with
//! what it had checkpointed left to resume from. It never ends as a shorter pass would, and nor
//! does one the server answered in part: what each end rests on is in
//! `docs/agent-guidance/imap-smtp.md` ("What proves a pass whole"). A message the server holds and
//! does not give is named in [`FeedChanges::withheld`] ([`crate::withheld`]).
//!
//! **A pass reads under the window it is asked for**, and names that one. The depth the provider
//! was built with is [`stream_email`](engine_provider::Provider::stream_email)'s default, not this
//! feed's.
//!
//! **[`ImapProvider::folder_feed`] checks the numbering again before an end a host may decide
//! from.** The feed a sync reads (`Provider::mail_feed`) does not: its next pass opens the folder
//! anyway, and starts it over under another `UIDVALIDITY`. A folder deleted and
//! made again under one name keeps its name and changes its `UIDVALIDITY`, and a session that has
//! the old one open need not hear of it: Stalwart answers its next `UID FETCH` with nothing and
//! `OK`, which reads as nothing being there (Dovecot closes the session). So
//! [`PassOutcome::Exhausted`] and [`PassOutcome::Complete`] rest on an `EXAMINE` after the last
//! message was read there, the count's own where that came last ([`crate::whole`]), and another
//! value fails the pass ([`ImapError::Renumbered`]). The next pass starts the folder over.

use engine_core::{
    ids::{AccountId, MailboxId},
    sync::{MailboxWindows, SyncScope, SyncState},
};
use engine_provider::{
    Checkpoint, EmailChunk, FeedChanges, FeedGuarantee, FeedItem, FeedPass, FeedScope, FeedTuning,
    ListedAfter, MailFeed, PassFailure, PassMode, PassOutcome, Provider, ProviderError,
    RAW_STATE_FEED, SyncKind, refuse_mismatch,
};
use futures_util::StreamExt;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    cursor::MailboxCursor,
    error::{ImapError, ImapResult},
    provider::ImapProvider,
    transport::Connection,
};

/// The feed of the one folder an [`ImapProvider`] is bound to
/// ([`ImapProvider::folder_feed`]).
///
/// It lists that folder's scope alone. Its cursors are those
/// [`Provider::stream_email`](engine_provider::Provider::stream_email) stores, in both directions,
/// so a host changes from one to the other without a new sync.
#[derive(Debug)]
pub struct ImapFeed<'a, S> {
    provider: &'a ImapProvider<S>,
    account: AccountId,
    /// Whether the numbering is checked again before a conclusive end (module docs).
    rechecks: bool,
}

impl<S> ImapProvider<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    /// The bound folder's mail as a feed whose passes end explicitly, serving the host's
    /// `account`.
    ///
    /// It is for a host that decides from one pass. A sync reads
    /// [`Provider::mail_feed`](engine_provider::Provider::mail_feed), which sends no command more
    /// than [`stream_email`](Provider::stream_email).
    #[must_use]
    pub fn folder_feed(&self, account: &AccountId) -> ImapFeed<'_, S> {
        ImapFeed {
            provider: self,
            account: account.clone(),
            rechecks: true,
        }
    }

    /// [`folder_feed`](Self::folder_feed) without the check of the numbering.
    pub(crate) fn sync_feed(&self, account: &AccountId) -> ImapFeed<'_, S> {
        ImapFeed {
            rechecks: false,
            ..self.folder_feed(account)
        }
    }
}

impl<S> ImapFeed<'_, S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    fn scope(&self) -> FeedScope {
        let scope: SyncScope = self.provider.email_scope(&self.account);
        FeedScope::new(scope, RAW_STATE_FEED)
    }
}

impl<S> MailFeed for ImapFeed<'_, S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    fn scopes(&self) -> Vec<FeedScope> {
        vec![self.scope()]
    }

    fn scope_for(&self, folder: &MailboxId) -> Option<FeedScope> {
        (*folder == self.provider.mailbox).then(|| self.scope())
    }

    fn guarantee(&self) -> FeedGuarantee {
        FeedGuarantee::EndsExplicitly
    }

    fn pass<'a>(
        &'a self,
        scope: &'a FeedScope,
        from: Option<&'a Checkpoint>,
        window: MailboxWindows,
        tuning: FeedTuning,
    ) -> FeedPass<'a> {
        if let Some(refused) = refuse_mismatch(self, scope, from) {
            return refused;
        }
        let (provider, rechecks) = (self.provider, self.rechecks);
        let at = |state: SyncState| Checkpoint::new(scope.clone(), state);
        FeedPass::new(Box::pin(async_stream::stream! {
            let mut connection = match provider.folder_session().await {
                Ok(connection) => connection,
                Err(error) => {
                    yield Err(PassFailure::Failed(error));
                    return;
                }
            };
            // The window asked, and never the provider's own depth: a reader refuses a listing of
            // any other, since it removes what the listing leaves out.
            let own = window.window_for(&provider.mailbox);
            // Its borrow ends as `ImapProvider::folder_stream`'s does: before the error, and
            // parked only after a refusal.
            let mut ended: Result<Option<End>, ProviderError> = Ok(None);
            let mut said_as = SyncKind::Delta;
            {
                let chunks = crate::stream::stream_email(
                    &mut connection,
                    Some(&provider.pool),
                    &provider.mailbox,
                    from.map(Checkpoint::state),
                    own,
                    tuning.fetch_batch,
                    tuning.chunk_size,
                    provider.detail,
                );
                futures_util::pin_mut!(chunks);
                let mut said = None;
                while let Some(chunk) = chunks.next().await {
                    let mut chunk = match chunk {
                        Ok(chunk) => chunk,
                        Err(error) => {
                            ended = Err(error);
                            break;
                        }
                    };
                    let (unproven, listed_all) = (chunk.unproven(), chunk.is_reconcile_final());
                    let advance_to = chunk.advance_to.take();
                    let (kind, changes) = changes_of(chunk);
                    said_as = kind;
                    // A chunk that only marks a checkpoint repeats the pass's total.
                    if !changes.is_empty() || changes.total != said {
                        said = changes.total;
                        yield Ok(FeedItem::Changes(kind, changes));
                    }
                    let Some(state) = advance_to else { continue };
                    if let Some(after) = unproven {
                        ended = Ok(Some(End::Listed(state, after)));
                        break;
                    }
                    if read_whole(&state) {
                        ended = Ok(Some(End::Whole { state, listed_all }));
                        break;
                    }
                    yield Ok(FeedItem::Checkpoint(at(state)));
                }
            }
            // A listing was counted against the folder as it is opened again, which is that check
            // where nothing was read after it.
            let was_read = connection.selected.as_ref().is_none_or(|open| open.was_read);
            if let Ok(Some(End::Whole { listed_all, .. })) = ended
                && rechecks
                && (was_read || !listed_all)
                && let Err(error) = numbered_as_opened(&mut connection, &provider.mailbox).await
            {
                ended = Err(error.into());
            }
            let withheld = core::mem::take(&mut connection.withheld);
            if ended.is_ok() && !withheld.is_empty() {
                let named = FeedChanges { withheld, ..FeedChanges::default() };
                yield Ok(FeedItem::Changes(said_as, named));
            }
            match ended {
                // Parked before an end goes out, since a reader may keep the pass.
                Ok(Some(End::Listed(state, after))) => {
                    drop(connection);
                    yield Ok(FeedItem::End(PassOutcome::Listed { at: at(state), after }));
                }
                Ok(Some(End::Whole { state, listed_all })) => {
                    drop(connection);
                    let to = at(state);
                    let outcome = match from {
                        Some(from) if !listed_all => {
                            yield Ok(FeedItem::Checkpoint(to.clone()));
                            PassOutcome::Exhausted { from: from.clone(), to }
                        }
                        _ => PassOutcome::Complete {
                            to,
                            window,
                            fell_back: from.is_some(),
                        },
                    };
                    yield Ok(FeedItem::End(outcome));
                }
                // No end is claimed for a stream that stopped at a checkpoint: the pass reads as
                // interrupted.
                Ok(None) => {}
                Err(error) => {
                    connection.end_failed(&error);
                    yield Err(PassFailure::Failed(error));
                }
            }
        }))
    }
}

/// The end a pass's last chunk proves.
enum End {
    /// The rest of a backfill, which began before this pass.
    Listed(SyncState, ListedAfter),
    /// Everything there was to read: `listed_all` when every key was, and not a delta alone.
    Whole { state: SyncState, listed_all: bool },
}

/// Whether a pass that advanced to `state` read everything: the cursor of a folder left
/// reconciled, with no backfill still descending.
fn read_whole(state: &SyncState) -> bool {
    MailboxCursor::current(state)
        .is_some_and(|cursor| cursor.reconciled && cursor.backfill_low.is_none())
}

fn changes_of(chunk: EmailChunk) -> (SyncKind, FeedChanges) {
    let kind = match chunk.mode {
        PassMode::Additive => SyncKind::Delta,
        PassMode::Reconcile => SyncKind::Snapshot,
    };
    let changes = FeedChanges {
        changed: chunk.changed,
        patched: chunk.patched,
        removed: chunk.removed,
        present: chunk.present,
        total: chunk.total,
        ..FeedChanges::default()
    };
    (kind, changes)
}

/// Opens `mailbox` again and refuses another `UIDVALIDITY` than the pass read it under
/// (module docs).
async fn numbered_as_opened<S>(
    connection: &mut Connection<S>,
    mailbox: &MailboxId,
) -> ImapResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let read_under = connection.open_validity(mailbox.as_str());
    let now = connection.examine(mailbox.as_str()).await?.uid_validity;
    if read_under == Some(now) {
        Ok(())
    } else {
        Err(ImapError::Renumbered)
    }
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
