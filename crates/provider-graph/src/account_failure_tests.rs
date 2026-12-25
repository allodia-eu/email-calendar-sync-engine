//! A pass that fails, through the feed: no checkpoint, the baseline as good as it was, and no other
//! folder's concern.

use engine_provider::{FailureCause, PagedPass, PagedStep, ProviderError};

use super::*;

/// Reads the inbox from `from`, which fails, and says how.
async fn failure(account: &GraphAccount, from: Option<&str>) -> ProviderError {
    let from = from.map(|state| at(account, state));
    let (scope, all) = (account.scopes().remove(0), SyncWindow::full().into());
    let read = Collected::read(account, &scope, from.as_ref(), all, FeedTuning::default()).await;
    let failed = read.expect_err("the pass fails");
    assert!(failed.reached.is_none(), "no checkpoint before the end");
    let PassFailure::Failed(error) = failed.failure else {
        panic!("the provider's failure");
    };
    error
}

/// Nothing within a pass can be resumed from, so one that fails on a later page is asked again
/// from its baseline, and names the first page's changes again.
#[tokio::test]
async fn a_pass_that_fails_midway_is_resumed_from_its_baseline() {
    let gone = parsed(EXPIRED);
    for (from, status, class) in [
        (Some(STORED), 503, FailureClass::Retryable),
        (Some(STORED), 410, FailureClass::NeedsResync),
        (None, 503, FailureClass::Retryable),
    ] {
        let first = || Ok(continued(&[message("m1")]));
        let broken = answering(vec![
            ("skiptoken=2", Err((status, gone.clone()))),
            ("messages/delta", first()),
        ]);
        let baseline = from.map(|state| at(&broken, state));
        let (scope, all) = (broken.scopes().remove(0), SyncWindow::full().into());
        let tuning = FeedTuning::default();
        let read = Collected::read(&broken, &scope, baseline.as_ref(), all, tuning).await;
        let failed = read.expect_err("the page failed");
        assert!(failed.reached.is_none(), "no checkpoint before the end");
        let PassFailure::Failed(error) = failed.failure else {
            panic!("the provider's failure");
        };
        assert_eq!(error.class(), class);

        let mended = answering(vec![
            ("skiptoken=2", Ok(ending(&[message("m2")]))),
            ("messages/delta", first()),
        ]);
        let (changes, end) = pass(&mended, from).await;
        assert_eq!(changed(&changes), ["m1", "m2"]);
        assert_eq!(end.checkpoint(), &at(&mended, FRESH));
    }
}

/// Graph says that a round is complete by a new link. Without one the pass has nowhere to go on
/// from but where it began, however often it is asked, so it hands on no checkpoint. A listing
/// has none either, and the placeholder the stream stores is not one.
#[tokio::test]
async fn a_round_that_ends_without_a_link_fails_each_time_and_may_be_asked_again() {
    let first = || Ok(continued(&[message("m1")]));
    let short = json!({ "value": [message("m2")] });
    let broken = answering(vec![
        ("skiptoken=2", Ok(short)),
        ("messages/delta", first()),
    ]);
    let mended = answering(vec![
        ("skiptoken=2", Ok(ending(&[message("m2")]))),
        ("messages/delta", first()),
    ]);
    for from in [Some(STORED), None, Some("graph-pending")] {
        for _ in 0..3 {
            let error = failure(&broken, from).await;
            assert_eq!(error.class(), FailureClass::Retryable, "{from:?}");
        }
        let (changes, end) = pass(&mended, from).await;
        assert_eq!(changed(&changes), ["m1", "m2"]);
        assert_eq!(end.checkpoint(), &at(&mended, FRESH));
    }
}

/// A folder that never gets a link can still be copied: a reader that goes step by step has every
/// page before the pass fails, of a listing as of a delta.
#[tokio::test]
async fn a_reader_that_goes_step_by_step_keeps_what_a_round_without_a_link_named() {
    let account = answering(vec![
        ("skiptoken=2", Ok(json!({ "value": [message("m2")] }))),
        ("messages/delta", Ok(continued(&[message("m1")]))),
    ]);
    for from in [None, Some(STORED)] {
        let (scope, from) = (
            account.scopes().remove(0),
            from.map(|state| at(&account, state)),
        );
        let (all, tuning) = (SyncWindow::full().into(), FeedTuning::default());
        let mut paged = PagedPass::start(&account, &scope, from.as_ref(), all, tuning);
        let mut kept = Vec::new();
        let failed = loop {
            match paged.next().await {
                Ok(PagedStep::Changes(_, changes)) => kept.extend(changes.changed),
                Ok(step) => panic!("no end and no checkpoint: {step:?}"),
                Err(failed) => break failed,
            }
        };
        let kept: Vec<_> = kept.iter().map(|m| m.id.key().as_str()).collect();
        assert_eq!(kept, ["m1", "m2"], "{from:?}");
        assert!(matches!(failed, PassFailure::Failed(_)), "{failed:?}");
    }
}

/// A folder deleted since the host read the list answers `404`: its scope fails, from a link and
/// without one, and the other goes on.
#[tokio::test]
async fn a_folder_that_is_gone_fails_its_own_scope_alone() {
    let gone = || {
        refused(
            404,
            r#"{"error":{"code":"ErrorItemNotFound","message":"x"}}"#,
        )
    };
    let account = answering(vec![
        ("/mailFolders/folder-gone/", gone()),
        ("deltatoken=GONE", gone()),
        ("/mailFolders/folder-inbox/", Ok(ending(&[message("m1")]))),
    ])
    .with_folders(vec![folder("folder-gone"), folder("folder-inbox")]);
    for from in [None, Some("https://graph.test/delta?$deltatoken=GONE")] {
        let error = failure(&account, from).await;
        assert_eq!(
            error.cause(),
            Some(&FailureCause::http(404).with_code("ErrorItemNotFound"))
        );
        assert_eq!(error.class(), FailureClass::Permanent);
    }
    let inbox = account.scope_for(&folder("folder-inbox")).unwrap();
    let (all, tuning) = (SyncWindow::full().into(), FeedTuning::default());
    let read = Collected::read(&account, &inbox, None, all, tuning).await;
    let Ok(Collected::Unfinished(part)) = read else {
        panic!("the other folder's listing: {read:?}");
    };
    assert_eq!(part.seen().messages().len(), 1);
}
