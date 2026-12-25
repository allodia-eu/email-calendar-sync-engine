//! One round that names a message twice, which Microsoft documents it may: the message ends as its
//! last entry says, on the page and in the store, wherever the page is split into chunks.

use core::time::Duration;

use engine_core::ids::AccountId;
use engine_provider::Provider;
use engine_store::{MailSelector, ManualClock, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, StreamTuning, sync_mail};
use serde_json::json;
use store_sqlite::SqliteStore;

use super::*;
use crate::{
    GraphProvider,
    test_support::{FakeRoute, fake_client_fallible, folder_routes},
};

const STORED: &str = "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$deltatoken=A";
const FRESH: &str = "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$deltatoken=B";
const NEXT: &str = "https://graph.test/me/mailFolders/folder-inbox/messages/delta?$skiptoken=2";

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn full(id: &str) -> Value {
    json!({ "id": id, "parentFolderId": "folder-inbox", "@odata.etag": "e" })
}

fn removed(id: &str) -> Value {
    json!({ "id": id, "@removed": { "reason": "deleted" } })
}

fn state_change(id: &str) -> Value {
    json!({ "id": id, "isRead": true })
}

/// A provider whose server answers a round, a first listing or one from [`STORED`], with `pages`.
fn answering(pages: &[Vec<Value>]) -> GraphProvider {
    let mut routes: Vec<(&str, FakeRoute)> = vec![
        ("$select=id,isRead,isDraft", Ok(state_change("m1"))),
        ("/outlook/masterCategories", Ok(json!({ "value": [] }))),
    ];
    let first = |entries| match pages.len() {
        1 => json!({ "value": entries, "@odata.deltaLink": FRESH }),
        _ => json!({ "value": entries, "@odata.nextLink": NEXT }),
    };
    if let Some(second) = pages.get(1) {
        let second = json!({ "value": second, "@odata.deltaLink": FRESH });
        routes.push(("$skiptoken=2", Ok(second)));
    }
    routes.push(("/messages/delta?", Ok(first(&pages[0]))));
    routes.extend(folder_routes());
    let folder = MailboxId::try_from("folder-inbox").unwrap();
    GraphProvider::new(fake_client_fallible(routes), folder)
}

