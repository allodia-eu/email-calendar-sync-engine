//! One round that names a message twice, which Microsoft documents it may: the message ends as its
//! last entry says, on the page and in the store, wherever the page is split into chunks.

use core::time::Duration;
use std::collections::BTreeSet;

use engine_core::{ids::AccountId, sync::SyncScope};
use engine_provider::Provider;
use engine_store::{MailFilter, MailListScope, MailSelector, ManualClock, StoreRead, WorkerId};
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
/// The version a message read whole by its id has.
const RE_READ: usize = 4;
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

/// `id` whole and unread, with a category, a date and a recipient of its version's own.
fn version(id: &str, n: usize) -> Value {
    let mut whole = full(id);
    whole["categories"] = json!([format!("Version {n}")]);
    whole["lastModifiedDateTime"] = json!(format!("2026-07-01T00:00:0{n}Z"));
    whole["toRecipients"] = json!([{ "emailAddress": { "address": recipient(id, n) } }]);
    whole
}

fn recipient(id: &str, n: usize) -> String {
    format!("to{n}-{id}@example.com")
}

/// What every state-only read answers: read, in one category, at a later revision.
fn state_read() -> Value {
    json!({
        "isRead": true,
        "categories": ["Late"],
        "lastModifiedDateTime": "2026-07-02T00:00:00Z",
        "@odata.etag": "late",
    })
}

/// A provider whose server answers a round, a first listing or one from [`STORED`], with `pages`.
fn answering(pages: &[Vec<Value>]) -> GraphProvider {
    let named = pages
        .iter()
        .flatten()
        .map(|entry| entry["id"].as_str().unwrap());
    let whole: Vec<_> = named
        .map(|id| (format!("/messages/{id}?"), version(id, RE_READ)))
        .collect();
    let mut routes: Vec<(&str, FakeRoute)> = vec![
        ("/messages/lost?", Err((404, json!({})))),
        ("$select=id,isRead,isDraft", Ok(state_read())),
        ("/outlook/masterCategories", Ok(json!({ "value": [] }))),
    ];
    routes.extend(
        whole
            .iter()
            .map(|(route, whole)| (route.as_str(), Ok(whole.clone()))),
    );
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
    let held = held.map(|ids| ids.iter().map(|id| full(id)).collect());
    let (store, scope) = synced(held, pages, chunk).await;
    let objects = store.scope_objects(&scope).await.unwrap();
    let objects: Vec<ProviderKey> = objects.into_iter().map(|(key, _)| key).collect();
    let every = ["lost", "m1", "x1", "x2", "x3"].map(|id| ProviderKey::new(id).unwrap());
    let listed = store
        .list_mail(&[account()], MailSelector::Keys(&every), 10)
        .await
        .unwrap();
    let mut listed: Vec<ProviderKey> = listed.into_iter().map(|row| row.mail.key).collect();
    listed.sort();
    assert_eq!(listed, objects, "what is listed is what is held");
    objects.iter().map(|key| key.as_str().to_owned()).collect()
}

