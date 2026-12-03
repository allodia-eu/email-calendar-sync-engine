# Design note: one canonical spelling for every CalDAV and CardDAV href

Status: accepted (owner, 2026-12-02) and implemented in the engine; the hosts follow ("Phasing").
Read against `main` at `cae7e40e`. The probes ran on the Stalwart, SabreDAV and Nextcloud
harnesses on 2026-12-02; the tables are the record.

Principle 2 of `north-star.md` applies: **one question, one answer.** The question is "which
string names this object?". Today it has as many answers as there are code paths and servers.

The change, in five lines:

- Every id a DAV adapter returns (`EventId`, `ContactId`, `CalendarId`, `AddressBookId`,
  `DavCollectionId`, a shared account's handle) is one **canonical href**, whichever server
  spelling, listing method or write produced it. Ids stay plain strings.
- Canonical form: per segment, read every `%XX` once to bytes, write unreserved and `@ : ( )`
  literal and every other byte as upper-case `%XX`. The rule is `DavHref` in `engine-core`.
- Adapters canonicalise on the way out and in, and build every request from the canonical form.
- A `404` or `410` to a keyed write is verified before it is believed.
- DAV cursors carry an epoch, so every collection takes one healing snapshot after the upgrade.

## What changes for each host

| | Sync host (store) | Transfer host (ledger) | Direct host (store-less) |
|---|---|---|---|
| **Gains** | One row per object after a write; no ghost on a delete. | A listing and a write are one key: nothing counted missing; a delete the server did not take is not reported done. | Any spelling it holds still addresses the object. |
| **Must change** | Take the release (the store migrates itself); re-key any id it persists itself. | Re-key persisted ids; re-pin. | Re-pin; one `HrefContext` per request; encode a route id whole. |

A host that persists DAV ids re-keys them with `DavHref::respell`, or `RekeyIds` for a value that
holds them. How each host does it belongs to that host's repository.

**Breaking changes.**
1. Id values change: every Stalwart id (it encodes the account's `@` in collection paths), names
   with `+ = ! $ & ' * , ;` on Stalwart, and lower-case `%xx` escapes on SabreDAV and Nextcloud.
   A new object is named by its `UID` only when that is 251 bytes or fewer of `unreserved`, `@`
   and `:`, and by its hash otherwise (see the mint rule below), so a `UID` that needs an escape
   or holds `( )` gets a new name. An id already stored, which came from a listing, is
   unaffected; `new_event_id` for such an event created earlier names the hash, and an import
   finds the earlier copy by its `UID`.
2. DAV cursors from before `dav1:` are not continued: one unwindowed snapshot per collection. That
   includes an import's cursor (`import_cursor` now returns `dav1:` and the inner cursor): a transfer
   host's stored one from before is stale, so its next pass is a snapshot.
3. A `DELETE` or guarded `PUT` that answers `404` or `410` can now cost a lookup and end in an
   error where it ended in success.
4. The stored schema version advances; an older engine refuses the store.
5. Additions: `DavHref`, `HrefContext`, `DavHrefError`, `RekeyIds`, `From<DavHref>` for the id
   types, re-exported through `engine-api`; `engine-core` gains `url` and `sha2`.
   `CalDavProvider::event_href` keeps its signature. An old spelling passed in still works. A
   `UID` holding `/` is named by its `sha256-` hash, as an over-long one is, since `%2F` is `404`
   on SabreDAV and Nextcloud. An origin differing from the home's in scheme alone (a reverse
   proxy listing `http://` while the home is `https://`) is another origin: the listed id is
   absolute.

## Problem

One object, named by the mint rule (`href.rs`, `resource_name`), then listed. Every listing method
on one server (`sync-collection`, Depth 1 `PROPFIND`, `calendar-query`, `addressbook-query`, a
`404` removal entry) uses that server's one spelling. Calendars and address books answer alike.

| Name bytes | Stalwart lists | SabreDAV and Nextcloud list | Engine mints |
|---|---|---|---|
| `+ = ! $ & ' * , ;` | literal (XML `&amp;`, `&apos;`) | lower-case `%2b %3d %21 %24 %26 %27 %2a %2c %3b` | upper-case `%2B ...` |
| `@ : ( )` | literal | literal | literal |
| space, `%` | `%20`, `%25` | `%20`, `%25` | `%20`, `%25` |
| `é` | `%C3%A9` | `%c3%a9` | `%C3%A9` |
| `? #` | `%3F %23` | `%3f %23` | `%3F %23` |
| `%41 %7E` (unreserved) | decoded | decoded | not minted |
| `/` inside a name | `%2F` kept | `PUT` answers `404` | `%2F` |
| account `@` in a collection path | `carol%40test.local` | `alice@test.local` | not minted |

Also probed (calendars and address books):
- **Every spelling is accepted.** Six names (`plus+eq=`, `at@colon:paren()`, `café`, `sp ace`,
  `pct%25`, `q!$&'*,;`) in four spellings each (canonical, strict, lower-hex, sub-delims literal):
  `GET` `200` and `If-Match` `PUT` `204` on all three. A `DELETE` in lower-hex answered `204`
  everywhere, and the next `sync-collection`'s `404` entry carried the server's listing spelling,
  not the `DELETE`'s.
- **The collection path takes either spelling.** Stalwart accepts a literal `@` for `PUT`, `GET`,
  `PROPFIND`, `REPORT` and answers `%40`; SabreDAV accepts `%40` and answers `@`.
- **Raw non-ASCII bytes:** Nextcloud accepts them; **SabreDAV closes the connection.** Requests
  must be ASCII.
- **A `%` that starts no escape:** Stalwart and SabreDAV read it as a literal `%` (listed `%25`);
  Nextcloud answers `400`.
- **`%2F` in a name:** SabreDAV and Nextcloud answer `404`; it is the only byte of 1 to 127 any
  server refused as `%XX`.
- **A multiget names a member once per href asked:** Stalwart answered three `<response>`s for
  three spellings; SabreDAV one.
- **`+` is never a space** on the three.
- **An unknown sync-token:** SabreDAV and Nextcloud `403 valid-sync-token`; Stalwart a full snapshot.
- **The cloud servers** (probed December 2026 with test accounts; `spec-deviations.md`):
  Fastmail, and iCloud's and Google's calendars, answer every equivalent spelling of a name they
  hold, each listing its own way (PENDING-4). Three strand an escaped name: iCloud's CardDAV stores
  it decoded and never serves it again (ICLOUD-1), Google's calendar stores `%20` as `+`
  (GOOGLE-3), and Yahoo's CardDAV lists names raw and drops `( )` (YAHOO-16). Yahoo's CalDAV names
  an event by its `UID` whatever the request named (YAHOO-7) and lists `%40` as `%2540`
  (YAHOO-8). Unprobed: Radicale, Cyrus, Zimbra.

SabreDAV's and Nextcloud's spelling is unreserved plus `@ : ( )`, lower-case hex; the canonical
spelling is the same with upper-case hex; Stalwart keeps the rest of the `sub-delims` literal and
encodes only the account segment. **The mint rule writes no escape at all:** a `UID` of
`unreserved`, `@` and `:` up to 251 bytes is its own name, any other is named `sha256-` and the
hex of its hash. An escape is the one thing a server can store, list or serve another way, and
three of the cloud servers strand an object over it; a name without one is listed as sent
everywhere.

### What goes wrong

1. **One object, two ids.** A write returns the minted spelling, a listing the server's; hosts
   compare ids as strings. On SabreDAV a create of `a+b` returns `a%2Bb.ics` and the next sync
   lists `a%2bb.ics`: two rows, and a delta's `404` (listing spelling) never removes the stale one.
2. **Missing items.** A transfer host that compares a target listing with what it wrote counts
   every `+` or `=` object missing and copies it again.
3. **The private compares are not an answer.** `path_key` (`multiget.rs`) tolerates spellings
   inside the adapter and its result is thrown away. It is also wrong: `u8::from_str_radix`
   accepts a leading `+` (`%+f` reads as `0x0f`), and `from_utf8_lossy` makes two names meet.
4. **The docs say it works.** `href.rs` and `caldav.md` promise the id a write returns is the one
   a listing reports; true only for `@ : ( )` and plain bytes.

### Where ids are made, read and compared

| Site (in `provider-caldav/src`) | What it does |
|---|---|
| `href.rs` (`resource_name`), `provider.rs`, `calendar_import.rs`, `contact_import.rs`, `carddav.rs`, `carddav_ops.rs` | Mint, and ids from a holder; `collection_href` on an **incoming** collection id. |
| `calendar_create.rs`, `contact_create.rs`, `carddav_ops.rs` | New collection hrefs and `bind_collection`, by `format!`. |
| `sync.rs`, `carddav_ops.rs` | `removed`, `present` and the id from a listing, verbatim (absolute ones included). |
| `calendar.rs`, `carddav_ops.rs`, `provider.rs` | Collection ids; the scope's `DavCollectionId`. |
| `dav_import.rs`, `precondition.rs` | A holder's href from a lookup or a `403`/`409` body. |
| `shared.rs`, `owners.rs` | `same_resource` (`replace("%40","@")`), a raw-keyed owner cache, the shared handle. |
| `write.rs`, `carddav.rs` | Requests from `id.as_str()`. |
| `multiget.rs`, `sync_pages.rs`, `ctag_sync.rs` | The private compare, and the hrefs in a multiget **body**. |
| `calendar_user.rs`, `contact_query.rs` | A `mailto:` percent reader and a cursor hex reader: not hrefs, but both share the `+` flaw; they move to core's strict reader. |

## Design

### The canonical form

Input: an href reference `raw` (XML-unescaped, resolved against the URL of the request that
returned it, RFC 3986 §5) and a context `cx` (below).

1. **Origin**, parsed with `url::Url`, never by hand: scheme and host lower-case, IDN as
   punycode, IPv6 in brackets, default port dropped. If it equals the **home origin** of `cx` it
   is dropped (the id is a path); otherwise (a shared calendar on another host) the id stays
   absolute. Userinfo, a query and a fragment are refused. `respell`, which has no `cx`, runs the
   same origin step and never drops the origin, so `respell(build(x)) == build(x)` for any
   foreign origin; it therefore uses `url` too, through the one origin function.
2. **Path.** One leading `/` (`//x` is a network-path reference: refused). Split on literal `/`;
   interior empty segments are kept. Per segment:
   - **read**: `%` followed by two `is_ascii_hexdigit` bytes (either case) is that byte; any other
     `%` is a literal `%`; every other byte, non-ASCII included, is itself. No `from_str_radix`;
   - refuse a segment that reads to `.` or `..`, and a raw U+FFFD (the body reached the parser
     through a lossy decode, so U+FFFD marks a byte that was not UTF-8);
   - **write**: `A-Za-z0-9-._~` and `@ : ( )` as themselves, every other byte `%` plus two
     upper-case hex digits.
3. **Kind.** A collection id ends in `/`; a member id does not, and a trailing slash is not a
   member.

Properties (each a table or property test in `engine-core`, with no new test dependency: every
byte `0..=255`, every pair of 16 awkward bytes, 100,000 seeded strings):
- idempotent; equal for any two spellings that read to the same bytes (`+`/`%2B`, `%2b`/`%2B`,
  `é`/`%C3%A9`/`%c3%a9`, `%40`/`@`, `%41`/`A`); ASCII and upper-case hex only;
- injective on bytes with one exception: `%2F` never becomes `/` and `%25` differs from a `%`
  that starts an escape, but a `%` that starts no escape reads as `%`, so `100%` and `100%25` are
  one id. It is not legal in a URI, Stalwart and SabreDAV take it as a literal, and it is the
  only place two raw spellings meet that a server could tell apart;
- the mint rule names a `UID` of `unreserved`, `@` and `:` (at most 251 bytes) by itself, as the
  rule before it did, and any other by its hash, so a minted name never holds an escape;
- refusals (empty, `?`, `#`, userinfo, `//`, dot segments, U+FFFD, a trailing-slash member) and
  origins (`HTTPS://Host:443/p` equals `/p` on that home; an IDN host; `[::1]:8443`);
- `%+f` reads as `%`, `+`, `f` (red if `from_str_radix` returns); `fuzz/fuzz_targets/dav_href.rs`.

**Questions the design had to answer.**
- *Is writing `%2B` for `+` safe?* Yes on the three (probe); `%2B` is the portable form, and a
  literal `+` is the one a form-decoding server turns into a space.
- *`@ : ( )` literal in requests, collection paths included?* Accepted by all three; `:` cannot
  be a scheme because ids start with `/` or `https://`.
- *Raw non-ASCII, a stray `%`?* Read as bytes and a literal `%`, written as `%XX` and `%25`, so
  the request is ASCII and never the `400` Nextcloud gives.
- *Yahoo's `%2540`?* It reads to `uid%40x` and writes back `uid%2540x`: the id is the listed form
  and the retry on `400` still reaches the resource. Canonicalisation cannot repair it, since a
  correct server lists a name that truly holds `%40` the same way. See the phasing.
- *Two resources a strict server tells apart?* `%2B` and `+` would merge into one id. No such
  server is known; a snapshot that lists two raw hrefs of one id keeps the first (a test).

### The type and the context

```rust
pub struct DavHref(Box<str>);                 // always canonical; Eq, Hash, Ord, Display
#[derive(Clone)] pub struct HrefContext { /* home origin: Option<Arc<str>> */ }
impl DavHref {
    pub fn collection(raw: &str, cx: &HrefContext) -> Result<Self, DavHrefError>;
    pub fn member(raw: &str, cx: &HrefContext) -> Result<Self, DavHrefError>;
    pub fn mint(collection: &DavHref, uid: &[u8], ext: &str) -> Self;
    pub fn is_inside(&self, collection: &DavHref) -> bool;
    pub fn respell(stored: &str) -> Result<String, DavHrefError>;  // the re-key function, no cx
}
```

`DavHref` is a construction-time guarantee, not a new id: `EventId` and its siblings stay the
generic `object_id!` newtypes, so Graph and Google are untouched and hosts keep comparing strings.
`RekeyIds` lists the DAV id fields of every persisted type that holds them (`Event`,
`ContactCard`, `Person` with its `PersonSourceId`s, the calendar and contact write requests, the
two DAV sync scopes). A closure given to it must leave an id it does not recognise unchanged
(`respell_ids` does), because a `Person` names contacts of several providers.

Left out on purpose, because the engine never persists them: `SharedAccount.handle` (a host
stores the handle itself and re-keys it), the import receipts' `key`, `ContactWriteReceipt`,
`CalendarReach` and the calendar sync report's `Vec<CalendarId>`, and the outbox's
`PendingOutcome` (the store records its state, not the key it carries). None derives `Serialize`.

**The context does not depend on discovery order.** The home origin is the origin of the home the
connection bound to, fixed once when `connect` ends (`over_home`, after `settle_on`) and carried
as an immutable value. The configured `base_url` plays no part; a redirect-then-settle (an
iCloud-style shard) gives the ids of a direct connect, and a test runs both. Own-home ids are
paths, so they survive a base-URL change or a shard move. A shared account is bound to its own
home and has its own context. An absolute foreign-host id keeps its host; if that host later
becomes the home origin, the next snapshot replaces the row. `HrefContext` is cheap and holds no
shared state, so a store-less host builds one per request.

### Where it is applied

- **Out.** The multistatus parser yields `DavHref`s, resolved against the request that returned
  them. `path_key`, `same_path`, the string `is_inside` and `same_resource` are deleted. The
  collection's own entry, multiget slots, page merge, `without_listed`, the principal comparison
  and the owner cache compare `DavHref`.
- **In.** Every write and sync method that takes an id canonicalises it first, imports'
  collection ids included. Liberal in, canonical out.
- **Requests.** `DavExecutor::send` and `send_write` (crate-private) take `Target::Href(&DavHref)`
  or `Target::Issued(&str)`; `Issued` is for what a server handed over to follow once and never
  store (discovery, redirects, the principal). A multiget body's `<href>`s are the one exception: each member is asked for in the spelling the
  listing gave it (once), because a server that matches them by exact string would `404` an object
  it has just listed and a snapshot would tombstone it; the answers are keyed canonically. The
  Yahoo retry on `400` (`single_encoded`) acts on the wire target only.
- **Enforcement.** Inside `provider-caldav` each DAV id has its own crate-private wrapper
  (`DavEventId`, `DavContactId`, `DavCalendarId`, `DavAddressBookId`, `DavCollection`), whose only
  constructor is `From<DavHref>`; it converts to the public `EventId` and siblings at the trait
  boundary. A grep script, `scripts/ci/check-dav-id-construction.sh`, is the second net: it fails
  on `EventId::try_from`, `ContactId::try_from`, `CalendarId::try_from`,
  `AddressBookId::try_from`, `DavCollectionId::new` and `ProviderKey::new(` in
  `provider-caldav/src`, exempting test modules and the fuzz and iMIP literals. A contract test
  wraps the replay executor and asserts that every id an adapter method returns and every request
  target satisfies `respell(x) == x`.
- **A refused member** (a listed href that does not parse) is not stored, and stays in `present`
  under its **verbatim** href so a stored row is kept. It is an explicit carve-out from
  `respell(k) == k`: `RekeyIds::respell_ids` leaves such a key untouched, the contract test
  excludes it. The engine has no logging facility, so nothing is logged: a refused member is
  observable through the result alone (it is in `present` and in no object).

### The cursor epoch

`sync_events` and `sync_contacts` return `dav1:<inner>`, where `<inner>` is today's cursor (the
server token, or `ctag:<tag>`, `ctag_sync.rs`). On the way in `unwrap_epoch` runs **first**,
before `is_ctag_cursor` and the CTag equality test, which then see the inner form; a cursor
without the prefix is no cursor, so the pass is a snapshot (contacts: `cursor_recovered: true`).
The inner token goes to the server bare. A later change to the rule bumps the number.