/// The messages the store holds after a round of `pages`, over a copy that held `held`, or as the
/// folder's first listing where that is `None`: its objects, which are also what its lists show.
async fn stored_after(held: Option<&[&str]>, pages: &[Vec<Value>], chunk: usize) -> Vec<String> {
    let clock = ManualClock::new("2026-08-01T09:00:00Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    let before = held.map(|ids| vec![ids.iter().map(|id| full(id)).collect()]);
    let mut scope = None;
    for pages in before.as_deref().into_iter().chain([pages]) {
        let provider = [answering(pages)];
        let tuning = StreamTuning {
            chunk_size: chunk,
            ..StreamTuning::responsive()
        };
        let (worker, ttl) = (WorkerId::new("w"), Duration::from_mins(5));
        let account = account();
        let synced = sync_mail(
            &provider,
            &store,
            &account,
            worker,
            ttl,
            tuning,
            &IgnoreCommits,
        );
        let report = synced.await;
        assert!(report.is_ok(), "{:?}", report.first_error());
        scope = Some(provider[0].email_scope(&account));
    }
    let objects = store.scope_objects(&scope.unwrap()).await.unwrap();
    let objects: Vec<ProviderKey> = objects.into_iter().map(|(key, _)| key).collect();
    let every = ["m1", "x1", "x2", "x3"].map(|id| ProviderKey::new(id).unwrap());
    let listed = store
        .list_mail(&[account()], MailSelector::Keys(&every), 10)
        .await
        .unwrap();
    let mut listed: Vec<ProviderKey> = listed.into_iter().map(|row| row.mail.key).collect();
    listed.sort();
    assert_eq!(listed, objects, "what is listed is what is held");
    objects.iter().map(|key| key.as_str().to_owned()).collect()
}

/// Every place `m1`'s two entries can take: with others before them or not, on one page or two, in
/// a delta over a copy that held it or not, and in a first listing.
#[tokio::test]
async fn the_store_holds_a_message_named_twice_when_its_last_entry_was_whole() {
    let others: Vec<Value> = ["x1", "x2", "x3"].map(full).to_vec();
    for (earlier, later, stays) in [
        (removed("m1"), full("m1"), true),
        (full("m1"), removed("m1"), false),
    ] {
        for before in [&[][..], &others] {
            let first = [before, core::slice::from_ref(&earlier)].concat();
            let one = vec![[&first[..], core::slice::from_ref(&later)].concat()];
            let two = vec![first, vec![later.clone()]];
            for pages in [one, two] {
                for held in [None, Some(&["m1"][..]), Some(&[])] {
                    for chunk in [1, 3] {
                        let stored = stored_after(held, &pages, chunk).await;
                        let mut expected = if stays { vec!["m1"] } else { vec![] };
                        if !before.is_empty() {
                            expected.extend(["x1", "x2", "x3"]);
                        }
                        assert_eq!(stored, expected, "{held:?}, by {chunk}: {pages:?}");
                    }
                }
            }
        }
    }
}

/// A change of state alone also says that the server holds the message.
#[tokio::test]
async fn a_message_whose_state_changed_after_its_removal_on_a_page_stays() {
    for chunk in [1, 3] {
        let page = |entries: [Value; 2]| [entries.to_vec()];
        let back = page([removed("m1"), state_change("m1")]);
        assert_eq!(stored_after(Some(&["m1"]), &back, chunk).await, ["m1"]);
        let gone = page([state_change("m1"), removed("m1")]);
        let stored = stored_after(Some(&["m1"]), &gone, chunk).await;
        assert_eq!(stored, Vec::<String>::new());
    }
}

/// The page itself: a message is in what its last entry puts it in, and in nothing that says
/// otherwise. A snapshot's present keys follow.
#[tokio::test]
async fn a_page_names_a_message_as_its_last_entry_does() {
    let keys = |keys: Vec<&ProviderKey>| -> Vec<String> {
        keys.iter().map(|key| key.as_str().to_owned()).collect()
    };
    let m1 = || vec!["m1".to_owned()];
    let none = Vec::<String>::new;
    let (gone, whole, state) = (removed("m1"), full("m1"), state_change("m1"));
    for (entries, changed, patched, tombstoned) in [
        (vec![&gone, &whole], m1(), none(), none()),
        (vec![&whole, &gone], none(), none(), m1()),
        (
            vec![&whole, &gone, &whole],
            [m1(), m1()].concat(),
            none(),
            none(),
        ),
        (
            vec![&gone, &whole, &gone],
            none(),
            none(),
            [m1(), m1()].concat(),
        ),
        (vec![&gone, &state], none(), m1(), none()),
        (vec![&state, &gone], none(), none(), m1()),
    ] {
        let provider = answering(&[entries.iter().copied().cloned().collect()]);
        let cursor = SyncState::new(STORED);
        for cursor in [Some(&cursor), None] {
            if cursor.is_none() && entries.contains(&&state) {
                continue; // A listing names no state change.
            }
            let page = messages_page(
                provider.client(),
                &MailboxId::try_from("folder-inbox").unwrap(),
                cursor,
                None,
                None,
                Reading::default(),
                0,
            )
            .await
            .unwrap();
            assert_eq!(
                keys(page.changed.iter().map(|m| m.id.key()).collect()),
                changed
            );
            assert_eq!(keys(page.patched.iter().map(|p| &p.key).collect()), patched);
            assert_eq!(keys(page.removed.iter().collect()), tombstoned);
            if cursor.is_none() {
                assert_eq!(keys(page.present.iter().collect()), changed);
            }
        }
    }
}
