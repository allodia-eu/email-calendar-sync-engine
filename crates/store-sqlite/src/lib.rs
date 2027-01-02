//! `store-sqlite` — the durable SQLite backend for the PIM sync engine.
//!
//! [`SqliteStore`] implements the `engine-store` [`Store`](engine_store::Store) and
//! [`StoreRead`](engine_store::StoreRead)
//! contracts over SQLite, so it passes the shared `engine_store::contract` suite
//! the in-memory reference store passes. It is the first persistent store; other
//! backends are host adapters.
//!
//! Design (see `docs/agent-guidance/store-and-sync.md`):
//!
//! - **Mechanical.** The store writes the precomputed [`DerivedWrite`](engine_store::DerivedWrite)
//!   and the opaque serialized objects keyed by provider key; it performs no normalization, text
//!   extraction, or recurrence expansion.
//! - **Fenced.** Each scope and op carries a monotonic generation; a write is admitted only if its
//!   lease token still equals the stored generation, re-checked inside the write transaction.
//! - **Encryption-agnostic.** At-rest protection is a *construction* detail (plain SQLite over OS
//!   file encryption by default; SQLCipher is an opt-in build), so the contract holds either way.
//!   Credentials never enter this store.
//! - **Async over sync.** rusqlite is synchronous; every call runs on a blocking thread via
//!   [`tokio::task::spawn_blocking`]. A file database splits into one writer connection and a pool
//!   of `query_only` readers (`pool.rs`), so a committing sync and a list read no longer queue
//!   behind each other; an in-memory database keeps a single connection, because there each
//!   connection is its own database. A call the runtime cancels while shutting down fails with
//!   [`StoreError::ShuttingDown`](engine_store::StoreError::ShuttingDown) rather than panicking
//!   (`join.rs`).
//! - **One dependency on a provider crate.** Schema v26 rewrites the payload of each queued
//!   calendar write, and `engine_provider::respell_pending_payload` is the one list of the request
//!   type each kind stores. The store takes that call and no other type from `engine-provider`.
//!
//! The FTS5 search index and the normalized structured-filter tables layer over
//! this base in migration `V2` (`schema.rs`). On-demand message content (`V5`) splits
//! by *text vs bytes*: the raw message bytes live in a content-addressed filesystem
//! blob area (`blob.rs`) — never in SQLite — while the extracted body text and its
//! own lease-free FTS index live in `message_body`/`message_body_fts` (`source_ops.rs`).

mod arrival;
mod backfill;
mod blob;
mod contact_ops;
mod contact_store;
mod convert;
mod dav_rekey;
mod derived_ops;
mod join;
mod label_ops;
mod mail_ops;
mod mail_watch;
mod migrations;
mod object_ops;
mod outbox_ops;
mod photo_ops;
mod pool;
mod prune;
mod purge;
mod read;
mod schema;
mod scope_ops;
mod scope_renew;
mod search_ops;
mod source_ops;
mod sql;
mod state_edits;
mod sweep;
mod window_ops;
mod write;

use core::fmt;
use std::{path::Path, sync::Arc};

use engine_core::sync::SyncScope;
use engine_search::{CalendarQuery, MailQuery, SearchResults};
use engine_store::{BuildId, Clock, Result, SchemaStatus};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::{
    blob::BlobArea,
    convert::{backend, scope_key},
    mail_watch::MailWatch,
    pool::Pool,
};

/// A SQLite-backed [`Store`](engine_store::Store) + [`StoreRead`](engine_store::StoreRead),
/// parameterized by an injected
/// [`Clock`] for lease-expiry control (a [`engine_store::ManualClock`] in tests,
/// a host clock in production).
///
/// Writes take the pool's single writer connection; reads take a free reader (the
/// writer itself, for an in-memory database). rusqlite work is offloaded to a
/// blocking thread so the async runtime is never blocked.
pub struct SqliteStore<C> {
    clock: C,
    /// The build that opened the store, noted on a scope it could not read all of.
    build: Option<BuildId>,
    /// Where the schema stood after this store was opened, including what opening moved it
    /// from. Captured at open because that is the only moment the *previous* version exists.
    schema: SchemaStatus,
    pool: Arc<Pool>,
    /// What the writer changes of the stored mail, and who is told.
    watch: Arc<MailWatch>,
    /// The content-addressed blob area holding raw message sources beside (or, for
    /// in-memory stores, instead of) the database — large bytes never enter SQLite.
    blobs: Arc<BlobArea>,
}

impl<C> fmt::Debug for SqliteStore<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Redacted: the connection may map a file holding sensitive mail data.
        f.debug_struct("SqliteStore").finish_non_exhaustive()
    }
}