**Every DAV scope takes one healing snapshot after the upgrade.** The store migration rewrites
keys but never writes the prefix, so the first sync of each collection is a full snapshot. It is
unwindowed (`sync_events` ignores its window), tombstones the ghost rows the old bug left, and
replaces ids stored verbatim as absolute URLs. A truncation it cannot continue
(`CalDavError::Incomplete`) fails the pass: nothing is applied, the cursor is unchanged, the next
pass retries (a test with an epoch-less cursor and an uncontinuable first page). That is also what
a first sync of such a collection does.

**Downgrade.** A migrated store has a newer `user_version` and an older engine refuses it
(`migrations.rs`), so the way back is the backup. A host with its own cursor that sent
`dav1:<token>` to an older engine gets a snapshot from every probed server (above).

### A `404` to a keyed write is verified

Today a `DELETE` answering `404` or `410` is success (`write.rs`, `carddav.rs`). With canonical
requests, a server that refused the spelling would let a delete "succeed" and the object return,
and a transfer host would count it done. So, for a `DELETE` or a guarded `PUT` (patch, put, rsvp)
that answers `404` or `410` to target `T`:

1. **Ask for the member, not the collection.** A Depth 0 `PROPFIND` for its ETag, in a ladder of
   spellings of `T`: as sent, lower-case hex, sub-delimiters literal, fully encoded (repeats
   dropped). Nothing is listed and nothing is cached: a server may cut a Depth 1 listing short
   with no way to continue (Stalwart at 2,000), and a retried `DELETE` whose answer was lost must
   not become a permanent error on a big collection.
