use engine_core::{
    mail::{Keyword, LabelId, MailboxRole},
    rules::{
        Action, AddressField, AddressPart, Condition, Kept, Loss, LossReason, Match, PlanMode,
        RuleMailbox, RuleName, RulePart, TextOp, TextTest, plan_rules,
    },
};
use serde_json::json;

use super::*;
use crate::rules_read::tests::{from, named, subject};

/// The keyword the host named a label for in these tests (`rules_read::tests::named`).
fn work() -> BTreeSet<Keyword> {
    [Keyword::new("$work").unwrap()].into()
}

fn listing() -> Listing {
    Listing::new(vec![
        json!({"id": "b", "criteria": {"from": "a@example.com"}, "action": {"addLabelIds": ["STARRED"]}}),
        json!({"id": "a", "criteria": {"subject": "x"}, "action": {"addLabelIds": ["TRASH"]}}),
    ])
}

#[test]
fn the_listing_is_kept_in_id_order_so_its_version_ignores_how_gmail_listed_it() {
    let one = listing();
    let mut reversed = one.filters.clone();
    reversed.reverse();
    let other = Listing::new(reversed);
    assert_eq!(one.listing.version(), other.listing.version());
    assert_eq!(one.listing.fingerprint(), other.listing.fingerprint());
    assert_eq!(opt_str(&one.filters[0], "id"), Some("a"));

    let set = one.rule_set(&named());
    let back = Listing::from_raw(set.raw.as_ref().unwrap()).unwrap();
    assert_eq!(Some(back.listing.version()), set.version);
    assert!(Listing::from_raw(&RawRules::new("{}")).is_none());
    assert!(Listing::from_raw(&RawRules::new("not json")).is_none());
}

/// A set read from Gmail is written back as it is: every rule plans whole. Its order is
/// approximated: Gmail applies every filter that matches, with no stop, so the order meant nothing
/// there and keeps what it does elsewhere but a stop, which is lost on its own.
#[test]
fn rules_read_from_gmail_plan_whole_against_its_own_vocabulary() {
    let filters = vec![
        json!({"id": "1", "criteria": {"from": "a OR b", "to": "c", "subject": "\"d e\"",
            "hasAttachment": true, "size": 5, "sizeComparison": "smaller",
            "negatedQuery": "from:x OR larger:9"},
            "action": {"addLabelIds": ["STARRED", "IMPORTANT", "Label_77"],
                "removeLabelIds": ["INBOX", "UNREAD"], "forward": "f@example.net"}}),
        json!({"id": "2", "criteria": {"query": "from:a OR subject:b", "excludeChats": true},
            "action": {"addLabelIds": ["SPAM", "CATEGORY_SOCIAL"], "removeLabelIds": ["IMPORTANT"]}}),
        json!({"id": "3", "criteria": {"query": "invoice"}, "action": {"removeLabelIds": ["INBOX"]}}),
    ];
    let set = Listing::new(filters).rule_set(&named());
    let plan = plan_rules(&set.rules, &vocabulary(&work()), PlanMode::Edit);
    assert_eq!(plan.written(), set.rules);
    for outcome in &plan.outcomes {
        assert_eq!(outcome.kept, Kept::Whole, "{outcome:?}");
        assert!(
            outcome
                .losses
                .iter()
                .all(|loss| loss.reason == LossReason::Approximated),
            "{outcome:?}"
        );
    }
    // A keyword kept as a label is held only where the host named one.
    let unnamed = plan_rules(
        &set.rules[..1],
        &vocabulary(&BTreeSet::new()),
        PlanMode::Edit,
    );
    assert_eq!(unnamed.outcomes[0].kept, Kept::Reduced);
    assert!(
        unnamed.outcomes[0]
            .losses
            .contains(&Loss::new(RulePart::Action(1), LossReason::NotExpressible))
    );
}

