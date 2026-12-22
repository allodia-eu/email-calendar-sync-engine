//! What a host learns from an [`ApiError`].

use engine_provider::ProviderError;

use super::*;

#[test]
fn a_throttled_call_tells_a_host_when_to_come_back() {
    // The seam #218's follow-up exists for. A host cannot schedule around a quota
    // window it has to parse out of an error string, and it should not have to sleep
    // on one inside an engine call either.
    let throttled = ApiError::Sync(SyncError::Provider(ProviderError::rate_limited(
        "quota exceeded",
        Some(engine_core::time::Duration::from_parts(0, 0, 0, 0, 47, 0).unwrap()),
    )));
    assert_eq!(
        throttled
            .retry_after()
            .map(engine_core::time::Duration::seconds),
        Some(47),
    );
}

#[test]
fn nothing_else_names_an_instant() {
    // `None` has to mean "no server said when", so every other failure answers it:
    // including a throttle that named nothing, which is the JMAP case.
    let silent = ApiError::Sync(SyncError::Provider(ProviderError::rate_limited(
        "too many at once",
        None,
    )));
    assert_eq!(silent.retry_after(), None);
    let conflict = ApiError::Sync(SyncError::Provider(ProviderError::conflict("stale")));
    assert_eq!(conflict.retry_after(), None);
    assert_eq!(ApiError::Busy.retry_after(), None);
    assert_eq!(ApiError::InvalidInput("bad".into()).retry_after(), None);
}

#[test]
fn conflict_classification_is_exposed_to_hosts() {
    let conflict = ApiError::Sync(SyncError::Provider(ProviderError::conflict(
        "UIDVALIDITY changed for X: re-sync before retrying",
    )));
    assert!(conflict.is_conflict());

    let transient = ApiError::Sync(SyncError::Provider(ProviderError::retryable("blip")));
    assert!(!transient.is_conflict(), "retryable is not a conflict");
    assert!(!ApiError::Busy.is_conflict(), "Busy is not a conflict");
}

#[test]
fn a_write_that_may_have_been_applied_is_told_apart_from_one_that_was_not() {
    let unconfirmed = ApiError::Sync(SyncError::Provider(ProviderError::needs_confirmation(
        "the reply never came",
    )));
    assert!(unconfirmed.may_have_applied());
    let unrecorded = ApiError::Sync(SyncError::Unrecorded(StoreError::StaleLease));
    assert!(unrecorded.may_have_applied());
    // Something written is not "nothing was attempted".
    let shutdown = ApiError::Sync(SyncError::Unrecorded(StoreError::ShuttingDown));
    assert!(!shutdown.is_shutting_down());

    for not_applied in [
        ApiError::Sync(SyncError::Provider(ProviderError::retryable(
            "connect refused",
        ))),
        ApiError::Sync(SyncError::Provider(ProviderError::permanent("403"))),
        ApiError::Sync(SyncError::Provider(ProviderError::conflict("412"))),
        ApiError::Sync(SyncError::Store(StoreError::Backend("disk full".into()))),
        ApiError::Sync(SyncError::Outbox("not claimable".into())),
        ApiError::Busy,
        ApiError::InvalidInput("bad".into()),
    ] {
        assert!(!not_applied.may_have_applied(), "{not_applied}");
    }
}

#[test]
fn a_write_behind_an_older_one_is_queued_and_not_a_failure_to_apply() {
    let op = PendingOpId::new(7);
    let queued = ApiError::Sync(SyncError::Queued { op });
    assert!(queued.is_queued() && !queued.may_have_applied());
    for other in [
        ApiError::Busy,
        ApiError::Sync(SyncError::Outbox("not claimable".into())),
        ApiError::Sync(SyncError::Provider(ProviderError::retryable("blip"))),
    ] {
        assert!(!other.is_queued(), "{other}");
    }
}

#[test]
fn an_item_the_provider_can_never_serve_is_told_apart_from_other_permanent_failures() {
    let unavailable = ApiError::Sync(SyncError::Provider(ProviderError::item_unavailable(
        "cannot give this message back",
    )));
    assert!(unavailable.item_unavailable());
    for other in [
        ApiError::Sync(SyncError::Provider(ProviderError::permanent("403"))),
        ApiError::Sync(SyncError::Provider(ProviderError::retryable("blip"))),
        ApiError::Busy,
    ] {
        assert!(!other.item_unavailable(), "{other}");
    }
}

#[test]
fn a_call_the_shutdown_cancelled_is_told_apart_from_a_failure() {
    // Both shapes a store call cancelled at shutdown reaches a host in: a direct store
    // read, and a sync whose apply never ran.
    assert!(ApiError::Store(StoreError::ShuttingDown).is_shutting_down());
    assert!(ApiError::Sync(SyncError::Store(StoreError::ShuttingDown)).is_shutting_down());

    assert!(!ApiError::Store(StoreError::Backend("disk full".into())).is_shutting_down());
    assert!(
        !ApiError::Sync(SyncError::Provider(ProviderError::retryable("blip"))).is_shutting_down()
    );
    assert!(!ApiError::Busy.is_shutting_down());
}
