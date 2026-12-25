//! Passes that lose their connection, resume, or have the folder change under them: none may end
//! like one that read everything.

use std::collections::BTreeMap;

use engine_core::error::FailureClass;
use engine_provider::{ListedAfter, Stopped};

use super::*;

/// The two transcripts are alike up to the first checkpoint. A pass of one part ends there; one
/// of two parts that loses its connection fails, keeping what it may resume from.
#[tokio::test]
async fn a_connection_lost_after_the_first_of_two_parts_does_not_end_like_a_pass_of_one() {
    let one_part = [
        opened("a1", 1000, 3, 7),
        messages("a2", &[1, 2]),
        opened("a3", 1000, 3, 7),
    ];
    let lost = [opened("a1", 1000, 5, 7), messages("a2", &[3, 4])];
    for capabilities in [QRESYNC, WITHOUT[0], WITHOUT[1]] {
        let done = finished(collected(capabilities, None, &one_part).await);
        assert_eq!(done.changes().changed.len(), 2);

        let failed = collected(capabilities, None, &lost).await.unwrap_err();
        let PassFailure::Failed(error) = &failed.failure else {
            panic!("{:?}", failed.failure);
        };
        assert_eq!(error.class(), FailureClass::Retryable);
        let reached = failed.reached.as_ref().expect("the first part is kept");
        assert_eq!(reached.seen().messages().len(), 2);
        assert_eq!(reached.resume().state().as_str(), "v1000;n5;g2;m7;b3");
    }

    // Lost inside a delta, or before the folder is opened again: a failure too, never an end.
    let delta = [
        opened("a1", 1000, 5, 9),
        [&done("a2", ""), "* BYE closing\r\n"].concat(),
    ];
    for given in [1, 2] {
        let failure = end(QRESYNC, Some("v1000;n5;g2;m7;r"), &delta[..given]).await;
        assert!(
            matches!(failure, Err(PassFailure::Failed(_))),
            "{failure:?}"
        );
    }
}

/// What a host that applies passes holds, by UID: `true` for a flagged message.
#[derive(Default)]
struct Copy(BTreeMap<String, bool>);

impl Copy {
    fn apply(&mut self, changes: &FeedChanges) {
        for message in &changes.changed {
            self.0.insert(message.id.as_str().to_owned(), false);
        }
        for patch in &changes.patched {
            if let Some(flagged) = self.0.get_mut(patch.key.as_str()) {
                *flagged = !patch.state.keywords.is_empty();
            }
        }
        for key in &changes.removed {
            self.0.remove(key.as_str());
        }
    }

    fn uids(&self) -> Vec<(&str, bool)> {
        self.0
            .iter()
            .map(|(key, &flagged)| {
                let uid = key.split_once(":u").unwrap().1;
                (uid.split_once('@').unwrap().0, flagged)
            })
            .collect()
    }
}

/// Between the two parts of a first sync, another client flags UID 4, moves UID 3 away, removes
/// UID 1 and files one message more. The resumed part concludes nothing; the pass after it brings
/// the copy to what the server holds and may be decided from, with QRESYNC and without.
#[tokio::test]
async fn changes_between_the_parts_of_a_first_sync_all_arrive() {
    let with = [
        opened_holding(3, "a1", 1000, 6, 20),
        done(
            "a2",
            "* VANISHED (EARLIER) 1,3\r\n* 2 FETCH (UID 4 FLAGS (\\Flagged) MODSEQ (9))\r\n",
        ),
        messages("a3", &[5]),
        done("a4", "* SEARCH 2 4 5\r\n"),
        opened_holding(3, "a5", 1000, 6, 20),
    ];
    let without = [
        opened_holding(3, "a1", 1000, 6, 20),
        done("a2", "* 1 FETCH (UID 2 FLAGS ())\r\n"),
        done("a3", "* 2 FETCH (UID 4 FLAGS (\\Flagged))\r\n"),
        messages("a4", &[5]),
        opened_holding(3, "a5", 1000, 6, 20),
    ];
    for (capabilities, last) in [
        (QRESYNC, &with),
        (WITHOUT[0], &without),
        (WITHOUT[1], &without),
    ] {
        let mut copy = Copy::default();
        // An earlier sync left UID 1 behind, which the first part does not reach.
        copy.0.insert("imap:v1000:u1@INBOX".to_owned(), false);

        let part = [opened("a1", 1000, 5, 7), messages("a2", &[3, 4])];
        let failed = collected(capabilities, None, &part).await.unwrap_err();
        let reached = failed.reached.expect("the first part");
        copy.0.extend(
            reached
                .seen()
                .messages()
                .iter()
                .map(|message| (message.id.as_str().to_owned(), false)),
        );
        let from = reached.resume().state().as_str().to_owned();

        let rest = [
            opened_holding(3, "a1", 1000, 6, 20),
            messages("a2", &[2]),
            done("a3", "* SEARCH 2 4 5\r\n"),
        ];
        let Ok(Collected::Unfinished(rest)) = collected(capabilities, Some(&from), &rest).await
        else {
            panic!("a resumed listing proves nothing");
        };
        assert_eq!(rest.why(), Stopped::Listed(ListedAfter::NoCheckpoint));
        copy.0.extend(
            rest.seen()
                .messages()
                .iter()
                .map(|message| (message.id.as_str().to_owned(), false)),
        );
        let from = rest.resume().state().as_str().to_owned();

        let done = finished(collected(capabilities, Some(&from), last).await);
        let Coverage::Everything { fell_back, .. } = done.coverage() else {
            panic!("{:?}", done.coverage());
        };
        assert!(fell_back);
        copy.apply(done.changes());
        let present: Vec<&str> = done
            .changes()
            .present
            .iter()
            .map(ProviderKey::as_str)
            .collect();
        copy.0.retain(|key, _| present.contains(&key.as_str()));
        assert_eq!(copy.uids(), [("2", false), ("4", true), ("5", false)]);
        assert_eq!(done.to().state().as_str(), "v1000;n6;g2;m20;r");
    }
}

