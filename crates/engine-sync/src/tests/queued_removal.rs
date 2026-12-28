//! The queued writes that take a message out of a folder, read back from either store's queue.

use engine_provider::{MessageReport, ReportVerdict};
use engine_store::mem::MemStore;

use super::*;
use crate::{QueuedRemoval, queue_mail_edit, queued_removal};

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).unwrap()
}

async fn removals<S: StoreRead>(store: &S) -> Vec<QueuedRemoval> {
    let rows = store.list_mail_edits(account()).await.unwrap();
    rows.iter().filter_map(queued_removal).collect()
}

async fn a_removal_is_listed_until_it_settles<S: Store + StoreRead>(store: S) {
    let (inbox, archive, junk) = (id("inbox"), id("archive"), id("junk"));
    let to_archive = |key_: &str, source: Option<&MailboxId>| MailEdit::MoveTo {
        target: key(key_),
        destination: archive.clone(),
        source: source.cloned(),
    };
    let relabel = MailEdit::SetMailboxes {
        target: key("m4"),
        add: BTreeSet::new(),
        remove: [inbox.clone()].into(),
    };
    let delete = MailEdit::Delete { target: key("m3") };
    let edits = [
        to_archive("m1", Some(&inbox)),
        to_archive("m2", None),
        delete,
        relabel,
        MailEdit::mark_seen(key("m5"), true),
    ];
    let mut ops = Vec::new();
    for (n, edit) in edits.iter().enumerate() {
        let queued = queue_mail_edit(&store, &account(), &format!("edit:{n}"), edit).await;
        ops.push(queued.unwrap());
    }
    let report = MessageReport::new(key("m6"), ReportVerdict::Junk, junk.clone());
    let report = PendingOp::new(
        IdempotencyKey::new("report").unwrap(),
        PendingOpKind::MailReport,
        ResourceKey::new("mail:m6").unwrap(),
        serde_json::to_value(report).unwrap(),
    );
    let report = store.enqueue_pending_op(account(), report).await.unwrap();

    let removal =
        |op, message, source: Option<&MailboxId>, destination: Option<&MailboxId>| QueuedRemoval {
            op,
            message: key(message),
            source: source.cloned(),
            destination: destination.cloned(),
        };
    let mut listed = vec![
        removal(ops[0], "m1", Some(&inbox), Some(&archive)),
        removal(ops[1], "m2", None, Some(&archive)),
        removal(ops[2], "m3", None, None),
        removal(report, "m6", None, Some(&junk)),
    ];
    assert_eq!(removals(&store).await, listed);

    let refused = store.cancel_pending_op(account(), ops[1]).await.unwrap();
    assert_eq!(refused, None);
    listed.remove(1);
    assert_eq!(removals(&store).await, listed);

    // Moved back before the first move went out: both are listed, the later one last.
    let back = MailEdit::MoveTo {
        target: key("m1"),
        destination: inbox.clone(),
        source: Some(archive.clone()),
    };
    let op = queue_mail_edit(&store, &account(), "back", &back).await;
    listed.push(removal(op.unwrap(), "m1", Some(&archive), Some(&inbox)));
    assert_eq!(removals(&store).await, listed);
}

#[tokio::test]
async fn a_removal_is_listed_until_it_settles_in_either_store() {
    a_removal_is_listed_until_it_settles(MemStore::new(clock())).await;
    a_removal_is_listed_until_it_settles(SqliteStore::open_in_memory(clock()).unwrap()).await;
}
