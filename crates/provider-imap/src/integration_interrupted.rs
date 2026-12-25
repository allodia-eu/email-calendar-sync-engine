//! A backfill from no cursor over a store that holds the folder already, interrupted any number of
//! times: what was expunged before it began is named by no delta after it, and leaves the store all
//! the same.

use core::time::Duration;
use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::Message,
    sync::{SyncState, SyncUpdate, SyncWindow},
};
use engine_provider::{PassMode, Provider};
use engine_store::{
    ApplyBatch, DerivedWrite, LeaseRequest, ManualClock, Store, StoreRead, WorkerId,
};
use engine_sync::{IgnoreCommits, MailSyncReport, StreamTuning, sync_mail};
use futures_util::StreamExt;
use store_sqlite::SqliteStore;
use tokio::io::DuplexStream;

use crate::{
    ImapProvider,
    mock_folder::{Folder, Quirk, Sent, serve},
};

/// The copy of a mailbox the engine keeps.
pub(crate) type Mirror = SqliteStore<ManualClock>;

/// With QRESYNC no later delta names the expunged message; without it every pass lists the folder.
pub(crate) const SESSIONS: [&[&str]; 2] = [&["QRESYNC", "LIST-STATUS"], &["LIST-STATUS"]];
/// How the cursor went: cleared, written by an older sync, or by a sync before versions.
const LOST: [Option<&str>; 3] = [None, Some("v1000;n7;g0;m7;r"), Some("v1000;n7;m7")];

/// The account's one folder.
pub(crate) const LISTED: &str = "* LIST () \"/\" \"INBOX\"\r\n* STATUS \"INBOX\" (UNSEEN 0)\r\n";

pub(crate) fn account() -> AccountId {
    AccountId::try_from("imap-acct").unwrap()
}

/// A session over `folder` that ends at the content fetch after the first `groups`.
pub(crate) async fn session(
    capabilities: &[&str],
    folder: &Folder,
    groups: usize,
) -> (ImapProvider<DuplexStream>, Sent) {
    let mut left = groups;
    let quirk: Quirk = Box::new(move |command, _| {
        if command.starts_with("LIST ") {
            return Some(LISTED.to_owned());
        }
        if !command.contains("ENVELOPE") {
            return None;
        }
        if left == 0 {
            return Some("* BYE cut\r\n%tag OK done\r\n".to_owned());
        }
        left -= 1;
        None
    });
    let (conn, sent) = serve(capabilities, folder.clone(), quirk).await;
    let inbox = MailboxId::try_from("INBOX").unwrap();
    (ImapProvider::with_connection(conn, inbox), sent)
}

/// One sync, two messages a group.
pub(crate) async fn sync(provider: &ImapProvider<DuplexStream>, store: &Mirror) -> MailSyncReport {
    sync_mail(
        core::slice::from_ref(provider),
        store,
        &account(),
        WorkerId::new("imap"),
        Duration::from_mins(5),
        StreamTuning::new(2, 0),
        &IgnoreCommits,
    )
    .await
}

pub(crate) fn uid(key: &str) -> u32 {
    let (_, uid) = key.split_once(":u").unwrap();
    uid.split_once('@').unwrap().0.parse().unwrap()
}

pub(crate) async fn held(provider: &ImapProvider<DuplexStream>, store: &Mirror) -> BTreeSet<u32> {
    let scope = provider.email_scope(&account());
    let keys = store.object_keys(&scope).await.unwrap();
    keys.iter().map(|key| uid(key.as_str())).collect()
}

/// Leaves `cursor` recorded for the folder, and its rows as they are.
pub(crate) async fn replace_cursor(
    provider: &ImapProvider<DuplexStream>,
    store: &Mirror,
    cursor: Option<&str>,
) {
    let scope = provider.email_scope(&account());
    store.clear_scope_cursor(&scope).await.unwrap();
    let Some(cursor) = cursor else { return };
    let request = LeaseRequest::new(WorkerId::new("w"), Duration::from_mins(5));
    let claim = store.claim_sync_scope(account(), &scope, request);
    let lease = claim.await.unwrap().lease;
    let nothing = SyncUpdate::<Message>::delta(Vec::new(), Vec::new());
    let (derived, state) = (DerivedWrite::empty(), SyncState::new(cursor));
    let batch = ApplyBatch::with_cursor(&nothing, &derived, &[], Some(&state));
    store.apply_sync_update(&lease, batch).await.unwrap();
    store.release_sync_scope(lease).await.unwrap();
}

