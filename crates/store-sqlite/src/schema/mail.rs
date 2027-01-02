//! The mail row and the message-id graph: schema steps v8 through v10, v17, v21, v27 and v29; and
//! v18, the instants every table stores.
//!
//! Split from [`super`], which holds the base store, the search layer and the calendar steps.
//! These are one story — a message's mutable half becoming a table, the graph its conversation
//! is a component of, and the keywords it shows while a change to them is queued — and they are
//! the steps a mail change touches.

/// Migration v8: the thread lookup `mail_index` never had.
///
/// The table carried a date index and nothing on `thread_id`, so gathering a
/// conversation's members meant reading every row of every folder and comparing in
/// the caller — a whole-mailbox scan to answer a question about a handful of
/// messages. `mail_index` is `WITHOUT ROWID` keyed on `(scope_key, provider_key)`, so
/// this index carries the provider key alongside and answers
/// `derived_ops::scope_thread_keys` without touching the table at all.
///
/// It is created on an existing database, so the first open after an upgrade builds
/// it over the mail already stored.
pub(crate) const V8: &str = "\
CREATE INDEX mail_index_thread ON mail_index (scope_key, thread_id);
";

/// Migration v9: `message` — a mail row, and the retirement of `mail_index`.
///
/// `mail_index` carried the keys a *filter* needs and nothing a row *shows*, so a list read
/// ranked every message in the account by date and then opened the surviving payloads one JSON
/// document at a time. This table carries what the row shows, so the first page costs the size of
/// the page. `object` stays the canonical normalized record and leaves the list path entirely;
/// opening a message still reads it.
///
/// **This table is a message's mutable half.** Its immutable half — headers, MIME tree, body —
/// never changes once the server holds it and lives in `object` as `MailContent`. Everything
/// here moves without those bytes moving: the keyword bitfield, the derived thread, the revision
/// tokens and `last_modified` that bump whenever any of it does. One home per fact, so there is
/// no second copy to disagree (`store-and-sync.md`).
///
/// `account` is denormalized onto the row — derivable from `scope_key` through `sync_scope`, and
/// kept here anyway — because "all inboxes" is then a predicate over one ordered index instead of
/// a query per account merged in the caller. It is filled from `sync_scope` on every write, so it
/// cannot disagree with the scope.
///
/// The four indices each answer one read and no more: `message_date` the unified newest-first
/// window (with `account` in the key so the filter is answered from the index rather than by
/// reading each candidate row), `message_account_date` one account's, `message_account_thread` a
/// conversation's members, `message_account_key` a named message. The primary key stays
/// `(scope_key, provider_key)`, matching every other derived table, so the tombstone cascade in
/// `derived_ops::delete_derived_rows` reaches this table the same way as the rest.
///
/// `flags` is the system-keyword bitfield ([`engine_core::mail::MailFlags`]): the only keywords a
/// row's appearance depends on, where a sort or a filter must not pay a junction join for them.
/// Every keyword, system and user alike, still lands in `membership` — that is where a set of
/// arbitrary cardinality belongs, and it is what `keyword:` searches.
///
/// `RevisionTokens` also carries a `schedule_tag`; that is CalDAV scheduling state, which a
/// message can never have, so it gets no column.
///
/// No backfill: `mail_index` is dropped in the same step, and no store carrying rows in it
/// survives to reach this version.
pub(crate) const V9: &str = "\
CREATE TABLE message (
    scope_key      TEXT    NOT NULL,
    provider_key   TEXT    NOT NULL,
    account        TEXT    NOT NULL,
    thread_id      TEXT,
    message_id     TEXT,
    date_utc       TEXT,
    flags          INTEGER NOT NULL,
    has_attachment INTEGER NOT NULL,
    from_name      TEXT,
    from_addr      TEXT,
    subject        TEXT,
    preview        TEXT,
    last_modified  TEXT,
    etag           TEXT,
    change_key     TEXT,
    mod_seq        INTEGER,
    PRIMARY KEY (scope_key, provider_key)
) STRICT, WITHOUT ROWID;

CREATE INDEX message_date           ON message (date_utc, account);
CREATE INDEX message_account_date   ON message (account, date_utc);
CREATE INDEX message_account_thread ON message (account, thread_id);
CREATE INDEX message_account_key    ON message (account, provider_key);

DROP TABLE mail_index;
";

