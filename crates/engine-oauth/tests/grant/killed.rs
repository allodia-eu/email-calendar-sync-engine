//! A process killed anywhere in a refresh or a sign-out, over a real file and a real file lock, and
//! what the next process makes of what it left. Unix only, as `files.rs` is.
//!
//! The next process goes on without asking anybody, unless the issuer took the refresh token, its
//! answer was not stored, and the issuer does not forgive a repeat. Those cases say so, each
//! with its reason.

use std::{sync::Arc, time::Duration};

use engine_oauth::{Grant, GrantError, SignInReason, Standing};
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::Notify;

use crate::{
    files::{Files, Process, Step, grant, number},
    issuer::{Fault, Issuer, Reuse},
    support::{LIFE, T0, World},
};

/// How long one case may take.
const LIMIT: Duration = Duration::from_secs(60);

/// A spent refresh token: once by the killed process, and then until the refusals have gone on for
/// the hour it takes before a person is asked.
const SPENT: &[u32] = &[1; 11];

/// Where a process is killed.
#[derive(Debug, Clone, Copy)]
enum At {
    /// At this step of its own.
    Step(Step),
    /// While the issuer has this request of its, and has not answered.
    Request(usize),
}

/// How a grant ends after the kill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The next process has a token, a later refresh works too, and nobody is asked.
    Works,
    /// The person has to sign in again: the next process never has a token, for this reason.
    Asks(&'static str),
    /// The next process has a token, and the person has to sign in again once it has expired, for
    /// this reason.
    Ends(&'static str),
}

struct Case {
    issuer: Reuse,
    /// How many of the first requests never arrive.
    lost: usize,
    killed: At,
    /// The seconds until the next process starts.
    later: u64,
    /// A copy of the first request arrives after the next process has its token.
    copy: bool,
    /// What the kill leaves stored: which refresh token, and how many unanswered requests.
    stored: (u32, Option<u64>),
    /// Which refresh token every request presented, those of the killed process first.
    presented: &'static [u32],
    end: End,
}

/// A process killed at `killed` with nothing else going wrong, and the next one soon after.
const fn case(
    issuer: Reuse,
    killed: At,
    stored: (u32, Option<u64>),
    presented: &'static [u32],
    end: End,
) -> Case {
    Case {
        issuer,
        lost: 0,
        killed,
        later: 3,
        copy: false,
        stored,
        presented,
        end,
    }
}

/// A sign-in in files, and its issuer.
struct Host {
    world: World,
    files: Files,
    waits: Arc<Notify>,
    _directory: TempDir,
}

impl Host {
    fn new(issuer: Reuse) -> Self {
        let directory = tempfile::tempdir().expect("a directory");
        let host = Self {
            world: World::new(issuer),
            files: Files::new(directory.path()),
            waits: Arc::default(),
            _directory: directory,
        };
        host.files
            .put(host.world.disk.json().to_string().as_bytes());
        host
    }

    fn issuer(&self) -> &Issuer {
        &self.world.issuer
    }

    /// This process, as one that has just started.
    fn process(&self) -> Grant {
        let endpoint = self.issuer().endpoint();
        grant(&self.files, endpoint, &self.world.clock, &self.waits)
    }

    /// Another process that refreshes, once it is at `at`.
    async fn another_at(&self, at: At) -> Process {
        let url = self.issuer().url();
        match at {
            At::Step(step) => {
                let mut process = Process::refreshes(&self.files, &url, Some(step));
                process.reaches_its_step().await;
                process
            }
            At::Request(number) => {
                self.issuer().hold_from(number);
                let process = Process::refreshes(&self.files, &url, None);
                self.issuer().has_received(number).await;
                process
            }
        }
    }

    /// Which refresh token is stored, and how many of its requests have no answer. The record is
    /// whole, with the host's own document in it.
    fn stored(&self) -> (u32, Option<u64>) {
        let bytes = self.files.read().expect("readable").expect("a record");
        let record: Value = serde_json::from_slice(&bytes).expect("a whole record");
        assert_eq!(record["host_data"], "the host's own");
        let token = record["refresh_token"].as_str().expect("a refresh token");
        (number(token), record["sending"]["tries"].as_u64())
    }

    fn presented(&self) -> Vec<u32> {
        let presented = self.issuer().presented();
        presented.iter().map(|token| number(token)).collect()
    }

    /// Asks for a token whenever the library says to come back, until one comes (`true`) or the
    /// person is asked to sign in (`false`).
    async fn has_a_token(&self, grant: &Grant) -> bool {
        for _ in 0..40 {
            match grant.access_token().await {
                Ok(_) => return true,
                Err(GrantError::Waiting { until }) => self.world.clock.set(until.as_unix()),
                Err(GrantError::SignInAgain(reason)) => {
                    assert_eq!(reason, SignInReason::Refused);
                    assert!(self.world.clock.unix() >= T0 + 3600, "asked too early");
                    return false;
                }
                Err(error) => panic!("{error:?}"),
            }
        }
        panic!("neither a token nor a question");
    }
}

/// Runs `work`, named `what`, for no longer than [`LIMIT`].
async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, work)
        .await
        .unwrap_or_else(|_| panic!("{what}: it hangs"))
}