2. **Every rung answers `404` or `410`:** gone; the first `404` stands. A `400` to a rung past
   the first, and a `207` that names nothing or only names the member not found, count as `404`
   (success for a delete; the usual answer for a guarded write).
3. **A rung answers `207`:** the server did not take the spelling. Only a write that **carried a
   guard** is re-sent, once, to the spelling that answered, and only when the ETag it answered is
   **the one the caller's `If-Match` carries** (compared as opaque tags); the re-send carries that
   ETag, so the caller's guard is never weakened. A different ETag means the object changed since
   the caller read it: the answer is the `412` an `If-Match` mismatch gives (class Conflict) and
   nothing is re-sent. A schedule-tag guard cannot be compared with an ETag, so it goes to that
   spelling as it is, for the server to hold. The engine has no logging facility, so a re-send is
   observable only through the result. An **unguarded** write that meets a member that is there is
   an error (`412`), never a re-send: that closes the race where another client recreated the
   object.
4. **Any other answer** (a `5xx`, a throttle, a refusal, a `200` that is no multistatus) is an
   error, and so is a re-send that also `404`s.

Cost: up to four `PROPFIND`s, only after a `404`/`410`, the member's own and never the
collection's. A server seen to need it gets a `spec-deviations.md` row by hand; there is no new
public code or channel. A **read** that answers `404` or `400` to a canonical target is retried at
most twice, in the strict spelling (unreserved literal only) and the literal one (sub-delims
literal); a read has no effect, so the ladder hides nothing.

