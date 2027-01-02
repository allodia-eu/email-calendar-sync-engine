# Store and Sync Concurrency Contract

This document fixes the concurrency, transaction, and lease semantics of the
`Store` trait and the sync/outbox workers that drive it. `north-star.md` states
the Store Contract guarantees at a high level; this document is the
authoritative source for the trait signature and its concurrency model. Read it
before working in `engine-store`, `store-sqlite`, or `engine-sync`.

## Scope

Covered here: what a sync scope is, how writers are serialised, what commits
atomically, and how the outbox claims and resolves work.

Out of scope (owned elsewhere): object identity and membership
(`modeling.md`), provider cursor formats and capability detection
(`providers.md`), and the search/index data model (`north-star.md` Search
Contract). This document only constrains *when and under what lock* those land.

What it does **not** constrain is what any of it costs. The suite's mailboxes hold
single digits of messages, where a full scan and an indexed seek measure the same.
Before changing a read path, an apply, or the derivation pass, take a baseline against a
mailbox that can tell them apart: `cargo bench -p mailbox-fixture` (`rust.md` →
"Measuring at scale").

## Principles

- **At most one effective writer per scope, and per in-flight op, at a time.**
  Enforced by store-issued fencing tokens checked inside the write
  transaction — never by trusting a worker to behave.
- **Every durable state transition is lease-gated and atomic.** Provider data,
  derived search/occurrence rows, the next cursor, reconciliations, and
  tombstones for one scope commit together or not at all.
- **The store is mechanical.** It performs no normalization, text extraction, or
  recurrence expansion. All such work is done by pure `engine-core` /
  `engine-recurrence` functions *before* the store call; the store writes the
  result. (Occurrence expansion is `engine_recurrence::expand`; text/structured
  projection is `engine_core::search_index`.)

  **One exception, and it is the only one: the derived thread id** (`threading.md`). It is a
  function of the incoming object *and* of what is already stored across every scope of the
  account, so it cannot be precomputed: reading the components, releasing, then writing leaves a
  window in which a concurrent scope of the same account merges into the same component, and the
  per-scope sync lease cannot fence that. The apply's transaction can. Every backend therefore
  implements the same incremental rule, and the shared contract suite is what holds them to one
  answer.
- `engine-core` stays I/O-free and async-free. Async and I/O live only in store
  implementations and provider crates.

## One writer, a pool of readers

WAL admits one writer and many readers at once, so a store that funnels both
through a single connection makes a committing sync block the list read a user is
waiting on. `store-sqlite` therefore opens a writer plus a small pool of readers
for a file database (`pool.rs`), and each call site picks: transactions and
pragmas take `call`, everything else takes `read`.

Three things hold that split honest, and each is load-bearing:

- **Readers are `query_only`.** A write handed to `read` fails outright rather
  than quietly taking a reader's lock and serializing again. Routing is a
  judgement per call site; a judgement nothing checks is one that drifts.
- **The contract suite runs on disk as well as in memory.** An in-memory database
  is a single connection — one connection *is* the database, so a second would be
  a different, empty one — which means `:memory:` alone exercises no routing at
  all.
- **Every statement goes through `sql::execute` / `query_opt` / `query_all`**, so
  it is compiled once per connection instead of on every call. The point queries
  behind a windowed read and the upserts behind a sync page are the same dozen
  statements run thousands of times, and re-parsing them was most of what they
  cost.

An index is part of the query that uses it. Adding one without the read that plans
through it is write cost for no read benefit, and no test can tell the difference —
a list read returns the same rows scanned or seeked. Assert the plan
(`EXPLAIN QUERY PLAN`) when you add an index, and add it in the same change as its
reader. Where the planner's choice decides whether a read costs the page or the
mailbox, **name the index** (`INDEXED BY`) rather than hoping: SQLite plans this schema
unanalysed, and the failure mode is a correct answer arrived at by sorting everything.

## The mail list is a table, not a scan

`message` holds one row per stored mail object carrying exactly what a list row, a sort,
a conversation group and a date filter need — `(account, scope_key, provider_key)`,
`thread_id`, `message_id`, `date_utc`, the `flags` bitfield, `has_attachment`, the sender's
`importance` (its RFC 2156 token), and the
row's visible text (`from_name`, `from_addr`, `subject`, `preview`). `object.payload`
stays the canonical normalized record and is off the list path entirely: opening a
message reads it, showing a message in a list does not.

`StoreRead::list_mail(accounts, selector, limit)` is that read, and the only one a
mailbox list is built from. Five selectors, one projection:

- `Newest` — one ordered statement over every account named. **A unified inbox is a
  predicate, not a loop with a merge above it**: the ordering across accounts is the
  backend's, so two accounts cannot be interleaved differently by two callers.