/// Kills a process as `case` says, lets the next one go on, and holds it to `case`.
async fn judge(case: &Case) {
    let what = format!(
        "{:?}, killed at {:?}, {} lost, {} s later",
        case.issuer, case.killed, case.lost, case.later
    );
    within(&what, async {
        let host = Host::new(case.issuer);
        host.issuer().next(vec![Fault::Lost; case.lost]);
        host.another_at(case.killed).await.dies();
        host.issuer().release();
        assert_eq!(host.stored(), case.stored, "{what}: stored");

        host.world.clock.pass(case.later);
        let next = host.process();
        let has_one = host.has_a_token(&next).await;
        if case.copy {
            host.issuer().a_copy_arrives("rt-1");
        }
        let goes_on = has_one && {
            host.world.clock.pass(LIFE);
            host.has_a_token(&next).await
        };
        assert_eq!(host.presented(), case.presented, "{what}: presented");
        let expected = match case.end {
            End::Works => (true, true, ""),
            End::Asks(why) => (false, false, why),
            End::Ends(why) => (true, false, why),
        };
        assert_eq!(
            (has_one, goes_on),
            (expected.0, expected.1),
            "{what}: {}",
            expected.2
        );
    })
    .await;
}

/// The issuer here forgives nothing, so one request too many would show.
#[tokio::test]
async fn a_process_killed_at_any_step_leaves_a_record_the_next_one_goes_on_from() {
    use At::{Request, Step as Own};
    use Step::{Before, Beside, Guarded, Stored};

    const DIED: End = End::Asks("the successor died in memory, and a repeat is refused");
    const BESIDE: End = End::Asks(
        "the successor is only in the temporary file, which a store need not recover, and a repeat \
         is refused",
    );
    let killed = |at, stored, presented, end| case(Reuse::Revokes, at, stored, presented, end);
    let lost = |lost, case| Case { lost, ..case };
    for case in [
        killed(Own(Guarded), (1, None), &[1, 2], End::Works),
        // Connected.
        killed(Own(Before(1)), (1, None), &[1, 2], End::Works),
        killed(Own(Beside(1)), (1, None), &[1, 2], End::Works),
        // About to send.
        killed(Own(Stored(1)), (1, Some(1)), &[1, 2], End::Works),
        // Sent, and never arrived.
        lost(1, killed(Request(1), (1, Some(1)), &[1, 1, 2], End::Works)),
        // About to repeat a request that got no answer.
        lost(
            1,
            killed(Own(Before(2)), (1, Some(1)), &[1, 1, 2], End::Works),
        ),
        lost(
            1,
            killed(Own(Stored(2)), (1, Some(2)), &[1, 1, 2], End::Works),
        ),
        lost(
            2,
            killed(Request(2), (1, Some(2)), &[1, 1, 1, 2], End::Works),
        ),
        // Sent, and taken by the issuer.
        killed(Request(1), (1, Some(1)), SPENT, DIED),
        // Answered, and not stored.
        killed(Own(Before(2)), (1, Some(1)), SPENT, DIED),
        killed(Own(Beside(2)), (1, Some(1)), SPENT, BESIDE),
        // Stored, and handed to nobody.
        killed(Own(Stored(2)), (2, None), &[1, 2], End::Works),
    ] {
        judge(&case).await;
    }
}

/// The issuer took the refresh token and its answer died with the process.
#[tokio::test]
async fn a_token_spent_for_nothing_is_forgiven_by_an_issuer_that_allows_a_repeat() {
    let taken = |issuer, presented, end| {
        let killed = At::Request(1);
        case(issuer, killed, (1, Some(1)), presented, end)
    };
    for case in [
        taken(Reuse::NeverReplaced, &[1, 1, 1], End::Works),
        taken(Reuse::SameSuccessor, &[1, 1, 2], End::Works),
        taken(Reuse::NewSuccessor, &[1, 1, 3], End::Works),
        taken(
            Reuse::Refuses,
            SPENT,
            End::Asks("the successor died in memory, and a repeat is refused"),
        ),
        // It was the repeat that the issuer took.
        Case {
            lost: 1,
            killed: At::Request(2),
            stored: (1, Some(2)),
            ..taken(Reuse::SameSuccessor, &[1, 1, 1, 2], End::Works)
        },
    ] {
        judge(&case).await;
    }
}

