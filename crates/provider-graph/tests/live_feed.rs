//! Gated live: how the passes of a mailbox's feed end, against the stream over the same folder.
//!
//! Reads only, and prints counts and ends only. Skips unless `GRAPH_ACCESS_TOKEN` is set
//! (`tools/graph-oauth`). A folder that changes while it is read can fail the comparison.

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::MailboxRole,
    sync::{MailboxWindows, SyncState, SyncUpdate, SyncWindow},
    time::CalendarDate,
};
use engine_provider::{
    Checkpoint, Collected, FeedScope, FeedTuning, ListedAfter, MailFeed, MessageDetail, Provider,
    Stopped, Unfinished,
};
use futures_util::StreamExt;
use provider_graph::{GraphAccount, GraphClient, GraphProvider};

mod common;

const TUNING: FeedTuning = FeedTuning {
    fetch_batch: 0,
    chunk_size: 0,
};

fn client(token: &str) -> GraphClient {
    GraphClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client")
}

/// The mailbox's inbox and archive as one feed, each with a provider of its own for the stream.
async fn mailbox(token: &str) -> (GraphAccount, Vec<GraphProvider>) {
    let client = client(token);
    let bound = |folder: MailboxId| {
        GraphProvider::new(client.clone(), folder).with_message_detail(MessageDetail::Identity)
    };
    let account: AccountId = common::account();
    let inbox = bound(MailboxId::try_from("inbox").unwrap());
    let folders = inbox.sync_mailboxes(&account, None).await.expect("folders");
    let SyncUpdate::Snapshot { objects, .. } = folders.update else {
        panic!("the folder list is a snapshot");
    };
    let read: Vec<MailboxId> = (objects.into_iter())
        .filter(|folder| {
            let role = folder.role.as_ref();
            role == Some(&MailboxRole::Inbox) || role == Some(&MailboxRole::Archive)
        })
        .map(|folder| folder.id)
        .collect();
    let streams = read.iter().cloned().map(bound).collect();
    (
        GraphAccount::new(inbox, account).with_folders(read),
        streams,
    )
}

async fn read(
    feed: &GraphAccount,
    scope: &FeedScope,
    from: Option<&Checkpoint>,
    window: &MailboxWindows,
) -> Unfinished {
    match Collected::read(feed, scope, from, window.clone(), TUNING).await {
        Ok(Collected::Unfinished(part)) => part,
        Ok(Collected::Finished(_)) => panic!("a feed that may lag finished a pass"),
        Err(failed) => panic!("{failed}"),
    }
}

/// The keys a first listing of the stream names.
async fn streamed(provider: &GraphProvider, window: &MailboxWindows) -> BTreeSet<String> {
    let account = common::account();
    let mut stream = provider.stream_email(&account, None, window.clone(), 0, 0);
    let mut keys = BTreeSet::new();
    while let Some(chunk) = stream.next().await {
        let changed = chunk.expect("a chunk").changed;
        keys.extend(changed.iter().map(|m| m.id.key().as_str().to_owned()));
    }
    keys
}

#[tokio::test]
async fn live_every_kind_of_pass_ends_as_documented() {
    let Some(token) = common::token() else {
        eprintln!("skipping: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let (feed, streams) = mailbox(&token).await;
    let recent = SyncWindow::since(CalendarDate::new(2026, 9, 1).unwrap());
    let scopes = feed.scopes();
    assert_eq!(scopes.len(), streams.len());
    for (n, (scope, stream)) in scopes.iter().zip(&streams).enumerate() {
        for (name, window) in [("whole", SyncWindow::full()), ("windowed", recent)] {
            let window = MailboxWindows::new(window);
            let first = read(&feed, scope, None, &window).await;
            assert_eq!(first.why(), Stopped::Listed(ListedAfter::NoCheckpoint));
            assert_eq!(first.seen().unreadable().len(), 0);
            let listed: BTreeSet<String> = (first.seen().messages().iter())
                .map(|m| m.id.key().as_str().to_owned())
                .collect();
            let by_stream = streamed(stream, &window).await;
            assert!(listed == by_stream, "the stream names other messages");

            // Both ways of reading continue the same cursor.
            let delta = read(&feed, scope, Some(first.resume()), &window).await;
            assert_eq!(delta.why(), Stopped::MayLag);

            // The token cut short, which Graph cannot read.
            let link = first.resume().state().as_str();
            let (_, token) = link.split_once("deltatoken=").expect("a delta token");
            let cut = &link[..link.len() - token.len() / 2];
            let cut = Checkpoint::new(scope.clone(), SyncState::new(cut));
            let restarted = read(&feed, scope, Some(&cut), &window).await;
            assert_eq!(
                restarted.why(),
                Stopped::Listed(ListedAfter::LostCheckpoint)
            );
            eprintln!(
                "folder {n}, {name}: first {:?} of {}, delta {:?} of {}, cut token {:?} of {}",
                first.why(),
                listed.len(),
                delta.why(),
                delta.seen().messages().len(),
                restarted.why(),
                restarted.seen().messages().len(),
            );
        }
    }
}
