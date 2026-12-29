//! The rule by itself, on an account that files in mailboxes and on one that files by label.

use engine_core::{ids::ProviderKey, sync::SyncScope};

use super::*;
use crate::ReportVerdict;

fn id(name: &str) -> MailboxId {
    name.try_into().unwrap()
}

fn rules(by_label: bool) -> FilingRules {
    let folders = [
        ("inbox", Some(MailboxRole::Inbox)),
        ("sent", Some(MailboxRole::Sent)),
        ("trash", Some(MailboxRole::Trash)),
        ("junk", Some(MailboxRole::Junk)),
        ("archive", Some(MailboxRole::Archive)),
        ("work", None),
        ("home", None),
    ];
    let mailboxes = folders.map(|(name, role)| {
        let mut mailbox = Mailbox::new(id(name), name);
        if by_label && role.is_none() {
            mailbox.kind = MailboxKind::Label;
        }
        mailbox.role = role;
        mailbox
    });
    FilingRules {
        by_label,
        mailboxes: mailboxes.to_vec(),
    }
}

/// Which of `filed` the message is still in, on a `(mailbox, label)` account.
fn left<'a>(removal: &MailRemoval, filed: &[&'a str]) -> (Vec<&'a str>, Vec<&'a str>) {
    let ids: Vec<MailboxId> = filed.iter().map(|name| id(name)).collect();
    let of = |by_label| {
        let rules = rules(by_label);
        let stays = |name: &&&str| !removal.takes_out_of(&id(name), &ids, &rules);
        filed.iter().filter(stays).copied().collect()
    };
    (of(false), of(true))
}

fn moved(source: Option<&str>, destination: &str) -> MailRemoval {
    MailRemoval::Move {
        source: source.map(id),
        destination: id(destination),
    }
}

fn both(left: &[&'static str]) -> (Vec<&'static str>, Vec<&'static str>) {
    (left.to_vec(), left.to_vec())
}

#[test]
fn a_move_leaves_the_mailbox_it_names() {
    let filing = moved(Some("inbox"), "work");
    assert_eq!(left(&filing, &["inbox", "home"]), both(&["home"]));
    assert_eq!(left(&filing, &["inbox", "work"]), both(&["work"]));
    let within = moved(Some("work"), "work");
    assert_eq!(left(&within, &["work"]), both(&["work"]));
}

#[test]
fn archiving_or_junking_a_labelled_message_takes_it_out_of_the_inbox_too() {
    for destination in ["archive", "junk"] {
        let removal = moved(Some("work"), destination);
        let (mailboxes, labels) = left(&removal, &["inbox", "work", "home"]);
        assert_eq!(mailboxes, ["inbox", "home"]);
        assert_eq!(labels, ["home"], "{destination}");
    }
}

#[test]
fn a_move_that_names_no_source_leaves_everything_but_a_sent_label() {
    let replaced = moved(None, "work");
    let (mailboxes, labels) = left(&replaced, &["inbox", "home", "sent", "work"]);
    assert_eq!(mailboxes, ["work"]);
    assert_eq!(labels, ["sent", "work"]);
}

#[test]
fn a_label_and_the_sent_copy_outlast_a_move_to_trash_and_a_report() {
    let report = MessageReport::new(
        ProviderKey::new("m").unwrap(),
        ReportVerdict::Junk,
        id("junk"),
    );
    for removal in [moved(None, "trash"), MailRemoval::of_report(&report)] {
        let (mailboxes, labels) = left(&removal, &["inbox", "work", "sent"]);
        assert_eq!(mailboxes, [""; 0]);
        assert_eq!(labels, ["work", "sent"]);
    }
    let (mailboxes, labels) = left(&moved(Some("work"), "trash"), &["inbox", "work"]);
    assert_eq!(mailboxes, ["inbox"]);
    assert_eq!(labels, ["work"]);
}

#[test]
fn a_message_leaves_the_archive_for_any_label() {
    assert_eq!(
        left(&moved(Some("archive"), "inbox"), &["archive"]),
        both(&[])
    );
}

#[test]
fn a_delete_leaves_trash_alone_unless_mailboxes_are_labels() {
    let (mailboxes, labels) = left(&MailRemoval::Delete, &["trash", "work"]);
    assert_eq!(mailboxes, ["work"]);
    assert_eq!(labels, [""; 0]);
    let elsewhere = left(&MailRemoval::Delete, &["inbox", "work"]);
    assert_eq!(elsewhere, both(&[]));
}

#[test]
fn only_a_label_list_files_by_label() {
    let account = || "a".try_into().unwrap();
    assert!(SyncScope::GmailLabelList { account: account() }.files_by_label());
    assert!(!SyncScope::ImapMailboxList { account: account() }.files_by_label());
}