#[tokio::test]
async fn a_token_spent_for_nothing_is_lost_once_the_time_for_a_repeat_is_over() {
    const OVER: End = End::Asks("the successor died in memory, and the time to repeat is over");
    for (issuer, later) in [(Reuse::SameSuccessor, 61), (Reuse::NewSuccessor, 31)] {
        judge(&Case {
            later,
            ..case(issuer, At::Request(1), (1, Some(1)), SPENT, OVER)
        })
        .await;
    }
}

/// The killed process's request was slow and not lost: it arrives after the next one's.
#[tokio::test]
async fn a_copy_that_arrives_after_the_repeat_ends_only_a_grant_that_forgives_nothing() {
    const REVOKED: End = End::Ends("the issuer ends the grant when it sees a spent token");
    for (issuer, presented, end) in [
        (Reuse::NeverReplaced, &[1, 1, 1][..], End::Works),
        (Reuse::SameSuccessor, &[1, 1, 2], End::Works),
        (Reuse::NewSuccessor, &[1, 1, 2], End::Works),
        (Reuse::Refuses, &[1, 1, 2], End::Works),
        (Reuse::Revokes, &[1, 1, 2, 2, 2, 2, 2, 2, 2, 2], REVOKED),
    ] {
        judge(&Case {
            lost: 1,
            copy: true,
            ..case(issuer, At::Request(1), (1, Some(1)), presented, end)
        })
        .await;
    }
}

#[tokio::test]
async fn a_sign_out_wins_over_a_refresh_in_another_process() {
    for (at, presented) in [
        (At::Step(Step::Before(1)), &[][..]),
        (At::Request(1), &[1]),
        (At::Step(Step::Before(2)), &[1]),
    ] {
        let what = format!("signed out at {at:?}");
        within(&what, async {
            let host = Host::new(Reuse::Refuses);
            let mut other = host.another_at(at).await;
            host.process().sign_out().await.unwrap();
            assert!(host.files.hold_nothing(), "{what}");
            match at {
                At::Step(_) => other.goes_on(),
                At::Request(_) => host.issuer().release(),
            }
            assert_eq!(other.ends().await, "nothing: signed out", "{what}");
            assert!(host.files.hold_nothing(), "{what}: a token came back");
            assert_eq!(host.presented(), presented, "{what}");
        })
        .await;
    }
}

#[tokio::test]
async fn a_process_killed_while_signing_out_has_signed_out_or_has_not() {
    for (step, erased) in [(Step::BeforeErasing, false), (Step::Erased, true)] {
        let what = format!("killed at {step:?}");
        within(&what, async {
            let host = Host::new(Reuse::Refuses);
            let mut other = Process::signs_out(&host.files, &host.issuer().url(), step);
            other.reaches_its_step().await;
            other.dies();
            let next = host.process();
            if !erased {
                assert_eq!(host.stored(), (1, None), "{what}");
                assert!(host.has_a_token(&next).await, "{what}");
                next.sign_out().await.unwrap();
            }
            assert_eq!(next.standing().await.unwrap(), Standing::SignedOut);
            let error = next.access_token().await.unwrap_err();
            assert!(matches!(error, GrantError::SignedOut), "{what}: {error:?}");
            assert!(host.files.hold_nothing(), "{what}");
            assert_eq!(host.presented().len(), usize::from(!erased), "{what}");
        })
        .await;
    }
}

/// The other process has the guard and its request is with the issuer, which forgives nothing, when
/// this one asks: it waits, and goes on when the other ends, or is killed.
#[tokio::test]
async fn a_process_waits_for_the_one_that_refreshes_and_not_for_a_dead_one() {
    for (dies, presented) in [(false, &[1][..]), (true, &[1, 1])] {
        let what = format!("the holder dies: {dies}");
        within(&what, async {
            let host = Host::new(Reuse::Revokes);
            host.issuer().next(vec![Fault::Lost; usize::from(dies)]);
            let other = host.another_at(At::Request(1)).await;
            let grant = host.process();
            let asking = tokio::spawn(async move { grant.access_token().await });
            host.waits.notified().await;
            assert_eq!(host.presented(), [1], "{what}");
            let theirs = if dies {
                other.dies();
                host.issuer().release();
                None
            } else {
                host.issuer().release();
                Some(other.ends().await)
            };
            let token = asking.await.unwrap().expect("a token");
            let ours = format!("token {}", number(token.secret().expose()));
            assert_eq!(theirs.unwrap_or_else(|| ours.clone()), ours, "{what}");
            assert_eq!(host.presented(), presented, "{what}");
            assert_eq!(host.stored(), (2, None), "{what}");
        })
        .await;
    }
}
