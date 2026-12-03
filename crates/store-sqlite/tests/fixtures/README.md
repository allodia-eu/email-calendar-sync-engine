# Recorded store files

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
