//! Mail the server does not give, synced into a store: the report names it, so that a host can say
//! what is missing. An answer that cannot be read stops the folder instead.

use std::collections::BTreeSet;

use engine_core::{error::FailureClass, ids::MailboxId};
use engine_provider::NotGivenReason;
use engine_store::ManualClock;
use engine_sync::{FolderSync, SyncError};
use store_sqlite::SqliteStore;
use tokio::io::DuplexStream;

use crate::{
    ImapProvider,
    integration_interrupted::{LISTED, Mirror, SESSIONS, held, session, sync, uid},
    mock_folder::{Folder, serve},
};

/// A session over `folder` whose content fetches answer `row` for UID 3.
async fn answering(
    capabilities: &[&str],
    folder: &Folder,
    row: &'static str,
) -> ImapProvider<DuplexStream> {
    let quirk = move |command: &str, folder: &mut Folder| {
        if command.starts_with("LIST ") {
            return Some(LISTED.to_owned());
        }
        let arguments = command.strip_prefix("UID FETCH ")?;
        let mut without = folder.clone();
        without.messages.remove(&3)?;
        let named = folder.in_set(arguments.split_once(' ')?.0).contains(&3);
        (named && arguments.contains("ENVELOPE")).then(|| without.fetch(arguments) + row)
    };
    let (conn, _) = serve(capabilities, folder.clone(), Box::new(quirk)).await;
    ImapProvider::with_connection(conn, MailboxId::try_from("INBOX").unwrap())
}

fn store() -> Mirror {
    SqliteStore::open_in_memory(ManualClock::new("2026-06-08T00:00:00Z".parse().unwrap())).unwrap()
}

async fn synced(provider: &ImapProvider<DuplexStream>, store: &Mirror) -> FolderSync {
    sync(provider, store).await.folders.remove(0)
}

#[tokio::test]
async fn a_sync_reports_the_message_it_went_on_without_once() {
    for capabilities in SESSIONS {
        let store = store();
        let provider = answering(capabilities, &Folder::of(6), "").await;
        let first = synced(&provider, &store).await;
        assert!(first.result.is_ok(), "{first:?}");
        let named = first.not_given.iter();
        let named: Vec<_> = named
            .map(|one| (uid(one.key.as_str()), one.reason))
            .collect();
        assert_eq!(named, [(3, NotGivenReason::NoAnswer)], "{capabilities:?}");
        assert_eq!(
            held(&provider, &store).await,
            BTreeSet::from([1, 2, 4, 5, 6])
        );

        let (provider, _) = session(capabilities, &Folder::of(6), usize::MAX).await;
        let next = synced(&provider, &store).await;
        assert!(next.result.is_ok() && next.not_given.is_empty(), "{next:?}");
    }
}

#[tokio::test]
async fn a_sync_fails_at_an_answer_it_cannot_read_and_finds_the_message_once_it_can() {
    for capabilities in SESSIONS {
        let store = store();
        for _ in 0..2 {
            let row = "* 3 FETCH (UID 3 FLAGS () ENVELOPE \"s3\")\r\n";
            let provider = answering(capabilities, &Folder::of(6), row).await;
            let failed = synced(&provider, &store).await;
            let Err(SyncError::Provider(error)) = &failed.result else {
                panic!("{capabilities:?}: {failed:?}");
            };
            assert_eq!(error.class(), FailureClass::Permanent, "{error}");
            assert!(error.to_string().contains("message UID 3 "), "{error}");
            assert!(failed.not_given.is_empty(), "{failed:?}");
        }
        for _ in 0..2 {
            let (provider, _) = session(capabilities, &Folder::of(6), usize::MAX).await;
            assert!(synced(&provider, &store).await.result.is_ok());
            assert_eq!(
                held(&provider, &store).await,
                (1..=6).collect::<BTreeSet<u32>>()
            );
        }
    }
}
