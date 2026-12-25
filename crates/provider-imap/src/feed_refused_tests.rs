//! A server that refuses a whole group for one message in it, with a `NO` or by closing the
//! session.

use std::sync::{Arc, Mutex};

use super::{
    stream::{Streamed, drain},
    *,
};
use crate::{mock_folder::CLOSED, pool::Dial};

/// A provider whose every connection is a session over one `folder` that `refuses`.
async fn provider(
    capabilities: &'static [&'static str],
    folder: &Folder,
    refuses: impl Fn(&str, &[u32]) -> Option<String> + Send + Sync + 'static,
) -> (
    ImapProvider<tokio::io::DuplexStream>,
    Arc<Mutex<Vec<String>>>,
) {
    let refuses = Arc::new(refuses);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let (folder, log) = (folder.clone(), Arc::clone(&sent));
    let dial: Dial<tokio::io::DuplexStream> = Arc::new(move || {
        let (folder, refuses, log) = (folder.clone(), Arc::clone(&refuses), Arc::clone(&log));
        Box::pin(async move {
            log.lock().unwrap().push("DIAL".to_owned());
            let quirk: Quirk = Box::new(move |command, folder| {
                log.lock().unwrap().push(command.to_owned());
                let (uids, _) = command.strip_prefix("UID FETCH ")?.split_once(' ')?;
                refuses(command, &folder.in_set(uids))
            });
            Ok(serve(capabilities, folder, quirk).await.0)
        })
    });
    let first = dial().await.unwrap();
    let account = crate::ImapAccount::offline_dialling(first, dial, None);
    (account.provider(inbox()), sent)
}

const REFUSALS: [&str; 3] = [
    "%tag NO [SERVERBUG] Internal error\r\n",
    CLOSED,
    "* BYE going away\r\n%tag OK done\r\n",
];

/// Every pass over a folder of 16: what it reads, and UID 11 among it.
const PASSES: [(&[&str], Option<&str>); 6] = [
    (QRESYNC, None),
    (WITHOUT[1], None),
    (QRESYNC, Some("v1000;n9;g2;m6;r")),
    (QRESYNC, Some("v1000;n11;g2;m6")),
    (WITHOUT[1], Some("v1000;n9;g2;r")),
    (WITHOUT[1], Some("v1000;n17;g2;b13")),
];

async fn streamed(
    provider: &ImapProvider<tokio::io::DuplexStream>,
    from: Option<&str>,
) -> Streamed {
    let (account, state) = (account(), from.map(SyncState::new));
    let window = SyncWindow::full().into();
    drain(provider.stream_email(&account, state.as_ref(), window, 8, 0)).await
}

#[tokio::test]
async fn one_refused_message_does_not_stop_its_folder() {
    let mut folder = Folder::of(16);
    folder.multipart = true;
    for (capabilities, from) in PASSES {
        for refusal in REFUSALS {
            for item in ["ENVELOPE", "BODYSTRUCTURE"] {
                let refuses = move |command: &str, uids: &[u32]| {
                    let refused = command.contains(item) && uids.contains(&11);
                    refused.then(|| refusal.to_owned())
                };
                let name = format!("{capabilities:?} {from:?} {refusal} {item}");
                let (one, sent) = provider(capabilities, &folder, refuses).await;
                let read = streamed(&one, from).await;
                let withheld = [(11, engine_provider::NotGivenReason::Refused)];
                let named: &[_] = if item == "ENVELOPE" { &withheld } else { &[] };
                assert_eq!(read.not_given, named, "{name}");
                let mut changed = read.changed.clone();
                changed.dedup();
                assert_eq!(
                    changed.contains(&11),
                    item == "BODYSTRUCTURE",
                    "{name}: {changed:?}"
                );
                let low = if from.is_some_and(|from| from.contains(";b")) {
                    1..13
                } else {
                    11..17
                };
                assert!(
                    low.clone().all(|uid| uid == 11 || changed.contains(&uid)),
                    "{name}: {changed:?}"
                );
                if let Some(present) = read.present {
                    assert_eq!(present, (1..=16).collect::<Vec<_>>(), "{name}");
                }
                let commands = sent.lock().unwrap().len();
                assert!(commands < 48, "{name}: {commands}");

                let (one, _) = provider(capabilities, &folder, refuses).await;
                let feed = one.folder_feed(&account());
                let from = from.map(checkpoint);
                let (items, failure) = items(&feed, from.as_ref(), SyncWindow::full()).await;
                let read = Read {
                    items,
                    failure,
                    sent: String::new(),
                };
                read.outcome();
                let unreadable: &[u32] = if item == "ENVELOPE" { &[11] } else { &[] };
                assert_eq!(read.unreadable(), unreadable, "{name}");
            }
        }
    }
}

