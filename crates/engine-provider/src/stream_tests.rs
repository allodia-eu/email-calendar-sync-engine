//! What each kind of chunk checkpoints and tombstones.

use engine_core::{
    ids::{MailboxId, MessageId},
    mail::Message,
    membership::Memberships,
};

use super::*;

fn message(id: &str) -> Message {
    Message::new(
        MessageId::try_from(id).unwrap(),
        Memberships::of_one(MailboxId::try_from("a").unwrap()),
    )
}

fn key(value: &str) -> ProviderKey {
    ProviderKey::new(value).unwrap()
}

#[test]
fn additive_chunk_checkpoints_and_never_tombstones() {
    let chunk = EmailChunk::additive(
        vec![message("m1")],
        vec![key("gone")],
        Some(10),
        SyncState::new("v1;n5;b3"),
    );
    assert_eq!(chunk.mode, PassMode::Additive);
    assert!(!chunk.mode.tombstones());
    assert!(!chunk.is_reconcile_final());
    assert_eq!(chunk.advance_to, Some(SyncState::new("v1;n5;b3")));
    assert_eq!(chunk.present, []);
}

#[test]
fn reconcile_pages_hold_then_tombstone_on_the_last() {
    let intermediate = EmailChunk::reconcile_page(vec![message("m1")], vec![key("m1")], Some(2));
    assert_eq!(intermediate.mode, PassMode::Reconcile);
    assert!(intermediate.mode.tombstones());
    assert!(intermediate.advance_to.is_none());
    assert!(!intermediate.is_reconcile_final());

    let last = EmailChunk::reconcile_last(
        vec![message("m2")],
        vec![key("m2")],
        Some(2),
        SyncState::new("v1;n9"),
    );
    assert!(last.is_reconcile_final());
    assert_eq!(last.advance_to, Some(SyncState::new("v1;n9")));
}
