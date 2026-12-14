//! `AddLabels` against a target's label axis.

use super::{plan_tests::one, *};
use crate::{
    ids::MailboxId,
    mail::{Category, Keyword, LabelAxis, LabelId, SystemKeyword},
};

fn keyword(name: &str) -> LabelId {
    LabelId::Keyword(Keyword::new(name).unwrap())
}

fn category(name: &str) -> LabelId {
    LabelId::Category(Category::new(name).unwrap())
}

fn mailbox(id: &str) -> LabelId {
    LabelId::Mailbox(MailboxId::try_from(id).unwrap())
}

fn kept(labels: impl IntoIterator<Item = LabelId>, target: &RuleVocabulary) -> Kept {
    let rule = MailRule::typed(
        Match::default(),
        vec![Action::AddLabels(labels.into_iter().collect())],
    );
    one(&rule, target, PlanMode::Edit).1.kept
}

#[test]
fn a_target_holds_labels_of_its_own_axis_only() {
    for (axis, own, other) in [
        (LabelAxis::Keyword, keyword("work"), category("Work")),
        (LabelAxis::Category, category("Work"), mailbox("Label_1")),
        (LabelAxis::Mailbox, mailbox("Label_1"), keyword("work")),
    ] {
        let target = RuleVocabulary::new().with_label_axis(axis);
        assert_eq!(kept([own.clone()], &target), Kept::Whole);
        assert_eq!(kept([other.clone()], &target), Kept::NotKept);
        assert_eq!(kept([own, other], &target), Kept::NotKept);
    }
}

#[test]
fn a_target_without_an_axis_holds_no_label() {
    assert_eq!(
        kept([keyword("work")], &RuleVocabulary::new()),
        Kept::NotKept
    );
    assert_eq!(
        kept(
            [],
            &RuleVocabulary::new().with_label_axis(LabelAxis::Keyword)
        ),
        Kept::NotKept
    );
}

#[test]
fn labels_count_as_folders_where_a_rule_names_one() {
    let target = RuleVocabulary::new()
        .with_label_axis(LabelAxis::Mailbox)
        .with_limit(RuleLimit::OneFolderPerRule);
    assert_eq!(kept([mailbox("Label_1")], &target), Kept::Whole);
    assert_eq!(
        kept([mailbox("Label_1"), mailbox("Label_2")], &target),
        Kept::NotKept
    );
}

#[test]
fn an_import_does_not_translate_a_label_to_another_axis() {
    let rule = MailRule::typed(
        Match::default(),
        vec![
            Action::AddLabels([category("Work")].into()),
            Action::AddKeywords([Keyword::system(SystemKeyword::Seen)].into()),
        ],
    );
    let target = RuleVocabulary::new()
        .with_label_axis(LabelAxis::Keyword)
        .with_exact([RuleFeature::MarkRead]);
    let (written, outcome) = one(&rule, &target, IMPORT_MODE);
    assert_eq!(outcome.kept, Kept::Reduced);
    let Some(MailRule {
        body: RuleBody::Typed(typed),
        ..
    }) = written
    else {
        panic!("not kept");
    };
    assert_eq!(typed.actions.len(), 1);
}

const IMPORT_MODE: PlanMode = super::plan_tests::IMPORT;

#[test]
fn a_keyword_that_is_no_label_is_not_applied_as_one() {
    let target = RuleVocabulary::new().with_label_axis(LabelAxis::Keyword);
    for name in ["junk", "nonjunk", "$forwarded", "$seen"] {
        assert_eq!(kept([keyword(name)], &target), Kept::NotKept, "{name}");
    }
    assert_eq!(kept([keyword("$label1")], &target), Kept::Whole);
}
