//! More messages the server closes the session on than one pass opens sessions for. Each pass keeps
//! what it settled, so the passes get past them all.

use engine_provider::PassMode;

use super::*;
use crate::error::ImapError;

/// Reads `folder` pass by pass until one ends, each from the last checkpoint, and returns the
/// cursor, how many passes failed and what was read.
async fn passes(
    capabilities: &'static [&'static str],
    folder: &Folder,
    from: Option<&str>,
    closes_on: fn(u32) -> bool,
    batch: usize,
) -> (String, usize, Vec<u32>) {
    let mut cursor = from.map(SyncState::new);
    let mut changed = Vec::new();
    for failed in 0..12 {
        let refuses = move |command: &str, uids: &[u32]| {
            let closes = command.contains("ENVELOPE") && uids.iter().any(|&uid| closes_on(uid));
            closes.then(|| CLOSED.to_owned())
        };
        let (provider, sent) = provider(capabilities, folder, refuses).await;
        let (account, from) = (account(), cursor.clone());
        let window = SyncWindow::full().into();
        let mut stream = provider.stream_email(&account, from.as_ref(), window, batch, 0);
        let (mut error, mut reconciles) = (None, false);
        while let Some(item) = stream.next().await {
            match item {
                Ok(chunk) => {
                    changed.extend(chunk.changed.iter().map(|m| uid(m.id.as_str())));
                    reconciles |= chunk.mode == PassMode::Reconcile;
                    cursor = chunk.advance_to.or(cursor);
                }
                Err(failure) => error = Some(failure),
            }
        }
        let sessions = sent
            .lock()
            .unwrap()
            .iter()
            .filter(|sent| *sent == "DIAL")
            .count();
        assert!(sessions <= 65, "{sessions} sessions in one pass");
        let now = cursor.clone().map(|state| state.as_str().to_owned());
        let Some(error) = error else {
            changed.sort_unstable();
            changed.dedup();
            return (now.unwrap(), failed, changed);
        };
        assert_eq!(error.class(), FailureClass::Retryable, "{error}");
        assert!(!reconciles, "a pass that failed names all there is");
        let before = from.as_ref().map(|state| state.as_str().to_owned());
        assert_ne!(now, before, "pass {failed} settled nothing");
    }
    panic!("no pass ended: {cursor:?}");
}

/// Sixteen of 128 messages in one group.
#[tokio::test]
async fn a_backfill_gets_past_any_number_of_messages_that_close_the_session() {
    let refused = |uid: u32| uid % 8 == 3;
    let given: Vec<u32> = (1..=128).filter(|uid| uid % 8 != 3).collect();
    for capabilities in [WITHOUT[1], QRESYNC] {
        for from in [None, Some("v1000;n129;g2;m7;b129")] {
            let folder = Folder::of(128);
            let (cursor, failed, changed) = passes(capabilities, &folder, from, refused, 0).await;
            assert!((1..6).contains(&failed), "{failed}");
            assert_eq!(changed, given);
            assert_eq!(cursor, "v1000;n129;g2;m7");
            let (cursor, failed, _) =
                passes(capabilities, &folder, Some(&cursor), refused, 0).await;
            assert_eq!((cursor.as_str(), failed), ("v1000;n129;g2;m7;r", 0));
        }
    }
}

/// The same of the mail that arrived since a cursor.
#[tokio::test]
async fn a_delta_gets_past_any_number_of_arrivals_that_close_the_session() {
    let refused = |uid: u32| uid > 8 && uid % 8 == 3;
    let given: Vec<u32> = (9..=136).filter(|uid| uid % 8 != 3).collect();
    for (capabilities, from) in [
        (WITHOUT[1], "v1000;n9;g2;r"),
        (QRESYNC, "v1000;n9;g2;m6;r"),
        (QRESYNC, "v1000;n9;g2;m6"),
    ] {
        let (cursor, failed, changed) =
            passes(capabilities, &Folder::of(136), Some(from), refused, 0).await;
        assert!((1..6).contains(&failed), "{failed}");
        assert_eq!(changed, given, "{from}");
        assert_eq!(cursor, "v1000;n137;g2;m7;r", "{from}");
    }
}

