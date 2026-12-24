//! A store an older build kept, under the cursors that build wrote. It wrote `;r` after every
//! delta, and never listed a folder to know that it was so.

use core::time::Duration;

use engine_provider::Provider;
use engine_store::{LeaseRequest, ManualClock, Store, WorkerId};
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
