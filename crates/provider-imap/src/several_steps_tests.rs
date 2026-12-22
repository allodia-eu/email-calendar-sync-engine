//! A write of several commands that stopped after one of them was carried out, and what a server
//! that cannot remove one message alone is asked for.

use super::*;

/// What can end a write after its first step: a lost answer, a refusal for now, one for good.
const FAULTS: [Fault; 3] = [
    Fault::Closes(""),
    Fault::Says("NO [UNAVAILABLE] later"),
    Fault::Says("NO [LIMIT] never"),
];

/// A folder with another beneath it, and a Trash that holds none.
const NESTED: Site = Site {
    folders: "* LIST () \"/\" INBOX\r\n* LIST () \"/\" Projects\r\n\
         * LIST () \"/\" Projects/2026\r\n* LIST (\\Trash \\Noinferiors) \"/\" Trash\r\n",
    ..SITE
};

fn named(name: &str) -> Verb {
    let found = verbs().into_iter().find(|verb| verb.name == name);
    found.expect("a verb of that name")
}

/// The wrong ends of `verb` over every fault at `at`: unknown after `writes` changing commands is
/// right.
async fn wrong_ends(site: Site, verb: &Verb, at: At, writes: usize) -> Vec<String> {
    let mut wrong = Vec::new();
    for fault in FAULTS {
        let got = became_at(site, verb, at, fault).await;
        if got != unknown_after(verb.kind, writes) {
            wrong.push(format!("{} {at:?} {fault:?}: {got:?}", verb.name));
        }
    }
    wrong
}

/// The message may have been flagged, undeleted or moved back since.
#[tokio::test]
async fn a_change_stopped_halfway_is_not_made_again() {
    let mut wrong = Vec::new();
    for (name, steps) in [
        ("two keywords", 2),
        ("delete", 2),
        ("report", 3),
        ("draft removal", 2),
    ] {
        for step in 2..=steps {
            wrong.extend(wrong_ends(SITE, &named(name), At::Write(step), step).await);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Another client may have made the folder again, with mail in it, or taken mail back out of
/// Trash. A read between two commands that fails stops the change as a refused one does.
#[tokio::test]
async fn a_folder_removal_stopped_halfway_is_not_made_again() {
    let delete = named("folder delete");
    let mut wrong = Vec::new();
    // `DELETE` of the folder beneath, then of the folder.
    wrong.extend(wrong_ends(NESTED, &delete, At::Write(2), 2).await);
    let ended = became_at(NESTED, &delete, At::ReadAfter(1), Fault::Closes("")).await;
    if ended != unknown_after(PendingOpKind::MailboxEdit, 1) {
        wrong.push(format!("folder delete, the connection gone: {ended:?}"));
    }
    // Two `UID MOVE`s, each after a `SELECT`, an `EXAMINE`, then two `DELETE`s.
    for step in 2..=4 {
        wrong.extend(wrong_ends(NESTED, &to_trash(), At::Write(step), step).await);
    }
    for read in [1, 2] {
        wrong.extend(wrong_ends(NESTED, &to_trash(), At::ReadAfter(read), read).await);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The label came off in one folder and not in the next.
#[tokio::test]
async fn a_label_delete_stopped_halfway_is_not_made_again() {
    let delete = named("label delete");
    let mut wrong = wrong_ends(SITE, &delete, At::Write(2), 2).await;
    // The search that shows whether any is left, then the next folder's `SELECT` and search. A
    // `NO` to the `SELECT` leaves that folder out, so only the connection's end stops it there.
    for fault in FAULTS {
        let got = became_at(SITE, &delete, At::ReadAfter(1), fault).await;
        if got != unknown_after(delete.kind, 1) {
            wrong.push(format!("read {fault:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A `NO` to a command that names several messages can follow some of them changed (RFC 6851 §3.3,
/// RFC 2180 §4.2.3).
#[tokio::test]
async fn a_refusal_that_covers_several_messages_is_unknown() {
    let several = Site {
        labelled: "1 2",
        ..NESTED
    };
    let mut wrong = Vec::new();
    for verb in [to_trash(), named("label delete")] {
        for said in ["NO [UNAVAILABLE] later", "NO [LIMIT] never", "NO some"] {
            let got = became_at(several, &verb, At::Write(1), Fault::Says(said)).await;
            if got != unknown_after(verb.kind, 1) {
                wrong.push(format!("{} {said}: {got:?}", verb.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Marked and not removed, the message would go with the next `EXPUNGE` of any client, after the
/// delete was reported as failed. So nothing is sent.
#[tokio::test]
async fn a_server_that_cannot_remove_one_message_is_asked_nothing() {
    let without = Site {
        capabilities: "IMAP4rev1 MOVE SPECIAL-USE",
        ..SITE
    };
    let refused = Fault::Says("BAD unknown command");
    for name in ["delete", "draft removal"] {
        let got = became_at(without, &named(name), At::Write(2), refused).await;
        assert_eq!((got.outcome, got.writes), ("refused", 0), "{name}");
    }
    let rev2 = Site {
        capabilities: "IMAP4rev2 SPECIAL-USE",
        ..SITE
    };
    let got = became_at(rev2, &named("delete"), At::Write(9), refused).await;
    assert_eq!((got.outcome, got.writes), ("made", 2));
}

/// A saved draft stays saved when the copy it supersedes cannot be removed.
#[tokio::test]
async fn a_draft_whose_older_copy_stayed_is_saved() {
    for step in [2, 3] {
        let got = became_at(
            SITE,
            &named("draft save"),
            At::Write(step),
            Fault::Closes(""),
        )
        .await;
        assert_eq!((got.outcome, got.writes), ("made", step));
    }
}