/// A reader may keep a pass that has ended, and the folder's next command needs its connection.
#[tokio::test]
async fn a_pass_that_ended_holds_no_connection() {
    let rest = [
        opened("a1", 1000, 5, 7),
        messages("a2", &[1, 2]),
        done("a3", "* SEARCH 1 2 3 4\r\n"),
    ];
    let delta = [
        opened("a1", 1000, 5, 7),
        done("a2", ""),
        opened("a3", 1000, 5, 7),
    ];
    for (from, replies) in [
        ("v1000;n5;g2;m7;b3", &rest[..]),
        ("v1000;n5;g2;m7;r", &delta),
    ] {
        let (provider, _) = provider(QRESYNC, replies).await;
        let feed = provider.folder_feed(&account());
        let (scope, from) = (feed.scope(), checkpoint(from));
        let window = MailboxWindows::new(SyncWindow::full());
        let mut pass = feed.pass(&scope, Some(&from), window, TUNING);
        while !matches!(pass.next().await.unwrap(), FeedItem::End(_)) {}
        // The server cannot be dialled again, so only the pass's own connection can serve this.
        let next = tokio::time::timeout(
            core::time::Duration::from_secs(1),
            provider.folder_session(),
        );
        assert!(matches!(next.await, Ok(Ok(_))), "{from:?}");
        drop(pass);
    }
}

#[tokio::test]
async fn a_backfill_after_a_lost_checkpoint_says_so() {
    let rest = [
        opened("a1", 1000, 5, 7),
        messages("a2", &[1, 2]),
        done("a3", "* SEARCH 1 2 3 4\r\n"),
    ];
    let outcome = end(QRESYNC, Some("v1000;n5;g2;m7;x;b3"), &rest).await;
    let PassOutcome::Listed { at, after } = outcome.unwrap() else {
        panic!("it listed");
    };
    assert_eq!(after, ListedAfter::LostCheckpoint);
    assert_eq!(at.state().as_str(), "v1000;n5;g2;m7");
}

/// The folder is deleted and made again while it is read. A session holding the old one may be
/// told nothing: Stalwart answers what is left of the pass with nothing and `OK`.
#[tokio::test]
async fn a_folder_renumbered_during_a_pass_ends_no_pass() {
    let moved = |tag: &str| opened(tag, 1001, 4, 9);
    let first = [
        opened("a1", 1000, 5, 7),
        messages("a2", &[3, 4]),
        done("a3", ""),
        moved("a4"),
    ];
    let delta = [opened("a1", 1000, 5, 7), done("a2", ""), moved("a3")];
    let listing = [
        opened("a1", 1000, 5, 7),
        done("a2", ""),
        done("a3", "* SEARCH\r\n"),
        moved("a4"),
    ];
    let flags = [
        opened("a1", 1000, 5, 7),
        done("a2", ""),
        done("a3", ""),
        moved("a4"),
    ];
    // A window is counted before anything is read, so its count opens the folder too early to tell.
    let window = [
        opened_holding(2, "a1", 1000, 5, 7),
        done("a2", "* SEARCH 3 4\r\n"),
        done("a3", "* SEARCH\r\n"),
        opened_holding(2, "a4", 1000, 5, 7),
        messages("a5", &[3, 4]),
        moved("a6"),
    ];
    let (full, since) = (
        SyncWindow::full(),
        SyncWindow::since(CalendarDate::new(2026, 1, 1).unwrap()),
    );
    let cases = [
        (full, QRESYNC, None, &first[..]),
        (full, QRESYNC, Some("v1000;n5;g2;m7;r"), &delta[..]),
        (full, QRESYNC, Some("v1000;n5;g2;m7"), &listing[..]),
        (full, WITHOUT[0], Some("v1000;n5;g2;m7;r"), &flags[..]),
        (full, WITHOUT[1], Some("v1000;n5;g2;m7;r"), &flags[..]),
        (since, QRESYNC, None, &window[..]),
        (since, WITHOUT[1], None, &window[..]),
        (since, WITHOUT[1], Some("v1000;n3;g2;m7;r"), &window[..]),
    ];
    for (within, capabilities, from, replies) in cases {
        let failure = end_within(within, capabilities, from, replies).await;
        let Err(PassFailure::Failed(error)) = failure else {
            panic!("{from:?}: {failure:?}");
        };
        assert_eq!(error.class(), FailureClass::Retryable, "{from:?}");
        let source = core::error::Error::source(&error).and_then(|s| s.downcast_ref());
        assert!(
            matches!(source, Some(ImapError::Renumbered)),
            "{from:?}: {error:?}"
        );
    }
}