#[tokio::test]
async fn an_interrupted_backfill_over_a_full_store_loses_what_was_expunged_before_it() {
    let before = Folder::of(6);
    for capabilities in SESSIONS {
        for cursor in LOST {
            // In the first group the backfill reads, and in the last.
            for expunged in [6, 1] {
                for interruptions in 0..=2 {
                    let name = format!(
                        "{capabilities:?} {cursor:?} UID {expunged}, {interruptions} times"
                    );
                    let clock = ManualClock::new("2026-06-08T00:00:00Z".parse().unwrap());
                    let store = SqliteStore::open_in_memory(clock).unwrap();
                    let (provider, _) = session(capabilities, &before, usize::MAX).await;
                    assert!(sync(&provider, &store).await.is_ok(), "{name}");
                    let all = held(&provider, &store).await;
                    assert_eq!(all.len(), 6, "{name}");

                    replace_cursor(&provider, &store, cursor).await;
                    let mut now = before.clone();
                    now.messages.remove(&expunged);
                    now.modseq = 20;
                    let left: BTreeSet<u32> = now.messages.keys().copied().collect();

                    for _ in 0..interruptions {
                        let (provider, _) = session(capabilities, &now, 1).await;
                        assert!(!sync(&provider, &store).await.is_ok(), "{name}: cut");
                        assert_eq!(held(&provider, &store).await, all, "{name}");
                    }
                    let (provider, _) = session(capabilities, &now, usize::MAX).await;
                    let ended = sync(&provider, &store).await;
                    assert!(ended.is_ok(), "{name}: {ended:?}");
                    if interruptions > 0 {
                        assert_eq!(ended.tombstoned(), 0, "{name}: it saw only the rest");
                        let (provider, sent) = session(capabilities, &now, usize::MAX).await;
                        let next = sync(&provider, &store).await;
                        assert!(next.is_ok(), "{name}: {next:?}");
                        assert_eq!(next.tombstoned(), 1, "{name}");
                        let sent = sent.lock().unwrap().clone();
                        assert!(!sent.contains("ENVELOPE"), "{name}: {sent}");
                        if capabilities[0] == "QRESYNC" {
                            assert_eq!(sent.matches("UID SEARCH ALL").count(), 1, "{name}: {sent}");
                        }
                    }
                    assert_eq!(held(&provider, &store).await, left, "{name}");

                    // Listed once: the folder is reconciled, and the next pass is a plain delta.
                    let (provider, sent) = session(capabilities, &now, usize::MAX).await;
                    assert!(sync(&provider, &store).await.is_ok(), "{name}");
                    assert!(!sent.lock().unwrap().contains("SEARCH"), "{name}");
                    assert_eq!(held(&provider, &store).await, left, "{name}");
                }
            }
        }
    }
}

/// The host asks the same provider again from the checkpoint it was handed, without a sync between.
#[tokio::test]
async fn a_backfill_called_again_from_its_own_checkpoint_is_reconciled_by_the_call_after_its_end() {
    let mut folder = Folder::of(6);
    folder.messages.remove(&2);
    folder.modseq = 20;
    for from in LOST {
        for interruptions in [1, 2] {
            let (provider, sent) = session(SESSIONS[0], &folder, usize::MAX).await;
            let account = account();
            let mut copy: BTreeSet<u32> = (1..=6).collect();
            let mut cursor = from.map(SyncState::new);
            let mut ends = Vec::new();
            // The interrupted calls, the one that ends the backfill, and the next.
            for call in 0..interruptions + 2 {
                let window = SyncWindow::full().into();
                let from = cursor.clone();
                let mut stream = provider.stream_email(&account, from.as_ref(), window, 2, 0);
                let mut present = BTreeSet::new();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.unwrap();
                    copy.extend(chunk.changed.iter().map(|m| uid(m.id.as_str())));
                    present.extend(chunk.present.iter().map(|key| uid(key.as_str())));
                    for key in &chunk.removed {
                        copy.remove(&uid(key.as_str()));
                    }
                    let ended = chunk.is_reconcile_final();
                    if ended {
                        copy.retain(|uid| present.contains(uid));
                    }
                    if let Some(state) = chunk.advance_to.clone() {
                        cursor = Some(state);
                        if call < interruptions {
                            break;
                        }
                        ends.push((chunk.mode, chunk.unproven().is_some()));
                    }
                }
            }
            let name = format!("{from:?}, {interruptions} times");
            assert_eq!(
                ends.last(),
                Some(&(PassMode::Reconcile, false)),
                "{name}: {ends:?}"
            );
            assert_eq!(ends[ends.len() - 2], (PassMode::Additive, true), "{name}");
            assert_eq!(copy, [1, 3, 4, 5, 6].into(), "{name}");
            assert!(cursor.unwrap().as_str().ends_with(";r"), "{name}");
            let sent = sent.lock().unwrap().clone();
            assert!(sent.contains("UID SEARCH ALL"), "{name}: {sent}");
        }
    }
}

