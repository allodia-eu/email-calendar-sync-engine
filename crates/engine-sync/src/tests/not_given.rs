//! Mail the server holds and did not give, which a folder's pass goes on without: the report says
//! which, or nobody would know that it is missing.

use engine_provider::{EmailChunk, NotGiven, NotGivenReason};

use super::{pass_end::Scripted, *};

fn missing(id: &str, reason: NotGivenReason) -> NotGiven {
    NotGiven::new(key(id), reason)
}

fn past(checkpoint: &str, not_given: Vec<NotGiven>) -> EmailChunk {
    EmailChunk::additive(Vec::new(), Vec::new(), None, SyncState::new(checkpoint))
        .with_not_given(not_given)
}

/// What the report of each pass says is missing, and whether the folder's own result is `Ok`.
async fn reported(passes: Vec<Vec<ProviderResult<EmailChunk>>>) -> Vec<(Vec<NotGiven>, bool)> {
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let count = passes.len();
    let provider = Scripted::of(passes);
    let mut reports = Vec::new();
    for _ in 0..count {
        let mut report = sync_mail(
            core::slice::from_ref(&provider),
            &store,
            &account(),
            worker(),
            Duration::from_mins(1),
            StreamTuning::new(0, 0),
            &IgnoreCommits,
        )
        .await;
        let folder = report.folders.remove(0);
        reports.push((folder.not_given, folder.result.is_ok()));
    }
    reports
}

#[tokio::test]
async fn a_pass_reports_the_mail_it_went_on_without() {
    let silent = missing("m1", NotGivenReason::NoAnswer);
    let refused = missing("m2", NotGivenReason::Refused);
    let passes = vec![
        vec![
            Ok(past("1", vec![refused.clone()])),
            Ok(past("2", Vec::new())),
            // A pass that asks for the same message in two of its parts names it twice.
            Ok(past("3", vec![silent.clone(), refused.clone()])),
        ],
        vec![Ok(past("4", Vec::new()))],
    ];
    assert_eq!(
        reported(passes).await,
        [(vec![silent, refused], true), (Vec::new(), true)]
    );
}

/// The stored cursor has moved past the message, so the next pass will not name it.
#[tokio::test]
async fn a_pass_that_fails_later_still_reports_what_it_moved_past() {
    let refused = missing("m2", NotGivenReason::Refused);
    let passes = vec![vec![
        Ok(past("1", vec![refused.clone()])),
        Err(ProviderError::retryable("connection reset")),
    ]];
    assert_eq!(reported(passes).await, [(vec![refused], false)]);
}