/// An attachment flag and a stored message's flags are no part of a position. The pass leaves the
/// ones it has no sessions for, and ends.
#[tokio::test]
async fn structures_and_flags_that_close_the_session_leave_sessions_for_the_mail() {
    let mut folder = Folder::of(128);
    folder.multipart = true;
    let all: Vec<u32> = (1..=128).collect();
    for (item, capabilities, from) in [
        ("BODYSTRUCTURE", WITHOUT[1], None),
        ("BODYSTRUCTURE", QRESYNC, Some("v1000;n1;g2;m6;r")),
        ("(UID FLAGS)", WITHOUT[1], Some("v1000;n129;g2;r")),
    ] {
        let refuses = move |command: &str, uids: &[u32]| {
            let closes = command.contains(item) && uids.iter().any(|&uid| uid % 8 == 3);
            closes.then(|| CLOSED.to_owned())
        };
        let (provider, sent) = provider(capabilities, &folder, refuses).await;
        let (account, state) = (account(), from.map(SyncState::new));
        let window = SyncWindow::full().into();
        let read = drain(provider.stream_email(&account, state.as_ref(), window, 0, 0)).await;
        assert!(
            read.cursor.ends_with(";r"),
            "{item} {from:?}: {}",
            read.cursor
        );
        if item == "BODYSTRUCTURE" {
            let changed: std::collections::BTreeSet<u32> = read.changed.into_iter().collect();
            assert_eq!(changed.into_iter().collect::<Vec<_>>(), all, "{from:?}");
        } else {
            assert_eq!(read.present, Some(all.clone()));
        }
        let sessions = sent
            .lock()
            .unwrap()
            .iter()
            .filter(|sent| *sent == "DIAL")
            .count();
        assert!(sessions < 45, "{item} {from:?}: {sessions}");
    }
}

/// What a delta settled before it failed is no end: the folder's changes since the cursor are still
/// to be told, and a feed that stopped there would call them read.
#[tokio::test]
async fn a_delta_that_stops_part_way_is_a_failed_pass_with_a_checkpoint() {
    let refuses = |command: &str, uids: &[u32]| {
        let closes = command.contains("ENVELOPE") && uids.iter().any(|&uid| uid % 8 == 3);
        closes.then(|| CLOSED.to_owned())
    };
    let (provider, _) = provider(QRESYNC, &Folder::of(136), refuses).await;
    let feed = provider.folder_feed(&account());
    let from = checkpoint("v1000;n9;g2;m6;r");
    let (items, failure) = items(&feed, Some(&from), SyncWindow::full()).await;
    assert!(
        matches!(failure, Some(PassFailure::Failed(_))),
        "{failure:?}"
    );
    let Some(FeedItem::Checkpoint(at)) = items.last() else {
        panic!("no checkpoint before {failure:?}");
    };
    // The mod-sequence is the one it started from, and the next pass lists the folder.
    let state = at.state().as_str();
    assert!(state.ends_with(";g2;m6"), "{state}");
}

/// A temporary refusal says nothing of the message, however many others are answered.
#[tokio::test]
async fn a_message_refused_for_now_is_not_passed_over() {
    for code in ["INUSE", "UNAVAILABLE", "LIMIT"] {
        for (capabilities, from) in [
            (QRESYNC, None),
            (WITHOUT[1], Some("v1000;n9;g2;r")),
            (QRESYNC, Some("v1000;n9;g2;m6;r")),
        ] {
            let refuses = move |command: &str, uids: &[u32]| {
                let refused = command.contains("ENVELOPE") && uids.contains(&11);
                refused.then(|| format!("%tag NO [{code}] later\r\n"))
            };
            let (provider, _) = provider(capabilities, &Folder::of(16), refuses).await;
            let feed = provider.folder_feed(&account());
            let from = from.map(checkpoint);
            let (items, failure) = items(&feed, from.as_ref(), SyncWindow::full()).await;
            let Some(PassFailure::Failed(error)) = failure else {
                panic!("{code} {from:?}: {items:?}");
            };
            let class = match code {
                "LIMIT" => FailureClass::RateLimited,
                _ => FailureClass::Retryable,
            };
            assert_eq!(error.class(), class, "{code}: {error}");
            for item in &items {
                if let FeedItem::Changes(_, changes) = item {
                    assert!(changes.unreadable.is_empty(), "{code} {from:?}");
                }
            }
        }
    }
}

/// The last message asked for was expunged, so its `OK` says nothing of whether the server gives
/// content: a witness is asked for all the same.
#[tokio::test]
async fn a_refusal_before_an_empty_answer_still_needs_a_witness() {
    for (gives_others, passes_over) in [(true, true), (false, false)] {
        let quirk: Quirk = Box::new(move |command, folder| {
            let (set, _) = command.strip_prefix("UID FETCH ")?.split_once(' ')?;
            let named = folder.in_set(set);
            let refused = named.contains(&5) || (!gives_others && !named.is_empty());
            refused.then(|| "%tag NO cannot read it\r\n".to_owned())
        });
        let mut folder = Folder::of(6);
        folder.messages.remove(&6);
        let (mut conn, _) = serve(WITHOUT[1], folder, quirk).await;
        conn.select("INBOX").await.unwrap();
        let asked = [5, 6].into();
        let read = conn.uid_fetch_apart(&asked, "UID FLAGS", 500).await;
        match read {
            Ok(rows) => assert!(passes_over && rows.rows.is_empty(), "{rows:?}"),
            Err(error) => assert!(!passes_over && matches!(error, ImapError::No(_)), "{error}"),
        }
    }
}
