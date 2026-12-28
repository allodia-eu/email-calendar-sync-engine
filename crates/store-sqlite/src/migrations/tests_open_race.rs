//! Two openers of one file, each past its first read of the schema version before either has
//! applied a step: the interleaving is driven by hand, on two connections in one thread.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::*;

/// Two connections to one new file, as two openers hold them.
fn two_openers() -> (tempfile::TempDir, Connection, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let first = Connection::open(&path).unwrap();
    let second = Connection::open(&path).unwrap();
    (dir, first, second)
}

/// The versioned schema as SQLite records it, to compare two stores by.
fn schema_of(conn: &Connection) -> Vec<(String, Option<String>)> {
    conn.prepare(
        "SELECT name, sql FROM sqlite_master WHERE name NOT GLOB 'mailbox_count*' ORDER BY name",
    )
    .unwrap()
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

/// The schema one opener alone makes.
fn schema_made_alone() -> Vec<(String, Option<String>)> {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn).unwrap();
    schema_of(&conn)
}

#[test]
fn a_second_opener_of_a_new_store_skips_the_steps_the_first_applied() {
    let (_dir, mut first, mut second) = two_openers();
    let found = applied_steps(&first, MIGRATIONS).unwrap();
    assert_eq!(found, 0);
    assert_eq!(applied_steps(&second, MIGRATIONS).unwrap(), found);

    assert!(apply_from(&mut first, MIGRATIONS, found).unwrap());
    let moved = apply_from(&mut second, MIGRATIONS, found).unwrap();

    assert!(!moved, "the first opener applied every step");
    assert_eq!(
        applied_steps(&second, MIGRATIONS).unwrap(),
        MIGRATIONS.len()
    );
    assert_eq!(schema_of(&second), schema_made_alone());
}

/// The two may also take turns: each step is applied once, by whichever gets to it.
#[test]
fn two_openers_of_an_older_store_apply_each_step_once_between_them() {
    let (_dir, mut first, mut second) = two_openers();
    let older = MIGRATIONS.len() - 2;
    migrate_to(&mut first, older).unwrap();
    assert_eq!(applied_steps(&first, MIGRATIONS).unwrap(), older);
    assert_eq!(applied_steps(&second, MIGRATIONS).unwrap(), older);

    assert!(apply_from(&mut first, &MIGRATIONS[..=older], older).unwrap());
    assert!(apply_from(&mut second, MIGRATIONS, older).unwrap());
    assert!(!apply_from(&mut first, MIGRATIONS, older + 1).unwrap());

    assert_eq!(schema_of(&first), schema_made_alone());
}

/// A step that moves data rather than adding a table would run twice without failing.
#[test]
fn a_data_step_another_opener_applied_is_not_run_again() {
    let steps = [
        Migration::sql("CREATE TABLE t (n INTEGER NOT NULL) STRICT; INSERT INTO t VALUES (1);"),
        Migration::sql("UPDATE t SET n = n + 1;"),
    ];
    let (_dir, mut first, mut second) = two_openers();
    run(&mut first, &steps[..1]).unwrap();
    assert_eq!(applied_steps(&second, &steps).unwrap(), 1);

    apply_from(&mut first, &steps, 1).unwrap();
    apply_from(&mut second, &steps, 1).unwrap();

    let n: i64 = second
        .query_row("SELECT n FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
}

/// A newer build may upgrade the store while an older one waits for the lock.
#[test]
fn a_store_a_newer_build_upgraded_meanwhile_is_refused() {
    let steps = [
        Migration::sql("CREATE TABLE a (x TEXT) STRICT;"),
        Migration::sql("CREATE TABLE b (x TEXT) STRICT;"),
    ];
    let (_dir, mut newer, mut older) = two_openers();
    assert_eq!(applied_steps(&older, &steps[..1]).unwrap(), 0);
    run(&mut newer, &steps).unwrap();

    let refused = apply_from(&mut older, &steps[..1], 0).unwrap_err();
    assert!(
        refused.to_string().contains("newer than this build"),
        "{refused}"
    );
}

/// An opener that waits longer than its busy timeout for another's step fails with something to
/// retry, and leaves the store as it was.
#[test]
fn a_lock_held_past_the_busy_timeout_is_a_failure_to_retry() {
    let (_dir, mut first, second) = two_openers();
    let older = MIGRATIONS.len() - 2;
    migrate_to(&mut first, older).unwrap();
    second.execute_batch("BEGIN IMMEDIATE;").unwrap();
    first.busy_timeout(core::time::Duration::ZERO).unwrap();

    let refused = migrate(&mut first).unwrap_err();
    assert!(refused.to_string().contains("locked"), "{refused}");
    assert!(refused.failure_class().is_retryable(), "{refused}");
    assert!(first.is_autocommit(), "no transaction is left open");
    assert_eq!(applied_steps(&first, MIGRATIONS).unwrap(), older);

    second.execute_batch("COMMIT;").unwrap();
    let status = migrate(&mut first).unwrap();
    assert_eq!(status.migrated_from, Some(u32::try_from(older).unwrap()));
    assert_eq!(schema_of(&first), schema_made_alone());
}

/// An opener in the middle of an upgrade commits one step and begins the next at once, and
/// SQLite's waiting is not fair: another opener may wait out its busy timeout again and again
/// though no step lasts that long. It gives up only when a whole timeout passes without a step.
#[test]
fn many_short_steps_do_not_use_up_the_patience_of_a_waiting_opener() {
    const STEPS: usize = 6;
    let steps = [const { Migration::sql("CREATE TABLE never (x TEXT) STRICT;") }; STEPS];
    let (_dir, upgrading, mut waiting) = two_openers();
    upgrading
        .execute_batch("PRAGMA journal_mode = WAL; BEGIN IMMEDIATE; CREATE TABLE t0 (x TEXT);")
        .unwrap();
    // The handler stands for the busy timeout: while it "waits", the upgrade commits a step and
    // takes the lock for the next, and then the timeout is spent. After its last step the other
    // opener holds the lock on, as one that began to sync does.
    let waits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&waits);
    waiting
        .busy_handler(Some(move |_| {
            let step = counted.fetch_add(1, Ordering::Relaxed) + 1;
            if step <= STEPS {
                upgrading
                    .execute_batch(&format!(
                        "PRAGMA user_version = {step}; COMMIT;
                         BEGIN IMMEDIATE; CREATE TABLE t{step} (x TEXT);"
                    ))
                    .unwrap();
            }
            false
        }))
        .unwrap();

    let status = run(&mut waiting, &steps).unwrap();

    assert_eq!(status.migrated_from, None, "it applied no step");
    assert_eq!(applied_steps(&waiting, &steps).unwrap(), STEPS);
    // One wait per step, and none for a store that needs nothing more.
    assert_eq!(waits.load(Ordering::Relaxed), STEPS);
}
