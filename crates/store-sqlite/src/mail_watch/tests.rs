//! The writes only this store has, and what holds because SQLite itself reports. What every store
//! tells is held by the shared contract.

use std::sync::{Arc, Mutex};

use engine_core::{
    ids::AccountId,
    sync::{SearchDomain, SyncScope, SyncWindow},
    time::CalendarDate,
    write::{IdempotencyKey, PendingOp, PendingOpKind, ResourceKey},
};
use engine_store::{
    ChangedMessages, MailChanged, MailSelector, ManualClock, Store, StoreError, StoreRead,
};
use rusqlite::Connection;

use crate::{SqliteStore, convert::backend, scope_key};

type Told = Arc<Mutex<Vec<(String, Vec<String>)>>>;

fn account(name: &str) -> AccountId {
    AccountId::try_from(name).unwrap()
}

fn inbox(name: &str) -> SyncScope {
    SyncScope::ImapMailbox {
        account: account(name),
        mailbox: "inbox".try_into().unwrap(),
    }
}

/// Accounts `a` and `b`, each with an old message and a new one, and a watcher that hears of what
/// comes after.
async fn seeded() -> (SqliteStore<ManualClock>, Told) {
    let clock = ManualClock::new("2026-06-01T00:00:00Z".parse().unwrap());
    let store = SqliteStore::open_in_memory(clock).unwrap();
    store
        .call(|conn| {
            for name in ["a", "b"] {
                let scope = scope_key(&inbox(name));
                conn.execute(
                    "INSERT INTO sync_scope (scope_key, account, token) VALUES (?1, ?2, 1)",
                    [&scope, name],
                )
                .map_err(backend)?;
                for (key, date) in [
                    ("old", "2026-01-01T00:00:00Z"),
                    ("new", "2026-05-01T00:00:00Z"),
                ] {
                    conn.execute(
                        "INSERT INTO object (scope_key, provider_key, payload)
                         VALUES (?1, ?2, json_object('received_at', ?3))",
                        [&scope, key, date],
                    )
                    .map_err(backend)?;
                    conn.execute(
                        "INSERT INTO message
                             (scope_key, provider_key, account, date_utc, flags, has_attachment)
                         VALUES (?1, ?2, ?3, ?4, 0, 0)",
                        [&scope, key, name, date],
                    )
                    .map_err(backend)?;
                    conn.execute(
                        "INSERT INTO membership (scope_key, provider_key, kind, value)
                         VALUES (?1, ?2, 'mailbox', 'inbox')",
                        [&scope, key],
                    )
                    .map_err(backend)?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    let told = Told::default();
    let heard = Arc::clone(&told);
    store.watch_mail(Arc::new(move |change: &MailChanged| {
        let ChangedMessages::Keys(keys) = &change.messages else {
            panic!("few enough to name");
        };
        let keys = keys.iter().map(|key| key.as_str().to_owned()).collect();
        let account = change.account.as_str().to_owned();
        heard.lock().unwrap().push((account, keys));
    }));
    (store, told)
}

fn take(told: &Told) -> Vec<(String, Vec<String>)> {
    core::mem::take(&mut *told.lock().unwrap())
}

fn both(name: &str) -> (String, Vec<String>) {
    (name.to_owned(), vec!["new".to_owned(), "old".to_owned()])
}

#[tokio::test]
async fn a_prune_tells_what_it_drops() {
    let (store, told) = seeded().await;
    let window = SyncWindow::since(CalendarDate::new(2026, 4, 1).unwrap());
    let a = account("a");
    let pruned = store.prune_account_mail_outside_window(&a, window).await;
    assert_eq!(pruned.unwrap().messages_removed, 1);
    assert_eq!(take(&told), [("a".to_owned(), vec!["old".to_owned()])]);
}

#[tokio::test]
async fn removing_an_account_or_its_mail_tells_every_message_of_it() {
    let (store, told) = seeded().await;
    // An edit of a message no folder holds leaves its list with the account.
    let edit = PendingOp::new(
        IdempotencyKey::new("move").unwrap(),
        PendingOpKind::MailEdit,
        ResourceKey::new("mail:gone").unwrap(),
        serde_json::json!({}),
    );
    store.enqueue_pending_op(account("a"), edit).await.unwrap();
    assert_eq!(take(&told), [("a".to_owned(), vec!["gone".to_owned()])]);
    store.forget_account(&account("a")).await.unwrap();
    let every = ["gone", "new", "old"].map(str::to_owned).to_vec();
    assert_eq!(take(&told), [("a".to_owned(), every)]);

    let (store, told) = seeded().await;
    store.forget_accounts_except(&[account("a")]).await.unwrap();
    assert_eq!(take(&told), [both("b")]);

    let (store, told) = seeded().await;
    store
        .forget_account_domain(&account("b"), SearchDomain::Mail)
        .await
        .unwrap();
    assert_eq!(take(&told), [both("b")]);
}

#[tokio::test]
async fn a_change_of_any_column_is_told() {
    let (store, told) = seeded().await;
    for table in super::TABLES {
        let columns = store
            .call(move |conn| {
                let mut read = conn
                    .prepare("SELECT name FROM pragma_table_info(?1)")
                    .map_err(backend)?;
                let names = read
                    .query_map([table], |row| row.get::<_, String>(0))
                    .map_err(backend)?;
                names.collect::<Result<Vec<_>, _>>().map_err(backend)
            })
            .await
            .unwrap();
        assert!(columns.len() > 4, "{table}");
        for column in columns {
            store
                .call(move |conn| {
                    let sql = format!(
                        "UPDATE {table} SET {column} = {column} WHERE provider_key = 'old'"
                    );
                    conn.execute(&sql, []).map_err(backend)
                })
                .await
                .unwrap();
            let old = |name: &str| (name.to_owned(), vec!["old".to_owned()]);
            assert_eq!(take(&told), [old("a"), old("b")]);
        }
    }
}

#[tokio::test]
async fn a_write_rolled_back_tells_nothing_then_or_later() {
    let (store, told) = seeded().await;
    let touch = |conn: &Connection, key: &str| {
        conn.execute(
            "UPDATE message SET flags = 1 WHERE provider_key = ?1",
            [key],
        )
        .map_err(backend)
    };
    let failed = store.call(move |conn| {
        let tx = conn.transaction().map_err(backend)?;
        touch(&tx, "old")?;
        Err::<(), _>(StoreError::StaleLease)
    });
    failed.await.unwrap_err();
    assert_eq!(take(&told), []);
    store.call(move |conn| touch(conn, "new")).await.unwrap();
    let new = |name: &str| (name.to_owned(), vec!["new".to_owned()]);
    assert_eq!(take(&told), [new("a"), new("b")]);
}

/// The database in memory has one connection, so this also holds that the writer is free by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_watcher_can_read_what_was_written() {
    let (store, _) = seeded().await;
    let store = Arc::new(store);
    let read = Arc::new(Mutex::new(Vec::new()));
    let (reader, seen) = (Arc::downgrade(&store), Arc::clone(&read));
    store.watch_mail(Arc::new(move |change: &MailChanged| {
        let store = reader.upgrade().unwrap();
        let accounts = [change.account.clone()];
        let rows = store.list_mail(&accounts, MailSelector::Newest, 10);
        let rows = tokio::runtime::Handle::current().block_on(rows).unwrap();
        seen.lock().unwrap().push(rows.len());
    }));
    store
        .call(|conn| {
            conn.execute("DELETE FROM message WHERE provider_key = 'old'", [])
                .map_err(backend)
        })
        .await
        .unwrap();
    assert_eq!(*read.lock().unwrap(), [1, 1]);
}