#[test]
fn what_a_filter_cannot_be_is_decided_by_the_plan() {
    let vocabulary = vocabulary(&BTreeSet::new());
    let trash = vec![Action::Discard];
    let plan = |rule: MailRule| {
        plan_rules(&[rule], &vocabulary, PlanMode::Edit)
            .outcomes
            .remove(0)
    };

    // Stored off: Gmail runs every filter it holds.
    assert_eq!(
        plan(MailRule::typed(Match::all(vec![subject(&["x"])]), trash.clone()).disabled()).kept,
        Kept::NotKept
    );
    // A name and a stop are lost; the rule does less, never more.
    let named = MailRule::typed(Match::all(vec![subject(&["x"])]), trash.clone())
        .named(RuleName::new("n").unwrap())
        .stopping();
    assert_eq!(plan(named).kept, Kept::Reduced);
    // A condition Gmail would widen drops the rule: as a condition, and as an exception.
    let contains = |field| Condition::Address {
        field,
        part: AddressPart::All,
        test: TextTest::new(TextOp::Contains, vec!["x".to_owned()]).unwrap(),
    };
    let words = |field, part| Condition::Address {
        field,
        part,
        test: TextTest::new(TextOp::Words, vec!["x".to_owned()]).unwrap(),
    };
    let widened = [
        contains(AddressField::From),
        contains(AddressField::ToOrCc),
        // A word match is Gmail's on the sender with its name alone: `from:` over an address
        // alone, or `to:` over every recipient, would match more.
        words(AddressField::From, AddressPart::All),
        words(AddressField::ToOrCc, AddressPart::WithName),
        words(AddressField::ToOrCc, AddressPart::All),
        words(AddressField::To, AddressPart::All),
        words(AddressField::Cc, AddressPart::WithName),
        Condition::Address {
            field: AddressField::From,
            part: AddressPart::All,
            test: TextTest::new(TextOp::Is, vec!["x@example.com".to_owned()]).unwrap(),
        },
        Condition::Header {
            field: engine_core::rules::HeaderField::Subject,
            test: TextTest::new(TextOp::Is, vec!["x".to_owned()]).unwrap(),
        },
        Condition::Body(TextTest::new(TextOp::Contains, vec!["x".to_owned()]).unwrap()),
        Condition::Address {
            field: AddressField::From,
            part: AddressPart::Domain,
            test: TextTest::new(TextOp::Is, vec!["example.com".to_owned()]).unwrap(),
        },
        Condition::Address {
            field: AddressField::To,
            part: AddressPart::All,
            test: TextTest::new(TextOp::Contains, vec!["x".to_owned()]).unwrap(),
        },
        Condition::SentToMe(engine_core::rules::MeField::To),
        Condition::Importance(engine_core::mail::Importance::High),
    ];
    for condition in widened {
        let rule = MailRule::typed(Match::all(vec![condition.clone()]), trash.clone());
        assert_eq!(plan(rule).kept, Kept::NotKept, "{condition:?}");
        let except = MailRule::typed(
            Match::all(vec![from(&["a"])]).except(vec![condition.clone()]),
            trash.clone(),
        );
        assert_eq!(plan(except).kept, Kept::NotKept, "{condition:?}");
    }
    // One forward address per filter; a redirect that keeps no copy is no Gmail forward.
    let two = MailRule::typed(
        Match::all(vec![from(&["a"])]),
        vec![Action::Redirect {
            to: vec![
                engine_core::rules::RuleAddress::new("a@example.com").unwrap(),
                engine_core::rules::RuleAddress::new("b@example.com").unwrap(),
            ],
            copy: true,
        }],
    );
    let outcome = plan(two);
    assert_eq!(outcome.kept, Kept::NotKept);
    assert!(outcome.losses.contains(&Loss::new(
        RulePart::Action(0),
        LossReason::ForwardNotAllowed
    )));
    let without_copy = MailRule::typed(
        Match::all(vec![from(&["a"])]),
        vec![
            Action::Redirect {
                to: vec![engine_core::rules::RuleAddress::new("a@example.com").unwrap()],
                copy: false,
            },
            Action::Discard,
        ],
    );
    assert_eq!(plan(without_copy).kept, Kept::Reduced);
    // Only real folders, and no system keyword but read and flagged.
    let all_mail = MailRule::typed(
        Match::all(vec![from(&["a"])]),
        vec![Action::FileInto {
            mailbox: RuleMailbox::Role(MailboxRole::All),
            copy: false,
        }],
    );
    assert_eq!(plan(all_mail).kept, Kept::NotKept);
    let answered = MailRule::typed(
        Match::all(vec![from(&["a"])]),
        vec![Action::AddKeywords(
            [Keyword::system(engine_core::mail::SystemKeyword::Answered)].into(),
        )],
    );
    assert_eq!(plan(answered).kept, Kept::NotKept);
}

/// Gmail answers an account with no filters `204 No Content`, with no body at all (observed live;
/// `forwardingAddresses` does the same): that is an empty listing, not a malformed one.
#[tokio::test]
async fn no_filters_is_an_empty_answer_and_an_empty_listing() {
    let (base, _seen) = crate::test_support::capturing_server("204 No Content", "");
    let client = GoogleClient::with_base(
        "t",
        base,
        crate::test_support::tls(),
        &crate::test_support::retry(),
        &crate::test_support::user_agent(),
    )
    .unwrap();
    let listing = Listing::read(&client).await.unwrap();
    assert_eq!(listing.filters.len(), 0);
    assert_eq!(listing.rule_set(&named()).rules.len(), 0);
}