impl<C: Clock> SqliteStore<C> {
    /// Opens an ephemeral in-memory store (one connection = one database), driven
    /// by `clock`. Each call is an isolated, empty database.
    ///
    /// # Errors
    ///
    /// Returns [`engine_store::StoreError::Backend`] if the database cannot be
    /// opened or the schema cannot be created.
    pub fn open_in_memory(clock: C) -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(backend)?;
        Self::configure(conn, clock, None, None, BlobArea::temporary()?)
    }

    /// [`open_by`](Self::open_by) for an opener that names no build.
    ///
    /// # Errors
    ///
    /// As [`open_by`](Self::open_by).
    pub fn open(path: impl AsRef<Path>, clock: C) -> Result<Self> {
        Self::open_by(path, clock, None)
    }

    /// Opens (creating if absent) a file-backed store at `path`, driven by
    /// `clock`. File databases run in WAL mode with a large mmap window.
    ///
    /// Several openers may open one path at once, a new one or one an older build left. One waits
    /// for another's schema upgrade for as long as that commits a step every five seconds.
    ///
    /// `build` is the host's own build. A scope holding items a different one could not read loses
    /// its cursor and collection tag here, so its next sync reads it afresh. With `None` such an
    /// item is read again only when it changes on the server or
    /// [`NORMALIZER_VERSION`](engine_store::NORMALIZER_VERSION) does.
    ///
    /// # Errors
    ///
    /// Returns [`engine_store::StoreError::Backend`] if the database cannot be
    /// opened or the schema cannot be created. The class is retryable for every cause, and a
    /// retry helps with one of these two:
    ///
    /// - "database is locked": another connection held the lock for five seconds, such as one
    ///   schema step over a large store. The store is whole, and a later open succeeds.
    /// - "newer than this build": a newer build upgraded the store. This does not pass with a
    ///   retry: only a build that knows the schema opens the store.
    pub fn open_by(path: impl AsRef<Path>, clock: C, build: Option<BuildId>) -> Result<Self> {
        let path = path.as_ref();
        // Open the database first: an unusable path must fail here, before we would
        // otherwise create the blob directory (whose `create_dir_all` would mask the
        // bad path by materializing its missing parent).
        let conn = Connection::open(path).map_err(backend)?;
        let blobs = BlobArea::beside_db(path)?;
        Self::configure(conn, clock, build, Some(path), blobs)
    }

    /// Applies the pragmas, migrates the schema to the latest version, opens the
    /// reader pool, and wraps them alongside the blob area.
    ///
    /// `path` is `Some` exactly when the database is file-backed — which is what
    /// decides both the WAL pragmas and whether readers can be opened at all.
    fn configure(
        mut conn: Connection,
        clock: C,
        build: Option<BuildId>,
        path: Option<&Path>,
        blobs: BlobArea,
    ) -> Result<Self> {
        pool::tune(&conn, path.is_some())?;
        let schema = migrations::migrate(&mut conn)?;
        reconcile_normalizer_version(&mut conn, engine_store::NORMALIZER_VERSION)?;
        if let Some(build) = &build {
            reread_what_others_skipped(&conn, build)?;
        }
        // After the migration, whose rewrites nobody can watch yet.
        let watch = MailWatch::attach(&mut conn)?;
        // After the migration, so a reader never sees a schema mid-step.
        let readers = match path {
            Some(path) => pool::open_readers(path)?,
            None => Vec::new(),
        };
        Ok(Self {
            clock,
            build,
            schema,
            pool: Arc::new(Pool::new(conn, readers)),
            watch: Arc::new(watch),
            blobs: Arc::new(blobs),
        })
    }

    /// Runs `f` against the **writer** on a blocking thread. Every transaction and
    /// every pragma that changes the database goes here, and the mail it changed is told to the
    /// watchers from here, before it returns ([`mail_watch`]).
    async fn call<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let pool = Arc::clone(&self.pool);
        let watch = Arc::clone(&self.watch);
        join::joined(tokio::task::spawn_blocking(move || {
            let mut writer = pool.writer();
            let result = f(&mut writer);
            let changed = watch.committed();
            // Freed first: a watcher may read, which on an in-memory database takes the writer.
            drop(writer);
            watch.watchers.tell(&changed);
            result
        }))
        .await
    }

    /// Runs `f` against a free **reader** on a blocking thread, so it does not wait
    /// on a sync that is committing.
    ///
    /// Readers are `query_only`: routing a write here fails rather than silently
    /// falling back to the writer's lock.
    async fn read<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let pool = Arc::clone(&self.pool);
        join::joined(tokio::task::spawn_blocking(move || f(&pool.reader()))).await
    }

    /// Runs `f` on a blocking thread **without** holding the connection lock — for
    /// filesystem blob I/O (a multi-megabyte read/write) that must not serialize the
    /// whole store behind the SQLite mutex the way [`Self::call`] does.
    async fn block<F, R>(f: F) -> Result<R>
    where
        F: FnOnce() -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        join::joined(tokio::task::spawn_blocking(f)).await
    }

    /// Searches mail across `scopes`, returning ranked hits and the answer's
    /// coverage. The query compiles to indexed structured filters plus an FTS5
    /// `bm25()` ranking; pass the account's mail scopes (search is per-account).
    ///
    /// # Errors
    ///
    /// Returns [`engine_store::StoreError::Backend`] on a backend failure.
    pub async fn search_mail(
        &self,
        scopes: &[SyncScope],
        query: &MailQuery,
        limit: usize,
    ) -> Result<SearchResults> {
        let scope_keys: Vec<String> = scopes.iter().map(scope_key).collect();
        let scope_count = scopes.len();
        // Search is per-account, so every scope shares one account; the body-FTS
        // source filters on it (IMAP keys can collide across accounts).
        let account = scopes
            .first()
            .map(|scope| scope.account().as_str().to_owned())
            .unwrap_or_default();
        let query = query.clone();
        let ranked = self
            .read(move |conn| search_ops::search_mail(conn, &account, &scope_keys, &query, limit))
            .await?;
        search_ops::assemble_results(ranked, scope_count)
    }

    /// Searches calendar events across `scopes`, returning ranked hits and
    /// coverage. Time-range (`before:`/`after:`) filters match materialized
    /// occurrences.
    ///
    /// # Errors
    ///
    /// Returns [`engine_store::StoreError::Backend`] on a backend failure.
    pub async fn search_calendar(
        &self,
        scopes: &[SyncScope],
        query: &CalendarQuery,
        limit: usize,
    ) -> Result<SearchResults> {
        let scope_keys: Vec<String> = scopes.iter().map(scope_key).collect();
        let scope_count = scopes.len();
        let query = query.clone();
        let ranked = self
            .read(move |conn| search_ops::search_calendar(conn, &scope_keys, &query, limit))
            .await?;
        search_ops::assemble_results(ranked, scope_count)
    }

    /// Clears every scope's sync cursor (and fences off any pass holding one), so the next sync
    /// re-snapshots the account from scratch — re-fetching and **re-normalizing** every
    /// object. The durable outbox (queued sends) and the schema are untouched. Backs a
    /// host "reset / full refetch" action; the caller should sync afterwards to
    /// repopulate.
    ///
    /// # Errors
    ///
    /// Returns [`engine_store::StoreError::Backend`] on a backend failure.
    pub async fn reset_sync(&self) -> Result<()> {
        self.call(|conn| clear_sync_cursors(conn)).await
    }

    /// Clears one scope's sync cursor, so the next sync of that scope re-snapshots it
    /// from scratch. The targeted counterpart of [`reset_sync`](Self::reset_sync): a
    /// host reconciles a single domain without re-fetching the whole account. For mail
    /// this is the fallback for a non-QRESYNC server (a QRESYNC delta already picks up
    /// flag/move/expunge changes incrementally — `imap-smtp.md`) or a forced full
    /// re-snapshot.
    ///
    /// It also takes the scope from any pass holding it, bumping the fencing token and
    /// freeing the lease, because a host clears a cursor to change what the next pass
    /// fetches (a wider sync window, an account added again). A pass still running under
    /// the old terms would otherwise write its cursor back over the clear at its next
    /// commit; fenced, that commit is refused and the scope can be claimed at once. The
    /// scope row, its objects, and the durable outbox are left in place.
    ///
    /// # Errors
    ///
    /// Returns [`engine_store::StoreError::Backend`] on a backend failure.
    pub async fn clear_scope_cursor(&self, scope: &SyncScope) -> Result<()> {
        let key = scope_key(scope);
        self.call(move |conn| clear_one_cursor(conn, &key)).await
    }

    /// Compacts the database, reclaiming the free pages that deletions leave behind —
    /// e.g. the out-of-window messages a re-snapshot tombstones after a sync-depth
    /// reduction, or after a [`reset_sync`](Self::reset_sync) and its follow-up sync drop
    /// everything past the window. SQLite holds a file at its high-water mark and reuses
    /// freed pages rather than shrinking, so without this the on-disk size never falls as
    /// mail ages out. Runs `VACUUM` then a `TRUNCATE` checkpoint, so the main file is
    /// rewritten compact and the WAL truncated **then** — in WAL mode `VACUUM` alone defers
    /// the on-disk shrink to the next checkpoint. The content-addressed blob area is
    /// separate and untouched.
    ///
    /// It rewrites the whole database, so it needs transient free disk space about the size
    /// of the database and briefly holds the store's single connection. Call it off the hot
    /// path, once the deletions are committed (a host runs it after a reset's re-sync has
    /// settled), not on every sync.
    ///
    /// # Errors
    ///
    /// Returns [`engine_store::StoreError::Backend`] on a backend failure.
    pub async fn vacuum(&self) -> Result<()> {
        self.call(|conn| {
            // execute_batch tolerates the rows the checkpoint pragma echoes back; VACUUM
            // runs in autocommit (the bare connection holds no transaction), as it requires.
            conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
                .map_err(backend)
        })
        .await
    }
}

