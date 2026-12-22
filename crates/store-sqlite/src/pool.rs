//! One writer connection, and the readers that no longer queue behind it.
//!
//! WAL admits one writer *and* many readers at once. Routing every read through the
//! writer's mutex spends that guarantee: a streaming sync's commits block the list
//! read a user is waiting on. A file database therefore opens [`READERS`] further
//! connections onto the same file, and reads take whichever is free.
//!
//! Each reader is `query_only`, so a write routed to one fails loudly instead of
//! quietly serializing behind the writer again — the routing is a choice per call
//! site, and a choice nothing checks is one that drifts.
//!
//! An in-memory database cannot be split: one connection *is* the database, and a
//! second `:memory:` open would be a different, empty one. Those stores hold a
//! single connection and read through the writer.

use std::{
    path::Path,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use engine_store::Result;
use rusqlite::{Connection, ErrorCode};

use crate::convert::backend;

/// The mmap window for file-backed databases: fewer read syscalls on the hot search path,
/// so query cost tracks index size.
///
/// It is meant to cover the whole file. A mapped page is the system's own copy, shared by
/// every connection and given back under pressure; a page past the window is copied into
/// the page cache of each connection that reads it ([`CACHE_KIB`]), and stays there.
///
/// Every connection maps the file for itself, so the address space this can take is one
/// window for the writer and one for each of [`READERS`]. Where that is scarce the window
/// is smaller: iOS caps what a process may have, by an amount it does not document. Where a
/// mapping is refused, SQLite reads the file instead.
const MMAP_BYTES: i64 = MMAP_MIB * 1024 * 1024;
const MMAP_MIB: i64 = if cfg!(any(target_os = "ios", target_pointer_width = "32")) {
    256
} else {
    1024
};

/// The page cache each connection keeps, in KiB (SQLite reads a negative `cache_size`
/// that way; a positive one counts *pages*, which changes meaning with the page size).
///
/// The ~2 MB default was written for a database far smaller than a mailbox: at 344 MB
/// it holds a fraction of the b-tree interior pages, so an index seek re-reads them
/// from the OS every time. 8 MiB per connection covers the index levels the hot reads
/// walk, and across the writer plus [`READERS`] it is ~40 MiB — a budget a phone can
/// carry.
const CACHE_KIB: i64 = 8 * 1024;

/// How long a connection waits for another connection's lock before the call fails.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The pause between two tries at [`enter_wal`].
const WAL_RETRY: Duration = Duration::from_millis(5);

/// Prepared statements kept compiled per connection.
///
/// The apply path alone uses more than a dozen distinct statements (the object upsert,
/// one per derived-row kind, one delete per derived table), so rusqlite's default of 16
/// would evict on every batch and re-compile the statement it had just dropped. This is
/// comfortably above the store's whole statement set.
const STATEMENT_CACHE: usize = 64;

/// Reader connections opened beside the writer for a file database.
///
/// Enough that a host's concurrent reads — a list read, a thread expansion, a search —
/// overlap each other and a running sync, while the page cache this multiplies
/// ([`CACHE_KIB`]) stays small enough for a phone.
pub(crate) const READERS: usize = 4;

/// Applies the pragmas every connection needs, plus the WAL set a file database adds.
///
/// `execute_batch` tolerates the rows `journal_mode`/`mmap_size` echo back.
pub(crate) fn tune(conn: &Connection, on_disk: bool) -> Result<()> {
    conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = {};
         PRAGMA cache_size = -{CACHE_KIB};
         PRAGMA temp_store = MEMORY;",
        BUSY_TIMEOUT.as_millis()
    ))
    .map_err(backend)?;
    crate::mail_ops::ordered::register_functions(conn)?;
    if on_disk {
        enter_wal(conn, BUSY_TIMEOUT, || std::thread::sleep(WAL_RETRY))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL;")
            .map_err(backend)?;
        map_window(conn, MMAP_BYTES)?;
    }
    Ok(())
}

/// Switches the database to WAL, trying again while another connection holds a lock, until
/// `patience` is spent; `pause` runs between two tries.
///
/// The busy timeout does not cover this pragma. On a file not yet in WAL it reads the header and
/// then asks for the write lock while it still holds its read lock, and SQLite runs no busy
/// handler for that, as waiting there can deadlock: of two connections opening one new file, the
/// loser fails at once with `SQLITE_BUSY`. Tried again, it finds the file in WAL and changes
/// nothing.
fn enter_wal(conn: &Connection, patience: Duration, mut pause: impl FnMut()) -> Result<()> {
    let started = Instant::now();
    loop {
        match conn.execute_batch("PRAGMA journal_mode = WAL;") {
            Err(err)
                if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && started.elapsed() < patience =>
            {
                pause();
            }
            done => return done.map_err(backend),
        }
    }
}