#[test]
fn one_label_of_the_users_per_filter_and_none_without_a_criterion() {
    let plan = |rule: MailRule| {
        plan_rules(&[rule], &vocabulary(&work()), PlanMode::Edit)
            .outcomes
            .remove(0)
    };
    let label = |id: &str| Action::FileInto {
        mailbox: RuleMailbox::Id(engine_core::ids::MailboxId::try_from(id).unwrap()),
        copy: true,
    };
    let two = MailRule::typed(
        Match::all(vec![from(&["a"])]),
        vec![label("Label_1"), label("Label_2")],
    );
    assert!(
        plan(two)
            .losses
            .contains(&Loss::new(RulePart::Action(1), LossReason::NotExpressible))
    );
    let keyword = MailRule::typed(
        Match::all(vec![from(&["a"])]),
        vec![
            label("Label_1"),
            Action::AddKeywords([Keyword::new("$work").unwrap()].into()),
        ],
    );
    assert!(
        plan(keyword)
            .losses
            .contains(&Loss::new(RulePart::Action(1), LossReason::NotExpressible))
    );
    let every = MailRule::typed(Match::all(Vec::new()), vec![Action::Discard]);
    assert_eq!(plan(every).kept, Kept::NotKept);
}

#[test]
fn only_mailbox_labels_are_applied_and_still_one_per_filter() {
    let plan = |labels: Vec<LabelId>| {
        let rule = MailRule::typed(
            Match::all(vec![from(&["a"])]),
            vec![Action::AddLabels(labels.into_iter().collect())],
        );
        plan_rules(&[rule], &vocabulary(&work()), PlanMode::Edit)
            .outcomes
            .remove(0)
            .kept
    };
    let mailbox = |id: &str| LabelId::Mailbox(engine_core::ids::MailboxId::try_from(id).unwrap());
    assert_eq!(plan(vec![mailbox("Label_1")]), Kept::Whole);
    assert_eq!(
        plan(vec![mailbox("Label_1"), mailbox("Label_2")]),
        Kept::NotKept
    );
    assert_eq!(
        plan(vec![LabelId::Keyword(Keyword::new("work").unwrap())]),
        Kept::NotKept
    );
}

/// A subject that contains a value is written as a word search, which matches less: held as a
/// condition (the rule does less), lost as an exception (it would veto less, so the rule would do
/// more).
#[test]
fn a_subject_that_contains_is_approximated_as_a_condition_and_lost_as_an_exception() {
    let contains = Condition::Header {
        field: engine_core::rules::HeaderField::Subject,
        test: TextTest::new(TextOp::Contains, vec!["x".to_owned()]).unwrap(),
    };
    let plan = |rule: MailRule| {
        plan_rules(&[rule], &vocabulary(&BTreeSet::new()), PlanMode::Edit)
            .outcomes
            .remove(0)
    };
    let condition = MailRule::typed(Match::all(vec![contains.clone()]), vec![Action::Discard]);
    assert_eq!(plan(condition).kept, Kept::Whole);
    let exception = MailRule::typed(
        Match::all(vec![from(&["a"])]).except(vec![contains]),
        vec![Action::Discard],
    );
    assert_eq!(plan(exception).kept, Kept::NotKept);
}

/// Gmail's own actions other than a forward send no mail, so they never take the one forward a
/// filter holds: a label change kept native, and an action key Gmail may add later
/// (`rules_read`).
#[test]
fn only_a_forward_counts_against_the_one_forward_a_filter_holds() {
    let read = |action: serde_json::Value| {
        let filter = json!({"id": "1", "criteria": {"subject": "x"}, "action": action});
        Listing::new(vec![filter]).rule_set(&named()).rules
    };
    let plan = |rules: Vec<MailRule>| {
        plan_rules(&rules, &vocabulary(&work()), PlanMode::Edit)
            .outcomes
            .remove(0)
    };
    let labelled = read(json!({"addLabelIds": ["CATEGORY_SOCIAL"],
        "removeLabelIds": ["SPAM"], "forward": "f@example.net"}));
    assert_eq!(plan(labelled).kept, Kept::Whole);
    let unknown = read(json!({"somethingNew": {"x": 1}, "forward": "f@example.net"}));
    assert_eq!(plan(unknown).kept, Kept::Whole);
}

#[test]
fn an_archive_is_not_held_beside_a_label_applied() {
    let mailbox = LabelId::Mailbox(engine_core::ids::MailboxId::try_from("Label_1").unwrap());
    let archive = Action::FileInto {
        mailbox: RuleMailbox::Role(MailboxRole::Archive),
        copy: false,
    };
    let lost = |actions: Vec<Action>| {
        let rule = MailRule::typed(Match::all(vec![from(&["a"])]), actions);
        plan_rules(&[rule], &vocabulary(&work()), PlanMode::Edit)
            .outcomes
            .remove(0)
    };
    let labelled = Action::AddLabels([mailbox].into());
    for actions in [
        vec![labelled.clone(), archive.clone()],
        vec![archive.clone(), labelled.clone()],
    ] {
        let outcome = lost(actions);
        assert_eq!(outcome.kept, Kept::Reduced);
        assert!(
            outcome
                .losses
                .iter()
                .any(|l| l.reason == LossReason::NotExpressible)
        );
    }
    assert_eq!(lost(vec![archive]).kept, Kept::Whole);
}
