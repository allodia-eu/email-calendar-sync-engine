# Recorded store files

What an earlier engine wrote, kept so that a later one can be held to it. Each is frozen once the
engine moves on: a change to its recorder, or to the engine, leaves the file as it is.

| File | Holds | Recorded by |
| --- | --- | --- |
| `dav_before_href_migration.db` | DAV rows in the servers' own spellings, schema 25 | `dav_world_record.rs` |
| `stored_scopes.jsonl` | the stored key and cursor of every sync scope | `stored_scopes.rs` |
| `queued_edits.db`, `queued_edits.json` | a synced mail account with edits waiting in its outbox, schema 28 | `provider-jmap/tests/record_queued_edits.rs`, from the Stalwart harness |
| `queued_sends.db`, `queued_sends.json` | an outbox with three sends waiting after one attempt, schema 28 | `provider-jmap/tests/record_queued_sends.rs`, from the Stalwart harness |

## `dav_before_href_migration.db`

`dav_before_href_migration.db` (with its `.blobs` directory) is a store written by the engine at
schema version 25, the last before the step that gives every CalDAV and CardDAV href one
spelling. `dav_href_upgrade.rs` opens it and checks what the step made of it.

It holds two DAV accounts and one that is not: `stalwart` (collection paths with `%40`, sub-delims
literal), `sabre` (lower-case hex) and `jmap`. Each DAV account has its calendar and address-book
lists, events and cards (one of each listed twice, once under the server's spelling and once under
the engine's own), derived rows, photos, queued writes of every DAV kind, and a person that joins
a card of each account with one of `jmap`. Every identifier is a reserved name (`test.local`,
`example.com`).

It is made by `tests/dav_world`, through the store's own API, and only on the commit that
precedes the migration (the recorder asserts the schema version):

```sh
git checkout <the commit that added dav_world_record.rs>
cargo test -p store-sqlite --test dav_world_record -- --ignored
```

A later commit that changes `dav_world` leaves this file as it is: the file is the bytes an
earlier build wrote, which is the point of keeping it.

## `stored_scopes.jsonl`

One `sync_scope` row a line: `scope_key`, `account` and `cursor` as the columns hold them (JSON
escaping is exact, so the strings give back the bytes). There is a row for every shape of scope an
adapter constructs, with a cursor in a form that adapter writes. The ids and tokens are made up.
JMAP's `Thread` and `EmailSubmission` are not among them, because nothing syncs them.

`stored_scopes.rs` fails when the store writes other bytes, when a store holding these rows no
longer finds a scope or returns another cursor for it, and when a shape an adapter constructs has
no row here. A new variant of `SyncScope` or `JmapDataType` does not compile there until it is
named, as one that is synced or one that is not. The cursors themselves are read by the code that
wrote them: the depth stamped on an `Email` cursor in `stored_scopes.rs`, and the forms of IMAP,
Graph, Gmail, Google's calendars and DAV in each adapter's `stored_cursor_tests.rs`, and the place
of a JMAP widening in `provider-jmap`'s `account_tests.rs`. The rest are a server's own token or
link, or a constant, and no code parses them. What a server does with a token of its own is not
covered. **A difference is not fixed by recording again**: a key that changed means every account of
every host is fetched afresh. Record again only to add a row, and check that the diff only adds
lines:

```sh
cargo test -p store-sqlite --test stored_scopes -- --ignored
```

## `queued_edits.db`

A JMAP account synced from the seeded Stalwart harness, with six messages of the recorder's own.
`queued_edits.json` names the engine revision, the schema version and the server image, lists every
operation with the edit, how it was produced and where it stands, and gives the server's mailboxes
and the six messages as they were when the file was closed. The store's mail cursor is the state
the server was in then.

| Case | Waiting | Succeeded after it | On the server |
| --- | --- | --- | --- |
| delete, filed elsewhere too | 1: permanent delete | | in Trash and Projects |
| delete, in Trash only | 2: permanent delete | | in Trash |
| keyword change replaced by a newer one | 3: flag | 7: unflag | not flagged |
| move replaced by a newer one | 4: Inbox to Archive | 8: Inbox to Projects | in Projects |
| move, then a mark as read | 5: Inbox to Archive | 9: mark read | in Inbox, read |
| edit and its opposite, both waiting | 6: mark unread; 10: mark read | | read |

Operations 1 to 6 were sent over a cut connection and stand after one attempt, due at their
`next_attempt_at`. Operation 10 was never attempted, so it is due at once, but goes after
operation 6, which is older and on the same message. A succeeded edit keeps its row and loses its payload; the
manifest has what it was.

`queued_edits.rs` reads the waiting edits back through the store and as today's `MailEdit`, and
checks the frozen rows against the manifest; `provider-jmap/tests/delete_memberships.rs` drains them
against a server that holds the messages as the manifest says. To record the file (this replaces both files, with new
ids, which the test names; it refuses a server that is not on this machine, an account other than
the seeded one, an engine that writes another schema version, and one whose sources, manifests or
lock file are not those of the `main` commit it is based on):

```sh
STALWART_HTTP_ADDR=127.0.0.1:18080 \
  cargo test -p provider-jmap --test record_queued_edits -- --ignored
```

## `queued_sends.db`

Three sends the engine attempted once and left waiting. Two were carried out by the server and
answered `500` and `503` by a proxy; the third met a cut connection and reached nothing.
`queued_sends.json` says which is which and how many copies the server held. Apart from their ids,
keys and payloads the rows are the same: the store kept the class of the failure and nothing
else, which is why a later engine holds all three.

`queued_sends.rs` checks that no path sends them unasked. An engine that holds such a send cannot
record the file, so the recorder has to run on one that does not: the tests of this tree over the
sources of the revision the manifest names. This replaces both files:

```sh
STALWART_HTTP_ADDR=127.0.0.1:18080 \
  cargo test -p provider-jmap --test record_queued_sends -- --ignored
```