/// The server gives no content at all for now. Nothing is passed over: the pass fails and the next
/// one asks again, for one new message as for many.
#[tokio::test]
async fn a_server_that_gives_no_content_for_now_has_no_message_passed_over() {
    for (capabilities, from) in [
        (QRESYNC, None),
        (QRESYNC, Some("v1000;n16;g2;m6;r")),
        (QRESYNC, Some("v1000;n9;g2;m6;r")),
        (WITHOUT[1], Some("v1000;n16;g2;r")),
    ] {
        for refusal in REFUSALS {
            let refuses = move |command: &str, _: &[u32]| {
                command.contains("ENVELOPE").then(|| refusal.to_owned())
            };
            let (provider, sent) = provider(capabilities, &Folder::of(16), refuses).await;
            let (account, state) = (account(), from.map(SyncState::new));
            let window = SyncWindow::full().into();
            let mut stream = provider.stream_email(&account, state.as_ref(), window, 8, 0);
            let mut failed = false;
            while let Some(item) = stream.next().await {
                match item {
                    Ok(chunk) => assert!(chunk.advance_to.is_none(), "{from:?} {refusal}"),
                    Err(_) => failed = true,
                }
            }
            assert!(failed, "{from:?} {refusal}");
            let commands = sent.lock().unwrap().len();
            assert!(commands < 48, "{from:?} {refusal}: {commands}");
        }
    }
}

/// A folder of one message that is refused: nothing shows that the server gives any content.
#[tokio::test]
async fn a_folder_of_one_refused_message_fails_for_now() {
    let refuses =
        |command: &str, _: &[u32]| command.contains("ENVELOPE").then(|| REFUSALS[0].to_owned());
    let (provider, _) = provider(WITHOUT[1], &Folder::of(1), refuses).await;
    let account = account();
    let mut stream = provider.stream_email(&account, None, SyncWindow::full().into(), 8, 0);
    assert!(stream.next().await.unwrap().is_err());
}

/// The folder is made again while the session is closed on a message. The new session's UIDs name
/// other messages, so nothing is read or concluded from them.
#[tokio::test]
async fn a_folder_renumbered_behind_a_closed_session_ends_no_pass() {
    let validity = Arc::new(Mutex::new(1000));
    let dial: Dial<tokio::io::DuplexStream> = Arc::new(move || {
        let validity = Arc::clone(&validity);
        Box::pin(async move {
            let mut folder = Folder::of(16);
            folder.uid_validity = *validity.lock().unwrap();
            let quirk: Quirk = Box::new(move |command, _| {
                let mut validity = validity.lock().unwrap();
                let first = *validity == 1000 && command.contains("ENVELOPE");
                first.then(|| {
                    *validity = 2000;
                    CLOSED.to_owned()
                })
            });
            Ok(serve(WITHOUT[1], folder, quirk).await.0)
        })
    });
    let first = dial().await.unwrap();
    let provider = crate::ImapAccount::offline_dialling(first, dial, None).provider(inbox());
    let account = account();
    let mut stream = provider.stream_email(&account, None, SyncWindow::full().into(), 8, 0);
    let error = stream.next().await.unwrap().unwrap_err();
    let source = core::error::Error::source(&error).and_then(|source| source.downcast_ref());
    assert!(
        matches!(source, Some(crate::error::ImapError::Renumbered)),
        "{error:?}"
    );
    assert!(stream.next().await.is_none());
}

#[path = "feed_converges_tests.rs"]
mod converges;

#[path = "feed_refused_for_now_tests.rs"]
mod for_now;
