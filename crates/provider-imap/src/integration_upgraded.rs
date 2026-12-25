//! A store an older build kept, under the cursors that build wrote. It wrote `;r` after every
//! delta, and never listed a folder to know that it was so.

use core::time::Duration;

use engine_core::{
    sync::{SyncState, SyncWindow, Widening},
    time::CalendarDate,
};
use engine_provider::{EmailChunk, EmailStream, Provider};
use engine_store::{LeaseRequest, ManualClock, Store, WorkerId};
use futures_util::StreamExt;
use store_sqlite::SqliteStore;
use tokio::io::DuplexStream;

use crate::{
    ImapProvider,
    integration_interrupted::{Mirror, SESSIONS, account, held, replace_cursor, session, sync},
    mock_folder::Folder,
};

/// Every kind of session, the last with a mod-sequence that shows a quiet folder.
const KINDS: [&[&str]; 3] = [
    SESSIONS[0],
    SESSIONS[1],
    &["LIST-STATUS", "XYMHIGHESTMODSEQ"],
];

/// A store that holds UIDs 1 to 8 under `cursor`.
async fn stored(capabilities: &[&str], cursor: &str) -> Mirror {
    let clock = ManualClock::new("2026-06-08T00:00:00Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    let (provider, _) = session(capabilities, &Folder::of(8), usize::MAX).await;
    assert!(sync(&provider, &store).await.is_ok());
    replace_cursor(&provider, &store, Some(cursor)).await;
    store
}

async fn cursor(provider: &ImapProvider<DuplexStream>, store: &Mirror) -> String {
    let scope = provider.email_scope(&account());
    let request = LeaseRequest::new(WorkerId::new("w"), Duration::from_mins(5));
    let claim = store.claim_sync_scope(account(), &scope, request);
    let claimed = claim.await.unwrap();
    store.release_sync_scope(claimed.lease).await.unwrap();
    claimed.state.unwrap().as_str().to_owned()
}

/// UID 2 was expunged before an older build resumed a backfill over the full store. That ended
/// without `;r`, and the build's next delta was told of no expunge and wrote the cursor here.
#[tokio::test]
async fn a_folder_an_older_build_called_reconciled_is_listed_once() {
    for capabilities in KINDS {
        for (from, modseq) in [
            ("v1000;n9;g1;m7;r", 7),
            ("v1000;n9;g1;m7;r", 8),
            ("v1000;n9;g1;m7", 7),
            ("v1000;n9;g1;m7", 8),
        ] {
            let name = format!("{capabilities:?} {from} {modseq}");
            let store = stored(capabilities, from).await;
            let mut now = Folder::of(8);
            now.messages.remove(&2);
            now.modseq = modseq;

            let (provider, sent) = session(capabilities, &now, usize::MAX).await;
            let pass = sync(&provider, &store).await;
            assert!(pass.is_ok(), "{name}: {pass:?}");
            assert_eq!(pass.tombstoned(), 1, "{name}");
            let left = [1, 3, 4, 5, 6, 7, 8].into();
            assert_eq!(held(&provider, &store).await, left, "{name}");
            let now_at = format!("v1000;n9;g2;m{modseq};r");
            assert_eq!(cursor(&provider, &store).await, now_at, "{name}");
            // Nothing held is fetched again.
            let sent = sent.lock().unwrap().clone();
            assert!(!sent.contains("ENVELOPE"), "{name}: {sent}");

            let (provider, sent) = session(capabilities, &now, usize::MAX).await;
            assert_eq!(sync(&provider, &store).await.tombstoned(), 0, "{name}");
            let sent = sent.lock().unwrap().clone();
            assert!(!sent.contains("SEARCH"), "{name}: {sent}");
        }
    }
}

/// The backfill goes on below where the older build stopped, and the pass after it lists.
#[tokio::test]
async fn a_backfill_an_older_build_began_is_resumed() {
    for capabilities in KINDS {
        let store = stored(capabilities, "v1000;n9;g1;m7;b5").await;
        let mut now = Folder::of(8);
        now.messages.remove(&7);
        now.messages.remove(&2);
        let (provider, sent) = session(capabilities, &now, usize::MAX).await;
        let pass = sync(&provider, &store).await;
        assert!(pass.is_ok(), "{pass:?}");
        assert_eq!(pass.tombstoned(), 0, "it read the rest alone");
        assert_eq!(cursor(&provider, &store).await, "v1000;n9;g2;m7");
        let sent = sent.lock().unwrap().clone();
        assert!(sent.contains("UID FETCH 3:4 "), "{sent}");
        assert!(!sent.contains("UID FETCH 5:"), "{sent}");

        let (provider, sent) = session(capabilities, &now, usize::MAX).await;
        assert_eq!(sync(&provider, &store).await.tombstoned(), 2);
        assert!(!sent.lock().unwrap().contains("ENVELOPE"));
        assert_eq!(held(&provider, &store).await, [1, 3, 4, 5, 6, 8].into());
        assert_eq!(cursor(&provider, &store).await, "v1000;n9;g2;m7;r");
    }
}

/// The last chunk, and how many messages the stream named as present.
async fn last_of(stream: &mut EmailStream<'_>) -> (EmailChunk, usize) {
    let (mut last, mut present) = (None, 0);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        present += chunk.present.len();
        last = Some(chunk);
    }
    (last.unwrap(), present)
}

/// A widening an older build was part way through: the delta before the band lists the folder, and
/// the band goes on below where it was.
#[tokio::test]
async fn a_band_an_older_build_began_is_resumed_and_its_folder_listed() {
    let floor = |year| SyncWindow::since(CalendarDate::new(year, 1, 1).unwrap()).into();
    let widening = Widening::new(floor(2027), floor(2026)).unwrap().resuming();
    let account = account();
    for capabilities in KINDS {
        let from = SyncState::new("v1000;n9;g1;m7;r;w5");
        let mut now = Folder::of(8);
        now.messages.remove(&2);

        let (provider, sent) = session(capabilities, &now, usize::MAX).await;
        let whole = SyncWindow::full().into();
        let mut stream = provider.stream_email(&account, Some(&from), whole, 0, 0);
        let (last, present) = last_of(&mut stream).await;
        assert!(last.is_reconcile_final(), "{capabilities:?}: {last:?}");
        assert_eq!(present, 7);
        let after = last.advance_to.unwrap();
        assert_eq!(after.as_str(), "v1000;n9;g2;m7;r;w5");
        assert!(!sent.lock().unwrap().contains("ENVELOPE"));

        // From either cursor, and only a count gives the end its `;r`.
        for (state, end) in [(&after, "v1000;n9;g2;m7;r"), (&from, "v1000;n9;g2;m7")] {
            let (provider, sent) = session(capabilities, &now, usize::MAX).await;
            let mut stream = provider.widen_email(&account, state, &widening, 0, 0);
            let (last, _) = last_of(&mut stream).await;
            assert_eq!(last.advance_to.unwrap().as_str(), end);
            let sent = sent.lock().unwrap().clone();
            assert!(sent.contains("UID SEARCH UID 1:4 SINCE"), "{sent}");
            assert!(sent.contains("UID FETCH 1,3:4 "), "{sent}");
        }
    }
}