/// The store after a round of `pages`, over a copy that held `held`, or as the folder's first
/// listing where that is `None`.
async fn synced(
    held: Option<Vec<Value>>,
    pages: &[Vec<Value>],
    chunk: usize,
) -> (SqliteStore<ManualClock>, SyncScope) {
    let clock = ManualClock::new("2026-08-01T09:00:00Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    let before = held.map(|entries| vec![entries]);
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
    (store, scope.unwrap())
}

/// `m1`'s two entries on one page or two, with others before them or not, in a delta over a copy
/// that held it or not, and in a first listing.
#[tokio::test]
async fn the_store_holds_a_message_named_twice_unless_its_last_entry_removed_it() {
    let others: Vec<Value> = ["x1", "x2", "x3"].map(full).to_vec();
    for (earlier, later, stays) in [
        (removed("m1"), full("m1"), true),
        (full("m1"), removed("m1"), false),
        (removed("m1"), state_change("m1"), true),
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

/// What an entry can say of a message.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Says {
    /// Whole, at a version of its own.
    Whole,
    Gone,
    /// A change of state alone, which [`state_read`] answers.
    State,
}

impl Says {
    /// The entry that says it of `id`, as its `n`th.
    fn entry(self, id: &str, n: usize) -> Value {
        match self {
            Self::Whole => version(id, n),
            Self::Gone => removed(id),
            Self::State => state_change(id),
        }
    }
}

/// A message as a store shows it.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    read: bool,
    categories: Vec<String>,
    etag: String,
    modified: String,
    /// The versions whose recipient the store finds it by.
    recipients: Vec<usize>,
}

impl Shown {
    fn version(n: usize) -> Self {
        Self {
            read: false,
            categories: vec![format!("Version {n}")],
            etag: "e".to_owned(),
            modified: format!("2026-07-01T00:00:0{n}Z"),
            recipients: vec![n],
        }
    }
}

/// A message after `says`, read one entry after the other over a copy that held version 0 or not.
fn read_in_order(held: bool, says: &[Says]) -> Option<Shown> {
    let mut known = held.then(|| Shown::version(0));
    let mut gone = false;
    for (says, n) in says.iter().zip(1..) {
        match says {
            Says::Whole => (known, gone) = (Some(Shown::version(n)), false),
            Says::Gone => (known, gone) = (None, true),
            Says::State if gone => (known, gone) = (Some(Shown::version(RE_READ)), false),
            Says::State => {
                if let Some(known) = &mut known {
                    known.read = true;
                    known.categories = vec!["Late".to_owned()];
                    known.etag = "late".to_owned();
                    known.modified = "2026-07-02T00:00:00Z".to_owned();
                }
            }
        }
    }
    known
}

async fn shown(store: &SqliteStore<ManualClock>, scope: &SyncScope, id: &str) -> Option<Shown> {
    let (account, key) = ([account()], [ProviderKey::new(id).unwrap()]);
    let listed = store.list_mail(&account, MailSelector::Keys(&key), 1).await;
    let row = listed.unwrap().pop();
    let object = store.object_payload(scope, &key[0]).await.unwrap();
    assert_eq!(
        row.is_some(),
        object.is_some(),
        "{id} is listed as it is held"
    );
    let row = row?;
    let mut recipients = Vec::new();
    for n in 0..=RE_READ {
        let to = [recipient(id, n)];
        let to = Some(MailFilter::AddressedTo(&to));
        if store
            .count_mail(MailListScope::Accounts(&account), to)
            .await
            .unwrap()
            > 0
        {
            recipients.push(n);
        }
    }
    let categories = row.categories.iter().map(|name| name.as_str().to_owned());
    Some(Shown {
        read: row.mail.flags.seen(),
        categories: categories.collect(),
        etag: row.mail.revisions.etag.unwrap().as_str().to_owned(),
        modified: row.mail.last_modified.unwrap().to_string(),
        recipients,
    })
}

/// Every order of two and of three entries, each for a message of its own on one page: the store
/// ends as it would had it read the entries one by one, in the read state, the categories, the
/// revision and the recipients.
#[tokio::test]
async fn a_page_leaves_a_message_as_its_entries_in_order_do() {
    let each = [Says::Whole, Says::Gone, Says::State];
    let after = |before: &[Vec<Says>]| -> Vec<Vec<Says>> {
        let longer = before
            .iter()
            .flat_map(|says| each.map(|next| [&says[..], &[next]].concat()));
        longer.collect()
    };
    let pairs = after(&each.map(|says| vec![says]));
    let orders = [after(&pairs), pairs].concat();
    for (listing, held) in [(true, false), (false, false), (false, true)] {
        // A first listing answers a change of state whole, so it has none.
        let orders = orders
            .iter()
            .filter(|says| !(listing && says.contains(&Says::State)));
        let named: Vec<_> = orders
            .enumerate()
            .map(|(n, says)| (format!("c{n}"), says))
            .collect();
        let entry = |id: &str, says: &[Says], n: usize| Some(says.get(n)?.entry(id, n + 1));
        // Each message's entries side by side, and as far apart as the page allows.
        let close = named
            .iter()
            .flat_map(|(id, says)| (0..3).filter_map(|n| entry(id, says, n)));
        let apart = (0..3).flat_map(|n| {
            named
                .iter()
                .filter_map(move |(id, says)| entry(id, says, n))
        });
        let pages: [Vec<Value>; 2] = [close.collect(), apart.collect()];
        for (page, chunk) in pages
            .iter()
            .flat_map(|page| [1, 3, 0].map(|chunk| (page, chunk)))
        {
            let copy = named.iter().filter(|_| held).map(|(id, _)| version(id, 0));
            let copy = (!listing).then(|| copy.collect());
            let (store, scope) = synced(copy, core::slice::from_ref(page), chunk).await;
            for (id, says) in &named {
                let expected = read_in_order(held, says);
                let case = format!("{says:?} by {chunk}, listing {listing}, held {held}");
                assert_eq!(shown(&store, &scope, id).await, expected, "{case}");
            }
        }
    }
}

/// A change whose read finds no message says nothing of it: the entry before it stands.
#[tokio::test]
async fn a_change_of_a_message_that_is_gone_leaves_what_the_page_said() {
    let content = json!({ "id": "lost", "subject": "changed" });
    for change in [state_change("lost"), content] {
        for chunk in [1, 3] {
            let page = |first: Value| [vec![first, change.clone()]];
            let whole = stored_after(Some(&["lost"]), &page(full("lost")), chunk).await;
            assert_eq!(whole, ["lost"]);
            let gone = stored_after(Some(&["lost"]), &page(removed("lost")), chunk).await;
            assert_eq!(gone, Vec::<String>::new());
        }
    }
}

/// The page itself: a message is among the removed or among the rest, whole at most once. A state
/// change stays beside the whole message that has it. A snapshot's present keys follow.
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
        (vec![&whole, &gone, &whole], m1(), none(), none()),
        (vec![&whole, &whole], m1(), none(), none()),
        (vec![&whole, &state], m1(), m1(), none()),
        (
            vec![&gone, &whole, &gone],
            none(),
            none(),
            [m1(), m1()].concat(),
        ),
        (vec![&gone, &state], m1(), none(), none()),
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
                let present: BTreeSet<_> = page.present.iter().collect();
                assert_eq!(keys(present.into_iter().collect()), changed);
            }
        }
    }
}
