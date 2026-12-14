use engine_core::{
    error::FailureClass,
    ids::AccountId,
    mail::{Category, LabelColour, LabelId, Rgb},
};
use engine_provider::{LabelChange, Provider};
use serde_json::json;

use crate::{
    labels_fake::{Item, item, mailbox},
    labels_palette,
};

const MESSAGES: &str = "/me/messages";

fn account() -> AccountId {
    AccountId::try_from("a").unwrap()
}

fn label(name: &str) -> LabelId {
    LabelId::Category(Category::new(name).unwrap())
}

fn colour(preset: &str) -> Option<LabelColour> {
    labels_palette::colour(preset)
}

/// Items carrying `Work` in every kind of collection, more than a page of messages.
fn carrying(name: &str) -> Vec<Item> {
    vec![
        item("/messages", "m1", &[name, "Other"]),
        item("/messages", "m2", &["Keep"]),
        item("/messages", "m3", &["Other", &name.to_uppercase()]),
        item("/messages", "m4", &[name]),
        item("/calendars/cal1/events", "e1", &[name]),
        item("/contacts", "c1", &[name, "Friends"]),
        item("/contactFolders/f2/contacts", "c2", &[name]),
    ]
}

#[tokio::test]
async fn graph_labels_are_categories_with_presets_and_a_retagging_rename() {
    let (graph, _) = mailbox(&[], vec![]);
    let support = graph
        .mail_labels()
        .expect("offered")
        .label_support(&account());
    assert_eq!(support.axis, engine_core::mail::LabelAxis::Category);
    assert!(support.listed);
    assert_eq!(support.rename, engine_core::mail::LabelRename::Retag);
    assert_eq!(support.max_name_len, None);
    assert!(matches!(
        support.colours,
        engine_core::mail::LabelColours::Palette(ref palette) if palette.len() == 25
    ));
}

#[tokio::test]
async fn the_master_list_is_the_label_list() {
    let (graph, _) = mailbox(
        &[("a", "Red category", "preset0"), ("b", "Plain", "none")],
        vec![],
    );
    let labels = graph
        .mail_labels()
        .unwrap()
        .list_labels(&account())
        .await
        .unwrap();
    assert_eq!(labels.len(), 2);
    assert_eq!(labels[0].id, label("Red category"));
    assert_eq!(labels[0].colour, colour("preset0"));
    assert_eq!(labels[1].colour, None);
}

#[tokio::test]
async fn a_create_posts_the_name_and_preset() {
    let (graph, state) = mailbox(&[], vec![]);
    let receipt = graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Create {
                name: "Work".into(),
                colour: colour("preset7"),
            },
        )
        .await
        .unwrap();
    assert_eq!(receipt.label, Some(label("Work")));
    assert_eq!(
        state.requests("POST")[0].1,
        Some(json!({ "displayName": "Work", "color": "preset7" }))
    );
}

#[tokio::test]
async fn a_create_retried_after_it_landed_succeeds_but_another_labels_name_conflicts() {
    let (graph, _) = mailbox(&[("a", "Work", "preset7")], vec![]);
    let labels = graph.mail_labels().unwrap();
    let again = LabelChange::Create {
        name: "work".into(),
        colour: colour("preset7"),
    };
    assert!(labels.change_label(&account(), &again).await.is_ok());
    let other = LabelChange::Create {
        name: "work".into(),
        colour: colour("preset1"),
    };
    let err = labels.change_label(&account(), &other).await.unwrap_err();
    assert_eq!(err.class(), FailureClass::Conflict);
}

#[tokio::test]
async fn a_recolour_patches_the_color_of_the_entry_found_ignoring_case() {
    let (graph, state) = mailbox(&[("a", "Work", "preset7")], vec![]);
    graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Recolour {
                target: label("WORK"),
                colour: None,
            },
        )
        .await
        .unwrap();
    let patches = state.requests("PATCH");
    assert!(patches[0].0.ends_with("/outlook/masterCategories/a"));
    assert_eq!(patches[0].1, Some(json!({ "color": "none" })));
    assert_eq!(state.master()[0].2, "none");
}

