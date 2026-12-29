//! What the store adds to the rule for one removal: how several of one message combine.

use engine_core::{
    ids::AccountId,
    mail::Message,
    membership::Memberships,
    write::{IdempotencyKey, ResourceKey},
};

use super::*;
use crate::outbox::PendingOpState;

fn folder(name: &str) -> MailboxId {
    name.try_into().unwrap()
}

/// In which of `folders`, all of which it is filed in, the list still shows a message whose
/// `moves` are queued, as `(source, destination)`.
fn shown<'a>(moves: &[(&str, &str)], folders: &[&'a str]) -> Vec<&'a str> {
    let account = AccountId::try_from("a").unwrap();
    let filed = Memberships::new(folders.iter().map(|name| folder(name))).unwrap();
    let message = Message::new("m".try_into().unwrap(), filed);
    let row = MailListRow::project(&account, &message);
    let queued = moves.iter().map(|(source, destination)| {
        let key = row.mail.key.clone();
        let edit = MailEdit::move_from(key, folder(source), folder(destination));
        PendingOpRow {
            id: PendingOpId::new(1),
            kind: Some(PendingOpKind::MailEdit),
            idempotency_key: IdempotencyKey::new("move").unwrap(),
            resource_key: ResourceKey::of_message(edit.target()),
            payload: serde_json::to_value(edit).unwrap(),
            state: PendingOpState::Pending,
            attempts: 0,
            next_attempt_at: None,
            failure_class: None,
            detail: None,
        }
    });
    let queued: Vec<_> = queued.collect();
    let removals = Removals::read(&queued, || Ok(FilingRules::default())).unwrap();
    let shown = |name: &&str| !removals.hide(&row, &folder(name));
    folders.iter().copied().filter(shown).collect()
}

#[test]
fn of_several_moves_the_last_that_names_the_folder_stands() {
    let (there, back) = (("inbox", "archive"), ("archive", "inbox"));
    let folders = ["inbox", "archive"];
    assert_eq!(shown(&[there, back], &folders), ["inbox"]);
    assert_eq!(shown(&[there, back, there], &folders), ["archive"]);
    let on = ("archive", "label");
    let folders = ["inbox", "archive", "label"];
    assert_eq!(shown(&[there, on], &folders), ["label"]);
}