Tests (red first, each by reverting the named step): each rung that answers is re-sent to, with
the caller's ETag (revert step 3: the delete reports success without it; revert: the ladder stops
at the first rung); every rung `404` is `Ok` with no re-send and no Depth 1 request; a `500`,
`429`, `403` or non-`207` lookup is an error (revert step 1); a different ETag is a `412` with no
re-send (revert: the re-send takes the lookup's ETag); an unguarded write over a member that is
there errors; nothing is remembered between writes; a contact without a UID is found by its href;
reads: `404` then `200` in the strict spelling, and all `404`. A **live test** behind a test-only
TCP proxy that `404`s any path not byte-identical to the spelling the server lists exercises
steps 1 to 4 against a real server. It proves the mechanism, **not that any real server refuses a
spelling**.

### Why this set, and the alternatives

| Literal set | Stored ids that change | Request risk |
|---|---|---|
| **Unreserved + `@ : ( )`, upper hex (chosen)** | Stalwart: every id (collection `%40`) and names with `+ = ! $ & ' * , ;`. SabreDAV, Nextcloud: names with a hex letter in an escape. Minted ids: none. | None known: accepted in four spellings on three servers. |
| Unreserved only (RFC 3986 §6.2.2) | Every name with `@ : ( )` on all three (email-like `UID`s), every minted id. | None. |
| Stalwart's set (all `pchar`) | SabreDAV, Nextcloud: every sub-delim and hex letter. | A literal `+ & '` meets XML escaping and form decoding. |

SabreDAV and Nextcloud list exactly the chosen set, so the engine adopts the spelling of the two
servers that agree and upper-cases the hex (RFC 3986 §2.1). The collection segment follows the
same rule; Stalwart accepts a literal `@` there (probe).

| Alternative | Why it loses |
|---|---|
| **A. Canonical at the adapter boundary (chosen)**, with `DavHref` as the guarantee. This includes the variant newtype whose `Eq`/`Hash` is canonical but keeps the server's spelling. | Needs one re-key. The variant exists only in memory: ids are persisted as strings (a store key, a host's own record, a store-less host's next request), so after a restart the second spelling is a second row. |
| B. Ask the server after each write | One request per write, and only the writer's id; a delta, a CTag listing and a holder still disagree. A live cross-check, not the mechanism. |
| C. A compare helper (`path_key`) | Cannot reach a host's `HashMap` or SQL `=`. It is the bug. |
| D. Canonical names, collection prefix as listed | Two spellings of one calendar from two discovery routes. |
| E. Learn each server's spelling | An id depends on who served it; a transfer between two servers sees two rules. |
| F. Opaque ids (base64url or a hash of the href) | The canonical form is still needed to make the token; a hash needs a map. Route safety is a host rule: encode the whole id (`encodeURIComponent`, `%` included) or use base64url; never split or half-decode it. |

## Store migration

One `Migration::filled` step in `store-sqlite` (`migrations.rs`), after the current last. It uses
`DavHref::respell` only, so it needs no connection. It rewrites keys and pending ops so queued
writes keep their objects; **it never writes `dav1:`**, so the first sync of each collection is
the healing snapshot above.

**Which rows.** DAV is recognised by the scope key, the JSON of a `SyncScope` (`convert.rs`):
`DavCollection{collection}` and `CardDavAddressBook{address_book}` have their id fields
canonicalised; `DavCollectionList` and `CardDavAddressBookList` hold collections as objects; any
other scope is untouched. The scope keys of `sync_scope` and `contact_source_availability` are
read once and each is mapped to its canonical key (`dav_rekey::plan`). The **DAV accounts** are the accounts of those scopes; **an account has one provider
kind**, so every `(account, id)` table is rewritten for a DAV account and left alone otherwise.

| Tables | Columns | Rule |
|---|---|---|
| `sync_scope`, `contact_source_availability` | `scope_key` | `dav_scope` |
| `object`, `fts_doc`, `event_index`, `event_participant`, `embedding`, `membership`, `event_occurrence` | `scope_key`, `provider_key` or `event` | `dav_scope`; `respell` where the scope is DAV |
| `membership` | `value` where `kind = 'calendar'` | `respell` |
| `contact_photo`, `person_source` | `(account, contact)` | `respell` for a DAV account |
| `mail_index`, `mail_address`, `message`, `msgid_ref`, `message_source`, `message_body`, `server_keywords`, `source_attachment`, `recipient_*` | mail | untouched (asserted) |
| `pending_op` | `resource_key` | the `contact:<id>` and `contact-create:<book>` prefixes; `event:<uid>`, `mail:`, `draft:` hold no href |
| `pending_op` | `idempotency_key`, `depends_on` | untouched: caller-minted tokens. **A host must not derive an idempotency key from an href**, or the migration would leave it naming nothing |
| `pending_op_payload`, `object.payload`, **`person.payload`** (`Person.sources`) | JSON | typed rewrite, below |
| `sync_scope` | `collection_tag` | cleared. The store keeps no map keyed by `CalendarId`: a collection's tag sits beside its cursor, and a listing whose tag equals it skips the sync, so without this the healing snapshot would wait for the calendar to change |

**Payloads are rewritten by type.** The trait `RekeyIds` in `engine-core` lists the id fields
once: `Event` (`id`, `calendars`), `ContactCard` (`id`, `address_books`), `Person` and
`PersonSource` (every `PersonSourceId`), the two DAV sync scopes, and the targets inside each DAV
request type (`EventDraft`, `EventWrite`, `EventEdit`, `EventRsvp`, `EventDeletion`,
`ContactDraft`, a bare `ContactId` for a delete). The step reads `pending_op.kind`, deserialises
as that kind's request, rekeys, writes back; the match over `PendingOpKind` has no wildcard arm. A
`NULL` kind is left alone. A **sentinel-id test** per type builds a value with a distinguishable
id in each field, serialises it, runs the rewrite, and asserts each id changed and nothing else
did; the impls destructure their structs exhaustively where the type is small, so adding a field
fails to compile until someone classifies it.

**Collisions** (a write's receipt row and a listing's row for one object) keep the row with a
listing's body and ETag (a collection: its ETag), then the later `updated`, then the one already
under the canonical key, then the smaller old key, and delete the other with its derived rows.
A row under the canonical key of a scope that has no scope row takes part too. The listing's body
stays, but a dropped receipt that was updated after it brings its ETag: the receipt's is the one
the server holds now, and a guarded write on the older one would send a stale `If-Match` until
the snapshot.
Two scopes that meet keep the one with a cursor, then the higher fencing token, and the token never goes
down; two photos, the one that is no recorded absence, then the later fetch; rows of other
tables, the one already canonical. A
**pending op that named the dropped row** is re-pointed to the survivor in the same transaction
(its payload and `resource_key` are rewritten to the survivor's canonical id), so no op is left
naming a deleted key.

**Introspection test.** Open a fresh database; walk `sqlite_master` and `pragma_table_info`.
Every column named `scope_key`, `provider_key`, `*_key`, `contact`, `event`, `calendar`, `value`
or `resource` on any real table must be in the migration's list or an allowlist with a stated
reason (`mail`, `caller-minted`); a new table or column fails until someone decides.

**Upgrade and pending-op tests** run on **recorded bytes**: a store file written by the current
engine through its own API (`store-sqlite/tests/fixtures`, which says how it was made), not an
older engine as a dependency. A
second test per kind (patch, delete, create then edit) with the op queued and unclaimed asserts:
after the step the op's base id, the `object` key and the op agree and are canonical; the op
drains against the canonical target; the healing snapshot upserts the same key, so the row and
the op laid over it are the same before the step, after it and after the pass. The create-then-
edit chain holds because the create's receipt id is minted, hence canonical. The listing's
duplicate row merges into the minted key. Every DAV key satisfies `respell(k) == k` (refused
members aside), non-DAV rows are byte-identical, and a second run changes nothing. Red first:
revert the payload rewrite and the patch drain misses its base row; revert the `resource_key`
rewrite and the contact chain fails.

## Incremental sync: what no other section says

- A write then a delta in the server's spelling, a `404` entry in any spelling, a report listing a
  member both removed and present (`STALWART-12`, now compared as `DavHref`), a CTag listing, a
  multiget filling a bodiless member (slots by `DavHref`, each member requested once, Stalwart's
  repeated answers landing in one slot) and truncated-page merge all reduce to one key, because
  the parser canonicalises every `<href>` once, against the request that returned it.
- Probed: the `404` entry carries the server's listing spelling on all three whichever spelling
  the `DELETE` used.
- An old-engine store that is not migrated meets a cursor without `dav1:`, so the snapshot
  tombstones every non-canonical row in one apply: no ghost survives.
- The sync token is never rewritten.

## Test plan: what has no other home

Offline fixtures live in `provider-caldav/tests/fixtures/spelling/`, scrubbed from the probes
(harness accounts, `example.com` for the cloud ones): one set each for Stalwart, SabreDAV,
Nextcloud and Fastmail, calendar and address book, and for iCloud's and Google's calendars with
the multiget that fills their bodiless sync, for the six names above; iCloud's address book (a raw
`&`) and Yahoo's (raw names, a multiget refused over a stray `%`) beside them. Each test names the
change it reverts:
- every server's snapshot gives the canonical id, and a create of the same `UID` names it by its
  hash (revert: canonicalising a listed id, or the mint rule);
- a delta `404` in listing spelling removes exactly the stored row (revert: the removal path);
- `dav1:ctag:x` takes the CTag path, `ctag:x` alone a snapshot (revert: the strip order);
- redirect-then-settle gives a direct connect's ids (revert: elision against `base_url`);
- an old-spelling id given to `patch`, `delete` or `rsvp` is sent canonical; a principal and an
  owner-cache hit across two spellings;
- a refused member is kept in `present`, absent from objects;
- an iCloud-shaped `https://p01-caldav.example.net:443/...` collection stays absolute with the
  port dropped; raw `é`, `%zz` and a stray `%` give canonical ids;
- Yahoo `%2540` fixture: the id is the listed form and the `400` retry still sends `%40`;
- an `&` a server did not escape is read as sent, iCloud's listing included (revert: the pre-pass
  in `dav_ampersand.rs`);