/// Lets `conn` map up to `bytes` of its file, dropping the mapping it holds when that is 0.
fn map_window(conn: &Connection, bytes: i64) -> Result<()> {
    conn.execute_batch(&format!("PRAGMA mmap_size = {bytes};"))
        .map_err(backend)
}

/// Opens the reader connections for a file database, each `query_only`.
pub(crate) fn open_readers(path: &Path) -> Result<Vec<Connection>> {
    (0..READERS)
        .map(|_| {
            let conn = Connection::open(path).map_err(backend)?;
            tune(&conn, true)?;
            conn.execute_batch("PRAGMA query_only = 1;")
                .map_err(backend)?;
            Ok(conn)
        })
        .collect()
}

/// The store's connections: one writer, zero or more readers.
#[derive(Debug)]
pub(crate) struct Pool {
    writer: Mutex<Connection>,
    /// Empty for an in-memory database, where reads fall back to the writer.
    readers: Vec<Mutex<Connection>>,
    /// Where the next reader search starts, so concurrent readers spread out
    /// instead of all contending on the first connection.
    next: AtomicUsize,
}

impl Pool {
    /// Wraps a writer and its readers.
    pub(crate) fn new(writer: Connection, readers: Vec<Connection>) -> Self {
        Self {
            writer: Mutex::new(writer),
            readers: readers.into_iter().map(Mutex::new).collect(),
            next: AtomicUsize::new(0),
        }
    }

