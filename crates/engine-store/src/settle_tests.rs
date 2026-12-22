use super::*;

fn now() -> UtcDateTime {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn retryable() -> PendingOutcome {
    PendingOutcome::Failed {
        class: FailureClass::Retryable,
        retry_after: None,
    }
}

#[test]
fn a_send_never_settles_on_its_attempt_count() {
    let send = Some(PendingOpKind::MailSubmit);
    let parked = record_outcome(send, MAX_ATTEMPTS * 10, &retryable(), now()).unwrap();
    assert_eq!(parked.state, PendingOpState::Pending);
    assert!(parked.next_attempt_at.is_some());

    // Every other write still stops after its bound.
    let edit = Some(PendingOpKind::MailEdit);
    let settled = record_outcome(edit, MAX_ATTEMPTS - 1, &retryable(), now()).unwrap();
    assert_eq!(settled.state, PendingOpState::Failed);
}

#[test]
fn a_class_no_retry_fixes_settles_a_send_at_once() {
    let refused = PendingOutcome::Failed {
        class: FailureClass::Authentication,
        retry_after: None,
    };
    let recorded = record_outcome(Some(PendingOpKind::MailSubmit), 0, &refused, now()).unwrap();
    assert_eq!(recorded.state, PendingOpState::Failed);
    assert_eq!(recorded.failure_class, Some(FailureClass::Authentication));
    assert!(!recorded.keeps_hand_over);
}

#[test]
fn only_an_ambiguous_outcome_keeps_the_hand_over() {
    let ambiguous = PendingOutcome::NeedsConfirmation {
        detail: "lost".to_owned(),
    };
    let kept = record_outcome(Some(PendingOpKind::MailSubmit), 0, &ambiguous, now()).unwrap();
    assert!(kept.keeps_hand_over);
    assert_eq!(kept.detail.as_deref(), Some("lost"));

    for definitive in [
        retryable(),
        PendingOutcome::Succeeded {
            provider_key: engine_core::ids::ProviderKey::new("k").unwrap(),
        },
    ] {
        let recorded =
            record_outcome(Some(PendingOpKind::MailSubmit), 0, &definitive, now()).unwrap();
        assert!(!recorded.keeps_hand_over, "{definitive:?}");
    }
}

/// A row a build wrote before parked sends were marked reads as this one does without its detail.
#[test]
fn a_parked_send_says_that_nothing_was_sent() {
    let send = Some(PendingOpKind::MailSubmit);
    let parked = record_outcome(send, 0, &retryable(), now()).unwrap();
    let unproven = |row: &Recorded, detail: Option<&str>| {
        is_unproven_send(send, row.attempts, row.failure_class, detail)
    };
    assert!(!unproven(&parked, parked.detail.as_deref()));
    assert!(unproven(&parked, None));

    let held = unproven_send(parked.attempts);
    assert_eq!(held.state, PendingOpState::NeedsConfirmation);
    assert_eq!(held.attempts, 1);
    // The host's answer that it did not arrive queues it again without its detail.
    assert!(!unproven(&held, None));

    assert!(!is_unproven_send(send, 0, None, None), "never attempted");
    let throttled = Some(FailureClass::RateLimited);
    assert!(!is_unproven_send(send, 1, throttled, None), "refused");
    assert!(
        is_unproven_send(send, 2, throttled, None),
        "nothing says how the first attempt failed"
    );
    let edit = Some(PendingOpKind::MailEdit);
    assert!(!is_unproven_send(edit, 1, parked.failure_class, None));
}

#[test]
fn an_interrupted_write_turns_on_whether_it_had_handed_over() {
    let send = PendingOpKind::MailSubmit;
    assert!(matches!(
        interrupted_outcome(send, true),
        PendingOutcome::NeedsConfirmation { .. }
    ));
    // Not handed over: an ordinary retry, due at once.
    for kind in [send, PendingOpKind::MailEdit, PendingOpKind::ContactCreate] {
        let retry = interrupted_outcome(kind, false);
        let recorded = record_outcome(Some(kind), 0, &retry, now()).unwrap();
        assert_eq!(recorded.state, PendingOpState::Pending);
        assert_eq!(recorded.next_attempt_at, Some(now()));
    }

    // Any other write that had may have been made: never again.
    let edit = interrupted_outcome(PendingOpKind::MailEdit, true);
    let recorded = record_outcome(Some(PendingOpKind::MailEdit), 0, &edit, now()).unwrap();
    assert_eq!(recorded.state, PendingOpState::Cancelled);
    assert!(was_let_go(recorded.state, recorded.detail.as_deref()));
}

#[test]
fn a_failed_send_is_listed_and_every_other_settled_op_is_not() {
    let send = Some(PendingOpKind::MailSubmit);
    assert!(stays_listed(send, PendingOpState::Failed));
    assert!(stays_listed(send, PendingOpState::NeedsConfirmation));
    assert!(!stays_listed(send, PendingOpState::Succeeded));
    assert!(!stays_listed(send, PendingOpState::Cancelled));
    assert!(!stays_listed(
        Some(PendingOpKind::MailEdit),
        PendingOpState::Failed
    ));
    assert!(!stays_listed(None, PendingOpState::Failed));
    assert!(stays_listed(None, PendingOpState::Pending));
}
