//! A master entry under a registered keyword's name is not one of the account's labels: messages
//! carrying it are read as the keyword. It is left out of the list, and no change creates,
//! renames or touches it.

use engine_core::{error::FailureClass, mail::Keyword};
use engine_provider::{KeywordName, LabelChange, Provider};

use super::tests::{account, label};
use crate::labels_fake::mailbox;

fn graph() -> (crate::GraphProvider, crate::labels_fake::Shared) {
    let (graph, state) = mailbox(
        &[
            ("a", "Work", "preset0"),
            ("b", "project x", "preset1"),
            ("c", "Projekt X", "none"),
        ],
        vec![],
    );
    let named = KeywordName::new(Keyword::new("project-x").unwrap(), "Project X")
        .unwrap()
        .also_known_as("Projekt X");
    (graph.with_keyword_names(vec![named]), state)
}

#[tokio::test]
async fn an_entry_under_any_name_of_a_keyword_is_left_out_of_the_list() {
    let (graph, _) = graph();
    let labels = graph
        .mail_labels()
        .unwrap()
        .list_labels(&account())
        .await
        .unwrap();
    let names: Vec<_> = labels.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Work"]);
}

#[tokio::test]
async fn no_change_creates_renames_recolours_or_deletes_a_keywords_entry() {
    let (graph, state) = graph();
    let labels = graph.mail_labels().unwrap();
    let before = state.request_count();
    for change in [
        LabelChange::Create {
            name: "PROJECT X".into(),
            colour: None,
        },
        LabelChange::Rename {
            target: label("Work"),
            name: "Projekt X".into(),
        },
        LabelChange::Rename {
            target: label("project x"),
            name: "Other".into(),
        },
        LabelChange::Recolour {
            target: label("Projekt X"),
            colour: None,
        },
        LabelChange::Delete {
            target: label("project x"),
        },
    ] {
        let err = labels.change_label(&account(), &change).await.unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState, "{change:?}");
    }
    assert_eq!(state.request_count(), before);
}
