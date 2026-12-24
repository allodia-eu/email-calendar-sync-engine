//! One pass over a scripted session, its chunks folded together.

use engine_core::{
    ids::{MailboxId, ProviderKey},
    mail::{MailStateChange, Message},
    sync::{SyncState, SyncWindow},
};
use engine_provider::{EmailChunk, MessageDetail, PassMode, ProviderError, SyncKind};
use futures_util::StreamExt;

use crate::{mock::MockStream, stream::stream_email, transport::Connection, unanswered::Unread};

/// Everything a pass that ended said. `kind` is a snapshot when it tombstones what `present` lacks.
#[derive(Debug)]
pub(crate) struct Pass {
    pub(crate) kind: SyncKind,
    pub(crate) changed: Vec<Message>,
    pub(crate) patched: Vec<MailStateChange>,
    pub(crate) removed: Vec<ProviderKey>,
    pub(crate) present: Vec<ProviderKey>,
    pub(crate) total: Option<usize>,
    pub(crate) next_cursor: SyncState,
}

/// Reads a pass whole; `batch` is the most UIDs one `FETCH` names.
pub(crate) async fn sync_page(
    conn: &mut Connection<MockStream>,
    mailbox: &MailboxId,
    cursor: Option<&SyncState>,
    batch: usize,
    window: SyncWindow,
) -> Result<Pass, ProviderError> {
    let stream = stream_email(
        conn,
        None,
        mailbox,
        cursor,
        window,
        batch,
        0,
        MessageDetail::Full,
        Unread::PassedOver,
    );
    let chunks: Vec<EmailChunk> = stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<_, _>>()?;
    let last = chunks.last().expect("a pass has a last chunk");
    Ok(Pass {
        kind: match last.mode {
            PassMode::Reconcile => SyncKind::Snapshot,
            PassMode::Additive => SyncKind::Delta,
        },
        total: last.total,
        next_cursor: last.advance_to.clone().expect("the last chunk advances"),
        changed: chunks.iter().flat_map(|c| c.changed.clone()).collect(),
        patched: chunks.iter().flat_map(|c| c.patched.clone()).collect(),
        removed: chunks.iter().flat_map(|c| c.removed.clone()).collect(),
        present: chunks.iter().flat_map(|c| c.present.clone()).collect(),
    })
}
