//! The hiding rule by itself: which folders' lists leave a message out for its queued removals.

use engine_core::{ids::AccountId, mail::Message, membership::Memberships};

use super::*;

fn folder(name: &str) -> MailboxId {
    name.try_into().unwrap()
}

/// In which of `folders`, all of which it is filed in, the list still shows a message whose
/// `removals` are queued, as `(source, destination)`, on an account with a Trash.
fn shown<'a>(removals: &[(Option<&str>, Option<&str>)], folders: &[&'a str]) -> Vec<&'a str> {
    let account = AccountId::try_from("a").unwrap();
    let message = Message::new(
        "m".try_into().unwrap(),
        Memberships::of_one(folder(folders[0])),
    );
    let mut row = MailListRow::project(&account, &message);
    row.mailboxes = folders.iter().map(|name| folder(name)).collect();
    let queued = removals.iter().map(|(source, destination)| QueuedRemoval {
        op: PendingOpId::new(1),
        message: row.mail.key.clone(),
        source: source.map(folder),
        destination: destination.map(folder),
    });
    let removals = Removals::new(queued.collect(), Some(folder("trash")));
    let shown = |name: &&str| !removals.hide(&row, &folder(name));
    folders.iter().copied().filter(shown).collect()
}

#[test]
fn a_move_hides_from_the_folder_it_leaves_and_no_other() {
    let archived = [(Some("inbox"), Some("archive"))];
    assert_eq!(shown(&archived, &["inbox"]), [""; 0]);
    assert_eq!(shown(&archived, &["inbox", "label"]), ["label"]);
    assert_eq!(shown(&archived, &["inbox", "archive"]), ["archive"]);
}

#[test]
fn a_move_or_report_without_a_source_hides_everywhere_but_where_it_goes() {
    let binned = [(None, Some("trash"))];
    assert_eq!(shown(&binned, &["inbox", "label", "trash"]), ["trash"]);
}

#[test]
fn a_move_to_where_the_message_is_hides_nothing() {
    for source in [Some("archive"), None] {
        assert_eq!(
            shown(&[(source, Some("archive"))], &["archive"]),
            ["archive"]
        );
    }
}

#[test]
fn of_several_moves_the_last_that_names_the_folder_stands() {
    let there = (Some("inbox"), Some("archive"));
    let back = (Some("archive"), Some("inbox"));
    let folders = ["inbox", "archive"];
    assert_eq!(shown(&[there, back], &folders), ["inbox"]);
    assert_eq!(shown(&[there, back, there], &folders), ["archive"]);
    let on = (Some("archive"), Some("label"));
    let folders = ["inbox", "archive", "label"];
    assert_eq!(shown(&[there, on], &folders), ["label"]);
}

#[test]
fn a_delete_takes_a_message_in_trash_out_of_trash_alone() {
    let deleted = [(None, None)];
    assert_eq!(shown(&deleted, &["trash", "label"]), ["label"]);
    assert_eq!(shown(&deleted, &["inbox", "label"]), [""; 0]);
}