- a multiget names a member listed under an invalid URI canonically (revert: `wire_spelling`).

**Live, `provider-caldav/tests/live_href_spelling.rs`** (Stalwart, SabreDAV, Nextcloud, calendars
and address books; iCloud's calendars and Fastmail's calendars and address books, from
`HREF_*`), for each name, written by another client canonically, and three `UID`s the adapter
creates under a hash name (a long one, one with `/`, one with sub-delims):
1. the id is canonical and a snapshot lists it once, in the spelling that server lists; a create's
   receipt id is that id;
2. change it through a raw client in another spelling with `If-Match`; the delta's `changed`
   holds the receipt's id, `removed` is empty, one store row; patch with the delta's ETag
   succeeds;
3. the CTag path called directly, **on Nextcloud too**: same id, same row;
4. give the adapter the pre-canonical spelling the server listed: `patch` and `delete` succeed;
5. **seed in an old spelling, delete by another client in a third**: the delta's `404` removes the
   row;
6. **Stalwart's repeated multiget member**: a proxy strips `calendar-data` so `fill_bodies`
   multigets; one member results;
7. the collection requested as `%40` and as `@`;
8. **the epoch path against a real server**: a pre-epoch cursor taken from a raw `sync-collection`
   gives a snapshot with canonical ids;
