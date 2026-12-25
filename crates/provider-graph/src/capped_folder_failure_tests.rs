//! What a pass over a capped folder does where the count or the listing is refused.

use engine_core::error::FailureClass;

use super::*;

/// The pass fails with its cursor where it was, so the next one lists the window again.
#[tokio::test]
async fn a_failure_that_may_pass_fails_the_pass_and_removes_nothing() {
    for (status, class) in [
        (503, FailureClass::Retryable),
        (429, FailureClass::RateLimited),
        (401, FailureClass::Authentication),
        // The adapter's class for it, although the same request may succeed later.
        (408, FailureClass::Permanent),
    ] {
        for (counts, lists) in [(Some(status), None), (None, Some(status))] {
            let synced = Synced::new(hourly(CAP + 30));
            synced.pass().await;
            synced.server().expire();
            synced.server().fail_counts = counts;
            synced.server().fail_lists = lists;
            let before = synced.cursor().await;
            let failed = synced.pass_within(window()).await;
            let Some(SyncError::Provider(error)) = failed.first_error() else {
                panic!("{status}: the pass fails on what the provider said")
            };
            assert_eq!(error.class(), class);
            assert_eq!(synced.cursor().await, before);
            synced.assert_whole().await;

            synced.server().fail_counts = None;
            synced.server().fail_lists = None;
            synced.server().delete("m7");
            assert_eq!(synced.pass().await.tombstoned(), 1);
            synced.assert_whole().await;
        }
    }
}

/// A count that is refused for good is replaced by the listing. Where that is refused too nothing
/// can be proven, and the folder's sync goes on: its cursor moves, and new mail arrives.
#[tokio::test]
async fn a_refusal_that_lasts_does_not_stop_the_folder() {
    let synced = Synced::new(hourly(CAP + 30));
    synced.server().fail_counts = Some(400);
    synced.pass().await;
    synced.assert_whole().await;

    synced.server().fail_lists = Some(400);
    synced.server().expire();
    synced.server().delete("m75");
    let expired = synced.cursor().await;
    assert_eq!(synced.pass().await.tombstoned(), 0);
    assert_ne!(synced.cursor().await, expired);

    // The new link reports what is deleted from here on.
    synced.server().delete("m70");
    assert_eq!(synced.pass().await.tombstoned(), 1);
    assert_unproven(&synced.chunks(window()).await);
}

/// Past a crowded second the listing can prove nothing any more, so a server that keeps failing
/// there ends the pass and does not hold up the folder. One failure is asked about again.
#[tokio::test]
async fn a_server_that_fails_on_its_own_links_ends_the_listing_unproven() {
    let synced = Synced::new(with_a_crowded_second(CAP + 30));
    synced.server().link_faults = vec![504];
    synced.pass().await;
    synced.assert_whole().await;

    synced.server().expire();
    synced.server().link_faults = vec![504; 2];
    synced.server().delete("m75");
    let expired = synced.cursor().await;
    assert_eq!(synced.pass().await.tombstoned(), 0);
    assert_ne!(synced.cursor().await, expired);
    synced.server().link_faults = vec![504; 2];
    assert_unproven(&synced.chunks(window()).await);

    // A throttle and a refused sign-in say nothing about the link.
    for status in [429, 401] {
        synced.server().expire();
        synced.server().link_faults = vec![status];
        let before = synced.cursor().await;
        assert!(!synced.pass_within(window()).await.is_ok(), "{status}");
        assert_eq!(synced.cursor().await, before);
    }
}