/// Everything the store holds of the folder, as `(UIDVALIDITY, UID)`.
async fn numbered(provider: &ImapProvider<DuplexStream>, store: &Mirror) -> BTreeSet<(u32, u32)> {
    let scope = provider.email_scope(&account());
    let keys = store.object_keys(&scope).await.unwrap();
    keys.iter()
        .map(|key| {
            let (validity, _) = key.as_str().split_once(":u").unwrap();
            let validity = validity.strip_prefix("imap:v").unwrap();
            (validity.parse().unwrap(), uid(key.as_str()))
        })
        .collect()
}

/// The folder is made again under its name. The rows of the old numbering go once every message of
/// the new one is known, and not before: not while the pass is interrupted, nor after one whose
/// server left a message out.
#[tokio::test]
async fn a_renumbered_folder_loses_its_old_rows_and_keeps_every_new_one() {
    let mut again = Folder::of(5);
    again.uid_validity = 2000;
    let old: BTreeSet<_> = (1..=6).map(|uid| (1000, uid)).collect();
    let new: BTreeSet<_> = (1..=5).map(|uid| (2000, uid)).collect();
    for capabilities in SESSIONS {
        for (interruptions, left_out) in [(0, None), (1, None), (2, None), (0, Some(2))] {
            let name = format!("{capabilities:?}, {interruptions} times, {left_out:?}");
            let clock = ManualClock::new("2026-06-08T00:00:00Z".parse().unwrap());
            let store = SqliteStore::open_in_memory(clock).unwrap();
            let (provider, _) = session(capabilities, &Folder::of(6), usize::MAX).await;
            assert!(sync(&provider, &store).await.is_ok(), "{name}");
            assert_eq!(numbered(&provider, &store).await, old, "{name}");

            for _ in 0..interruptions {
                let (provider, _) = session(capabilities, &again, 1).await;
                assert!(!sync(&provider, &store).await.is_ok(), "{name}: cut");
                assert!(
                    numbered(&provider, &store).await.is_superset(&old),
                    "{name}"
                );
            }
            if let Some(uid) = left_out {
                let quirk: Quirk = Box::new(move |command, folder| {
                    if command.starts_with("LIST ") {
                        return Some(LISTED.to_owned());
                    }
                    let mut without = folder.clone();
                    without.messages.remove(&uid);
                    command.starts_with("UID ").then(|| without.answer(command))
                });
                let (conn, _) = serve(capabilities, again.clone(), quirk).await;
                let inbox = MailboxId::try_from("INBOX").unwrap();
                let provider = ImapProvider::with_connection(conn, inbox);
                assert!(sync(&provider, &store).await.is_ok(), "{name}");
                let held = numbered(&provider, &store).await;
                assert!(
                    held.is_superset(&old) && !held.contains(&(2000, uid)),
                    "{name}"
                );
            }
            // The rest of an interrupted backfill concludes nothing, and the pass after it does.
            for _ in 0..=interruptions.min(1) {
                let (provider, _) = session(capabilities, &again, usize::MAX).await;
                assert!(sync(&provider, &store).await.is_ok(), "{name}");
            }
            assert_eq!(numbered(&provider, &store).await, new, "{name}");
        }
    }
}
