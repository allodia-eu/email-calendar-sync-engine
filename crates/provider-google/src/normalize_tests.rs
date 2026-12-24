//! Offline normalization tests for Gmail labels and messages, driven by the captured
//! (scrubbed) fixtures under `tests/fixtures/mail/`.

use engine_core::mail::MailboxRole;
use serde_json::Value;

use super::*;

const LABELS: &str = include_str!("../tests/fixtures/mail/labels.json");
const META: &str = include_str!("../tests/fixtures/mail/message_metadata.json");
const META_LABELED: &str = include_str!("../tests/fixtures/mail/message_metadata_labeled.json");
const FULL: &str = include_str!("../tests/fixtures/mail/message_full.json");

/// The fixture's labels as `fetch::labels` builds them: normalized, then nested. Both halves,
/// because a label's name is only its own once the nesting pass has taken the path off it.
fn labels() -> Vec<Mailbox> {
    let doc: Value = serde_json::from_str(LABELS).unwrap();
    let mut labels: Vec<Mailbox> = doc["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| label_from_json(l).unwrap())
        .collect();
    nest_labels(&mut labels);
    labels
}

fn message(fixture: &str) -> Message {
    message_from_json(&serde_json::from_str(fixture).unwrap()).unwrap()
}

#[test]
fn labels_map_system_ids_to_roles_and_keep_custom_labels_roleless() {
    let all = labels();
    let role = |id: &str| {
        all.iter()
            .find(|m| m.id.as_str() == id)
            .unwrap_or_else(|| panic!("no label {id}"))
            .role
            .clone()
    };
    assert_eq!(role("INBOX"), Some(MailboxRole::Inbox));
    assert_eq!(role("SENT"), Some(MailboxRole::Sent));
    assert_eq!(role("DRAFT"), Some(MailboxRole::Drafts));
    assert_eq!(role("TRASH"), Some(MailboxRole::Trash));
    assert_eq!(role("SPAM"), Some(MailboxRole::Junk));
    assert_eq!(role("IMPORTANT"), Some(MailboxRole::Important));
    // A user's label is a roleless mailbox.
    let custom = all.iter().find(|m| m.name == "Fixture Label").unwrap();
    assert_eq!(custom.role, None);
}

#[test]
fn the_inbox_categories_and_chat_are_not_mailboxes() {
    // The captured labels.list carries `CHAT` and all five `CATEGORY_*`: none is a place a user
    // files mail in, so none reaches the folder list.
    let all = labels();
    assert!(
        !all.iter()
            .any(|m| m.id.as_str() == "CHAT" || m.id.as_str().starts_with("CATEGORY_")),
        "{:?}",
        all.iter().map(|m| m.id.as_str()).collect::<Vec<_>>()
    );
}

#[test]
fn a_category_chat_or_superstar_label_is_no_membership() {
    let filed = message_from_json(&serde_json::json!({
        "id": "m", "threadId": "t",
        "labelIds": ["INBOX", "CATEGORY_PROMOTIONS", "YELLOW_STAR", "STARRED", "Label_1"]
    }))
    .unwrap();
    let places: Vec<&str> = filed.mailboxes.iter().map(MailboxId::as_str).collect();
    assert_eq!(places, ["INBOX", "Label_1"]);
    assert!(filed.has_system_keyword(SystemKeyword::Flagged));

    // Archived from a tab, it keeps its category and is archived.
    let archived = message_from_json(&serde_json::json!({
        "id": "m", "threadId": "t", "labelIds": ["CATEGORY_SOCIAL", "CHAT", "RED_BANG"]
    }))
    .unwrap();
    let places: Vec<&str> = archived.mailboxes.iter().map(MailboxId::as_str).collect();
    assert_eq!(places, [ALL_MAIL_ID]);
}

#[test]
fn keyword_only_labels_are_not_mailboxes() {
    // UNREAD/STARRED are keyword state, so the real labels.list entries for them do not
    // become mailboxes.
    let all = labels();
    assert!(!all.iter().any(|m| m.id.as_str() == "UNREAD"));
    assert!(!all.iter().any(|m| m.id.as_str() == "STARRED"));
    // The synthetic home is presented as Gmail's archive, not as its All Mail view.
    let archive = all_mail_mailbox();
    assert_eq!(archive.id.as_str(), "ALL_MAIL");
    assert_eq!(archive.name, "Archive");
    assert_eq!(archive.role, Some(MailboxRole::Archive));
}

#[test]
fn message_carries_gmails_size_estimate() {
    // Read so a caller can weigh a body against a metered link before fetching it; the
    // fixture is a real captured response, and every `format` carries the field.
    assert_eq!(message(META).size, Some(561));
}

#[test]
fn message_normalizes_tier1_fields() {
    let msg = message(META);
    // Multi-membership from labelIds, minus the keyword-only labels.
    assert!(
        msg.mailboxes
            .contains(&MailboxId::try_from("INBOX").unwrap())
    );
    assert!(
        msg.mailboxes
            .contains(&MailboxId::try_from("SENT").unwrap())
    );
    // UNREAD is a keyword, never a membership.
    assert!(
        !msg.mailboxes
            .contains(&MailboxId::try_from("UNREAD").unwrap())
    );
    // The self-sent fixture: from/to are the scrubbed account, with the display name.
    assert_eq!(msg.envelope.from[0].email, "testuser@example.test");
    assert_eq!(msg.envelope.from[0].name.as_deref(), Some("Test User"));
    assert_eq!(msg.envelope.to[0].email, "testuser@example.test");
    assert_eq!(
        msg.envelope.subject.as_deref(),
        Some("Fixture: first message")
    );
    // Message-Id is bracket-stripped, preserved as a threading hint.
    let mid = msg.envelope.message_id[0].as_str();
    assert!(!mid.starts_with('<') && mid == "message-1@mail.gmail.test");
    // threadId → provider-assigned thread, never derived.
    assert!(msg.thread.as_ref().is_some_and(|t| !t.is_derived()));
    // No per-message revision token (Gmail id is immutable, historyId is the cursor).
    assert!(msg.revisions.etag.is_none());
    // Captured unread (has UNREAD label) and not starred/draft.
    assert!(msg.is_unread());
    assert!(!msg.has_system_keyword(SystemKeyword::Flagged));
    assert!(!msg.is_draft());
    // internalDate → received_at; Date header → sent_at; snippet → preview.
    assert!(msg.received_at.is_some());
    assert!(msg.sent_at.is_some());
    assert_eq!(
        msg.preview.as_deref(),
        Some("The first fixture message body.")
    );
}

#[test]
fn a_labeled_message_carries_multi_membership_and_keywords() {
    let msg = message(META_LABELED);
    // Membership across INBOX, SENT, and the custom label at once.
    for id in ["INBOX", "SENT", "Label_1", "IMPORTANT"] {
        assert!(
            msg.mailboxes.contains(&MailboxId::try_from(id).unwrap()),
            "expected membership {id}"
        );
    }
    // STARRED → flagged keyword (not a membership); UNREAD removed → seen (read).
    assert!(msg.has_system_keyword(SystemKeyword::Flagged));
    assert!(
        !msg.mailboxes
            .contains(&MailboxId::try_from("STARRED").unwrap())
    );
    assert!(!msg.is_unread());
}

#[test]
fn messages_in_one_thread_share_a_provider_thread() {
    // A (root) and B (reply) share the same Gmail threadId → the same provider thread.
    let a = message(META);
    let b = message(META_LABELED);
    let thread = |m: &Message| m.thread.as_ref().unwrap().id.clone();
    assert_eq!(thread(&a), thread(&b));
}

#[test]
fn full_format_detects_no_attachment_on_a_plain_text_message() {
    // The `full` payload for a text/plain message has no attachment part.
    let msg = message(FULL);
    assert!(!msg.has_attachment);
    // The full format still normalizes the same envelope.
    assert_eq!(
        msg.envelope.subject.as_deref(),
        Some("Fixture: first message")
    );
}

#[test]
fn an_archived_uncategorized_message_falls_back_to_all_mail() {
    // A message whose only labels are keyword-only ones has no folder-like membership;
    // it falls back to the synthetic archive home so the non-empty invariant holds.
    let json = serde_json::json!({
        "id": "m", "threadId": "t", "labelIds": ["STARRED"]
    });
    let msg = message_from_json(&json).unwrap();
    assert!(
        msg.mailboxes
            .contains(&MailboxId::try_from(ALL_MAIL_ID).unwrap())
    );
    assert_eq!(msg.mailboxes.len().get(), 1);
    assert!(msg.has_system_keyword(SystemKeyword::Flagged));
}

#[test]
fn a_message_with_no_labels_field_still_lands_in_all_mail() {
    let json = serde_json::json!({ "id": "m", "threadId": "t" });
    let msg = message_from_json(&json).unwrap();
    assert!(
        msg.mailboxes
            .contains(&MailboxId::try_from(ALL_MAIL_ID).unwrap())
    );
    // No UNREAD → seen.
    assert!(!msg.is_unread());
}

#[test]
fn address_parsing_handles_names_bare_addrs_and_quoted_commas() {
    let json = serde_json::json!({
        "id": "m", "threadId": "t", "labelIds": ["INBOX"],
        "payload": { "headers": [
            { "name": "From", "value": "Alice Example <alice@example.test>" },
            { "name": "To", "value": "bob@example.test, \"Carol, Jr\" <carol@example.test>" }
        ]}
    });
    let msg = message_from_json(&json).unwrap();
    assert_eq!(msg.envelope.from[0].name.as_deref(), Some("Alice Example"));
    assert_eq!(msg.envelope.from[0].email, "alice@example.test");
    // The comma inside the quoted display name does not split the address list.
    assert_eq!(msg.envelope.to.len(), 2);
    assert_eq!(msg.envelope.to[0].email, "bob@example.test");
    assert_eq!(msg.envelope.to[0].name, None);
    assert_eq!(msg.envelope.to[1].name.as_deref(), Some("Carol, Jr"));
    assert_eq!(msg.envelope.to[1].email, "carol@example.test");
}

#[test]
fn encoded_word_subjects_and_display_names_are_decoded() {
    // Gmail returns `payload.headers` as the raw RFC 5322 values — unlike JMAP and
    // Graph, it does no RFC 2047 decoding — so without ours the encoded word reaches the
    // list row and the notification verbatim. `ISO-2022-JP` is the case that hides: it
    // is 7-bit, so a UTF-8 read produces no replacement character to notice.
    let json = serde_json::json!({
        "id": "m", "threadId": "t", "labelIds": ["INBOX"],
        "payload": { "headers": [
            { "name": "Subject",
              "value": "=?iso-2022-jp?b?GyRCPzckNyQkPnBKcyRyJCpDTiRpJDskNyReJDkbKEI=?=" },
            { "name": "From",
              "value": "=?iso-2022-jp?b?GyRCJSslOSU/JV4hPCU1JV0hPCVIGyhC?= \
                        <support@example.test>" },
            { "name": "To", "value": "=?UTF-8?Q?Caf=C3=A9?= <cafe@example.test>" }
        ]}
    });
    let msg = message_from_json(&json).unwrap();
    assert_eq!(
        msg.envelope.subject.as_deref(),
        Some("新しい情報をお知らせします")
    );
    assert_eq!(
        msg.envelope.from[0].name.as_deref(),
        Some("カスタマーサポート")
    );
    assert_eq!(msg.envelope.from[0].email, "support@example.test");
    // Every address header goes through the same decode, not just From.
    assert_eq!(msg.envelope.to[0].name.as_deref(), Some("Café"));
}

#[test]
fn malformed_messages_are_protocol_errors_not_panics() {
    // No id.
    assert!(message_from_json(&serde_json::json!({ "threadId": "t" })).is_err());
    // No threadId.
    assert!(message_from_json(&serde_json::json!({ "id": "m" })).is_err());
}

/// One property nobody can read degrades alone: not a number, and past the last instant there is.
#[test]
fn an_unreadable_date_or_message_id_is_left_out_and_the_rest_is_read() {
    for internal_date in ["not-a-number", "9223372036854775807"] {
        let message = message_from_json(&serde_json::json!({
            "id": "m",
            "threadId": "t",
            "labelIds": ["INBOX"],
            "internalDate": internal_date,
            "payload": { "headers": [
                { "name": "Subject", "value": "Hello" },
                { "name": "Message-Id", "value": format!("<{}@example.com>", "x".repeat(2000)) },
            ] },
        }))
        .unwrap();
        assert_eq!(message.received_at, None);
        assert_eq!(message.envelope.message_id, []);
        assert_eq!(message.envelope.subject.as_deref(), Some("Hello"));
    }
}

#[test]
fn a_nested_label_is_filed_under_the_label_its_path_names() {
    let all = labels();
    let find = |name: &str| {
        all.iter()
            .find(|m| m.name == name)
            .unwrap_or_else(|| panic!("no label named {name}"))
    };

    // Gmail reports one flat list of `Fixture Label`, `Fixture Label/Nested` and
    // `Fixture Label/Nested/Deeper`; the nesting is only in the names, and this is where it
    // comes back out of them.
    let parent = find("Fixture Label");
    assert_eq!(parent.parent, None);
    let nested = find("Nested");
    assert_eq!(nested.parent.as_ref().unwrap(), &parent.id);
    let deeper = find("Deeper");
    assert_eq!(deeper.parent.as_ref().unwrap(), &nested.id);

    // The ids are Gmail's own and are untouched, which is what keeps a message's `labelIds`
    // pointing at the same places.
    assert_eq!(nested.id.as_str(), "Label_2");
    assert_eq!(deeper.id.as_str(), "Label_3");
}

#[test]
fn a_label_whose_parent_does_not_exist_keeps_its_whole_name() {
    // Live-verified against the throwaway account: creating `Fixture Orphan/Child` does **not**
    // give Gmail a `Fixture Orphan` label. So that slash is a character in one label's name,
    // and reading it as nesting would file the label under something the account does not have
    // and leave a row called `Child` with no visible parent.
    let all = labels();
    let orphan = all
        .iter()
        .find(|m| m.name == "Fixture Orphan/Child")
        .unwrap();
    assert_eq!(orphan.parent, None);
}

#[test]
fn a_system_label_belongs_to_no_parent() {
    // `CATEGORY_PERSONAL` and friends carry no slash, and the archive home is ours rather than the
    // account's, so neither the categories nor the synthetic home acquire a parent.
    let mut all = labels();
    all.push(all_mail_mailbox());
    for label in &all {
        if label.role.is_some() || label.name.starts_with("CATEGORY_") {
            assert_eq!(label.parent, None, "{} gained a parent", label.name);
        }
    }
}

#[test]
fn the_nearest_existing_ancestor_is_the_parent() {
    // `A/B/C` with no `A/B`: the account has `A`, so the label sits there under the name it
    // keeps, `B/C`. Inventing the missing `A/B` would put a row in the pane that opens nothing.
    let mut labels = vec![
        Mailbox::new(MailboxId::try_from("Label_A").unwrap(), "A"),
        Mailbox::new(MailboxId::try_from("Label_C").unwrap(), "A/B/C"),
    ];
    nest_labels(&mut labels);
    assert_eq!(labels[1].parent.as_ref().unwrap().as_str(), "Label_A");
    assert_eq!(labels[1].name, "B/C");
}

#[test]
fn only_a_user_label_is_a_label_and_every_other_is_a_place() {
    let mut all = labels();
    all.push(all_mail_mailbox());
    for label in &all {
        let user = label.id.as_str().starts_with("Label_");
        let kind = if user {
            MailboxKind::Label
        } else {
            MailboxKind::Folder
        };
        assert_eq!(label.kind, kind, "{}", label.id.as_str());
    }
    assert!(all.iter().any(|label| label.kind == MailboxKind::Label));
}

#[test]
fn only_a_user_label_accepts_a_label_inside_it() {
    // Gmail holds a nested label as a user label whose name carries its parent's, and a system
    // label's name is not one a user label can start with: `INBOX/Receipts` is refused.
    let mut all = labels();
    all.push(all_mail_mailbox());
    for label in &all {
        let user = label.id.as_str().starts_with("Label_");
        assert_eq!(label.accepts_children, user, "{}", label.id.as_str());
    }
}

#[test]
fn label_without_an_id_is_a_protocol_error() {
    assert!(label_from_json(&serde_json::json!({ "name": "x" })).is_err());
}

#[test]
fn a_label_carries_an_unread_count_only_where_the_api_returns_one() {
    // `users.labels.get` returns the counts…
    let detailed = label_from_json(&serde_json::json!({
        "id": "Label_1", "name": "Clients", "messagesTotal": 90, "messagesUnread": 7
    }))
    .unwrap()
    .unwrap();
    assert_eq!(detailed.unread_count, Some(7));
    assert_eq!(detailed.total_count, Some(90));

    // …`users.labels.list`, the call the folder sync makes, does not. Absent rather
    // than zero, so a host shows no badge instead of a wrong one.
    let listed = label_from_json(&serde_json::json!({
        "id": "Label_1", "name": "Clients", "type": "user"
    }))
    .unwrap()
    .unwrap();
    assert_eq!(listed.unread_count, None);
    assert_eq!(listed.total_count, None);
}

#[test]
fn importance_is_read_from_the_metadata_headers() {
    let importance = |headers: serde_json::Value| {
        let json = serde_json::json!({
            "id": "m", "threadId": "t", "labelIds": ["INBOX"],
            "payload": { "headers": headers }
        });
        message_from_json(&json).unwrap().envelope.importance
    };
    assert_eq!(
        importance(serde_json::json!([{ "name": "Importance", "value": "High" }])),
        Importance::High
    );
    assert_eq!(
        importance(serde_json::json!([{ "name": "X-Priority", "value": "5 (Lowest)" }])),
        Importance::Low
    );
    assert_eq!(importance(serde_json::json!([])), Importance::Normal);
    // A header the rule reads but the metadata read does not name is not returned at all.
    for header in Importance::HEADERS {
        assert!(METADATA_HEADERS.contains(&header), "{header}");
    }
    // A header carried twice reads by its last occurrence, as on every other transport.
    assert_eq!(
        importance(serde_json::json!([
            { "name": "Importance", "value": "low" },
            { "name": "importance", "value": "high" }
        ])),
        Importance::High
    );
    assert_eq!(
        importance(serde_json::json!([{ "name": "X-MSMail-Priority", "value": "Low" }])),
        Importance::Low
    );
}

/// A draft carrying `Importance` and `X-Priority`, read with the metadata fetch's own
/// `metadataHeaders`: Gmail returns both, in the order the message carries them.
#[test]
fn the_metadata_read_returns_the_importance_headers() {
    let message = message(include_str!(
        "../tests/fixtures/mail/message_metadata_importance.json"
    ));
    assert_eq!(message.envelope.importance, Importance::High);
}

/// `Importance: low`, `X-MSMail-Priority: Low`, `Importance: high`: Gmail returns every occurrence
/// in the message's order, and the last `Importance` decides, as on every other transport.
#[test]
fn the_metadata_read_returns_every_occurrence_and_the_last_importance_decides() {
    let message = message(include_str!(
        "../tests/fixtures/mail/message_metadata_importance_twice.json"
    ));
    assert_eq!(message.envelope.importance, Importance::High);
}

/// A `Sender` different from `From` (a message sent on someone's behalf) is read into the
/// envelope's sender; the metadata read asks for the header.
#[test]
fn the_metadata_read_fills_the_sender_when_it_differs_from_from() {
    assert!(METADATA_HEADERS.contains(&"Sender"));
    let message = message(include_str!(
        "../tests/fixtures/mail/message_metadata_sender.json"
    ));
    assert_eq!(message.envelope.from[0].email, "author@example.test");
    assert_eq!(message.envelope.sender.len(), 1);
    assert_eq!(message.envelope.sender[0].email, "secretary@example.test");
}

#[test]
fn a_message_without_a_sender_header_leaves_the_sender_empty() {
    let message = message(include_str!(
        "../tests/fixtures/mail/message_metadata_importance.json"
    ));
    assert_eq!(message.envelope.sender.len(), 0);
}