    /// The writer, blocking until it is free. Every transaction runs here.
    pub(crate) fn writer(&self) -> MutexGuard<'_, Connection> {
        self.writer.lock().expect("sqlite writer mutex poisoned")
    }

    /// Runs `f` on the writer while no reader maps the file. Whatever shortens the file
    /// goes through here.
    ///
    /// Windows refuses to shorten a file that another connection still maps, and SQLite
    /// reports that refusal as success. Readers go on answering meanwhile, out of the file
    /// rather than the mapping: each is held only while its own window changes.
    pub(crate) fn with_readers_unmapped<R>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R>,
    ) -> Result<R> {
        let writer = self.writer();
        let outcome = self.map_readers(0).and_then(|()| f(&writer));
        // Put back whatever came of `f`, whose own error is the one to report.
        let mapped = self.map_readers(MMAP_BYTES);
        let value = outcome?;
        mapped.map(|()| value)
    }

    fn map_readers(&self, bytes: i64) -> Result<()> {
        self.readers.iter().try_for_each(|reader| {
            map_window(&reader.lock().expect("sqlite reader mutex poisoned"), bytes)
        })
    }

    /// A free reader — or the writer, when the database is in-memory and there are
    /// none.
    ///
    /// Scans from a rotating start for one that is not in use and blocks on that
    /// start only if every reader is busy, so N concurrent reads use N connections
    /// rather than piling onto one.
    pub(crate) fn reader(&self) -> MutexGuard<'_, Connection> {
        let Some(count) = core::num::NonZeroUsize::new(self.readers.len()) else {
            return self.writer();
        };
        let start = self.next.fetch_add(1, Ordering::Relaxed) % count;
        for offset in 0..count.get() {
            if let Ok(guard) = self.readers[(start + offset) % count].try_lock() {
                return guard;
            }
        }
        self.readers[start]
            .lock()
            .expect("sqlite reader mutex poisoned")
    }
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;
    use std::time::Duration;

    use super::{MMAP_BYTES, Pool, READERS, enter_wal, open_readers, tune};

    /// A new database file with a write lock held on it, as another opener switching it to WAL
    /// holds one, and a second connection to it.
    fn new_file_being_written() -> (
        tempfile::TempDir,
        rusqlite::Connection,
        rusqlite::Connection,
    ) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("store.db");
        let other = rusqlite::Connection::open(&path).expect("open");
        other.execute_batch("BEGIN IMMEDIATE;").expect("lock");
        let conn = rusqlite::Connection::open(&path).expect("open again");
        (dir, other, conn)
    }

    #[test]
    fn a_new_file_another_opener_is_writing_still_enters_wal() {
        // SQLite refuses the switch at once here, whatever the busy timeout: the pragma asks for
        // the write lock while it holds a read lock, where the busy handler does not run.
        let (_dir, other, conn) = new_file_being_written();
        let waits = Cell::new(0);
        enter_wal(&conn, Duration::from_secs(60), || {
            waits.set(waits.get() + 1);
            if waits.get() == 2 {
                other.execute_batch("COMMIT;").expect("release");
            }
        })
        .expect("enters WAL once the other opener is done");
        assert_eq!(waits.get(), 2);
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("mode");
        assert_eq!(mode, "wal");
    }

    #[test]
    fn a_file_that_stays_locked_is_a_failure_to_retry() {
        let (_dir, other, conn) = new_file_being_written();
        let refused = enter_wal(&conn, Duration::ZERO, || {}).expect_err("still locked");
        assert!(refused.to_string().contains("locked"), "{refused}");
        assert!(refused.failure_class().is_retryable(), "{refused}");
        // Nothing was left behind: the same connection enters once the lock is gone.
        other.execute_batch("COMMIT;").expect("release");
        enter_wal(&conn, Duration::ZERO, || {}).expect("enters WAL");
    }

    #[test]
    fn a_failure_other_than_a_lock_is_not_waited_for() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("store.db");
        std::fs::write(&path, [b'x'; 4096]).expect("write");
        let conn = rusqlite::Connection::open(&path).expect("open");
        enter_wal(&conn, Duration::from_secs(60), || {
            panic!("not a lock: waiting does not help")
        })
        .expect_err("not a database");
    }

    fn connection() -> rusqlite::Connection {
        rusqlite::Connection::open_in_memory().expect("open")
    }

    /// The window each reader has, as SQLite answers rather than as it was asked.
    fn reader_windows(pool: &Pool) -> Vec<i64> {
        pool.readers
            .iter()
            .map(|reader| {
                reader
                    .lock()
                    .expect("reader")
                    .query_row("PRAGMA mmap_size", [], |row| row.get(0))
                    .expect("mmap_size")
            })
            .collect()
    }

    #[test]
    fn readers_map_the_whole_window_except_while_the_file_may_shrink() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("store.db");
        let writer = rusqlite::Connection::open(&path).expect("open");
        tune(&writer, true).expect("tune");
        let pool = Pool::new(writer, open_readers(&path).expect("readers"));
        // SQLite caps the window at what it was built for, and says nothing when it does.
        assert_eq!(reader_windows(&pool), [MMAP_BYTES; READERS]);

        let during = pool
            .with_readers_unmapped(|_| Ok(reader_windows(&pool)))
            .expect("unmapped");
        assert_eq!(during, [0; READERS]);
        assert_eq!(reader_windows(&pool), [MMAP_BYTES; READERS]);
    }

    #[test]
    fn readers_map_the_file_again_after_a_failure() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("store.db");
        let writer = rusqlite::Connection::open(&path).expect("open");
        tune(&writer, true).expect("tune");
        let pool = Pool::new(writer, open_readers(&path).expect("readers"));

        let failed = pool.with_readers_unmapped(|conn| {
            conn.execute_batch("SELECT * FROM no_such_table;")
                .map_err(crate::convert::backend)
        });
        assert!(failed.is_err(), "the failure is the caller's to see");
        assert_eq!(reader_windows(&pool), [MMAP_BYTES; READERS]);
    }

    #[test]
    fn an_unsplit_pool_reads_through_its_writer() {
        // The in-memory case: one connection is the whole database, so a read must
        // still find one rather than deadlock or panic on an empty reader list.
        let pool = Pool::new(connection(), Vec::new());
        let value: i64 = pool
            .reader()
            .query_row("SELECT 1", [], |row| row.get(0))
            .expect("read through the writer");
        assert_eq!(value, 1);
    }

    #[test]
    fn concurrent_readers_land_on_different_connections() {
        // The point of the pool: two reads in flight at once must not serialize.
        // Holding one guard and taking another proves the second did not wait.
        let pool = Pool::new(connection(), (0..READERS).map(|_| connection()).collect());
        let first = pool.reader();
        let second = pool.reader();
        assert!(
            !core::ptr::eq(&raw const *first, &raw const *second),
            "a second reader taken while the first is held must be a different connection"
        );
    }

    #[test]
    fn every_reader_busy_falls_back_to_blocking_on_one() {
        // With all four held, a fifth caller has to wait — but only for a reader,
        // never for the writer, which stays free for the sync that is committing.
        let pool = Pool::new(connection(), (0..READERS).map(|_| connection()).collect());
        let held: Vec<_> = (0..READERS).map(|_| pool.reader()).collect();
        assert_eq!(held.len(), READERS);
        let value: i64 = pool
            .writer()
            .query_row("SELECT 1", [], |row| row.get(0))
            .expect("the writer is not blocked by busy readers");
        assert_eq!(value, 1);
    }
}
