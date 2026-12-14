use super::*;
use crate::mail::SystemKeyword;

fn keyword(value: &str) -> Keyword {
    Keyword::new(value).unwrap()
}

fn mailbox(value: &str) -> MailboxId {
    MailboxId::try_from(value).unwrap()
}

fn category(value: &str) -> Category {
    Category::new(value).unwrap()
}

#[test]
fn a_keyword_is_a_label_unless_it_is_the_protocols_own_or_a_junk_verdict() {
    assert!(LabelId::is_label_keyword(&keyword("project-x")));
    assert!(LabelId::is_label_keyword(&keyword("follow-up")));
    for tag in ["$label1", "$Label3", "$label5"] {
        assert!(LabelId::is_label_keyword(&keyword(tag)), "{tag}");
    }
    for own in [
        "$seen",
        "$flagged",
        "$junk",
        "$notjunk",
        "$forwarded",
        "$mailflagbit0",
        "$label6",
        "$label",
        "Junk",
        "NonJunk",
        "notjunk",
    ] {
        assert!(!LabelId::is_label_keyword(&keyword(own)), "{own}");
    }
    assert!(!LabelId::is_label_keyword(&Keyword::system(
        SystemKeyword::Answered
    )));
}

#[test]
fn a_label_id_keeps_its_axis_through_its_text_form() {
    let ids = [
        LabelId::Keyword(keyword("project-x")),
        LabelId::Mailbox(mailbox("Label_17")),
        LabelId::Category(category("Rode categorie")),
    ];
    for id in ids {
        let text = id.to_string();
        assert_eq!(text.parse::<LabelId>().unwrap(), id, "{text}");
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<LabelId>(&json).unwrap(), id);
    }
    assert_eq!(
        LabelId::Category(category("a:b")).to_string(),
        "category:a:b",
        "only the first colon separates the axis"
    );
    assert_eq!(
        "category:a:b".parse::<LabelId>().unwrap(),
        LabelId::Category(category("a:b"))
    );
}

#[test]
fn a_label_id_that_names_no_axis_or_no_value_does_not_parse() {
    for text in [
        "project-x",
        "folder:x",
        "keyword:",
        "keyword:a b",
        "category: ",
        "mailbox:",
    ] {
        assert!(text.parse::<LabelId>().is_err(), "{text}");
    }
    assert!(serde_json::from_str::<LabelId>("\"nope\"").is_err());
    assert_eq!(
        "nope".parse::<LabelId>().unwrap_err().to_string(),
        "not a label id: nope"
    );
}

#[test]
fn a_messages_labels_come_from_all_three_axes_and_only_from_labels() {
    let mut project = Mailbox::new(mailbox("Label_17"), "Project X");
    project.kind = MailboxKind::Label;
    let inbox = Mailbox::new(mailbox("INBOX"), "Inbox");
    let labels = LabelMailboxes::of([&project, &inbox]);
    assert!(labels.contains(&mailbox("Label_17")));
    assert!(!labels.contains(&mailbox("INBOX")));

    let keywords = [Keyword::system(SystemKeyword::Seen), keyword("todo")];
    let mailboxes = [mailbox("INBOX"), mailbox("Label_17")];
    let categories = [category("Groen")];
    assert_eq!(
        labels.labels_of(&keywords, &mailboxes, &categories),
        vec![
            LabelId::Keyword(keyword("todo")),
            LabelId::Mailbox(mailbox("Label_17")),
            LabelId::Category(category("Groen")),
        ]
    );
}

#[test]
fn a_message_with_nothing_but_state_and_a_place_has_no_labels() {
    let labels = LabelMailboxes::default();
    let keywords = [Keyword::system(SystemKeyword::Flagged)];
    let mailboxes = [mailbox("INBOX")];
    assert_eq!(
        labels.labels_of(&keywords, &mailboxes, []),
        Vec::<LabelId>::new()
    );
}