/// Migration v10: `msgid_ref` — the message-id graph, so threading stops rescanning the account.
///
/// A conversation is a connected component of the ids messages own (`Message-ID`) and reference
/// (`In-Reply-To`, `References`). That graph only ever existed in memory: every sync read *every*
/// payload in the account, rebuilt the whole union-find, and wrote back what had moved — after a
/// pass that may have changed one flag. Stored as rows, the component an incoming message joins is
/// an indexed lookup of the ids it touches, and the write is bounded by the members that actually
/// re-keyed.
///
/// `owned` separates the two kinds of id because they answer different questions: any id joins a
/// message to a component, but only an owned one can *name* the resulting thread. Two replies to a
/// root nobody has yet still belong together, and the thread is named after one of them.
///
/// Only **derivable** messages are here. A provider that assigns thread ids is authoritative, so
/// its messages project no rows and the table *is* the derivable set — a forged `References`
/// header has nothing to reach rather than a filter every reader must remember. A derivable
/// message with no headers at all projects no rows either: nothing can ever share an id with it,
/// so it is a singleton named after its own provider key and needs no entry to stay one.
///
/// `account` is denormalized onto the row for the same reason it is on `message`: the lookup that
/// matters is "which components in this account touch these ids", across every folder, and
/// threading is cross-scope by definition.
///
/// **Backfilled**, because the alternative is a re-sync: an existing store holds the payloads this
/// graph is a projection of, so [`crate::backfill`] rebuilds it from `object` in the same
/// transaction as the DDL. A database is therefore never at v10 with an empty graph, which would
/// read as "no message shares an id with any other" and strand every later reply in a thread of
/// its own.
pub(crate) const V10: &str = "\
CREATE TABLE msgid_ref (
    scope_key    TEXT    NOT NULL,
    provider_key TEXT    NOT NULL,
    account      TEXT    NOT NULL,
    msgid        TEXT    NOT NULL,
    owned        INTEGER NOT NULL,
    PRIMARY KEY (scope_key, provider_key, msgid)
) STRICT, WITHOUT ROWID;

CREATE INDEX msgid_ref_lookup ON msgid_ref (account, msgid);
";

/// Migration v17: the keywords a message shows while a change to them is queued.
///
/// A queued op carries the keyword change it makes (`pending_op.keyword_edit`, JSON; since v27 any
/// [`StateEdit`](engine_core::write::StateEdit)), which the store applies to the message the moment
/// the op is queued. `server_keywords` holds, for a message with such an op still unsettled, the
/// keyword set the server last reported: a sync replaces it, an accepted change joins it, and the
/// message row shows it with every unsettled change applied. `pending_op.settled_at` records when
/// an op settled, so a sync pass that began before an accepted change landed cannot undo it on
/// screen.
///
/// Nothing to fill: no op queued before v17 carries a change, and so no message has a server set
/// to keep.
pub(crate) const V17: &str = "\
ALTER TABLE pending_op ADD COLUMN keyword_edit TEXT;
ALTER TABLE pending_op ADD COLUMN settled_at TEXT;
CREATE TABLE server_keywords (
    account      TEXT NOT NULL,
    provider_key TEXT NOT NULL,
    keywords     TEXT NOT NULL,
    PRIMARY KEY (account, provider_key)
) STRICT, WITHOUT ROWID;
";

/// Migration v18: every stored instant in its fixed-width form,
/// [`UtcDateTime::to_sortable_string`](engine_core::time::UtcDateTime::to_sortable_string).
///
/// No DDL: the step is the rewrite in [`crate::backfill::fixed_width_instants`], which commits with
/// it. The form a store wrote before dropped a zero fraction and trailing zeros, and so did not
/// sort as text within one second.
pub(crate) const V18: &str = "";

/// Migration v21: `source_attachment` — whether a message carries a download, as its own source
/// says.
///
/// A provider's `has_attachment` is a guess made without the bytes (Gmail's metadata read has no
/// parts tree; a server's own rule need not count what the opened message lists). Reading the
/// source settles it, and a key's source never changes, so the answer is kept apart from the row
/// a sync rewrites: `derived_ops::upsert_message` takes it in place of the value a sync carries.
/// Keyed by `(account, provider_key)` like the body caches, since a body is read without a scope.
///
/// No backfill: it fills as sources are read, by an open or the warming pass.
pub(crate) const V21: &str = "\
CREATE TABLE source_attachment (
    account        TEXT    NOT NULL,
    provider_key   TEXT    NOT NULL,
    has_attachment INTEGER NOT NULL,
    PRIMARY KEY (account, provider_key)
) STRICT, WITHOUT ROWID;
";

/// Migration v22: `message.importance`, the importance the sender stated, as its RFC 2156 token
/// (`low`, `normal`, `high`).
///
/// A list row draws it, so it sits in the row rather than only in the payload. No backfill: a row
/// written before reads `normal` until its scope is read again (`SyncScope::reader_version`).
pub(crate) const V22: &str = "\
ALTER TABLE message ADD COLUMN importance TEXT NOT NULL DEFAULT 'normal';
";

/// Migration v24: `membership.date_utc`, the date of the message a membership row files, and the
/// index that walks one mailbox newest-first.
///
/// A folder's list is "the newest N messages filed here", and `membership` is keyed by the
/// message, not by its date. Walking `message`'s date index and probing the membership per row
/// (what a bounded span does) costs the rows *skipped* — a quiet folder in a busy account is read
/// by visiting the whole account. Joining from the membership and sorting costs the whole folder.
/// A copy of the date on the junction row lets one index answer the read: `(value, scope_key,
/// date_utc, provider_key)` fixes the mailbox and the scope by equality and leaves the rest in
/// the list's own order, so the read costs the rows it returns.
///
/// The copy is a **cache of `message.date_utc`**, kept by three triggers rather than by the
/// writers, so a future write path to either table cannot forget it: a membership insert takes the
/// date of its message, and a message insert or a change of its date rewrites it on the memberships
/// already there. It is `NULL` for a message with no date and for every membership that files no
/// message. The index is partial: only `mailbox` rows are ever walked this way, and keyword rows
/// far outnumber them.
///
/// Backfilled in the same transaction, from `message`.
pub(crate) const V24: &str = "\
ALTER TABLE membership ADD COLUMN date_utc TEXT;

