//! A label change cut short, refused or raced by another writer: it is finished by running it
//! again, and an item is never written over unguarded.

use engine_core::error::FailureClass;
use engine_provider::{LabelChange, Provider};

use super::tests::{account, carrying, label};
use crate::labels_fake::{item, mailbox};

#[tokio::test]
async fn a_delete_cut_short_is_finished_by_running_it_again() {
    // Messages and the event are stripped already; the contacts and the entry remain.
    let mut items = carrying("Work");
    for item in &mut items[..5] {
        item.categories
            .retain(|name| !name.eq_ignore_ascii_case("Work"));
    }
    let (graph, state) = mailbox(&[("a", "Work", "preset7")], items);
    graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("Work"),
            },
        )
        .await
        .unwrap();
    assert_eq!(state.master().len(), 0);
    assert_eq!(state.categories("c1"), ["Friends"]);
    assert_eq!(state.categories("c2"), Vec::<String>::new());
}

#[tokio::test]
async fn an_item_that_keeps_changing_is_retryable_after_three_attempts() {
    let (graph, state) = mailbox(
        &[("a", "Work", "none")],
        vec![item("/messages", "m1", &["Work"])],
    );
    state.with(|s| s.stale_once = vec!["m1".into(); 3]);
    let err = graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("Work"),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Retryable);
    assert_eq!(state.master().len(), 1, "the entry stays for the retry");
}

#[tokio::test]
async fn an_item_gone_when_written_counts_as_done() {
    let (graph, state) = mailbox(
        &[("a", "Work", "none")],
        vec![item("/messages", "m1", &["Work"])],
    );
    state.with(|s| s.vanished.push("m1".into()));
    graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("Work"),
            },
        )
        .await
        .unwrap();
    assert_eq!(state.master().len(), 0);
}

#[tokio::test]
async fn an_item_read_without_an_etag_is_never_written_unguarded() {
    let (graph, state) = mailbox(
        &[("a", "Work", "none")],
        vec![item("/messages", "m1", &["Work"])],
    );
    state.with(|s| s.no_etag = true);
    let err = graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("Work"),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Retryable);
    assert_eq!(state.requests("PATCH").len(), 0);
}

#[tokio::test]
async fn a_duplicate_refusal_with_the_name_not_in_the_list_is_retryable() {
    let (graph, state) = mailbox(&[], vec![]);
    state.with(|s| s.refuse_create = true);
    let err = graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Create {
                name: "Work".into(),
                colour: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Retryable);
}

#[tokio::test]
async fn calendars_or_contact_folders_the_account_cannot_list_are_skipped() {
    for code in [403, 404] {
        let (graph, state) = mailbox(&[("a", "Work", "none")], carrying("Work"));
        state.with(|s| s.list_status = Some(code));
        graph
            .mail_labels()
            .unwrap()
            .change_label(
                &account(),
                &LabelChange::Delete {
                    target: label("Work"),
                },
            )
            .await
            .unwrap();
        assert_eq!(state.categories("m4"), Vec::<String>::new());
        assert_eq!(state.categories("c1"), ["Friends"], "the default contacts");
        assert_eq!(
            state.categories("c2"),
            ["Work"],
            "{code}: a folder that cannot be listed is untouched"
        );
        assert_eq!(state.master().len(), 0);
    }
}

#[tokio::test]
async fn a_delete_strips_the_name_everywhere_then_deletes_the_entry() {
    let (graph, state) = mailbox(&[("a", "Work", "preset7")], carrying("Work"));
    let receipt = graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("work"),
            },
        )
        .await
        .unwrap();
    assert_eq!(receipt.label, None);
    assert_eq!(state.master().len(), 0);
    assert_eq!(state.categories("m1"), ["Other"]);
    assert_eq!(state.categories("m3"), ["Other"]);
    assert_eq!(state.categories("m4"), Vec::<String>::new());
    assert_eq!(state.categories("e1"), Vec::<String>::new());
    assert_eq!(state.categories("c1"), ["Friends"]);
    assert_eq!(state.categories("c2"), Vec::<String>::new());
    let log = state.0.lock().unwrap().log.clone();
    let delete = log.iter().position(|(m, ..)| *m == "DELETE").unwrap();
    assert!(
        log[delete..].iter().all(|(m, ..)| *m != "PATCH"),
        "every item is stripped before the entry goes"
    );
}

#[tokio::test]
async fn a_delete_of_an_entry_already_gone_still_strips_the_items() {
    let (graph, state) = mailbox(&[], carrying("Work"));
    graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("Work"),
            },
        )
        .await
        .unwrap();
    assert_eq!(state.categories("m4"), Vec::<String>::new());
}