#[tokio::test]
async fn a_rename_moves_every_item_and_never_patches_a_display_name() {
    let (graph, state) = mailbox(&[("a", "Work", "preset7")], carrying("Work"));
    let receipt = graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Rename {
                target: label("Work"),
                name: "Office".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(receipt.label, Some(label("Office")));
    assert_eq!(state.master().len(), 1);
    assert_eq!(state.master()[0].1, "Office");
    assert_eq!(
        state.master()[0].2,
        "preset7",
        "the new name keeps the old colour"
    );
    assert_eq!(state.categories("m1"), ["Office", "Other"]);
    assert_eq!(state.categories("m2"), ["Keep"]);
    assert_eq!(
        state.categories("m3"),
        ["Other", "Office"],
        "matched ignoring case"
    );
    assert_eq!(state.categories("m4"), ["Office"]);
    assert_eq!(state.categories("e1"), ["Office"]);
    assert_eq!(state.categories("c1"), ["Office", "Friends"]);
    assert_eq!(
        state.categories("c2"),
        ["Office"],
        "a contact in a child folder"
    );
    assert!(
        state.requests("PATCH").iter().all(|(_, body)| {
            body.as_ref()
                .is_some_and(|body| body.get("displayName").is_none())
        }),
        "Graph answers a displayName PATCH and changes nothing"
    );
    assert!(
        state
            .requests("PATCH")
            .iter()
            .all(|(url, _)| !url.contains("masterCategories")),
        "the entry is created and deleted, never patched"
    );
}

#[tokio::test]
async fn a_rename_cut_short_is_finished_by_running_it_again() {
    // The new entry exists in the old colour and one message has moved.
    let mut items = carrying("Work");
    items[0].categories = vec!["Office".into(), "Other".into()];
    let (graph, state) = mailbox(
        &[("a", "Work", "preset7"), ("b", "Office", "preset7")],
        items,
    );
    let change = LabelChange::Rename {
        target: label("Work"),
        name: "Office".into(),
    };
    let labels = graph.mail_labels().unwrap();
    labels.change_label(&account(), &change).await.unwrap();
    assert_eq!(state.master().len(), 1);
    assert_eq!(state.categories("c2"), ["Office"]);
    assert_eq!(state.categories("m1"), ["Office", "Other"]);
    assert!(
        state.requests("POST").is_empty(),
        "the entry made earlier is reused"
    );

    // Once finished, running again changes nothing.
    let before = state.requests("PATCH").len();
    labels.change_label(&account(), &change).await.unwrap();
    assert_eq!(state.requests("PATCH").len(), before);
}

#[tokio::test]
async fn a_rename_to_a_name_another_label_has_conflicts_and_touches_nothing() {
    let (graph, state) = mailbox(
        &[("a", "Work", "preset7"), ("b", "Office", "preset1")],
        carrying("Work"),
    );
    let err = graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Rename {
                target: label("Work"),
                name: "Office".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::Conflict);
    assert!(state.requests("PATCH").is_empty() && state.requests("DELETE").is_empty());
}

#[tokio::test]
async fn a_change_of_case_alone_is_refused_before_anything_is_sent() {
    let (graph, state) = mailbox(&[("a", "work", "preset4")], carrying("work"));
    let err = graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Rename {
                target: label("work"),
                name: "Work".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), FailureClass::InvalidState);
    assert_eq!(state.request_count(), 0);
}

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

#[tokio::test]
async fn a_name_with_a_quote_is_doubled_in_the_filter() {
    let (graph, state) = mailbox(
        &[("a", "Bob's", "none")],
        vec![item("/messages", "m1", &["Bob's"])],
    );
    graph
        .mail_labels()
        .unwrap()
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label("Bob's"),
            },
        )
        .await
        .unwrap();
    assert_eq!(state.categories("m1"), Vec::<String>::new());
    let filtered = state.requests("GET");
    assert!(
        filtered
            .iter()
            .any(|(url, _)| url.contains(MESSAGES) && url.contains("eq%20'Bob''s'"))
    );
}

#[tokio::test]
async fn a_change_the_account_cannot_hold_is_refused_before_anything_is_sent() {
    let (graph, state) = mailbox(&[], vec![]);
    let labels = graph.mail_labels().unwrap();
    let off_palette = Some(LabelColour::new(Rgb::new(1, 2, 3)));
    for change in [
        LabelChange::Create {
            name: " ".into(),
            colour: None,
        },
        LabelChange::Create {
            name: "x".into(),
            colour: off_palette,
        },
        LabelChange::Delete {
            target: LabelId::Keyword(engine_core::mail::Keyword::new("x").unwrap()),
        },
    ] {
        let err = labels.change_label(&account(), &change).await.unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState);
    }
    assert_eq!(state.request_count(), 0);
}

#[tokio::test]
async fn an_item_changed_since_it_was_listed_is_read_again_and_keeps_the_other_change() {
    let (graph, state) = mailbox(
        &[("a", "Work", "none")],
        vec![item("/messages", "m1", &["Work"])],
    );
    state.with(|s| s.stale_once.push("m1".into()));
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
    assert_eq!(state.categories("m1"), ["Changed elsewhere"]);
}

const MASTER_LIST: &str = include_str!("../tests/fixtures/mail/master_categories.json");
const FILTERED_PAGE: &str =
    include_str!("../tests/fixtures/mail/messages_filtered_by_category.json");

#[tokio::test]
async fn a_captured_master_list_reads_as_labels_with_their_presets() {
    let client = crate::test_support::fake_client(vec![(
        "masterCategories",
        crate::test_support::json(MASTER_LIST),
    )]);
    let graph = crate::GraphProvider::new(
        client,
        engine_core::ids::MailboxId::try_from("inbox").unwrap(),
    );
    let labels = graph
        .mail_labels()
        .unwrap()
        .list_labels(&account())
        .await
        .unwrap();
    assert_eq!(labels.len(), 7);
    assert_eq!(labels[0].id, label("Red category"));
    assert_eq!(labels[0].colour, colour("preset0"));
    assert_eq!(labels[3].colour, colour("preset4"));
}

#[test]
fn a_captured_filtered_page_gives_each_items_etag_and_categories() {
    let page = crate::test_support::json(FILTERED_PAGE);
    let item = &page["value"][0];
    assert_eq!(item["@odata.etag"], "W/\"etag-1\"");
    assert_eq!(
        crate::labels_items::held(item),
        ["zz-engine-test-0000", "zz-engine-test-other"]
    );
}