9. a cross-server transfer of `+ = ! $` names, run twice by a transfer host: zero copied the
   second time, zero missing, ids equal per UID (that host's own test, against these servers);
10. the strict-spelling proxy test above.

Each server's step 1 also asserts the spelling it expects (Stalwart literal, SabreDAV and Nextcloud
lower-case, Fastmail and iCloud as PENDING-4) so a server that changes it fails loudly. The
Nextcloud harness removes a calendar only softly, so the tests delete their objects, not their
collection. Steps 6 and 10 stand a proxy in front of the server and run on the harnesses only.
Google's calendar is not driven live (the test empties its collection, and Google makes none to
spare); its probe and fixtures cover it. The live run found FASTMAIL-1: a card's `UID` holding `,`
or `;` is now written as a URI in 4.0, in a write and in a patch.

**Unproven:** Radicale, Cyrus, Zimbra, and Yahoo's and Google's write paths beyond spelling (Yahoo
names an event by its `UID`, lists a window of time and numbers new calendars; Google names a card
itself and replaces its `UID`), which a change of their own covers. Ids are canonical there
(computed, not asked), and a minted name holds no escape, so it has the spelling every server
lists. For another server's name on a server that refuses the canonical spelling, reads find the
object by the ladder and writes by the verified `404`; nothing is lost, duplicated or reported
done that is not.