/// Clears every scope's cursor, collection tag and lease so the next sync re-snapshots from
/// scratch rather than skipping a calendar whose tag has not moved, bumping each fencing token
/// so a pass still running cannot commit its cursor back over the clear.
/// Leaves the scope rows (and their stable `scope_key`s) and objects in place — the
/// re-snapshot overwrites and tombstones them — so no object is orphaned.
fn clear_sync_cursors(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE sync_scope
         SET cursor = NULL, collection_tag = NULL, token = token + 1, lease_expiry = NULL",
        [],
    )
    .map_err(backend)?;
    Ok(())
}

/// Clears one scope's cursor and collection tag (by `scope_key`) so the next sync re-snapshots
/// it, and fences off the pass holding it (see [`SqliteStore::clear_scope_cursor`]).
fn clear_one_cursor(conn: &Connection, scope_key: &str) -> Result<()> {
    conn.execute(
        "UPDATE sync_scope
         SET cursor = NULL, collection_tag = NULL, token = token + 1, lease_expiry = NULL
         WHERE scope_key = ?1",
        [scope_key],
    )
    .map_err(backend)?;
    Ok(())
}

/// On open, clears the cursor and collection tag of every scope holding items a build other than
/// `build` could not read, as [`clear_one_cursor`] does. The note stays until the scope's next
/// pass says what this build can read.
///
/// A scope without a cursor is read afresh anyway and is left alone: clearing it would only fence
/// off the pass another opener has doing so. The update decides under the write lock it takes, and
/// is not run where there is nothing to clear, so that an open then waits for no writer.
fn reread_what_others_skipped(conn: &Connection, build: &BuildId) -> Result<()> {
    const SKIPPED: &str = "cursor IS NOT NULL AND unreadable_by <> ?1";
    let any: bool = conn
        .query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM sync_scope WHERE {SKIPPED})"),
            [build.as_str()],
            |row| row.get(0),
        )
        .map_err(backend)?;
    if any {
        conn.execute(
            &format!(
                "UPDATE sync_scope
                 SET cursor = NULL, collection_tag = NULL, token = token + 1, lease_expiry = NULL
                 WHERE {SKIPPED}"
            ),
            [build.as_str()],
        )
        .map_err(backend)?;
    }
    Ok(())
}

