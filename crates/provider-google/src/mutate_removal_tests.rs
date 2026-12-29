//! What a move takes off here is what [`MailRemoval::takes_out_of`] says it does, so a list that
//! shows it before the answer shows what the next sync will.

use engine_core::ids::{MailboxId, ProviderKey};
use engine_provider::{FilingRules, MailEdit, MailRemoval};
use serde_json::json;

use crate::{
    GoogleClient,
    named_labels::NamedLabels,
    normalize::{ALL_MAIL_ID, all_mail_mailbox, label_from_json, memberships_of},
    test_support::{capturing_replay_server, json, retry, tls, user_agent},
};

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).unwrap()
}

fn rules() -> FilingRules {
    let labels = [
        ("INBOX", "system"),
        ("SENT", "system"),
        ("DRAFT", "system"),
        ("Label_1", "user"),
        ("Label_2", "user"),
    ];
    let listed = labels.map(|(id, kind)| {
        let label = json!({ "id": id, "name": id, "type": kind });
        label_from_json(&label).unwrap().unwrap()
    });
    let mut mailboxes = listed.to_vec();
    mailboxes.push(all_mail_mailbox());
    FilingRules {
        by_label: true,
        mailboxes,
    }
}

/// The labels of a message that has `labels`, once the `modify` that `edit` sends is applied.
async fn labels_after(labels: &[&str], edit: &MailEdit) -> Vec<String> {
    let stored = json!({ "id": "m", "labelIds": labels });
    let (base, rx) = capturing_replay_server(vec![
        ("format=minimal", stored),
        ("/modify", json(r#"{"id":"m"}"#)),
    ]);
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    super::edit(&client, edit, &NamedLabels::default())
        .await
        .unwrap();
    let modify = rx
        .try_iter()
        .find(|sent| sent.contains("/modify "))
        .unwrap();
    let body: serde_json::Value =
        serde_json::from_str(modify.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let named =
        |field: &str| -> Vec<String> { serde_json::from_value(body[field].clone()).unwrap() };
    let removed = named("removeLabelIds");
    let mut after: Vec<String> = labels.iter().map(|&label| label.to_owned()).collect();
    after.retain(|label| !removed.contains(label));
    after.extend(named("addLabelIds"));
    after
}

#[tokio::test]
async fn a_move_takes_off_the_labels_the_shared_rule_says() {
    let filings: [&[&str]; 4] = [
        &["INBOX", "Label_1", "Label_2", "UNREAD"],
        &["INBOX", "SENT", "Label_1"],
        &["DRAFT", "Label_1"],
        &["UNREAD"],
    ];
    let sources = [
        None,
        Some("INBOX"),
        Some("Label_1"),
        Some("SENT"),
        Some(ALL_MAIL_ID),
    ];
    for labels in filings {
        for source in sources {
            for destination in [ALL_MAIL_ID, "Label_2", "INBOX"] {
                let edit = MailEdit::MoveTo {
                    target: ProviderKey::new("m").unwrap(),
                    destination: id(destination),
                    source: source.map(id),
                };
                let removal = MailRemoval::of_edit(&edit).unwrap();
                let owned: Vec<String> = labels.iter().map(|&label| label.to_owned()).collect();
                let filed: Vec<_> = memberships_of(&owned).unwrap().iter().cloned().collect();
                let after = memberships_of(&labels_after(labels, &edit).await).unwrap();
                for mailbox in &filed {
                    assert_eq!(
                        removal.takes_out_of(mailbox, &filed, &rules()),
                        !after.iter().any(|left| left == mailbox),
                        "{mailbox:?} of {labels:?}, {source:?} to {destination}"
                    );
                }
            }
        }
    }
}