- `FiledIn(&[(AccountId, MailboxId)], after)` — the newest rows filed in any named mailbox, each
  matched within **its own account** (a mailbox id is the account's own), a message in several of
  them once: **a folder's list, and a unified inbox**. Its order is `MailPlace`'s, date, account,
  key, all descending, so a tie between two scopes of one account breaks on the key where `Newest`
  breaks it on the scope. A row therefore names its own place, and `after` starts the read below
  one, whether or not that message is still stored. A message held in two scopes (a move that
  only one folder's sync has seen) is listed once; the copy kept may name its old folder until the
  next sync. The SQLite read walks the partial index
  `membership_mailbox_date (value, scope_key, date_utc, provider_key) WHERE kind = 'mailbox'`
  newest-first, key-only and covering, one seek per mailbox and account scope; the walks are merged,
  de-duplicated on `(date, account, key)` and cut at `limit`, and only then are the survivors
  projected. No sort, and it costs the rows returned, not the folder, the account or how far down
  `after` is.
  The index needs the message's date on the junction row, `membership.date_utc` (v24), a copy of
  `message.date_utc` that **triggers** keep (a membership insert, a message insert, and a change of
  its date), so no write path has to remember it. `Engine::mailbox_window` and
  `Engine::mailbox_page` are the facade.
- `Mailbox { mailbox, since, until }` — one mailbox over a span of time.
- `Threads(&[ThreadId])` and `Keys(&[ProviderKey])` — targeted seeks, one cached
  statement per value, against `message_account_thread` / `message_account_key`.

**A list on screen is `StoreRead::list_mail_page`** (`Engine::mail_list_page`): a page of entries
below a `MailPlace`, and whether more follow. `MailListGrouping` says what an entry is, a message or
a conversation, and nothing else differs. An entry stands at its newest message *filed in the
folders listed*, so a reply in Sent does not move a conversation. The rule is written once, in
`engine_store::MailListReader`, over the backend's own reads (`MailListSource`): walk `FiledIn` below
the place, read each conversation met once by `Threads`, and list it when the walk reaches the place
it stands at, which is never for one that stands at or above the start. It adds no SQL and no index. A
page does not read the pages before it, but it does walk past the older members of conversations that
stand higher up. SQLite runs it in one read transaction, the queue included, so a commit between two
statements can neither hide a conversation nor show a message that was moved away.

**The list hides what the queue takes out of it.** A message whose removal `list_mail_edits` lists is
left out of the folder it leaves (`removal.rs`, `Removals::hide`), so an entry stands at its newest
message that is not hidden, and has no place without one. Nothing else decides when a removal is over.
Which folders one write takes its message out of is `MailRemoval::takes_out_of` in
`engine-provider`, the only place that says so. It depends on whether the account files by label,
which `SyncScope::files_by_label` tells from the stored scopes: the store holds no provider, and a
queued write needs none to be shown offline. The mailboxes' roles and kinds come from the stored
list. Where it is not known what a server does with a mailbox, the message is hidden until the sync.
An adapter that sends something else for a move, a report or a delete changes that function with it;
`provider-google` tests its moves against it.

In a list of several folders of one account, a message moved from one to another is left out until a
sync has stored it in the second. `mailbox_page`, `mailbox_window` and `mail_by_keys` hide nothing.

`StoreRead::list_mail_changes` answers for changed keys, by the same rules. A tombstone deletes the
message's row and its thread with it, so a removed key names no conversation: it comes back in `gone`,
as a hidden one does, and the caller finds the conversation through the members that are left. The next
page starts after the last *page's* end: a changed entry that stands below it is left out until its
page is read, or the pages between would be skipped.

Order is `date_utc DESC` with undated mail last, ties broken on the row's own identity
so the window a `LIMIT` cuts is the same on every read of an unchanged store — a host
reconciling by row id must not see movement a data change did not cause.

**A row's date is the message's arrival, and the store sees to it that there is one.** The server
gives it (`received_at`). Where it gave none, or none that can be read, the message arrived when
this device first stored it. The `Date` header never stands in: it is the sender's word, and one
years ahead would lead every list and pass for the newest mail a host has seen.

- **The store stamps it, in the upsert**, from its own `Clock`, so every provider and every host
  gets one rule: `project_message` leaves `date_utc` empty, and the row takes the server's
  arrival, else the date it already has, else the stamp. A delta, a re-snapshot, a restart or a
  state change therefore leaves it where it is, and an arrival the server does give later
  replaces it.
- **The stamp is when the pass began reading the server** (`ApplyBatch::observed_from`), not when
  the page was committed. Mail the server takes in while a pass runs is read by the next one, and a
  host that remembers the newest arrival it has seen must not find that mail older than the stamp.
  All the messages one pass dates get the same instant, and among them the list falls back on the
  provider key as text, which is not the order they were filed in (an IMAP key ends in an unpadded
  UID, so 10 sorts before 9).
- **The clocks have to agree.** A device clock that runs ahead dates the message ahead of the
  server's mail by as much; one that runs behind puts it below mail that came before it, and a host
  that announces what is newer than the newest it has seen says nothing of it.
- **A widening's mail is older than what was held.** The server listed it before the depth the store
  covered, so a message a widening stores for the first time is dated the last second before that
  depth (`Widening::latest_arrival`, `DerivedWrite::arrived_by`), for the mailbox held furthest back
  among those it is filed in. As new mail, a band on a server whose arrivals nobody can read would
  lead the list whole. The bound is the orchestrator's, for a band (IMAP, JMAP) and for the default
  reopen (Graph, Gmail) alike; a reopen lists the held mail again, which keeps its date. A reopen
  that was interrupted goes on in the next pass's **first** stream, from its own cursor, so that
  stream is dated and reported as the widening's too. Mail that arrives while a reopen runs, and
  whose arrival cannot be read, gets the bound as well: nothing tells it from the older mail.
- **A date in the future comes back when the message is written again.** What a pass read had arrived
  when it began, so a held date after that, with no arrival from the server, comes back to it in the
  same upsert. It is a `Date` header an older build let stand in, or a stamp from a clock that ran
  ahead. A delta does not write an unchanged message again, so until then the row keeps the date and
  leads the list, and a host that remembers the newest arrival it has seen must not take one far
  ahead of its clock for that. Opening a store does not repair it: a clock far behind at that moment
  would put every such message at one wrong instant for good. An arrival the **server** puts in the
  future stands.
- **Whose date it is, the payload says.** `MailContent` keeps `received_at` as the server gave it,
  so it is `null` there. A `Message` read back carries the row's date
  (`StoredState::arrived`), and a `SyncCommit` reports the same one (`StoreRead::mail_arrivals`,
  asked of the commit's own scope), so an opened message, its list row and a row spliced from a
  commit agree. The commit is durable before that read, so it is reported without those dates where
  the read fails. `Message::metadata` is for a message a provider returned: on one read back from a
  store it would hand this device's date to the target as the arrival.
- **It is this device's.** Two devices date one message by their own first sight of it, and a store
  that is wiped, or a scope that is forgotten, dates it anew. So does a move that gives the message
  a new key or files it under another folder's scope: to the store that is another message.
- A row an older build stored can hold a `Date` header's instant in the past, which stays until the
  server gives an arrival: when the message was first stored is not recorded. One with no date gets
  one when the message is next written whole, and sorts last until then.

A list **sorted or narrowed by the person reading it** is the one other list read:
`StoreRead::list_mail_ordered(scope, filter, order, limit)` and its count,
`StoreRead::count_mail(scope, filter)` (`list_order.rs`). The scope is a set of accounts or of
`(account, mailbox)` pairs, as for `Newest` and `FiledIn`; the filter is one of unread, flagged,
has an attachment, or addressed (`To`/`Cc`) to given addresses; the order is a key (date, sender,
subject, size, importance, flagged) and a direction. No ordering index can answer it, so the
**folder** is the cost, never the account: SQLite finds the folder's members through
`membership_lookup` (one seek per mailbox and account scope, `UNION`ed so a message in two of them
is one row), probes `message` by primary key, and sorts. A row with no value for the key comes
last in either direction, then the order is `list_mail`'s, so it stays total. The sort keys and
the unread and flagged rules are `engine-store`'s functions (`sender_sort_key`,
`subject_sort_key`, `importance_rank`, `MailFlags`), registered as SQL functions on every
connection, so the SQLite and in-memory stores rank by one definition. A sender or subject is
folded (NFKD, combining marks dropped, lowercased), and a subject loses RFC 5256's `Re:`, `Fw:`,
`Fwd:` prefixes. With no filter and newest first, `Engine::mail_list_ordered` is the newest-first
read at its own cost.

`flags` carries the four RFC 8621 system keywords a row's appearance depends on
(`$seen`, `$flagged`, `$draft`, `$answered`), because a sort or a filter must not pay a
join for them. Every keyword, system and user alike, still lands in `membership`, which
is what `keyword:` searches and where a set of arbitrary cardinality belongs.

## SyncScope

A scope is the unit of sync state, leasing, and serialization. Its granularity
is dictated by the protocol, and the three protocols disagree — so `SyncScope`
is an enum, not a single id:

- **JMAP:** state is **per account, per data type** (`Email/changes`,
  `Mailbox/changes`, `CalendarEvent/changes`, … each carry their own state
  string). There is no per-mailbox email state. Scope = `(account, JmapType)`.
- **IMAP:** email state is **per mailbox** (`UIDVALIDITY`, `UIDNEXT`, and
  `HIGHESTMODSEQ` under CONDSTORE). Scope = `(account, MailboxKey)`
  (`ImapMailbox`). The account's **folder list** is a separate per-account
  container scope, `ImapMailboxList{account}` — a `LIST` re-snapshots it each pass
  (no folder-list cursor), applied before the per-mailbox email it parents
  (`imap-smtp.md`).
- **CalDAV/CardDAV:** state is **per collection** (RFC 6578 sync-token, or
  CTag + per-resource ETags). Scope = `(account, CollectionKey)`
  (`DavCollection`). The account's **collection list** (calendar discovery) is a
  separate per-account container scope, `DavCollectionList{account}`
  — a `PROPFIND` of the home re-snapshots it each pass (no list cursor), applied
  before the per-collection members it parents (`caldav.md`), exactly as
  `ImapMailboxList` parents `ImapMailbox`. CardDAV has its own pair,
  `CardDavAddressBookList{account}` and `CardDavAddressBook{account, address_book}`,
  so a calendar scope and an address-book scope are never the same variant.
- **SMTP** is not a sync scope. It is an outbox transport only; the outbox is
  leased per account (see below).
- **Push (IMAP `IDLE`) is not a sync scope either.** A `Watch` session
  (`providers.md`, `imap-smtp.md`) only signals that a scope *may* have changed; the
  host responds by running that scope's normal sync, under the same lease and atomic
  apply as a poll. Push adds no lease semantics and writes nothing itself — it is a
  latency optimization over polling, and the scope sync stays the authoritative,
  idempotent reconciliation.

Consequences that the orchestrator must not paper over:

- **A scope's stored key is its JSON, and those bytes are pinned.** SQLite finds a cursor by
  them, so a renamed variant, a reordered or a new field makes every scope of that shape one the
  store has never seen, and its account is fetched again. `store-sqlite`'s `stored_scopes.rs`
  holds every shape an adapter constructs to recorded bytes; a change that must move a key is a
  migration that rewrites it, as v26 does for DAV hrefs.
- **Lease cardinality differs by provider.** A JMAP account syncs under a few
  coarse leases (one per type); an IMAP and a Graph account under many fine leases
  (one per mailbox/folder). Do not assume a fixed fan-out per account.
- **The fan-out is a store bound, and it is not the network bound.** `MAX_CONCURRENT_FOLDERS`
  caps how many folders contend for the single write connection. How many *requests* an
  account may have in flight is a different question with a different answer per server, and
  it is enforced where every request passes — `engine_http::RequestGate`, one per account
  (`http-throttling.md`). Conflating them breaks in both directions: an IMAP folder holds its
  own socket, so its ceiling is per connection, while every Graph folder shares the mailbox's.
- **A calendar provider serves every calendar of its account, and the engine owns the
  fan-out.** `CalendarSync::event_scope(account, calendar)` names the scope a calendar's events
  sync under: one per calendar where the event delta is per collection (CalDAV, Graph,
  Google), one shared by every calendar where it is account-wide (JMAP). `sync_calendar`
  syncs the calendar list, groups the listed calendars by scope, and syncs each scope once,
  concurrently and bounded (`MAX_CONCURRENT_EVENT_SCOPES`, a store bound like the folder
  one). Between the two, once the list is stored, the caller's observer hears
  `calendar_list_synced` with the stored list, so a host can draw the calendars before their
  events arrive. Each scope reports its own outcome, so one refused calendar never fails the others.
  An event scope no listed calendar answers any more is forgotten whole, as a vanished
  folder's is; an empty list judges nothing. A calendar that appears later seeds the window
  the account's other scopes already hold, never the narrower horizon a pass was handed.
- **A collection tag skips an unchanged collection.** Where the listing carries a marker for a
  collection's contents (`CollectionTag`: a DAV sync-token or CTag), the store records the
  one the listing showed **before** the fetch with the scope's cursor, in the same
  transaction (`ApplyBatch::collection_tag`). A pass whose listing shows the recorded tag
  skips the scope without a request; a tag read after the fetch could claim a change the pass
  never saw. A streaming page leaves the recorded tag alone, a cursor written without one
  clears it, and a forgotten scope loses it. A post-write reconcile records none, so the next
  pass reads the calendar's new tag rather than trusting the old one. Clearing a cursor (a
  `NORMALIZER_VERSION` change, another build's note, `clear_scope_cursor`) clears the tag with it:
  an unchanged tag says the server's contents have not moved, never that the stored projection is
  current.
- **Referential apply order.** Container scopes (mailboxes, calendars, address
  books) are applied before the member scopes that reference them (emails,
  events, contacts). Membership rows resolve against already-applied containers,
  and snapshot tombstoning of a container set precedes member tombstoning.
- The cursor inside `SyncState` is opaque and provider-specific. The engine
  never parses it; it only round-trips it through the store.

## Leases and fencing tokens

There is one serialization mechanism, not two: **a store-issued lease carrying a
monotonic fencing token; a write is admitted iff its token is still current for
the scope.** The fencing token *is* the compare-and-swap key — leasing and CAS
are one mechanism here, not alternatives.

- `claim_sync_scope` atomically acquires the lease and returns the current
  `SyncState`, so the planner sees a consistent `(lease, state)` pair with no
  load-then-claim race. `load_sync_state` is a lease-free read for diagnostics
  and UI only; never plan a write from it.
- Each claim bumps the scope's stored fencing generation. An older lease is now
  stale. `apply_sync_update` and `apply_maintenance` re-check the token **inside
  the transaction** and fail with `StaleLease` if it is not current.
- Leases have a TTL (host-tunable via the injected clock). This matters most on
  mobile: an app suspended mid-sync sails past its TTL, another worker re-claims
  and bumps the generation, and when the suspended worker resumes its apply is
  rejected as stale instead of corrupting state. Workers handle `StaleLease` by
  re-claiming and recomputing — never by retrying the stale write.
- Clearing a cursor (`reset_sync`, `clear_scope_cursor`) also bumps the generation and frees
  the lease. A host clears one to change what the next pass fetches, so the pass running under
  the old terms must not commit its cursor back over the clear. The mail stream ends a pass
  whose re-claim finds the cursor moved rather than starting it over under the window it
  began with, and one whose re-claim finds the scope held ends the same way, not as busy: the
  next pass takes the scope up.
- A pass can outlast its lease: a backfill paced under a server's quota runs for as long as the
  mailbox is large. Unrenewed, its lease lapses mid-pass, the next poll claims the scope, and the
  two passes fence each other out commit by commit. So the mail stream renews its lease every
  third of the TTL while it waits on its provider (`engine_sync::keep_alive`,
  `Store::renew_sync_scope_lease`), the same shape as the outbox's renewal below. The
  `SyncLease` handle keeps its claim-time expiry; only the stored lease moves, which is what lets
  `read_since` read the pass's start off the handle.
- `release_sync_scope` frees a scope before its TTL so a finished worker does not
  block the next sync for the full lease window.
- **The claim → fetch → apply → release cycle lives in exactly one place**:
  `engine_sync::run_scope`, parameterized by `ScopeSyncer`. Every scope — mailboxes,
  email, calendars, events, address books, contact cards — goes through it. This is
  the part that is easy to get subtly wrong (release on fetch failure so a leaked
  lease does not become a spurious `ScopeHeld`; re-claim rather than retry on
  `StaleLease`), so a scope with an extra requirement **extends the trait, it does not
  copy the loop**. The seams that exist for that: `ScopeSyncer::observations` (extra
  rows to write in the *same* transaction — email's recipient observations use it),
  `ScopeFetch::Halt`/`ScopeRun::Halted` (a fetch that declines to produce a batch —
  an unavailable contact source), and the `Meta` associated type (per-fetch
  information carried back to the caller, e.g. "the cursor was rebuilt"). Bookkeeping
  a specific scope needs *around* the loop (contact-source availability) belongs in a
  thin wrapper, not inside the driver.
- `abandon_sync_leases` is the explicit **process-startup recovery** primitive for
  a host that knows prior workers for the store are gone after abrupt termination.
  It clears held sync leases, preserves cursors and objects, and bumps each
  affected fencing token so an abandoned worker cannot later commit under its old
  lease. It is not an in-process contention workaround: a live `ScopeHeld` still
  means "retry after the current worker finishes."
- `recover_interrupted_ops` is the same primitive for the outbox, under the same contract:
  every op left `InFlight` is recovered as `interrupted_outcome` says, live lease or not,
  and its token is bumped. Every other outbox path recovers an attempt too, but only once its
  lease has lapsed, so this call saves the next process waiting out a dead process's lease.
  It also settles the waiting ops a newer one replaced ("An older op never undoes a newer one").
  What a recovery records is "The outbox" → "A write survives its process".

## The atomic apply

`apply_sync_update` commits exactly one transaction for one scope, gated by the
lease token. The transaction contains, all-or-nothing:

1. Normalized provider objects and their preserved raw payloads.
2. Membership rows.
3. Derived FTS rows (from extracted text) and structured-filter rows — the scalar
   index rows and the address/participant/membership junctions that back the
   non-text filters.
4. Derived `event_occurrence` rows within the current horizon.
5. The next `SyncState` (cursor).
6. Pending-op reconciliations.
7. Tombstones for snapshot reconciliation.
8. Recipient observations derived from everything the update says is now filed in a resolved
   Sent collection — whole messages **and** messages a `MailStateChange` moved there. The second
   half is how a message usually *becomes* sent: JMAP's `EmailSubmission/set` moves the existing
   draft with `onSuccessUpdateEmail` and Gmail's `drafts.send` adds `SENT` to the message the
   draft already had, so neither mints a new object and neither arrives as a `created`. A change
   carries filing and keywords but no envelope, so the recipients are read from the message's
   stored payload — and only for a change whose resulting filing actually reaches Sent, so an
   ordinary mark-read costs no read. A change with no filing at all (`mailboxes: None`) is
   skipped outright: that is a provider filing through identity, where the move arrives as a
   whole object anyway. Their `(account, source message, canonical email)` identity is
   committed with the message/cursor so replay cannot inflate counts.

Contact-card applies also advance a contact-source generation. Unified people
are rebuilt from a consistent generation and atomically replaced only when that
generation is still current; a raced rebuild retries. Provider source rows are
never coalesced. Stable `PersonId` assignment, merge aliases, split retention,
history suppression, and the one-time existing-message interaction backfill are
owned by `ContactStore`; `contacts.md` is authoritative.

Contact-photo metadata is stored by `(account, contact)` with its provider
fingerprint and content hash. Bytes use the content-addressed blob area;
fingerprint mismatch or a missing/corrupt blob is a cache miss.

Items 3–4 are **precomputed by pure engine code before the call** and carried in
the batch; the store does not compute them. This keeps the transaction short
(no expansion under lock) and the store logic-free. The batch is one struct so
the atomic set is self-documenting:

```rust
pub struct ApplyBatch<'a, T> {                  // T is the scope's SyncObject
    pub update: &'a SyncUpdate<T>,              // provider-normalized objects, raw, membership
    pub derived: &'a DerivedWrite,              // FTS + structured-filter + occurrence rows, pure engine fns
    pub reconcile: &'a [PendingReconciliation],
    pub next_state: Option<&'a SyncState>,      // Some => advance cursor; None => leave it (streaming page)
}
```

- **Cursor disposition.** `next_state` is `Some(state)` to advance the scope
  cursor on commit (the normal case; `ApplyBatch::new`), or `None` to apply the
  objects/derived rows but **leave the cursor unchanged** (`ApplyBatch::with_cursor`).
  The non-streaming whole-scope apply always advances. A **streaming** apply picks
  its disposition per chunk from the chunk's `PassMode` (see **Streaming sync**
  below): an *additive* chunk passes `Some(checkpoint)` so the cursor advances with
  every commit (resumable), while a *reconcile* chunk passes `None` until its final
  chunk, which carries the real `Some(cursor)` and tombstones. So the store
  primitive is unchanged; only which disposition the orchestrator picks per chunk is
  new. The contract suite's `streaming_page_keeps_cursor` locks the `with_cursor`
  primitive for every backend.

- **Delta vs snapshot.** `SyncUpdate` is either a delta or a bounded/full
  snapshot. A snapshot carries the complete current provider-id set for its
  scope; the store tombstones local rows in that scope absent from the set.
  `cannotCalculateChanges` (JMAP) and a UIDVALIDITY reset (IMAP) produce
  snapshots, not deltas.
- **Reconciliation is re-validated in the transaction.** Matching an incoming
  object to an outstanding send (by generated `Message-ID`) is planned off the
  transaction by reading pending ops, so there is a TOCTOU window. Inside the
  apply transaction the store re-checks that each `PendingReconciliation`
  references an op still in its expected pre-resolution state, recovering a dead attempt
  first: the planner read the op as the queue read shows it, as its recovery will leave it,
  so a stored `InFlight` under a lapsed lease would otherwise never match. On mismatch it
  **skips** that reconciliation and stores the incoming object normally;
  duplicate suppression then falls back to presentation-layer dedup
  (consistent with "UI/search dedup is presentation policy, not storage
  identity").
  `engine_sync`'s mail stream plans them (`sent_copies.rs`) for sends in
  `NeedsConfirmation` only, and only from a copy filed in a **Sent** mailbox, whole or moved
  there by a state change (JMAP and Gmail send by moving the draft). A draft saved to the
  server carries the same `Message-ID`, so a copy anywhere else proves nothing; a send still
  `InFlight` records its own outcome.
- **A copy the store already holds settles a send too.** The server can file the copy, and a
  push store it, while the send is still in flight; the send is parked a moment later, and no
  delta brings an unchanged copy again. So `sent_copies::settle_by_stored_copies` looks the
  waiting sends up among the 500 newest messages in Sent, when a send is parked (it then
  succeeds) and at the end of every mail pass, a targeted `refresh_folders` included. The walk
  reads the mailbox index from the newest message and stops, so its cost does not grow with the
  folder. While no send waits, a pass costs one read of the outstanding ops' rows
  (`StoreRead::list_unconfirmed_sends`, which reads no other op's payload) and nothing of the
  folder. **A copy older than those 500 is not found**: `message` has no index by `Message-ID`, so
  looking further would read the whole folder. The send then waits for the host's answer, as one
  whose server files no copy does.
- **A change is whole, partial, or a removal.** `SyncUpdate::Delta` carries all three:
  `changed` (whole objects), `patched` (partials), `removed`. A partial names the fields that
  moved and nothing else, so the store writes those columns and leaves the rest — including the
  normalized payload — alone. The partial form is per object type, `SyncObject::Patch`; it is
  `MailStateChange` for a message and the uninhabited `NoPatch` for everything else, so
  `Vec<NoPatch>` makes "a calendar pass carries no partials" a fact the compiler checks.

  A key present in both `changed` and `patched` is resolved **in favour of `changed`**, inside
  `with_patched`: a whole object is strictly more information, and an adapter fetches it after
  learning of the change, so it is the later word. Gmail's history API produces both for one id
  in a single page, so this is a real case. Resolving it centrally means no adapter has to
  remember to and no store has to guess.

  A snapshot has no partials by construction — it is the scope's whole current state.

  Both drivers reach those two conclusions from the *same* code. The whole-scope
  `drain_email` and the streaming mail pass each put a chunk's partials **into**
  the `SyncUpdate` (via `with_patched`) rather than carrying them beside it, so neither can
  drift from the other and so the update is a complete account of the pass. Carrying them
  alongside is how a message moved into Sent by a state change became invisible to the
  recipient observations, which read the update.

- **A partial destroys nothing it is silent about.** `None` in a partial means *not reported*,
  never *gone*, and every provider produces that silence: Gmail's history record and JMAP's
  `Email/changes` carry no revision token at all, IMAP's `FLAGS` row carries no `MODSEQ` unless
  it was asked for, and Graph's narrow `$select` cannot name `@odata.etag` (an OData annotation
  is not selectable) so it answers with one only because the service chooses to. A store that
  wrote the silence through would blank the token the next conditional write quotes — and a
  write that quotes nothing is unguarded last-writer-wins, which fails as lost data rather than
  as an error. `store-sqlite` expresses this as `COALESCE(?, column)`; a backend that cannot
  uses `RevisionTokens::or`, the same rule in Rust. A **whole object** is authoritative about
  every token and replaces them instead.

- **A partial for a key the store does not hold writes nothing — in every table.** The row
  write is an `UPDATE`, so it no-ops; the membership junction does *not* no-op on its own,
  because `DELETE`/`INSERT` there does not care whether the message exists. `store-sqlite` gates
  the membership writes on the `UPDATE`'s row count (SQLite counts every row an `UPDATE`
  matched, identical values included, so `0` really means absent); the reference store gates on
  the row being present. Without the gate, a windowed sync with an account-global delta (Gmail's
  history, JMAP's `Email/changes`) accrues orphan rows on every label change to mail older than
  the window — invisible to every read, since they all join through the `message` row, and never
  cleaned up.

- **A message is an immutable half and a mutable half, and they are stored apart.** The content
  never changes once the server holds it — editing a draft mints a *new* provider object on every
  protocol we speak (a JMAP `Email` is immutable; IMAP does APPEND + EXPUNGE and the UID changes),
  so that half can be written once and never reconciled. It is `MailContent`, and it is the
  normalized payload.

  Everything that moves *without* those bytes moving is `MailState`: keywords, a derived thread,
  and the revision tokens plus `last_modified` that bump when any of it changes. Its home is the
  `message` row and the `membership` junction. A payload carrying a copy could only ever be a copy
  that disagrees.

  **Adding a state axis is adding a field to `MailState`**, not a new mechanism — Graph's
  `categories` is the next one, and it needs that field plus a `membership` kind. A category a
  host registered a name for already travels as a keyword (`KeywordName`, `graph.md`). A thread is
  present in the payload only when the **provider** assigned it, because then it is the provider's
  word; a derived one is the engine's and lives in the row alone.

  This is why a mark-read can no longer destroy anything: there is no second copy to overwrite.
  It replaces the old carry-forward, which refilled `thread` and `preview` from the stored copy
  before every apply because the apply was about to replace the whole payload.

  `MailContent` is built by **destructuring** `Message`, so a new field on `Message` stops the
  conversion compiling until someone decides whether it belongs in the payload or in the row. A
  silent default is exactly the failure the type exists to prevent.

  Reading is the mirror: a `Message` decoded from a payload alone is incomplete by construction,
  and `Engine::compose` rebuilds its state from the row and the junction. Every
  path from storage back to a `Message` goes through it. A provider-assigned thread that came
  back with the payload is left as it is — relabelling it derived would tell the derivation pass
  it may re-thread mail the provider threaded.

  **A provider key is not unique within an account** — the store's key is `(scope, key)`, and
  two of an account's mail scopes really can hold one key. A Microsoft Graph move keeps the
  message's immutable id (live-verified) and Graph mail sync is per folder, so between the
  destination folder's delta creating it and the source folder's reporting it `@removed`, both
  scopes hold it. `compose` therefore composes a key **once**, keeping the row with the later
  `last_modified` — the move bumped it, so that is where the message actually is. The payload is
  the immutable half and is the same bytes in either scope, so which one it was read from does
  not matter.
- **Idempotent replay.** Re-applying the same batch after a crash is a no-op:
  object writes are upserts keyed by provider key, the cursor advance is
  conditional on the prior state, and a resurrected stale-token worker is
  rejected before it can write.

## Streaming sync: additive checkpointing vs reconcile

The responsive mail path (`engine-sync::sync_mail`, driven from `Engine::sync_mail`) commits mail
**chunk by chunk** under one lease, so a host renders recent mail and live progress
before a pass finishes. The provider primitive is `Provider::stream_email`
(`providers.md`): a pull `EmailStream` of `EmailChunk`s. Each chunk carries a
`PassMode` (constant across the pass, except where a reconcile cannot list its scope whole
and ends on an additive chunk, which removes nothing: `graph.md`), its `changed` upserts,
explicit `removed` keys, a `present` id set (reconcile only), an optional `total`, and an
`advance_to` cursor disposition. The two modes differ in **resumability**:

- **Additive** — a first cold backfill, and every steady-state delta. Nothing local
  needs tombstoning (a first sync stored nothing; a delta reports its own removals),
  so each chunk applies as a `Delta { changed, removed }` and **advances the cursor to
  its own `advance_to` checkpoint** (`Some(cursor)` on every chunk). A crash therefore
  resumes from the last committed checkpoint instead of re-downloading from the start:
  the IMAP cold backfill checkpoints its lowest-committed UID per fetch group
  (`imap-smtp.md`), so a killed backfill of a large mailbox continues below the
  watermark. (A JMAP/Graph pass over `stream_email` is fast HTTP paging that is not cheaply resumable
  mid-pass, so its intermediate chunks are *held* — visible but no checkpoint — and a
  final marker chunk carries the cursor; a crash there re-runs the pass.)
- **Reconcile** — a re-snapshot: an IMAP `UIDVALIDITY` reset, a JMAP
  `cannotCalculateChanges`. Local rows exist and must be reconciled against the
  server's current set, so intermediate chunks apply **additively** (upsert, no
  removals) while the orchestrator accumulates `present` across chunks and **holds the
  cursor** (`None`); only the final chunk applies the real `Snapshot` with the complete
  accumulated `present` set — tombstoning exactly the genuinely-absent rows, never an
  earlier chunk's — and advances the cursor in one commit. It is **not**
  checkpoint-resumable (a crash re-runs the pass), acceptable because a re-snapshot is
  the rare path. A crash mid-reconcile leaves the prior cursor intact, so the next sync
  re-runs it idempotently.

**A pass over a feed.** Where the adapter offers a feed that proves its ends (`providers.md`,
`Provider::mail_feed`), `engine-sync::feed_drain` reads it step by step through `PagedPass` and
commits by the same helpers, windows and stamps. What differs is what ends a pass:

- **Only `PagedStep::Finished` concludes anything.** A complete snapshot applies the accumulated
  present set (the reconcile's last commit, above); an exhausted delta ends the pass, which lets the
  store settle a change whose answer was lost. After `CutShort`, `Listed`, `Progress`, a bare end or
  an error nothing is removed or settled: the store keeps the last checkpoint, and the next pass
  goes on from it.
- **A checkpoint is stored as it comes**, so a JMAP delta that breaks off resumes from its last page.
- **A message the feed names as unreadable fails the pass**, `Permanent`, before its item or any
  later checkpoint is stored, which is what `stream_email` does: the answer came and the engine
  could not read it, and a cursor stored past it would lose the message for good.
- **A message the feed names as withheld is passed over**: the server holds it and gives no content,
  and failing would stop its scope on every pass. The rest is stored and the cursor moves on. The
  message counts as present, so a listing does not remove it, and the pass settles no change whose
  answer was lost. `FolderSync::withheld` counts such messages for the host, on a failed pass too.
- **The feed is handed its own cursor.** The depth stamp comes off before the `Checkpoint` is made
  and goes on every cursor stored.

**Two decoupled knobs (`StreamTuning { window, fetch_batch, chunk_size }`).** A single
page size used to conflate network batching with commit granularity. `fetch_batch`
bounds each provider round trip (an IMAP `UID FETCH` window, a JMAP `Email/get` page, a
Graph delta page's `odata.maxpagesize`); `chunk_size` bounds how many messages accumulate
before a chunk is committed and reported. A large `fetch_batch` with a small `chunk_size` gives *both*
few round trips *and* row-as-it-arrives commits (`StreamTuning::responsive` is the
interactive default, `bulk` the throughput one). `window` is the per-sync **depth**
(`SyncWindow { since }`, `engine-core`) — a provider-neutral date floor, passed per sync so
a host changes depth without reconnecting providers. It is carried as `MailboxWindows`: the
account's `SyncWindow`, plus any mailbox held further back (below). It bounds the pass twice,
and the two are different jobs:

- **What is fetched.** Each adapter maps the floor to its protocol's date filter on the
  snapshot/backfill: IMAP `UID SEARCH SINCE`, JMAP an `Email/query` `after`, Graph a
  `receivedDateTime ge` `$filter`, Gmail `q: after:`. **No delta can carry one** — a
  `deltaLink`, a `startHistoryId` and `Email/changes` all take a cursor, not a query.
- **Where a pass resumes, and how it widens.** Each email cursor is stored with the depth it
  **covers** and, while a widening runs, the depth it widens **to** (`StampedCursor`, in
  `engine-core`, so a store can read the record): a folder-bound scope's folder window, an
  account-wide scope's account window and every mailbox held further back (below). The decision
  is `engine_sync::window_cursor`'s. A depth the covered one covers resumes with a delta: a host
  computes the floor from today, so it moves on every day and never widens anything. A depth
  reaching further back **widens**: the pass runs its delta, then `Provider::widen_email` with
  `Widening::new(covered, asked)` under the same lease, and records the asked depth as covered
  only in a commit of its own once the band stream has ended, so a pass killed mid-band claims
  nothing it did not fetch. The record also says whether the band has begun, and **the
  orchestrator, not the adapter, decides whether the next pass continues it**
  (`Widening::resuming`): only when the band had begun toward a depth covering the one asked, so
  a pass under a narrower window in between, which may have dropped band mail, makes the next
  widening start afresh. A band adapter (IMAP, JMAP)
  fetches only `Widening::bands()` as additive chunks that tombstone nothing and checkpoint the
  adapter's position in the band beside the kept delta cursor; the default **reopens**, a fresh
  pass over the wider window, which is what the clear used to cost and is still correct for
  every adapter. A host therefore never clears cursors to widen. `clear_mail_cursors` stops a
  pass already running at its next commit, and forces a fresh snapshot
  (`docs/design/windows-and-widening.md`).
- **What a `PassMode::Additive` delta stores.** Any incoming message the window does not
  admit (`MailboxWindows::admits`) is dropped before the apply. The rule lives on the chunk,
  `EmailChunk::into_update` in `engine-provider`, so `engine-sync`'s streaming loop and a host
  that applies `stream_email` to its own store share one implementation. A delta's "new arrival"
  is new to *us*, not recent: IMAP has no in-place edit, so filing a three-year-old message
  into a folder mints a UID above the cursor; Graph, Gmail and JMAP report a move the same
  way. Unfiltered, mail the user asked this device not to keep walks back in through every
  protocol, and no later pass removes it, because a delta never re-lists what it did not
  change. This is the only place that can say no — a delta has no present set, so nothing
  downstream revisits the decision.

**A `PassMode::Reconcile` snapshot is not filtered, deliberately.** Its `present` set *is* the
adapter's enumeration of the window, and the store tombstones by diffing against it, so the
adapter has already decided — with its server's date semantics, which are not the engine's.
Re-deciding with a second rule can only disagree: IMAP `SINCE` compares `INTERNALDATE` in the
**server's** timezone, so a message the snapshot deliberately asked for can read as
out-of-window here and be dropped *while its key stays in `present`* — absent from the store
and never tombstoned either. Depth on the snapshot path is the adapter's job, and
`prune_account_mail_outside_window` is the backstop when a host wants it enforced locally.

`admits` compares **dates**, inclusively, against `received_at`, which is what a provider's own
date filter compares, and admits a message without one. `sent_at` does not stand in for it: a
`Date` header may be years older than the arrival, and the cursor passes what is dropped here for
good. A message new to this device arrives now, which every window holds; one it already has keeps
its place, and the prune below keeps it too.

**No host does date arithmetic of its own.** `SyncWindow::months_back(n, today)` is the one rule
for "N months back" (whole calendar months, the day clamped to the month it lands in: 31 March
less one month is 28 February), `today` being the host's day, since the engine reads no clock
there; "all mail" is `SyncWindow::full()`. A calendar horizon around a day is
`Horizon::days(from, until)` over `CalendarDate::checked_add_days` and `checked_months_before`.

**A mailbox held further back (`MailboxWindows`).** A host that wants one mailbox's longer
history (a Sent folder) deepens it, `MailboxWindows::new(account).deepen(mailbox, window)`,
rather than widening every mailbox. An override only deepens: a mailbox's window is the wider
of the account's and its own. One rule decides, everywhere depth is decided: **a message is
inside when the window of any mailbox it is filed in admits it** (`MailboxWindows::admits`).

- **What is fetched.** `Provider::stream_email` takes the `MailboxWindows`, and a snapshot
  or backfill fetches what any mailbox's window admits and no more. A folder-bound scope
  (IMAP, Graph) fetches under its own folder's window (`window_for`). An account-wide scope
  fetches the account's window and, beside it, each deepened mailbox's own
  (`MailboxWindows::deepened`): JMAP joins `{after}` and `{inMailbox, after}` with an `OR`
  in its one `Email/query`; Gmail lists the account and then each deepened label alone
  (`labelIds`, `q: after: before:` over the API; `X-GM-LABELS` with `SINCE`/`BEFORE` in each
  folder over IMAP, Spam and Trash being folders of their own). Deepening Sent never fetches
  the account's older mail as a whole. A mailbox the server does not have is not fetched
  further back: Gmail lists an unknown `labelIds` as empty, and the IMAP path has no name to
  search it by.
- **What an additive chunk stores.** Judged per message, by its own mailboxes. This is what
  keeps a deeper pass's mail: a fresh IMAP backfill commits its older groups as *additive*
  chunks before its completing reconcile, so judging them by the account window would drop the
  deeper mail while its key stayed in `present`: fetched, never stored, never tombstoned.
- **What a prune keeps.** `prune_account_mail_outside_window` takes the same `MailboxWindows`,
  so a depth-reduction prune never deletes what a deeper pass fetched.
- **Recipient coverage** records the **account** window: it claims how far back every
  mailbox's recipients were observed, which a deeper Sent does not make true. A wider account
  window is recorded only once every folder of the pass reached it (`FolderSync::reached_window`):
  until a widening's bands have all ended, the record keeps the window it had.
- **The deeper pass starts on its own.** Every cursor records the depth it covers
  (`window_cursor`, above), so the next pass after a mailbox is deepened widens the one scope
  that fetches it, by that mailbox's band alone where the adapter widens by band
  (`Widening::band_for(folder)` for a folder-bound scope, `Widening::bands()` for an account-wide
  one), with every other folder resuming: deepening is widening. An adapter on the default reopen
  fetches its scope's whole new window again instead. A host does not clear the mail cursors to
  deepen a mailbox; a pass already running finishes under the windows it began with, and the
  next one widens. Holding a mailbox less far
  back, or no longer at all, resumes; what the narrower window no longer wants stays until a
  prune.

**Change events (`SyncObserver` / `SyncCommit`).** After every committed chunk the
orchestrator calls the caller's `SyncObserver::committed` with a `SyncCommit { scope,
fetched, total, upserted, widening }`: the running progress and the messages that just landed
(borrowed, zero-copy on the engine side), to announce new mail with. `widening` marks a commit of a
widening's band, whose `fetched`/`total` count the band alone, so a host can label it older mail.
It is not a list of what changed: that is `watch_mail`, below.
`IgnoreCommits` is the no-op sink, and a closure is a `SyncObserver` via the blanket
impl. `AccountProgress` is a ready-made observer that folds per-scope commits into one
account-level "downloaded Y of X" over a concurrent per-folder fan-out — keeping the
total indeterminate until every expected scope has reported one (so the bar never
rebases upward as later folders start) and tracking in-flight passes via `begin`/`finish`.

**What changed of the stored mail (`Store::watch_mail`, `Engine::watch_mail`).** After every write
that changed a message, whatever made it, each watcher is called with one `MailChanged { account,
messages }` an account: the keys, or `All` past `MAX_NAMED_MESSAGES`. A host asks
`mail_list_changes` about the keys, or reads the pages shown again.
- **No write path reports for itself.** `store-sqlite/src/mail_watch.rs` sets `TEMP` triggers on
  `message`, `membership` and the outbox's payloads on the writer connection, which is the only one that writes; the
  commit and rollback hooks decide what is told, and `SqliteStore::call` tells it once the writer
  is free. The reference store compares its rows as its write guard is dropped
  (`mem/guard.rs`). A new write needs no line for it. ⚠️ A new **table** that a mail row is read
  from does: add it to `TABLES`, and to `MailRows` of the reference store.
- ⚠️ `INSERT OR REPLACE` deletes the row it replaces without firing its delete trigger. The writes
  here are `ON CONFLICT DO UPDATE`, which fires; keep to it.
- A watcher runs on the thread that wrote, before the write returns. One that panics is passed
  over: the write is committed, so it may not look failed.
- Another store object on the same file, another process included, is not seen.
- It costs about 5 % on a first sync of 100,000 messages, and no measurable memory. SQLite's
  preupdate hook costs less, but `rusqlite` builds it only where `libclang` is installed.

## Derived-data maintenance (writes not driven by sync)

Some FTS/occurrence writes do not come from a sync cycle and must obey the same
discipline:

- The rolling occurrence **horizon advances** over time.
- **Timezone data changes** invalidate already-materialized occurrences.
- A **Tier-3 body fetched on demand** must be indexed so it becomes searchable.

These go through `apply_maintenance`, which writes only derived rows under the
**same scope lease** as sync — so maintenance and sync of one scope cannot race.
A cross-cutting trigger (a tzdata bump) fans out by acquiring each affected
scope's lease in turn.

For the occurrence triggers, the per-scope step is: re-run `engine_recurrence::expand`
for the scope's events over the (advanced) horizon with the current tzdata, then
commit a maintenance batch through `apply_maintenance`. Because `DerivedWrite::removed`
clears **every** derived kind for a key — not just occurrences — the batch re-derives
each event in full: `removed: [event keys]` plus a fresh projection
(`push_event`/`push_mail`) **and** the fresh occurrences, so a horizon advance does
not strip an event's FTS/structured rows. `removed`-before-upserts makes the replace
atomic, and unchanged occurrence instants stay byte-stable.

`engine_sync::expand_calendar_horizon` implements this, fanning out across the
account's event scopes (enumerated by `SyncScope::object_kind`, so a CalDAV account's
one-scope-per-collection and a JMAP account's single event type are both handled), and
is exposed on the facade as `Engine::expand_horizon`.

## The expansion window is the store's, not the caller's

`event_occurrence` rows are keyed by `(scope, event, start, recurrence-id)` and **upserted**,
so a changed event whose key set moved — a start that shifted, an `RRULE` that shrank — would
*add* rows beside its stale ones rather than replace them, and render at both instants on a
grid forever. So `EventScope::derive` clears each changed event's occurrence rows before
re-deriving them (`DerivedWrite::reset_occurrences` — the narrow counterpart of `removed`:
every other derived kind is a single upserted row or a per-object junction replace, so
clearing those too would be churn). This is not a calendar-write concern; a *remote* move
mis-synced the same way.

But that clear is **unwindowed**, and that is what forces the rest of this design. The rows
were always *relative to* a horizon, and the horizon was implicit — so re-expanding a cleared
event over whatever horizon the **caller** happened to hold silently destroyed everything
outside it: a routine one-month delta that touched one event deleted that event's whole
already-expanded year, while every *unchanged* event kept theirs. A weekly meeting vanished
from next month's grid because somebody renamed it, and no host signal said to re-expand.

So the store owns the window. `sync_scope` records the `ExpansionWindow` — the horizon its
occurrence rows span, the zone they were resolved through (schema v6), and the tzdata release
they were expanded under (v25) — `Store::set_expansion_window` writes it under the scope lease,
and `StoreRead::expansion_window` reads it back:

- **`expand_calendar_horizon` is the only call that moves it**, and it has just re-expanded
  *every* event in the scope to match, so recording it there is honest by construction.
- **A sync re-expands a changed event over the stored window**, never over its own `horizon`
  argument — which now only *seeds* the window on the very first sync of a scope, so a host
  that has not called `expand_horizon` yet still materializes something.
- **The release is what makes a tzdata bump heal.** `expand_calendar_horizon` skips a scope
  whose window equals the one asked for, and it always asks for this build's release
  (`engine_recurrence::tzdata_version`). A build on a new release therefore redoes every scope
  once, though horizon and zone are unchanged, and a host's launch-time expansion of its
  rolling horizon is that once. A first sync seeds this build's release even when it copies
  the window of a calendar still on an older one, since it expands all of its own events. A
  window from before v25 reads back with an empty release, so the first expansion after the
  upgrade redoes it.
- **A post-write reconcile takes the same window**, so `Engine`'s calendar writes need no
  `horizon`/`host_zone` at all: a write is not the place to state what the UI is showing.
  Reconciling a scope that has never been expanded is `SyncError::NoExpansionWindow` rather
  than a silent no-op — expanding nothing would store the events with zero occurrences *and*
  advance the cursor, leaving the grid confidently empty forever.

**A sync will not do this, and that is the trap.** `ScopeSyncer::derive` expands only
the objects the delta *changed*, so once an account is synced, a provider reporting "no
changes" (the steady state) derives no occurrences at all. A host that widens its
horizon and re-syncs to fill the new range gets **nothing, permanently** — the range
read over it returns empty, and syncing again never fixes it. Only a maintenance
re-expansion (or a full reset) materializes it. The same applies to a **host-zone
change**: a floating event's stored `start_utc` is only correct for the zone it was
expanded under.

Still deferred: an occurrence-only clear so a pure horizon advance (or a tzdata bump) need not
re-project unchanged text, and re-expanding only the events whose zones a new release changed
rather than the whole scope.
Today `expand_calendar_horizon` re-expands every event in the scope on every call, so a
host widens in coarse chunks against its own watermark rather than calling it per page.

**A held scope is waited for, not reported busy.** A sync that finds its scope held gives up,
because the holder brings the same changes. An expansion cannot: the holder expands only what
it changed, over the window it found, so giving up leaves the widening undone and the host
guessing when to ask again. So `expand_calendar_horizon` (and `reach_calendar`, below) poll the
claim with a backoff capped at a second until the holder releases the lease or its lease
lapses (`engine-sync/src/scope_wait.rs`). It is polled rather than woken because the holder
can be another process on the same store. A caller that wants to stop waiting drops the future.
An expansion widens every scope nobody holds before it waits on the held ones, so one long pass
does not keep the account's other calendars narrow.

## The fetch window is the store's too

Some transports fetch a calendar only inside a date window (`Capabilities::windowed_events`):
Graph's `calendarView/delta` takes a mandatory range and its `deltaLink` keeps it; Google's
`events.list` bounds the snapshot its `syncToken` continues with `timeMin`/`timeMax`. CalDAV and
JMAP fetch a calendar whole. On a windowed transport the store holds every event inside the
window the scope's cursor was opened over and, outside it, only what happened to arrive — so
`expand_calendar_horizon` over a wider horizon draws the repeating series there and none of the
one-off events.

So the engine, not the host's adapter construction, names the window: a windowed scope is
fetched with the window as an argument of `CalendarSync::sync_events`, which opens any cursor it
must open (none yet, or one the server expired) over it; a transport that fetches whole ignores
it, and an adapter takes no window at construction. That window is recorded **with the
cursor**, in the same commit (`ApplyBatch::fetch_window`, `StoreRead::fetch_window`, schema
v23), so the two cannot disagree: a snapshot records the window it was opened over, and a delta
records nothing and keeps it. The first sync opens over the expansion window (the host's horizon
then); a scope opened before windows were recorded has a cursor and no window, and is treated
as covering nothing beyond what the host shows.

`engine_sync::reach_calendar` (`Engine::reach_calendar`) fetches a further range. It does not
list the range beside the cursor, because the cursor would not keep those events current: a
Graph `deltaLink` reports changes only inside the window it was opened over, and although a Google
`syncToken` does report changes past a bounded list (both measured, in each adapter's
`tests/live_calendar_window.rs`), neither ever lists an event that was already there and did not
change. It **reopens** the scope's cursor over the union of the recorded
window and the range, as a fresh snapshot, and records the union. One cursor then covers every
event the store claims to hold, on every transport.

- **Not fetched twice.** The recorded window only grows. A range inside it is answered without a
  request, and a second caller asking for the same range waits for the first one's lease, then
  finds it covered.
- **Decided under the lease.** Every read a pass of an event scope decides on (the recorded
  fetch window, the expansion window, the tag a reopen keeps) is made after its claim, in
  `ScopeSyncer::prepare`, never before it. A read made before the claim goes stale while the
  holder of the lease finishes: a reach planned on it reopens over a smaller union, deleting the
  events the other reach fetched and shrinking the window, and events fetched after an
  expansion are expanded over the old horizon, leaving the new days empty
  (`engine-sync/src/tests/calendar_reach/race.rs`).
- **The tag survives.** A reopen records the collection tag the scope already had: the calendar
  it lists is at least as new as the state that tag names, so a later pass whose listing shows
  the same tag still skips the calendar without a request.
- **While it runs**, it holds the scope's lease; reads answer from the store as it was, and the
  fetched events land in one commit per calendar. A sync of the calendar meanwhile reports it
  held; an expansion waits.
- **On failure**, nothing is recorded: the old cursor and window stand, the scope reports its
  error (`CalendarReach::failures`), and asking again fetches the range again.
- **Cost.** A reopen re-reads the whole union, and its snapshot tombstones any stored event
  outside it (one a Google feed brought from past the bounds, say). Hosts reach in coarse steps.
- **Independent of the expansion window.** Reaching fetches; expanding materializes what is
  shown. A fetched event is expanded over the stored expansion window as any synced event is, so
  a host paging past its horizon calls both, in either order.

On-demand fetched bodies **are** searchable (resolving the "does opening old mail
make it searchable?" question: yes), via a separate lease-free body index — **not**
the scope-derived FTS — so opening a message indexes its body immediately and a
later re-snapshot cannot wipe it (below). Search coverage metadata must therefore
reflect that local coverage can grow over time; it is not a static property of the
corpus.

## On-demand message content: text vs bytes (Tier-3 bodies)

A message's on-demand content splits by **text vs bytes** (`north-star.md`):
searchable text in SQLite, the heavy byte payload on the filesystem. Both are cached
through **separate, lease-free** traits in `engine-store` (beside `Store`), keyed by
`(account, ProviderKey)`:

- They sit **outside** the scope-fencing/lease contract on purpose. The raw bytes for
  a `(UIDVALIDITY, UID)` (or JMAP blob) are immutable and the extracted text is a pure
  function of them, so the caches are idempotent and need no lease — a host opens and
  searches a message *while a sync of its scope is in flight*; taking the scope lease
  would needlessly serialize reads behind sync.
- **Bytes — `MessageSourceCache`** (`put_message_source`/`get_message_source`). The
  raw RFC 5322 source (the whole `BODY.PEEK[]`, which carries the attachments) can be
  1–15 MB, so it does **not** live in SQLite. `store-sqlite` writes it to a
  **content-addressed filesystem blob area** (`<db>.blobs/sources/<sha256>.eml`; an
  in-memory store uses a temp dir), deduping identical payloads and verifying the
  content hash on read; SQLite keeps only metadata (`message_source`). The blob I/O
  runs off the connection lock. The same raw-source blob is re-parsed on demand for
  inline CID parts and downloadable attachment bytes. This is the content-addressed blob
  foundation durable attachment entities will reuse. Kept for losslessness
  (DKIM/view-source/forward).
- **Text — `MessageBodyStore`** (`put_message_body`/`get_message_body`). The extracted
  body (plain + html) lives in the `message_body` table — small, the reading-view fast
  path (no disk read, no re-parse), and the **search** source. A trigger maintains
  `message_body_fts` (FTS5 over the plain text). Because this index is lease-free, an
  IMAP re-snapshot cannot wipe it wholesale — sync reaches it only through the tombstone,
  which drops the row for a message that is gone; `search_mail` matches it
  alongside the scope FTS (RRF-fused) and joins to the live `message` rows so stale rows
  for deleted messages drop out, and to `message_body.account` so IMAP keys that
  collide across accounts cannot cross over (`search.md`).
- **The source answers the row's paperclip** — `MessageSourceCache::set_mail_has_attachment`.
  A provider's `has_attachment` is a guess made without the bytes: Gmail's API fallback reads
  `format=metadata`, which has no parts tree, so it never sets one; JMAP's `hasAttachment` and
  Graph's `hasAttachments` are each server's own rule, which need not count what the opened
  message lists (`engine_mime::extract_attachments`). **One funnel answers it**
  (`engine_sync::source_answer`): a source a provider returns is answered as it enters the
  cache, on every road that fetches one (open, warm, attachments, inline parts, scheduling,
  export, `ensure_message_source`), and a cached source still owing an answer pays it when it
  is next read — including a body served from its cached text, which reads the blob once for
  that. That last case is every message cached before answers were recorded, so no backfill
  is needed. Bytes that do not parse as a message (`has_downloadable_attachment` → `None`)
  record nothing: a broken source must not clear a flag the server set correctly.
  The answer lives in `source_attachment (account, provider_key)`, beside the body caches and
  lease-free like them, and **wins over every later sync**: `derived_ops::upsert_message`
  takes it in place of the value a whole object carries, since a key's source never changes
  and a re-snapshot must not undo it. It is dropped with the other caches (tombstone, prune,
  purge). Until a message's source is read its row keeps the provider's guess, and the warming
  pass is what reaches mail nobody opened.
- The fetch-throughs are `engine_sync::fetch_message_body` (text in SQLite → on-disk
  raw → one provider fetch; best-effort caching of both),
  `fetch_inline_parts`, `fetch_message_attachments`, and `fetch_message_attachment`
  (raw blob → one provider fetch if missing; best-effort raw caching). They surface as
  `Engine::message_body`, `message_inline_parts`, `message_attachments`, and
  `message_attachment` (`engine-api.md`). Durable per-attachment blob entities and
  embeddings/RAG over the indexed text are later slices.
- **Both are bounded by sync depth, not by a size cap.** The scope tombstone removes a
  message's cached body and source with it, so the caches hold exactly the window the host
  chose to sync (below). A size cap survives only as a possible backstop for an account
  synced over all time.
- A host warming the cache in bulk (an offline-first client fetching every body in its
  synced window) plans its work with `Engine::mail_missing_body(accounts, limit)` —
  the list read's ranking (newest first) with the already-warm rows filtered out **in the
  query**, then pulls each result through `Engine::message_body` as usual. The absence
  test belongs in the store because the warm set is the larger half: answered in the
  caller, an already-warm mailbox has every cached key read out and diffed, every pass,
  to conclude there is nothing to do. The warming loop itself (pacing, retry, when to
  run) is host policy, not engine state.

## Re-normalization on a normalizer-version change

The store is a re-derivable cache of **normalized** provider data — how a provider
decodes wire bytes into objects (subject charset, header parsing) and how
`engine-core` projects them. When that logic changes, already-synced objects hold the
*old* normalization and an incremental delta sync will never refresh them (it only
fetches what changed on the server, not what the engine now decodes differently).

`engine_store::NORMALIZER_VERSION` is the marker for that logic. A backend records it
(store-sqlite: a `meta` row) and, **on open**, clears every scope cursor when the stored
value differs — so the next sync re-snapshots and re-normalizes everything. A pre-marker
database (no row) reads as a mismatch and gets exactly that one-time re-sync. Bump
`NORMALIZER_VERSION` whenever a change alters the bytes-to-object mapping in any provider
or in `engine-core` (e.g. the Windows-1252 subject fix); a purely additive change need not, nor
one that reads an item the adapter named as unreadable before (the next section). The cursor
clear leaves scope rows and objects in place — the re-snapshot overwrites
and tombstones them — so nothing is orphaned, and the durable outbox is untouched.

A fix to one adapter's **sync**, rather than to decoding, does not need this: the adapter
versions its own cursor and reads an older one as no cursor, or as one whose position holds and
whose claims do not, so only its scopes re-sync (IMAP: `CURSOR_VERSION`, `imap-smtp.md`).

Version **6** is a bump that is not about decoding bytes: a mailbox now carries the caller's
rights (`Mailbox::access`, `modeling.md`), read from JMAP `myRights` and the IMAP `MYRIGHTS`
letters. A mailbox stored before that holds none and loads as the `owner()` default. IMAP and
Graph re-list their folders every pass and would correct it on their own, but a JMAP folder
list is a `Mailbox/changes` delta, so an unchanged mailbox would keep the default for good —
the re-snapshot is what makes each one say what it really allows. The cost is the usual one
and is not small: the clear is global, so every account's **mail** re-snapshots once too,
not only its folder lists. A per-scope-kind invalidation would make a folder-only change
cheaper; it does not exist, and building it belongs in its own change. (No schema change.)

The **host-triggered reset** (`Engine::reset`) uses the same primitive: clear the cursors
so the next sync is a full refetch. It is the manual counterpart of the automatic
version-driven clear — a "reset / clean state" action a host exposes, and the escape hatch
if a store is ever suspected stale.

## A build that reads more than the last

A pass leaves out an item its adapter cannot read and moves the cursor past it (`providers.md`,
"One event that cannot be read"). The store notes on the scope which build of the host did so
(`sync_scope.unreadable_by`, schema v30), and a build of another `BuildId` that opens it clears the
cursor and collection tag of every scope with a note, so each is read afresh once. Stored objects
stay, as in any fresh read. The note is about the scope and not about events: an adapter that names
items through `ScopeSync::with_unreadable` gets it. Calendars are the ones that do.

The rule for the note is `ApplyBatch::unreadable_note`, applied with the cursor:

| Pass | Named some | Named none |
|---|---|---|
| snapshot | names this build | cleared |
| delta | names this build if none is named, `BuildId::several` if another is | kept |

So an item no build can read costs one fresh read of its scope for each build, never one for each
pass. Two builds can skip items of one scope while both have the store open, and either may read
what the other could not. A delta shows only its own, so the note then becomes a mark equal to no
build's id (the empty string, which `BuildId::new` refuses): the next open by any build clears the
cursor, and the fresh read settles the note. A scope without a cursor is left alone at open: it is
read afresh anyway, and a second opener would only fence off the pass doing so.

The engine's own version does not move between releases, so the id is the host's. A store opened
without one (`None`) adds no note, leaves one that is there unless a fresh read finds everything
readable, and clears nothing at open: its skipped items come back with a change on the server or a
new `NORMALIZER_VERSION`. An in-memory store ends with its process and takes none.

## Forgetting an account, or one domain of it

`forget_account` (`SqliteStore`, wrapped as `Engine::forget_account`) purges everything the
store holds for an account, for a host removing it. `forget_account_domain(account, domain)`
(`Engine::forget_account_domain`) purges one `SearchDomain` of it (mail, calendar or
contacts) and leaves the other two with their objects, scopes and cursors, for a host that
stops syncing that domain. Either way the purged domain's next sync is a full snapshot rather
than a delta off a cursor over rows that are gone.

- **Garbage collection of unlisted accounts.** `forget_accounts_except(keep)`
  (`Engine::forget_unlisted_accounts`) purges, with the same per-account purge, every account the
  store holds that the host does not list, and returns the ids it purged. The accounts it chooses
  from come from `stored_accounts` (`Engine::stored_accounts`): the distinct accounts of
  `sync_scope` and of every `ACCOUNT_TABLES` table, so an account whose scopes are gone but whose
  caches or queued writes remain is still found. It is for rows under an account's *earlier* id
  (a host that changes how it derives ids) and for accounts removed while the app was not
  running. Each account is its own transaction, so a failure leaves a prefix purged and a second
  call finishes. The facade **refuses an empty keep-set** (`ApiError::InvalidInput`): a host
  that lost its account list would otherwise erase the store; the store method reads an empty
  set as "purge nothing", so a direct caller cannot erase it by the same mistake. The purge
  clears the people index wholesale, so when it purged anything the facade rebuilds it from the
  kept accounts' contacts (`rebuild_people_index`), as `forget_account_domain` does for
  contacts. Not lease-gated, like `forget_account`.
- **Scopes are placed by `SyncScope::domain()`**, one exhaustive match over every variant,
  containers and discovery scopes included, and JMAP's `Thread` and `EmailSubmission` (which
  `object_kind` leaves out) as mail. It answers `None` only for a JMAP data type the build does
  not know; such a scope is kept.
- **Queued writes are placed by `PendingOpKind::domain()`.** A row enqueued before the store
  recorded kinds cannot be placed, is never attempted anyway (see the outbox), and is kept.
  Forgetting the account removes both.
- **Mail** also takes the cached bodies and raw sources and the recipient history, except a
  **suppressed** observation: it records that the user asked to forget an address, and
  dropping it would let the same Sent mail, synced again, bring the address back.
- **Contacts** also takes the cached photos and moves the contact generation; the facade then
  rebuilds the people index from the sources that remain, so person ids survive for everyone
  else and nobody is listed from a card the account no longer holds. `forget_account` instead
  clears the index outright and leaves the rebuild to the next contact sync.
- **Calendar** has no account-keyed rows of its own; its scopes carry everything.
- Neither is lease-gated: the host stops the account's (or the domain's) syncs and writes
  first, and the store's single connection serialises the purge. Both are **SQLite-only**, like
  the prune below, because the facade is bound to `SqliteStore`; the reference store has no
  lifecycle purge to hold them to. The purge tests read the schema, so a new account-keyed
  table that no domain names fails them rather than surviving a forget.

## Local depth narrowing without a provider

The per-sync `window` (`SyncWindow { since }`, above) lets a host **widen or narrow** sync
depth on the next sync without reconnecting. Widening needs nothing more: the next pass widens
each scope by band (above). Narrowing is enforced for a reachable account by clearing the mail
cursors and re-syncing (until the prune lowers the recorded depth itself, slice 3 of
`docs/design/windows-and-widening.md`; a cursor left stamped deeper than the store holds after a
prune would widen back to nothing): the snapshot under the narrower window carries only
in-window ids, so its reconciliation **tombstones the out-of-window rows**. That path needs the
provider. When the account cannot reach it, the app can store the new depth but cannot force
that re-snapshot, so the engine owns a local cleanup that reaches that state offline:
`SqliteStore::prune_account_mail_outside_window` (`Engine::prune_account_mail_outside_window`),
returning a `PruneReport { messages_removed }` (`engine-store`).

- It filters the arrival the server gave, which is what a provider's window compares (IMAP
  `SINCE`, JMAP `after` on `receivedAt`, Graph `receivedDateTime ge`), so the prune removes what a
  narrower-window snapshot would. On IMAP that snapshot leaves held mail of the day before the
  floor in place too, because it searches a day further (`imap-smtp.md`). Comparison is on the UTC
  **date** prefix against the window's **inclusive** floor date, so mail *on* the floor is kept and
  only strictly-earlier mail drops.
- **A message the server gave no arrival for is kept, however long ago this device stored it.** Its
  row's date is the device's, and no window is about that: a sync admits the message under every
  window, and an IMAP listing decided from each message's own date holds it in every one. Removed
  here, it would be stored anew by the next pass that lists it and arrive again, at the top of the
  list and as new mail. It leaves when the server stops listing it. The payload, which holds only
  what the server gave, tells it from a dated one.
- A **deepened mailbox keeps its older mail**: pass the same `MailboxWindows` the account
  syncs under, and a message filed in a deepened mailbox stays while that mailbox's window
  admits it (above).
- It reuses the scope **tombstone** (object + all derived search/thread/occurrence rows), so
  the removed mail leaves nothing orphaned and search/reads reflect it immediately — the same
  cleanup a snapshot reconciliation performs. It runs only over the account's **mail** scopes
  (`SyncScope::search_domain() == Mail`); calendar/contact objects, account metadata, and other
  accounts are untouched.
- Like `forget_account` it is **not lease-gated** — the store's single connection serializes it
  atomically against any in-flight sync — and it **advances no cursor**, so a later delta sync
  resumes unaffected: no delta re-adds the pruned tail (a QRESYNC delta's state changes match
  no row there, and the IMAP reconcile without QRESYNC reads only the window).
- The **caches follow the mail**: the scope tombstone drops the message's `message_body` and
  `message_source` rows with it, so depth bounds the caches too. Afterwards run
  `sweep_unreferenced_blobs` (the files) and `vacuum` (the database pages) — the two halves of
  the space a prune frees, and the file half is far the larger one.

## Dropping bytes without dropping mail

A prune removes *mail*. `drop_message_sources_over(account, octets)`
(`MessageSourceCache`, wrapped as `Engine::drop_message_sources_over`) removes only the cached
**raw sources** above a size, for a host lowering a message-size cap. It returns
`SourcesDropped { sources_removed, octets_freed }`.

- The message row and its `message_body` text **stay**, so the list, the threads and body search
  are unchanged. Dropping the text too would silently make old mail unsearchable to free bytes
  that are not where the bytes are. A body fetch is text-first, so the message goes on **reading
  offline**; what a later open re-fetches is the raw source itself — the attachments and inline
  images sliced from it.
- **`mail_missing_body` tests both halves for exactly this reason.** A dropped source leaves a
  message that reads fine, so a text-only work list would call it warm for ever and a raised cap
  would fetch nothing back.
- **A warm needs `ensure_message_source` as well as `message_body`.** The body fetch is
  text-first, so on a message whose text outlived its bytes it returns without a provider call
  and cannot put them back — the message would sit on the work list, looked at by every pass and
  fixed by none. `ensure_message_source` is that second half: one indexed metadata read where
  there is nothing to do, a single fetch where there is. It is deliberately **not** folded into
  `message_body`, because an *open* wants the text as fast as possible and re-caching bytes a
  lowered cap just discarded is the opposite of what the user asked for.
- `message_source.size_octets` is the byte count taken as the source was written, and blobs are
  stored uncompressed, so it is the file's size on disk rather than an estimate of it. It is what
  makes this one indexed-free scan of one row per cached body rather than a walk of the blob area.
- A row cached **before that column existed** carries `NULL`, which is every row in a store that
  predates it — so the pass measures those from their blobs and writes the answer back before
  filtering. Without that, the first lowering on an installed copy would free nothing and read as
  a bug. A row whose blob is already gone stays `NULL`: it occupies nothing.
- Like a prune it frees no disk by itself. Follow with `sweep_unreferenced_blobs` and `vacuum`,
  and note the sweep's five-minute grace period below — a body warmed moments ago waits for the
  next pass.

## Reclaiming blobs: the delete is asymmetric

A blob's name is the SHA-256 of its bytes, so two copies of one message share one file and **no
row owns a file**. Dropping the last `message_source` row that names a hash therefore cannot
delete it: another account's row may name the same hash. The file half is a mark-and-sweep —
`SqliteStore::sweep_unreferenced_blobs` (`Engine::sweep_unreferenced_blobs`), returning a
`SweepReport { blobs_removed, bytes_reclaimed }`.

- It covers **every** namespace in `blob::NAMESPACES` (raw sources and contact photos). A
  namespace missing from that list is a namespace that leaks, which is why it is one constant
  rather than a call site per kind.
- **Ordering is the safety.** A blob is written *before* the row that names it, so it lists the
  blob area **first** and reads the live hashes second: a file written after the listing is not a
  candidate at all. A five-minute grace period covers the remaining window (one directory scan),
  and any file young enough to be mid-write is skipped.
- It takes no lease and holds no transaction. A blob removed a moment early reads back as a
  **cache miss** — `read_source` verifies the hash — so the caller re-fetches; it can never serve
  wrong bytes.
- A host runs it after anything that drops mail in quantity: a depth narrowing, a narrower-window
  re-snapshot, `forget_account`, or `forget_account_domain`. Nothing calls it on a sync's own tombstones, so mail deleted
  on the server leaves its blob until the next sweep.

## The outbox

An illustrated overview of this section and the next, for a first read, is
[`../outbox-and-sending.md`](../outbox-and-sending.md). Its pictures are generated from
`docs/images/outbox-diagrams.py`: a change to a rule they show updates them in the same change.

Pending ops are durable before any side effect and are claimed with the same
fencing discipline as scopes. The thin inline drivers built on this are
`engine_sync::{submit_mail, edit_mail, create_calendar_event, patch_calendar_event,
delete_calendar_event, put_calendar_document}`. `edit_mail` applies a `MailEdit`
(mark-read/flag, move, or permanent delete) and serializes on the target message key
(`mail:{key}`). It is `queue_mail_edit` (record the op, no connection needed) then
`send_mail_edit` (claim, call the provider, record), and a host that shows the edit before
the server answers calls the two separately. A failure the outbox will retry is not an error:
the op parks and the answer is `MailEditSent::Queued`. Only one that settles the op is
returned. The calendar drivers do the same, and serialize on the
event's **`UID`** (`event:{uid}`) — the cross-system identity, which exists *before* a
create has a provider id and survives a transport that assigns its own (JMAP), so writes to
one event never race on either provider.

- **A write whose outcome is unknown is never repeated.** The adapter says so with
  `ProviderError::needs_confirmation` (`providers.md`), every driver and the drain record
  `PendingOutcome::NeedsConfirmation`, and `engine_store::record_outcome` decides what that
  makes of the op, once for both stores. Reading the server first and repeating what looks
  missing is not a cure: a change another client took back since looks the same.

  | The op | What it becomes | How it ends |
  |---|---|---|
  | a send, a draft save (`is_held_when_unknown`) | held in `NeedsConfirmation`, listed, with its payload: it may be the only copy of what the user wrote | the host's answer; a send also by its copy in Sent; a draft save also by a later save of the draft, or withdrawn |
  | any other change | **let go**: `Cancelled` with the detail kept (`was_let_go`), not listed as waiting | at once; the next sync shows what the server holds, and the user may make the change again |

  Neither blocks its resource. An op that waited on a change let go is withdrawn with it. The
  caller gets the provider's error (`ApiError::may_have_applied`), and a drain reports
  `DrainOutcome::AwaitingConfirmation`. The attempt of a process that ended is the same case
  once it had handed its write over ("A write survives its process"). The keys the engine mints from what it writes (a draft save, a draft removal) are
  queued anew once their last op was let go, withdrawn or refused, so asking again is a new op.
- **Ops on one resource run in the order they were queued.** An older op that waits (offline,
  throttled, due at the next drain) holds the newer ones of its `resource_key` back, or a retry
  would undo the user's later choice. A claim refuses the newer one with `ClaimRejection::Behind`,
  and its driver does not wait: it answers `SyncError::Queued` (`MailEditSent::Queued` for a mail
  edit, `ApiError::is_queued` for a host), and the next drain makes both. An op holds its place
  only while a drain will still send it (`engine_store::will_run`), or nothing would ever free the
  resource:

  | The older op | Holds newer ones back |
  |---|---|
  | `Pending`, whether or not its backoff has elapsed | yes, until it settles (a send is tried until it goes or is withdrawn, any other mail write at most `MAX_ATTEMPTS` times) |
  | `Pending` on a dependency that is in flight, or itself will run | yes |
  | `Pending` on a dependency that was refused, withdrawn, is held, or is not in the account's outbox | no |
  | held for confirmation | no |
  | a calendar or contact write, or a row with no recorded kind | no: no drain sends it |

  What holds the others back is the oldest waiting row of the same `resource_key` in
  `list_pending_ops`: its `next_attempt_at` says when a drain takes it again, `failure_class` why it
  waits. ⚠️ A server's `Retry-After` is obeyed however long it is, so one throttled folder change
  holds the account's other folder changes for that time; asking sooner would be refused as well,
  as the limit is the account's. A host may still try at once (`retry_pending_op_now`), or withdraw
  the op that waits (`cancel_pending_op`).

  **Where both wait, the two requests can say otherwise** (`outbox/precedence.rs`, which the drain
  and the drivers both ask). The newer one takes the older one's turn with `LeaseRequest::in_turn_of`:

  | The older op | The newer one | What is made |
  |---|---|---|
  | a move or a report | keywords or categories (over a report, not the keywords it sets itself) | the newer first: on IMAP a move ends the key the newer one names |
  | a move, a report or a permanent delete | a move or a report | the newer alone, or an older move leaves the message where it was put first. Both are made, in turn, where the newer one moves it out of where the older one puts it, or each names another source. On IMAP the second of those is a `Conflict`, because the first ended its key, and the message stays where the first put it (#518) |
  | a permanent delete | `SetMailboxes` that adds one | the newer alone |
  | a label's name | its colour | the newer first: a rename can give the label a new id |
  | any other change of a label | another of that label | the newer alone; a name after a colour is made after it |
  | a folder's rename or move | another, or its removal | the newer in the older one's place, with the field the older one changes and the newer does not. The older is withdrawn once the server took the newer; a newer one that is refused leaves the older to be made |
  | a folder's removal | another change of it | the newer alone, save that a permanent removal takes the place of a move to Trash as above |

  A draft's waiting saves are given up in the same way when it is saved again or sent. A drain lists
  what it withdrew in `DrainReport::withdrawn`. The message rows withdraw before the newer change
  is made, not after: a process that ends in between would otherwise make the older move over it.
  So where the server refuses the newer one, neither is made, and the same goes for a label; only a
  folder's older change is still made then. A move that withdraws a report leaves the provider untold
  of the verdict. None of this covers a second move asked for once the first is on its way, or made
  and not yet synced (#519).
- **An older op never undoes a newer one.** A newer op can still have gone out over one that waits:
  the older one could not run then and can now (a held send it depends on was delivered), or an
  earlier engine, which kept no order, left the file so. `engine_store::left_to_do` decides what is left of a waiting op once a newer one
  of its resource succeeded or was let go; a newer op that was refused replaces nothing:

  | The waiting op | A newer one that replaces it | What is left |
  |---|---|---|
  | keywords, mailboxes or categories | an edit of the same axis | the values the newer one does not name; nothing once it names them all |
  | a move, delete or report | another of those | nothing |
  | a draft save | a save or the submission of that draft | nothing |
  | a draft removal | a removal of that draft | nothing |

  An op with nothing left is withdrawn (`Cancelled`, with no detail) in the transaction that
  records the newer one's outcome, because the store shows a waiting op's change and would show it
  over the newer. A claim and `recover_interrupted_ops` do the same for a file an earlier engine
  left it waiting in, and a read shows it so.
- **Recording the outcome never changes what the caller is told.** Where `mark_pending_op`
  fails after the provider answered, a write's failure is still returned
  as the provider's error, so its class (a conflict, a throttle's instant, an expired
  credential) and an unknown outcome both survive. An applied write, and a send that was
  delivered or may have been, is `SyncError::Unrecorded`, never `SyncError::Store`. The op is
  left to recovery.
  `ApiError::may_have_applied` is the host's one question over both (`engine-api.md`).
- **A send can leave one follow-up.** On an adapter that keeps the keywords of a draft's
  `sent_copy_metadata` after the send (`Capabilities::sent_copy_keywords_deferred`: Graph, whose `sendMail` files the
  copy itself a moment later), an attempt queues a `MailEdit::SetKeywords` on the copy's placeholder
  key (`SubmissionReceipt::placeholder_key`) before it hands the message over, idempotent by
  `sent-copy-keywords:<Message-ID>` and **dependent on the send's op**. So the send's answer never
  waits for the copy, and the keywords are applied once the send has settled as delivered, whether
  its answer said so, its copy did, or the host. Withdrawing the send withdraws the edit. The
  adapter answers the edit **retryable** while the copy is not there yet, so it rides the store's
  backoff like any other write. A store failure recording it is not the send's: the op is settled
  and the message has gone, so it only leaves the keywords off the copy.

- **The payload is the intent, not the rendered bytes.** A calendar patch stores the
  `EventEdit` — which occurrence, and what changed — never the document it produced. That is
  what makes a `Conflict` recoverable: the retry re-applies the edit to a **freshly fetched**
  base. Re-sending bytes built from the copy the server has moved past would silently revert
  somebody else's edit with a write the server happily accepts. (The drainer that will do
  that recovery is issue #60; today a `Conflict` is recorded and surfaced to the caller.)

- **A write does not update the store; a *reconcile* does** (issue #65). The drivers are
  deliberately pure: they record the op, call the provider, record the outcome. They never
  touch the stored object — a write's response is a receipt, not a document, and the store's
  copy must keep coming from the **server** (`caldav.md`). So the read-your-writes step is a
  separate primitive, `engine_sync::reconcile_calendar_events`: the **event-scope delta** of
  the calendar the write touched (never every calendar of the account), which re-delivers the object the server now holds, tombstones a delete, and advances the
  cursor — one round trip, no new provider verb. The `Engine` facade runs it after every
  calendar write (`engine-api.md`), so a host gets read-your-writes by construction while the
  drivers stay usable by a **headless** caller — the #60 drainer has no host `horizon`/zone
  and cannot expand occurrences, which is exactly why the reconcile is not folded into them.
  It can never fail the write: a write that landed but did not reconcile is still a write,
  reported as `Reconciled::{Busy, Failed}` rather than as an error.

- **One exception: a queued state change is shown before the server has it.** A mark-read,
  a flag or a label is a change the user watches for, and an outbox may hold it for minutes
  (offline, rate limited, backing off). So a `MailEdit::SetKeywords`, `SetMailboxes` or
  `SetCategories` op carries a `write::StateEdit` naming the **axis** it changes (keywords,
  the mailboxes the message is filed in, categories), and the store applies it to the message
  **in the transaction that queues the op**. The server stays the authority, kept beside the
  message, axis by axis:
  - the store records what the server last reported on that axis for a message with a change
    to it still unsettled (`server_state`, keyed by account, message and axis), and shows it
    with every unsettled change applied, in the order queued; for keywords that is the
    membership rows and the `flags` bitfield;
  - a sync's write is the server's word on the axes it carries
    (`DerivedWrite::state_written`): it replaces that set and the changes go back on top, so
    a sync never undoes a change still waiting. An axis the sync said nothing about (an IMAP
    state change has no categories, most have no mailboxes) keeps what it showed;
  - an accepted change joins the server's set, and one refused for good or withdrawn simply
    stops being applied, so a refusal takes back only its own change and keeps whatever the
    server reported meanwhile;
  - a change accepted after a pass began reading (`ApplyBatch::observed_from`, the pass's
    claim instant) is applied over that pass too, because it may have read the message
    before the change landed;
  - a change that was let go (its outcome unknown, above) stays shown, neither flickering back nor
    outliving the server's word: the first pass that began after it was let go and **ran to its
    end** (`ApplyBatch::ends_pass`) shows what the server holds, whether it writes the message or
    has nothing to report for it. A checkpoint is no end: a growing scope saves one with every
    chunk, and the message may come with a later one. Only a message that still shows what the
    store put there is put back, since an older engine opening the file in between stores what a
    sync read and leaves the `server_state` row behind. A
    change accepted later is applied after it, so it never covers a later choice;
  - a change that would leave a message in no mailbox is not shown: a message is always filed
    somewhere, and where it lands (a Gmail message whose last label goes is in the archive) is
    the next sync's to say.

  A move or a delete is not shown early: hiding a row is the host's to do and undo, and the
  next sync brings the server's word. The rule is the same in both stores, held by the
  contract suite (`outbox_cases/keyword_edits.rs`, `outbox_cases/label_edits.rs`, `outbox_cases/let_go.rs`).

- **An op says which write it is.** `PendingOp::kind` is a `PendingOpKind`, one variant per
  driver, stored in its own column. The payload is an *untagged* serialization of the
  provider-layer request type, and nothing else in the row distinguishes the verbs: a mail
  edit and a report both serialize on `mail:{key}`, every calendar verb on `event:{uid}`, and
  the idempotency key is caller-minted for all but a submission. A drainer cannot dispatch
  what it cannot identify.
  ⚠️ **A row enqueued before v14 has no kind, and is never attempted.** The information was
  never written, and guessing would replay a months-old archive or send against a mailbox
  that has moved on. Such a row is listed by the queue read so a host can show it and cancel
  it, and refused by both claims as `Unknown`. One an older build left `InFlight` is
  released by recovery as a retryable failure, parked in `Pending`, so its dead lease holds no
  resource and the host can still withdraw it.

- **A throttled *read* does not park at all — it reports when to come back.** A scope
  refused by a rate limit fails with `FailureClass::RateLimited` and, where the server named
  an instant, `ApiError::retry_after()`. The engine does not sleep on it: the wait is a
  scheduling decision, scheduling is the host's (`north-star.md`), and a task asleep inside
  a sync call holds a lane of the account's `RequestGate` and stalls that account's *other*
  providers against limits they have not reached. Re-run the same call once the wait has
  passed; a refused read has done nothing and changed nothing. A short wait never reaches a
  host — `engine-http` absorbs it (`http-throttling.md`).
- **A retryable failure parks; it does not settle.** `mark_pending_op` reads the outcome's
  `FailureClass`: one that `is_retryable` puts the op back in `Pending` with `attempts`
  raised and `next_attempt_at` set from `engine_store::retry_delay` (the provider's own
  `retry_after` when it sent one, else 30s doubling to a 30-minute cap), and it becomes
  claimable again when that time passes. **The provider's own number is obeyed past that
  cap** — a server saying "come back in forty-five minutes" is an instruction, not a hint to
  average down — and every HTTP adapter now supplies one where its server named one
  (`http-throttling.md`); before that it was a path nothing ever exercised. It settles as `Failed` only once `attempts` reaches
  `MAX_ATTEMPTS`, **and a send never does** (`engine_store::settles_on_attempts`): the
  message is the user's own work, settling it on a count turns a server that was down for an
  afternoon into a message quietly not sent, and waiting costs nothing because an attempt
  happens only when the host drains. Every other class settles at once: a conflict or an auth
  failure needs recomputation or a human, and backing off changes neither. `Failed` therefore
  means *the outbox gave up*, not *one attempt failed*, and a claim refused for a backoff
  answers `ClaimRejection::Backoff` rather than `Settled`, because the caller must not
  conclude the op is finished. The rule is one function, `engine_store::record_outcome`,
  which both stores and their queue reads call.
- **A parked send says that nothing was sent, and one that does not is held.** `record_outcome`
  parks a send only after a failure that certainly delivered nothing, and writes that in the row's
  `detail`. Schema 28 builds also parked a send after a server error, which can follow a delivery,
  and kept no more than the failure's class, so their rows do not tell the two apart. A send with
  an attempt behind it, a retryable class and no `detail` (`engine_store::is_unproven_send`) is
  therefore shown as `NeedsConfirmation`, and both claims and the host's verbs move it there before
  they decide: no drain sends it, and its copy in Sent or the host's answer resolves it. An older
  build reads `detail` as text and clears it at its own next failure, so a row it touches loses the
  mark.

- **A removal stays listed until a sync has shown it.** The store shows a moved, deleted or
  reported message where it was until a pass reads what became of it, so its op outlives its answer
  in `list_mail_edits` (`engine_store::awaits_sync`): accepted or let go, it leaves in the commit
  that ends a pass which began after it settled; refused or withdrawn, at once. A pass speaks for
  its own scope, so while another scope holds the message the op stays until that one's pass ends:
  on Graph a message keeps its key across folders, and where the destination syncs first the op
  leaves with the destination's next pass. In a folder whose passes never end it stays.
  The payload is the mark: a settled op that still has one is not shown yet. An op an earlier version settled, which has none, is not listed.
- **What the queue takes out of a folder is typed.** `engine_store::queued_removal` reads a move, a
  permanent delete or a report back from its row, for the list reads that hide its message and for a
  host that shows what is under way (`Engine::queued_removals`), so a host does not decode payloads.
  It is why `engine-store` depends on `engine-provider`, which holds the request types and the rule.
  It asks `list_mail_edits`, which leaves the payload of a queued draft unread. A message's resource key is
  `ResourceKey::of_message`, and only that: the watcher reads the message back from it
  (`ResourceKey::message`). The folder left is there only when a move names its source; nothing else
  in the outbox records one.
- **The queue is readable, and withdrawable.** `StoreRead::list_pending_ops(account)` returns
  every row that has not settled, and every send that settled `Failed`
  (`engine_store::stays_listed`), in enqueue order, with its kind, payload, attempts, backoff
  and last failure class. This is what makes the outbox a queue rather than a set of ids a
  caller had to remember: `pending_op_state` answers about one op the caller already holds
  the id of, which a host that has restarted does not. A failed send stays because it is a
  message that has not gone: it leaves the queue only when the host sends it again
  (`retry_pending_op_now`, back to `Pending`) or withdraws it (`cancel_pending_op`).
  `Store::cancel_pending_op` settles a queued op as `Cancelled` (a state of its own: a user
  deleting a queued message is not a failure) and bumps its fence, refusing rather than
  erroring when the op is under a live lease or awaiting confirmation, neither of which can be
  called back. Every op that depends on the withdrawn one goes with it: it could never be claimed,
  and would stay listed for ever.

- **The drainer is what comes back for a queued op.** `engine_sync::drain_outbox` reads the
  account's queue, keeps the ops it dispatches, and takes each under a **targeted** claim,
  because the batch claim would lease kinds it cannot run and hold them for a whole lease:
  the failure #202 removed from the inline path. It dispatches mail only so far
  (`engine_store::is_drained`: `MailSubmit`, `MailEdit`, `MailReport`, `MailDraftPut`,
  `MailDraftDelete`, `MailboxEdit`, `MailLabelEdit`), whose provider calls are complete in the
  payload; a calendar patch or delete takes the `base` event *beside* the request, so
  draining one means re-reading it and re-applying the stored intent, which is the conflict
  recovery and is its own work. Everything else stays queued and untouched, counted as
  deferred. A provider failure is not an error: it is recorded against its own op and
  reported, so one bad recipient does not stop the rest of the queue going out.
  **The host decides when a pass runs** (on reconnect, after a sync, when a user asks). The
  engine holds no timer: the reachability signal is the host's, and polling from here would
  wake a dead network on a battery.
- ⚠️ **`DrainedOp::provider_key` is the only place a caller learns what a queued write
  became.** An op that parked while offline succeeds with nobody watching, and a settled op
  is not in the queue read (`list_pending_ops` returns what is still outstanding), so the
  report is the one channel. A **draft** is what makes this load-bearing: the next save has
  to name the copy it supersedes, and on three of the four adapters the key it resolved to
  is not the one that went in (`providers.md`). A host that drops the report stores a
  second draft beside the first.

- **A draft save carries its keywords in its payload** (`DraftPut::keywords`, defaulted so an
  older payload still reads), so a save queued offline stores them when it drains, and the
  op's name hashes them with the text: a save that changes only a keyword is a write of its
  own. Only the inline save reports what was kept (`PutDraftOutcome::kept`); a drained one
  is read from the next sync, as a Sent copy's keywords are.
- **A queued draft save supersedes the one before it.** A draft is saved *repeatedly*, so
  five saves with no network must not become five rounds of store-and-remove against a
  folder the user is watching. `put_draft_mail` withdraws an unsettled save already queued
  for the same draft before enqueuing, which needs no new primitive: `cancel_pending_op` is
  the same one a host uses. `submit_mail` does so once the send is queued. A save that was on its
  way at that moment and failed since is withdrawn as well, when it turns up in front. Two ops it leaves alone, each for a reason:
  - **One a worker holds**, because its provider call may be in flight and withdrawing it
    would claim to have stopped something that has gone. The resource key serialises the
    new save behind it anyway.
  - **The one this save would itself reuse.** The op is named by a hash of what it would
    store, so saving identical text twice is the *same* op by design; withdrawing it would
    cancel the row the enqueue then dedups onto, leaving the save with nothing to claim.
    (Found by a test, which is the only reason it is not a bug.)
- **A draft's writes serialise on the resource its submission uses** (`draft:<Message-ID>`),
  so saving and sending one composition cannot run at once: whichever is claimed first holds
  the resource and the other waits.

- **A folder change is judged when it runs, not when it was queued.**
  `engine_sync::edit_mailbox` stores a `MailboxChange`: the host's intent, plus `seen`, the
  place (name and parent) the user saw the folder in. It never stores the `MailboxEdit` the
  intent comes to. Its `Create` carries no role: the outbox makes ordinary folders, and a role
  on create (`MailboxEdit::create_with_role`, `providers.md`) is for a host that drives the
  provider directly. Before anything is sent, inline or from the drainer, the op reads the
  folder list from the server and plans against it (`outbox/mailbox_plan.rs`):
  - a folder that is gone, or no longer at `seen`, is a `Conflict`, settled and never
    sent. On JMAP, Graph and Gmail a folder id survives a rename, so without this a
    queued rename would silently overwrite one made in another client while this device
    was offline;
  - a create that finds its folder already made, and a delete that finds nothing, are
    **done** without a request: another client was first, or an attempt nobody saw the
    end of;
  - the name a trashed folder takes inside Trash (`Bills`, `Bills 2` …) is chosen from
    the list as it stands then.
  Every change to one account's tree serialises on one resource (`mailbox-tree`), because
  an IMAP rename moves the key of every folder beneath it. A name outside the engine's
  portable policy (empty, surrounded by whitespace, a control character, `/`) is refused
  before enqueue (`validate_mailbox_name`, in `engine_core::mail` and re-exported here and by
  `engine-api`, which a host can call while the user types), as `InvalidState` with the typed
  `MailboxNameError` as the error's source. It is a policy, not a transport limit, so the
  adapters do not apply it: each refuses only what its own transport cannot carry
  (`providers.md`).
- **An account's labels are a cache the store keeps, changed through the outbox.**
  `Store::replace_account_labels` replaces the account's list whole (`account_label`, one row
  per label in the order the account listed them, the colour as JSON); `StoreRead::account_labels`
  reads it back, and `labels_in_use` reads the label keywords (`LabelId::is_label_keyword`) and
  categories the stored messages carry, from the membership index per scope. Label-kind
  mailboxes (Gmail) are not read from messages: a message's mailbox memberships do not say
  which are labels, so those come from the list. The write takes no lease (a refresh is a
  cache; the latest wins) and forgetting an account or its mail drops it with the other
  account-keyed mail tables.
  - `engine_sync::edit_label` stores a `LabelChange` as a `PendingOpKind::MailLabelEdit`. It refuses,
    before queueing, an account with no `mail_labels()` and a change `LabelChange::check` rejects
    for the account's `LabelSupport`; the drainer runs the same check again. A change to one
    account's labels serialises on one resource, `labels`: a rename makes a new label, and a
    create racing a rename onto the same name must wait for it. A create or rename onto a name
    another label has, ignoring case (the stored list, and for categories the ones messages
    carry), is refused as a `Conflict` before queueing on an account that lists its labels; the
    label being renamed is not another label.
  - A success brings the store up to date: `list_labels` again (only where
    `LabelSupport::listed`), and for a renamed or deleted keyword or category
    `Store::rewrite_account_label` (`LabelRewrite`) renames or strips it on the account's stored
    messages: membership rows (a category matched ignoring case, a message that holds both
    names keeps one) and the `server_state` baselines; `flags` is untouched, since a label
    keyword is never a system one. A Gmail label (a mailbox) is left to the sync. A store
    failure there does not undo the change: `LabelEditOutcome::labels_refreshed` is `false` and
    the next pass fixes it. A store failure recording the outcome is `SyncError::Unrecorded`
    (the account has the change). A pass that read the list before an edit and writes it after
    puts the old list back until the next pass; no lock, it heals.
  - `sync_mail` refreshes the list once per pass, after the folder list, from the first
    provider. A failure does not stop the pass: it is `MailSyncReport::labels` (counted by `is_ok`
    and `first_error`), the stored list stays and the next pass asks again. `refresh_folders` does no account-level work and so does not.
- **A folder the list no longer holds takes its mail with it.** Where message sync is per
  folder (IMAP, Graph) a folder's mail is its own scope, and on IMAP a rename is a new path,
  so the old path's scope would otherwise keep a full copy of the mail that every search
  finds. `forget_vanished_folders` runs after every applied folder list (in `sync_mail`,
  before the fan-out, and in `reconcile_folders`) and forgets each per-folder scope
  (`SyncScope::folder`) the list does not name, through `Store::forget_scope`: objects,
  derived rows **and** cursor, since a folder that returns under the same path must start
  over rather than resume past mail that was dropped. A list that arrives empty judges
  nothing.

- **Enqueue is idempotent.** Every `PendingOp` carries a client
  `idempotency_key`. Re-enqueuing the same key (e.g. after a crash between the
  side effect's commit and the caller learning its id) returns the existing
  `PendingOpId` instead of creating a duplicate.
- ⚠️ **A settled row is the idempotency record — do not prune one.** `UNIQUE (account,
  idempotency_key)` is the whole mechanism above, so deleting a `Succeeded` row re-arms a replay
  of that op, and the ops include **sends**. Its **payload** is another matter: it lives beside
  the row in `pending_op_payload` and goes when the op reaches a state nothing dispatches from,
  by a trigger whose condition is `engine_store::stays_listed` negated, so a send that settled
  `Failed` or awaits confirmation keeps it, and an edit no sync has shown yet gets it back until
  one has. The payload is where the size is (a draft carries
  its attachments): one store with three weeks of drafts held 707 MB of settled payloads in
  1.5 GB. Beside the row it is also written once, rather than again by every claim and outcome,
  since SQLite rewrites a whole record on any `UPDATE` (schema v20).
- **Claim returns only runnable ops.** `claim_pending_ops` excludes any op whose
  `depends_on` are not all in a terminal-success state, and any op whose
  `resource_key` collides with an already-leased op or with an older one that still waits. This both honours offline
  `create → edit` dependency chains (the edit waits until the create's provider
  id is known) and serialises writes to the same provider resource.
- **There are two claims, and an inline driver takes the targeted one.**
  `claim_pending_ops` asks *what may run now* and is the drainer's primitive: ordered
  by id, capped at a batch size, leasing whatever it gets. `claim_pending_op` asks
  *may this op run now*, by id, and is what a driver resolving the op it just
  enqueued needs. Mixing them up is a queue with a head: an op the caller will not
  resolve gets leased and abandoned for the lease's whole TTL, and, worse, the batch
  never reaches an op past its cap, so once an account accumulates more runnable ops
  than the cap, **every** later write is refused and each refusal leaves one more
  behind. That is unrecoverable while the drainer is still future work, which is
  exactly why the targeted claim is not an optimisation.
- **A refusal names its condition.** `claim_pending_op` returns
  `PendingOpClaim::Refused(ClaimRejection::{Unknown, Settled, DependencyUnmet, Busy, Behind, Backoff})`
  rather than an empty result, because the caller acts on the difference: `Busy` is a
  wait and nothing else is. Both stores answer with the batch claim's own predicate —
  runnable means `Pending` **and due**, and in both stores a row with no kind is runnable in
  neither. An `InFlight` op is never runnable as it stands: one whose lease died is recovered
  first ("A write survives its process").
- **Serialising on a resource means waiting, not refusing.** The store defers an op
  whose `resource_key` a live lease holds; the inline drivers wait that out
  (`engine_sync::outbox::RESOURCE_WAIT`, an upper bound on one provider round trip)
  instead of failing. One that an older waiting op holds back is not waited for: that can take
  hours. A host marks a message read when it opens and archives it a
  moment later, so the second write routinely arrives inside the first's round trip;
  a refusal there loses the archive, and with no drainer it loses it permanently.
- **Resolution is fenced.** Each claimed op is leased individually with its own
  fencing token (`OpLease`). `mark_pending_op` takes the `OpLease`, not a bare
  id, and the store rejects a stale token. The outbox path is fenced exactly
  like the sync path: a sync-only fence would let a suspended-then-resumed mobile
  worker clobber an op that was already re-claimed.
- The outbox lease is **account-scoped**, independent of sync scopes.

### A write survives its process

A message the user pressed Send on is never lost and never delivered twice, whatever ends,
stalls or suspends the process at any point of the attempt. Any other write is made again if it
never left, and never made twice. Four rules make it so.

- **The hand-over is recorded before the point of no return.** Immediately before the first
  byte that could deliver the message, or make the first change of any other write, the attempt
  records through the outbox, under its lease, that it is handing the write over
  (`Store::record_hand_over`, reached only through `engine_provider::HandOver`; where that byte
  is on each transport, and how a write that is no send reaches the record, is `providers.md`). A provider writes the byte only once the record succeeded; a record that
  fails (a store error, a lease another worker took) ends the attempt as `Retryable` with
  nothing sent. The record is the token of the attempt that made it, and it is synced to disk
  before the provider goes on, as is every enqueue and every withdrawal: SQLite runs WAL with
  `synchronous = NORMAL`, which a power cut can roll back, and losing the record would make
  a delivered send look like one that never left.
- **A dead attempt is recovered by what the record says, on every path.** An attempt whose
  lease has lapsed is gone (or suspended, which is the same thing to everyone else). The store
  recovers it before any decision about the op, inside the same transaction: both claims, the
  host's verbs (`cancel_pending_op`, `retry_pending_op_now`, `confirm_pending_op`) and
  `recover_interrupted_ops`; the queue read and `pending_op_state` show it as the recovery
  will leave it. Recovery records `engine_store::interrupted_outcome` and bumps the token:
  - a write **with no record** never reached the point of no return, so it is a retryable
    failure due at once: "Send now" sends it, and so does the next drain;
  - a send **with the record** may be in front of its recipients, so it awaits confirmation
    (`NeedsConfirmation`), which no claim takes;
  - any other write **with the record** may have been made: its outcome is unknown, so it is let
    go, or held if it is a draft save, and never repeated. `recover_interrupted_ops` returns a
    count, not which ops these were.

  SQLite keeps the record in `handed_over`: the token of the attempt that made it, or `0` for a
  claimed write that is no send and has not. `NULL` in such a row in flight means an engine that
  recorded only sends claimed it, so it may have been made.
- **A live attempt keeps its lease for as long as it runs.** A large upload on a slow line or
  a server that takes ten minutes to accept a message (`deadlines.md`) outlasts any fixed
  lease, so the worker renews it every third of its TTL (`engine_sync::outbox::holding`,
  `Store::renew_pending_op_lease`) and stops when the attempt ends. A renewal refused as
  stale means another worker recovered the op (a suspended process past its lease); the
  record decides what is left: an attempt that had not handed over cannot any more, and one
  that had can still report its outcome.
- **Only the attempt that handed over, or the host, settles a send it may have delivered.**
  `mark_pending_op` hears one stale lease: that of the attempt whose record a recovery
  parked the send under, because it alone can know what happened (a process suspended mid-send
  that resumes). Otherwise a `NeedsConfirmation` send resolves by its copy in a Sent mailbox
  (`engine_sync`'s `sent_copies`), or by `Store::confirm_pending_op`:
  `Confirmation::Delivered` settles it, `NotDelivered` makes it due at once under a new
  token, so a late answer from the old attempt cannot settle the new one.

What the server says after the hand-over decides the rest: a refusal it states (an SMTP
`4xx`/`5xx` to the end of the message, an HTTP `4xx`, a JMAP `SetError`) is classified as such
and clears the record, so the next attempt starts clean; an answer that never comes, cannot be
read or is a server error that states no refusal is `NeedsConfirmation` (`providers.md`).

`recover_interrupted_ops` assumes the previous process has ended, as `abandon_sync_leases`
does. A store shared with a process that has not (an app and its background task) loses
nothing by it: the record is fenced, so a recovered attempt that had not handed over cannot
any more. The outbox's write transactions take SQLite's write lock up front
(`BEGIN IMMEDIATE`), so two processes claiming one op queue on `busy_timeout` and one wins,
rather than one failing with `SQLITE_BUSY`.

## Revised trait

```rust
#[async_trait]
pub trait Store: Send + Sync {
    // Read-only inspection. Never plan a write from this.
    async fn load_sync_state(
        &self,
        account: AccountId,
        scope: &SyncScope,
    ) -> Result<Option<SyncState>>;

    // Sync writer path. The lease pins (account, scope) + fencing token, so the
    // apply call carries no loose account/scope args to disagree with it.
    async fn claim_sync_scope(
        &self,
        account: AccountId,
        scope: &SyncScope,
        req: LeaseRequest,
    ) -> Result<SyncClaim>; // { lease, state: Option<SyncState> }

    async fn apply_sync_update<T>(
        &self,
        lease: &SyncLease,
        batch: ApplyBatch<'_, T>,
    ) -> Result<SyncApplied>
    where
        T: SyncObject + Serialize + Send + Sync;

    async fn apply_maintenance(
        &self,
        lease: &SyncLease,
        derived: &DerivedWrite,
    ) -> Result<()>;

    async fn release_sync_scope(&self, lease: SyncLease) -> Result<()>;
    async fn forget_scope(&self, lease: SyncLease) -> Result<()>; // objects, rows, cursor
    async fn abandon_sync_leases(&self) -> Result<usize>; // startup recovery only
    async fn recover_interrupted_ops(&self) -> Result<usize>; // startup recovery only

    // Outbox.
    async fn enqueue_pending_op(
        &self,
        account: AccountId,
        op: PendingOp,
    ) -> Result<PendingOpId>; // idempotent by (account, op key); PendingOp carries no account
    async fn list_pending_ops(&self, account: AccountId) -> Result<Vec<PendingOpRow>>;
    // and `list_unconfirmed_sends`, its sends awaiting confirmation, and `list_mail_edits`, its
    // edits and reports of messages: neither reads another op's payload
    async fn cancel_pending_op(
        &self,
        account: AccountId,
        op: PendingOpId,
    ) -> Result<Option<OpRejection>>;
    async fn claim_pending_ops(
        &self,
        account: AccountId,
        req: LeaseRequest,
        limit: usize,
    ) -> Result<Vec<LeasedPendingOp>>; // runnable ops only; the drainer's primitive
    async fn claim_pending_op(
        &self,
        account: AccountId,
        op: PendingOpId,
        req: LeaseRequest,
    ) -> Result<PendingOpClaim>; // Leased(..) | Refused(ClaimRejection)

    async fn record_hand_over(&self, lease: &OpLease) -> Result<()>; // before the point of no return
    async fn renew_pending_op_lease(&self, lease: &OpLease, ttl: Duration) -> Result<()>;
    async fn mark_pending_op(
        &self,
        lease: &OpLease,
        outcome: PendingOutcome,
    ) -> Result<()>;
    async fn retry_pending_op_now(&self, account: AccountId, op: PendingOpId)
    -> Result<Option<OpRejection>>;
    async fn confirm_pending_op(
        &self,
        account: AccountId,
        op: PendingOpId,
        confirmation: Confirmation, // Delivered | NotDelivered
    ) -> Result<Option<OpRejection>>;
}
```

The provider-neutral sync data shapes (`SyncScope`, `SyncState`, `SyncUpdate`,
`PendingOp`, `PendingOutcome`) live in `engine-core`; the lease, batch, and
fencing vocabulary lives in `engine-store`, beside the trait that issues it. The
trait is **encryption-agnostic** — at-rest encryption is a `store-sqlite`
construction detail (plain SQLite over OS file encryption by default, SQLCipher
opt-in), so the same contract holds either way. A small `StoreRead` companion
(lease-free object/key inspection, plus `account_scopes` to enumerate an account's
claimed scopes, `scope_objects` to batch-read a scope's objects, `object_payloads` to read the
named ones of a scope in one statement per 500 keys (what `Engine::messages_by_keys` asks of each
mail scope, so resolving a set of keys is a query per scope, not one per key and scope), and `list_mail` to read
a mailbox list — a window, a conversation, named messages, one mailbox over a span of time, or the newest mail filed in chosen mailboxes —
without reading the mail around it, beside `oldest_in_mailbox`, how far back the store holds a
mailbox, and the counts, `mailbox_counts` for every mailbox and `mailbox_counts_of` for one; see
"Counting a mailbox") backs the contract suite and the read path.

Supporting types (abbreviated):

- `SyncScope` — enum over `JmapType { account, ty }`, `ImapMailboxList { account }` (the IMAP folder-list container), `ImapMailbox { account, mailbox }`, `DavCollectionList { account }` (the CalDAV/CardDAV collection-list container), `DavCollection { account, collection }`.
- `SyncLease` / `OpLease` — opaque, store-issued; expose fencing token, bound identity, and expiry.
- `Keyed` — one accessor (`provider_key`) for anything a sync carries, whole object or partial, so a carrier can key what it holds without knowing which it is.
- `SyncObject: Keyed` — what a sync pass reports changes to. Names the object's partial form (`Patch`) and how it is persisted (`to_payload`, which mail overrides to write a `MailContent`). `ApplyBatch<'a, T>` and `apply_sync_update` are generic over it.
- `DerivedWrite` — precomputed FTS rows, structured-filter rows (scalar index rows
  plus the address/participant/membership junctions), and bounded
  `event_occurrence` rows, plus their tombstones; the store writes them, never
  computes them. The full-text and structured rows are projected by pure
  `engine-core` functions (`engine_core::search_index::{project_message, project_event}`,
  carried in via `DerivedWrite::push_mail`/`push_event`); occurrence rows come from
  `engine_recurrence::expand`, and each carries the `tzdata_version` it was expanded
  under (so a tzdata bump can find and re-expand exactly the affected rows). Junction
  and scalar rows **replace** per object on replay (idempotent), and
  `DerivedWrite::removed` is applied **before** the upserts, so a re-expansion batch
  (`{ removed: [event], occurrences: [fresh] }`) clears an event's stale occurrences
  and writes the fresh ones in one transaction. A small
  `StoreRead::index_row_counts` inspection backs the shared contract's structured-row
  parity case.
- `LeaseRequest { owner: WorkerId, ttl: Duration }`.
- `PendingOp { idempotency_key, depends_on: Vec<PendingOpId>, resource_key: ResourceKey, payload }`.
- `PendingOutcome` — `Succeeded { provider_key }` | `Failed { class, retry_after }` | `NeedsConfirmation { .. }`.

## Error classification

Store errors map onto the provider taxonomy in `providers.md`:

- `StaleLease` — token superseded; **not** retryable as-is. Re-claim, recompute,
  reapply.
- `ScopeHeld` — a live lease exists; retryable after backoff.
- `Conflict` — optimistic write conflict surfaced from the store (e.g. snapshot
  vs concurrent delta); recompute.
- `NotRunnable` — an op was asked to resolve but its dependencies regressed.

## Required tests

Lock these as failing tests before implementing the store:

- A write under a superseded lease is rejected with `StaleLease`; the winning
  writer's data is intact.
- `mark_pending_op` under an expired `OpLease` is rejected after the op was
  re-claimed.
- `mark_pending_op` records `Failed` and `NeedsConfirmation` outcomes distinctly,
  and a lease naming an op with no row is rejected as `StaleLease` (not silently
  applied); an unknown op id reads back no state.
- `claim_pending_ops` never returns an op with unsatisfied `depends_on`, nor two
  ops sharing a `resource_key`, and returns at most `limit` runnable ops.
- Re-enqueue with a duplicate `idempotency_key` returns the original id and
  creates no second op.
- Replaying an identical `ApplyBatch` after simulated crash leaves identical
  state (idempotent).
- A snapshot `SyncUpdate` tombstones exactly the local rows absent from its id
  set, and nothing else.
- A `PendingReconciliation` whose op changed state between planning and apply is
  skipped, and the incoming object is stored without loss; one whose op is still
  in its expected state resolves the op to `Succeeded` in the apply transaction.
- A `release_sync_scope` under a superseded lease is a no-op and does not free a
  scope a newer lease holds.
- `forget_scope` drops the scope's objects, derived rows and cursor and frees it, leaving
  every other scope alone; under a superseded lease it is rejected as `StaleLease`.
- `abandon_sync_leases` frees held leases without clearing cursors, and fences out
  the abandoned worker by bumping the token.
- `recover_interrupted_ops` takes an interrupted send that recorded its hand-over to
  `NeedsConfirmation`, where no claim reaches it however long ago its lease lapsed, and lets an
  edit that did go; a write that did not goes back to `Pending`, due at once, with its payload. It
  fences the dead workers (all but the right of the attempt that handed a send over to report),
  leaves an op nobody held untouched, and changes nothing on a second call.
- The hand-over record is written under the current lease only; a dead send with no record
  is retried and one with a record awaits confirmation on every path (both claims, the
  host's verbs, the queue read); a definitive refusal clears the record; a confirmation ends
  the old attempt's right to report; a renewed lease keeps a slow attempt its own and lapses
  once renewal stops; a send that settled `Failed` stays listed with its payload until it is
  sent again or withdrawn, and a transient failure never settles one
  (`contract/outbox_cases/hand_over.rs`). SQLite adds the restart, the upgrade of a store
  with a send in flight, and two stores on one file (`outbox_ops/restart_tests.rs`).
- Container-before-member apply ordering holds, including under snapshot
  tombstoning. (The store enforces per-scope snapshot tombstoning and keeps
  scopes independent; the cross-scope *apply order* itself is an orchestrator
  invariant, locked in `engine-sync` rather than in the store.)

### Counting a mailbox

`StoreRead::mailbox_counts` gives each mailbox's total and unread count, `mailbox_counts_of` those
of one mailbox. A message in two mailboxes counts in both, and one held in two scopes counts once
per scope. An empty mailbox has no entry in the first and is `0 / 0` in the second. The counts are
queries over indexes, not stored numbers, so there is nothing to keep in step. SQLite answers them
per scope of the account, in one read transaction, and reads no page of the wide `message` row:

- **The total** is a range of `membership_lookup`, so it costs the mailbox's size (the account's,
  for every mailbox), a few bytes a message. It does not look the message up: every path that
  writes a mailbox membership writes its message in the same transaction, and every delete takes
  both. No foreign key holds this, so a new write path must (`derived_ops`' tests pin it).
- **The unread** walk the partial index `message_unread (scope_key, provider_key, flags) WHERE
  (flags & 5) = 0` (v29) and probe the membership of each. This costs **the scope's unread mail**,
  not the mailbox's: where one scope holds all of an account's mail, a small mailbox costs what a
  large one does. An account that has read nothing is the slowest case. In return, marking a
  message read or unread writes an index entry too.

The unread rule is `MailFlags::is_unread`. The queries take its mask from `MailFlags::READ_MASK`;
the index holds the mask as a literal, as a schema step never changes. SQLite uses a partial index
only where the query's condition is the index's, and the queries name the index, so a rule that
moved without a new index fails every count rather than answering wrongly.

### A store says where its schema stands

`StoreRead::schema_status` is part of the contract, not one backend's extra: `SchemaStatus`
carries the version the data is at, the version the build expects, and — when opening upgraded it
— the version it moved *from*. A future `store-postgres` answers the same question, and a host
asking it never branches on which backend it is talking to. A backend with no persistent schema
(the in-memory reference store) reports `version == expected` and never migrates.

`migrated_from` is captured **at open**, because that is the only moment the previous version
exists; re-reading afterwards would report the current version as though nothing had moved. It is
`None` for a fresh store as well as an already-current one, so a host that logs the pair says
nothing on an ordinary launch and prints `7 → 9` exactly when that is the answer to a support
question. A store found *ahead* of the build is refused at open rather than reported, since
reading it could misinterpret a shape this build does not know.

### Several openers of one file

Threads, or an app and its background task, may open one path at once: a new file, or one an
older build left. Whatever opening does once per file is therefore decided under the lock it
writes with, never on what was read before it:

- **A schema step** takes the write lock (`BEGIN IMMEDIATE`), reads `user_version` again and is
  left out if another opener applied it. An opener that applied no step reports no
  `migrated_from`. A store already current is opened without the write lock, so an open does not
  wait for a sync that is committing.
- **The normalizer version** is compared again under the lock, so a second opener does not clear
  the cursors a first one's sync has written since. The schema version is read there too: an
  older build does not record its normalizer version in a store a newer one has upgraded.
- **A cursor another build's note clears** is chosen by the statement that clears it, under the
  lock; an open that finds none takes no write lock.
- **The switch to WAL** is tried again on `SQLITE_BUSY` (`pool::enter_wal`): the busy timeout
  does not cover it on a file not yet in WAL.

A whole upgrade may take longer than the five-second busy timeout, and an opener waiting for it
may never get the lock between two steps: SQLite polls for a lock and keeps no queue. An opener
whose wait runs out therefore reads `user_version` again, which needs no lock in WAL. If it
moved, the opener waits anew, and if the store is current it goes on without the lock. Only five
seconds without a committed step, one long data step say, fail the open, with
`StoreError::Backend` ("database is locked"), whose class is retryable. Each step commits whole
or not at all, so the store is then at some version, and the next open goes on from there.

The refusal of a store newer than the build is a `StoreError::Backend` too and so has the same
class, but it does not pass with a retry: only a build that knows the schema opens the store.

### A migration that moves data pins its SQL to its own version

Most steps are DDL only; v10, v18 and v26 also move data (`Migration::filled`). A data move runs
against the schema **as of that step**, and the live write path moves on, so a backfill must write
its own SQL rather than borrow `derived_ops`. Sharing the live upsert means a later migration
silently breaks an earlier one's backfill: adding columns in one step broke the backfill written
two steps earlier, against a store that had none of them. The migration tests catch it because
they build each step against the schema as of the step before.

### A step that rewrites keys covers every table that holds one

Schema v26 (`dav_rekey`) gives every CalDAV and CardDAV href its canonical spelling in the
keys, payloads and queued writes of the DAV accounts. A table that holds a DAV id is listed in
`dav_rekey::keyed` or rewritten by hand there; one that holds none is named in the introspection
test with a reason, so a table or key-like column added later fails that test until someone
decides. A queued write is read as the type its `PendingOpKind` names, with no wildcard arm. The
step never writes a cursor (an epoch-less cursor is a snapshot) and clears `collection_tag`, so
the first listing after the upgrade syncs every DAV collection. See
`docs/design/canonical-dav-hrefs.md`, "Store migration".