/// On open, compares the stored `normalizer_version` to the build's `current`; on a
/// mismatch (including a pre-V4 database with no row) it clears the sync cursors so the
/// next sync re-normalizes everything, then records `current`. See
/// [`engine_store::NORMALIZER_VERSION`].
fn reconcile_normalizer_version(conn: &mut Connection, current: u32) -> Result<()> {
    if normalizer_version_is(conn, current)? {
        return Ok(());
    }
    record_normalizer_version(conn, current)
}

/// Whether the store's objects were normalized by version `current`.
fn normalizer_version_is(conn: &Connection, current: u32) -> Result<bool> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'normalizer_version'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend)?;
    Ok(stored.as_deref() == Some(current.to_string().as_str()))
}

/// Clears the sync cursors and records `current`, unless another opener of the store has done both
/// since this one looked: clearing again would only fence off a pass started since then and fetch
/// everything once more.
///
/// # Errors
///
/// Refuses a store whose schema a newer build has moved past this one's since it was opened. The
/// normalizer version there is the newer build's, and recording an older one would clear its
/// cursors now and again when it next opens the store.
fn record_normalizer_version(conn: &mut Connection, current: u32) -> Result<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(backend)?;
    migrations::refuse_newer(&tx)?;
    if normalizer_version_is(&tx, current)? {
        return Ok(());
    }
    clear_sync_cursors(&tx)?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('normalizer_version', ?1)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [current.to_string()],
    )
    .map_err(backend)?;
    tx.commit().map_err(backend)
}

#[cfg(test)]
mod tests;