## Phasing and docs

**Doc fixes, with the code they describe.** `href.rs` (`resource_name`: its account of how
servers list names is wrong, since Stalwart lists every sub-delim literal whatever was sent and
SabreDAV and Nextcloud lower-case the hex), `provider.rs`, `contact_import.rs`, `carddav_ops.rs`,
`multiget.rs`, `shared.rs`, and `caldav.md` (the id promise and the identity section: identity is
the canonical href, said once).

**`spec-deviations.md`, "Permitted, and easy to get wrong".** Stalwart (sub-delims literal and the
account `@` as `%40`; a multiget answered once per requested href; a full snapshot to an unknown
sync-token), SabreDAV and Nextcloud (lower-case hex; `%2F` in a name `404`; SabreDAV drops a raw
non-ASCII request line; Nextcloud `400`s a stray `%`); Fastmail, iCloud and Google (PENDING-4).
Departures: ICLOUD-1, GOOGLE-3, YAHOO-16, FASTMAIL-1. **Yahoo's CalDAV** (`YAHOO-7`, `YAHOO-8`: the
id is the listed `%2540` form, the retry reaches the resource, and a write's minted id differs from
the listing's) was probed live; what it does beyond spelling is a change of its own. The rows land
with the adapter change that copes with each, with ids assigned at merge time.