UPDATE membership SET date_utc = (
    SELECT m.date_utc FROM message m
     WHERE m.scope_key = membership.scope_key AND m.provider_key = membership.provider_key);

CREATE INDEX membership_mailbox_date
    ON membership (value, scope_key, date_utc, provider_key) WHERE kind = 'mailbox';

CREATE TRIGGER membership_date_on_insert AFTER INSERT ON membership
WHEN (SELECT date_utc FROM message
       WHERE scope_key = NEW.scope_key AND provider_key = NEW.provider_key) IS NOT NULL
BEGIN
    UPDATE membership
       SET date_utc = (SELECT date_utc FROM message
                        WHERE scope_key = NEW.scope_key AND provider_key = NEW.provider_key)
     WHERE scope_key = NEW.scope_key AND provider_key = NEW.provider_key
       AND kind = NEW.kind AND value = NEW.value;
END;

CREATE TRIGGER membership_date_on_message_insert AFTER INSERT ON message
BEGIN
    UPDATE membership SET date_utc = NEW.date_utc
     WHERE scope_key = NEW.scope_key AND provider_key = NEW.provider_key
       AND date_utc IS NOT NEW.date_utc;
END;

CREATE TRIGGER membership_date_on_message_update AFTER UPDATE OF date_utc ON message
WHEN NEW.date_utc IS NOT OLD.date_utc
BEGIN
    UPDATE membership SET date_utc = NEW.date_utc
     WHERE scope_key = NEW.scope_key AND provider_key = NEW.provider_key;
END;
";

/// Migration v27: what the server last reported on **each axis** of a message with a queued change
/// to it, where v17 kept keywords alone.
///
/// A queued change names its axis ([`StateEdit`](engine_core::write::StateEdit)): its keywords,
/// the mailboxes it is filed in, or its categories, so a label added on Gmail or Outlook shows at
/// once as a flag does. `server_state` is `server_keywords` with the axis in its key and the same
/// JSON array of membership values; the keyword sets already held move across under `keyword`.
///
/// Safe to run again over a store it already moved (a store rewound to an earlier version re-runs
/// every later step): the old table is put back empty first, so the copy finds nothing to add.
pub(crate) const V27: &str = "\
CREATE TABLE IF NOT EXISTS server_keywords (
    account      TEXT NOT NULL,
    provider_key TEXT NOT NULL,
    keywords     TEXT NOT NULL,
    PRIMARY KEY (account, provider_key)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS server_state (
    account      TEXT NOT NULL,
    provider_key TEXT NOT NULL,
    kind         TEXT NOT NULL,
    vals         TEXT NOT NULL,
    PRIMARY KEY (account, provider_key, kind)
) STRICT, WITHOUT ROWID;

INSERT OR IGNORE INTO server_state (account, provider_key, kind, vals)
SELECT account, provider_key, 'keyword', keywords FROM server_keywords;

DROP TABLE server_keywords;
";

/// Migration v28: `account_label`, the labels an account lists, kept so a host reads them offline.
///
/// One row per label in the order the account listed them (`position`); a refresh replaces the
/// account's rows whole. `label_id` is the label's text form and `colour` the JSON of its
/// [`LabelColour`](engine_core::mail::LabelColour), `NULL` for none. The list is re-fetched from
/// the account, so there is nothing to move forward.
///
/// Safe to run again over a store that already has it.
pub(crate) const V28: &str = "\
CREATE TABLE IF NOT EXISTS account_label (
    account  TEXT    NOT NULL,
    position INTEGER NOT NULL,
    label_id TEXT    NOT NULL,
    name     TEXT    NOT NULL,
    colour   TEXT,
    PRIMARY KEY (account, position)
) STRICT, WITHOUT ROWID;
";

/// Migration v29: `message_unread`, the unread mail of each scope.
///
/// Partial, so it holds the unread alone, and with `flags` in its key, so that a count of them is
/// answered without a page of the wide `message` row: SQLite re-reads the mask from the index.
/// The mask is `$seen` and `$draft` as [`MailFlags`](engine_core::mail::MailFlags) stores them. A
/// query reaches the index by writing the same condition (`mail_ops::mailbox::unread_of_sql`).
///
/// Safe to run again over a store that already has it.
pub(crate) const V29: &str = "\
CREATE INDEX IF NOT EXISTS message_unread
    ON message (scope_key, provider_key, flags) WHERE (flags & 5) = 0;
";
