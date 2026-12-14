//! A label another account keeps is never carried into a Sieve script.

use engine_core::{
    ids::MailboxId,
    mail::LabelId,
    rules::{
        Action, ForwardingRules, Kept, Loss, LossReason, MailRule, Match, PlanMode, RulePart,
        plan_rules,
    },
};
use engine_sieve::dialect::vocabulary;

#[test]
fn a_gmail_label_applied_is_not_expressible_on_a_sieve_target() {
    let rule = MailRule::typed(
        Match::default(),
        vec![
            Action::AddLabels([LabelId::Mailbox(MailboxId::try_from("Label_1").unwrap())].into()),
            Action::Discard,
        ],
    );
    let target = vocabulary(["fileinto", "imap4flags"], None);
    let mode = PlanMode::Import {
        forwarding: ForwardingRules::Disabled,
    };
    let outcome = plan_rules(&[rule], &target, mode).outcomes.remove(0);
    assert_eq!(outcome.kept, Kept::Reduced);
    assert!(
        outcome
            .losses
            .contains(&Loss::new(RulePart::Action(0), LossReason::NotExpressible))
    );
}