**One engine PR** (squash-merged repository), commits in order: (1) this note; (2) `engine-core`:
`DavHref`, `HrefContext`, `RekeyIds`, tests, fuzz target; (3) the `store-sqlite` migration and its
tests, which need only `respell`, so the store is ready before any adapter emits a canonical id;
(4) `provider-caldav`: wrappers, parser, `Target`, cursor epoch, verified `404`, ladder, grep
script, fixtures, doc fixes and deviation rows; (5) live tests. The engine gate runs once, at the
end.

**Then, in parallel:** each host re-pins and re-keys what it persists in the same release as the
pin. (A minted name holds no escape from the start, so a `UID` with `/` is named by its hash:
`%2F` is `404` on SabreDAV and Nextcloud. An id already listed under an escape is unaffected, and
an import finds an earlier copy by its `UID`.)

## Decisions

1. Stalwart's re-key is total, with no exception: one spelling everywhere (alternative D avoids
   it and brings back two spellings of one calendar). Accepted by the owner.
2. Yahoo, Google, iCloud and Fastmail were probed live (December 2026). Their spelling is covered
   here; Yahoo's and Google's other write behaviour is a change of its own.
3. The first sighting on Radicale, Cyrus or Zimbra is unknown; the verified `404` and the read
   ladder make a refusal visible and safe there.
4. A minted name holds no escape: three cloud servers strand an object over one.
