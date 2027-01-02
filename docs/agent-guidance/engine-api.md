# `engine-api` — the host facade

`engine-api` is the stable entry point for a **sync host** (`north-star.md` →
"Hosts"): one that syncs a window into the engine's store and writes through the
outbox. It is that host's **composition point**: instead of wiring `engine-store`,
`engine-sync`, the providers, a search layer, and a clock together, a sync host —
mobile (UniFFI), desktop/daemon (the C ABI), the CLI, or a server — drives the
engine through this crate. It is a convenience, not a gate: any host may use the
provider layer directly, as a transfer host always does, and a direct host gets
its own store-less facade, `engine-direct` (planned). So the store-less `Account` contract
(`providers.md`, "One account, explicit endings") is not re-exported here: a host that uses it
depends on `engine-provider` and its adapters.

This doc is authoritative for the facade's shape and the order its slices land.
Read it before touching `engine-api` or adding a binding/reference-host seam.

## What it is

- An [`Engine`] owns **one durable [`SqliteStore`]** driven by a host wall clock
  ([`SystemClock`]), and exposes high-level operations over it.
- Hosts call `Engine::open` (with the `BuildId` of their release: one that changes with every
  release and is the same in all its processes) / `open_in_memory`, then `sync_mail` /
  `sync_calendar`; build a mailbox list with `mail_window` (the projected rows a list renders,
  across any set of accounts in one ordered answer) for an account-wide window, or `mailbox_window` (the newest rows filed in
  chosen `(account, mailbox)` pairs, each matched within its own account) for **a folder's list or
  a unified inbox**: filtering `mail_window` to a folder shows nothing for a quiet folder whose
  mail is older than the account's newest `limit` rows. Its next rows are `mailbox_page` after the
  last row's `place()`; fewer than `limit` is the end of what is stored, not of the server's
  folder. Those two read what is stored. **A list on screen is `mail_list_page`**, by
  message or by conversation (`MailListGrouping`), kept current by `mail_list_changes` with the keys
  `watch_mail` tells after every write. Both leave a message out of the folder a queued move, delete
  or report takes it from until a sync has shown it; `queued_removals` lists those still under way. A list the person sorted or narrowed
  (unread, flagged, with files, addressed to them; by sender, subject, size, importance, flag) is
  `mail_list_ordered`, counted by `mail_count`: it ranks the whole folder before the window is
  cut, so the first page is the true top of the order. Complete its conversations with
  `mail_on_threads` and resolve a named message with `mail_by_keys`; read one mailbox's messages between two instants with
  `mail_in_mailbox_between` (newest first, capped, with the oldest date the store holds for that
  mailbox beside them, so a host can tell "nothing older exists here" from "nothing older was
  synced"); read `mailboxes` / `messages` /
  `calendars` / `events` and `search_mail` / `search_calendar` (which now also
  matches fetched **body** text); open a message with `message_body` (fetch-on-demand;
  caches the raw bytes on disk and the extracted text in SQLite, so reopen is a fast
  SQLite read and the body becomes searchable), plan a bulk body-warming pass with
  `mail_missing_body` (the newest synced messages whose body text is not yet
  cached — a host feeds each through `message_body` to make its window readable
  offline), resolve inline CID resources with
  `message_inline_parts`, list ordinary downloadable attachments with
  `message_attachments`, fetch a selected attachment with `message_attachment`,
  hand a host the delivered bytes themselves with `message_source` (the read behind
  exporting a message to a file — cache-first on the same blob, so it is the *original*
  message and not a re-serialization of the projection),
  read a message the host holds on its own, with no account behind it (a saved `.eml`), with
  the free functions `read_message` and `extract_attachment` (`mime.md`, "A standalone
  message"),
  recognize a meeting invitation with `message_scheduling` (the inbound iMIP read —
  cache-first on the same raw source, so it costs no extra fetch; it *reports* what
  arrived and deliberately makes no decision, because whether to offer an RSVP is a
  product rule over the `METHOD` plus an `ATTENDEE` matching one of the account's own
  addresses — see `calendar-semantics.md`); and
  write with `submit_mail` (send) / `edit_mail` (mark-read/flag, move, delete) /
  `create_calendar_event` / `patch_calendar_event` / `delete_calendar_event`
  (+ `put_calendar_document`, the iMIP RSVP escape hatch) / `pending_op_state`, and change
  the folder tree with `edit_mailbox` (create, rename or move, trash, delete: a
  `MailboxChange` carrying where the user saw the folder, checked against the server's list
  before anything is sent), which re-reads the folder list afterwards; after a drain pass
  lands a queued one, `reconcile_folders` is that same re-read.
  Labels: `labels(account)` reads the stored list (offline), then the labels the account's
  messages carry that it does not list, as `Label::new(id, keyword or category name)` with no
  colour (a category already listed under another capitalisation is not repeated);
  `label_support(provider, account)` says what the account lets a host do (`None` where the
  provider keeps no labels); `edit_label` changes the list through the outbox
  (`LabelEditOutcome::label` is the new id after a rename on an account where a label is its
  name) and the stored list and messages show the result when it returns (`LabelEditOutcome::labels_refreshed`).
  Contact hosts use `sync_address_books`, source-bound `sync_contact_cards`, or
  combined `sync_contacts`; browse via generation-bound `people_page` and
  `person`, or read every match at once with `people` (the same `PeopleFilter` and order, plus
  the address books each match is filed in, so a host drawing the whole list reads the index
  once rather than once per page); list one account's books with `address_books` and one person's live
  source cards with `person_sources` (the two reads a host needs *before* a write:
  where a new card may go, and which stored card a person's values live in, since a
  person is several cards and a merged person's values must not be written back into
  one account's book); write one explicit destination with `create_contact` /
  `patch_contact` / `delete_contact`; fetch authenticated media with
  `contact_photo`; and compose recipients with `recipient_suggestions` plus the
  history-forget/clear methods. Unsupported destination fields are rejected
  before enqueue and successful writes refetch the canonical card.
  `contact_destinations(adapters)` enumerates the explicitly **writable** books
  and takes no account: each adapter is already bound to one, so an account
  parameter could only re-state what the caller chose when it assembled the
  list. A read-only source belongs in an address-book listing, never in a "save
  to…" picker. Group membership is a `PeopleFilter` field, and `contact_photo`
  is fingerprint-cache-first. A JMAP adapter must be rebound to each discovered
  opaque address-book id with `with_contact_address_book` before it is supplied
  as a host-facing destination — unbound, it offers no destination at all.
  `Person::display_name` is an `Option`: a person with no name and no address
  has none, and the host — not the engine — chooses what to call them.
- `message_previews(account, keys, max_chars)` reads short text previews from the body text
  already cached in the store: no provider, no network; a key with no cached body is absent from
  the map. It is not a second source of the list snippet: a row's `preview` stays the provider's
  or the one derived (200 chars) when the body was first cached, and both come from
  `engine_mime::preview_from_body_capped`.
- `mailbox_counts(account)` gives each mailbox's total and unread message count from the index
  alone, for a folder list's badges (an empty mailbox has no entry; counts are of the mail this
  device holds, not the server's totals; the server's own counts are `Mailbox::total_count` and
  `Mailbox::unread_count` on the mailbox itself, `None` where the provider reports none).
- `mailbox_counts_of(account, mailbox)` is the same count for **one** mailbox, at the cost of that
  mailbox's size and the unread mail of the scopes read, where `mailbox_counts` costs every
  message of the account (`store-and-sync.md`, "Counting a mailbox"). Use it where one folder is
  on screen, such as a folder switch comparing the held count with the server's; use
  `mailbox_counts` for a folder list's badges, which need every mailbox. An empty mailbox is
  `0 / 0`, not a miss, and the two agree for every mailbox.
- `forget_account(account)` removes one account's stored data; `forget_unlisted_accounts(keep)`
  garbage-collects every stored account the host does not list (`stored_accounts()` names what
  the store holds) and refuses an empty keep-set; see `store-and-sync.md`, "Forgetting an account".
- **A calendar grid reads `occurrences_in`, not `events`.** `events` returns the
  projected envelope — a recurring series is one object, at its series start — so a host
  that lays *that* out shows a weekly meeting in exactly one week. `occurrences_in(account,
  window)` returns the materialized instances overlapping a half-open UTC window, each
  pointing back at its master for the title/participants. Pair it with `to_local` /
  `day_bounds_utc` (the only UTC→local direction the engine offers, so a host never
  bundles a second tzdb) to build the window and place a row in a day column.
- **Widen the horizon with `expand_horizon`; a re-sync will not.** Sync expands only what
  its delta *changed*, so reading a window no sync ever materialized returns empty —
  permanently, no matter how often the host re-syncs. `expand_horizon` re-derives the
  stored events over a new window with no network, and is also the path for a display-zone
  or tzdata change. Call it on launch even over an unchanged window: a calendar expanded
  under an older tzdata release is redone then, and every other one is skipped. Both it and
  `sync_calendar` report the events they could **not** expand (`unexpandable`): those materialize zero occurrences and so render nowhere, and
  the host is expected to surface that rather than lose them silently. `sync_calendar` also names
  the events it could not **read** (`EventSyncReport::unreadable`, `providers.md`), only in the pass
  that met them: log the count and each reason, and not the key, which can hold an address. They
  come back by themselves with a release that reads them, if the host names its release at open
  (`Engine::open(path, Some(BuildId::new(…)))`). A calendar another
  pass holds is **waited for**, not answered `Busy`: the holder expands only what it changes,
  so nothing else would widen it, and a host has nothing better to do than ask again.
- **Fetch a further range with `reach_calendar`; expanding will not.** `expand_horizon`
  re-derives what the store holds, and on a windowed transport (Graph, Google) the store holds
  only the window the calendar's cursor was opened over: the host's horizon at the first sync.
  A page past it would render its repeating series and lack its one-off events.
  `reach_calendar(provider, account, range)` makes the store hold every event in `range` and
  keeps them current: a range inside the recorded window asks nothing, and one past it reopens
  the cursor over the union. It answers per calendar (`CalendarReach::failures`); a failed one
  records nothing, so asking again fetches again. A host paging past its horizon calls both, in
  either order, in coarse steps — each reopen re-reads the whole union.
- **A provider key resolves to one *message*, not to one row.** The store's key is
  `(scope, key)`, and two of an account's mail scopes can hold the same key: a Microsoft
  Graph move keeps the message's immutable id and Graph mail sync is per folder, so between
  the destination folder's delta and the source folder's, both scopes hold it. `mail_by_keys`
  therefore returns **two rows** in that window — a host reading rows sees the store's truth —
  while `messages` / `messages_by_keys` return **one** `Message`, composed from the row with
  the later `last_modified`. The payload is the message's immutable half and is the same bytes
  in either scope, so only the row's filing differs, and the later modification time is the
  move. Do not "simplify" `compose` back into a `HashMap` collect: that resolves the duplicate
  by whichever scope the read visited last, which is a coin flip between the old folder and the
  new one (`tests/sync/folder_scopes.rs` asserts both sort orders for exactly this reason).
  The read
  surface enumerates the account's scopes and filters by `SyncScope::object_kind`, so
  the facade never hard-codes which scopes a provider uses. The return values (e.g.
  `MailSyncReport`, `Vec<Message>`, `Vec<Event>`, `SearchResults`, `SubmitOutcome`) are
  the host's feedback.
- Providers are **host-constructed**, not owned by `Engine`: the host builds each
  provider — passing one shared `engine_tls::TlsClientConfig` for the account
  (`tls.md`) — and hands it to `sync_*`. Exposing the `TlsPolicy` over the bindings
  is a later slice.

## What it is not

- It is **not** a second home for domain logic. Normalization, projection,
  recurrence expansion, the store contract, and sync orchestration stay in their
  crates; `engine-api` only composes them.
- It is **not** provider-aware. It never switches on protocol or names a concrete
  provider — see the provider-agnostic invariant below.

## Key decisions

- **Concrete store, not `dyn Store`.** SQLite is the engine's first store, and the
  search and other conveniences live on `SqliteStore` (inherent methods), not on
  the `engine_store::Store` trait. The facade therefore holds a concrete
  `SqliteStore<SystemClock>`. Other stores are host adapters; if a second store
  ever ships, that is the point to introduce a store-selection seam, not before.
- **The wall clock lives here.** `engine-store` ships only `ManualClock` for
  deterministic tests and never reads wall-clock time itself; the engine's time
  source stays one injected seam. `engine-api` supplies the real one
  (`SystemClock`, built from `time::OffsetDateTime::now_utc()`, with
  its fraction, because the store orders an accepted change and the start of a pass within one
  second; it is a wall clock, so cross-step
  ordering rests on the TTL + `StaleLease` reclaim, not on the clock). It is
  crate-internal (`pub(crate)`) for now — nothing public accepts a clock — and
  becomes public when a clock-injection constructor lands (see deferred seams
  below). Keep new real-world I/O seams (clock, later: network policy, blob roots)
  on this side of the boundary.
- **Generic over `Provider`.** `sync_*` take `&impl Provider`, so the facade is
  provider-agnostic and a host passes a `provider-jmap` / `provider-imap` /
  `provider-caldav` adapter. (The `engine-sync` free functions are generic over
  `P: Provider`. A host that picks a concrete adapter at runtime can hold a
  `Box<dyn Provider>` and still call them: `engine-provider` provides a blanket
  `impl<P: Provider + ?Sized> Provider for Box<P>` that delegates every method to the
  box's contents — kept there, not special-cased in `engine-api`. `Provider`'s
  supertraits (`CalendarSync`, `CalendarWrites`, `MailboxWrites`) and `ContactsProvider`
  have the same blanket impl, and need it for the same reason. A host that wraps an
  adapter in a `Provider` of its own implements each supertrait too, forwarding to the
  inner adapter, or the wrapper answers with the rejecting defaults.)
- **Host-config is hardcoded in this slice, by design (deferred seams).** An
  `Engine` stamps a fixed `WorkerId` (`"engine-api"`), uses a fixed `LEASE_TTL`
  (5 min — a generous safety bound, not a deadline; the sync loop re-claims and
  recomputes on `StaleLease`), and constructs its own `SystemClock`. The durable
  docs describe all three as host-controlled seams — host-assigned worker identity,
  a *"TTL (host-tunable via the injected clock)"* (`store-and-sync.md`), and an
  *"injectable clock/time source"* (`north-star.md`) — and the engine layers below
  honor them; the **facade just does not expose them yet**. Host-supplied worker id
  (for multi-device lease attribution), host-tunable TTL, and clock injection (for
  deterministic facade tests) are deferred to a later slice; threading them through
  `open()`/`sync_*` then is an additive change. Until then, fencing tokens (not the
  worker id) still serialize writers correctly.
- **Concurrent same-scope syncs resolve to `Busy`, not corruption.** `Engine` is
  `Send + Sync`; share one as `Arc<Engine>`. Two syncs of *different* scopes run in
  parallel, but two of the *same* `(account, scope)` cannot both hold its lease: the
  store returns the retryable `ScopeHeld`, the sync loop surfaces it (it recovers
  only `StaleLease`), and the facade maps it to `ApiError::Busy` — a distinct,
  retryable signal separate from `ApiError::Sync`. A *sync* does **not** itself
  queue or auto-retry; a host serializes per account or retries on `Busy`. If a
  future slice wants transparent serialization, add a per-account async lock in the
  facade — do not widen `run_scope` to swallow `ScopeHeld`. The calendar maintenance calls
  are the exception, because the holder would not do their work: `expand_horizon` and
  `reach_calendar` wait out a held scope (`store-and-sync.md` → "A held scope is waited for")
  and never answer `Busy`.
- **Abrupt process recovery is explicit.** A host that knows prior workers for the
  store are gone after process death can call `Engine::abandon_sync_leases` once at
  startup. It clears held scope leases and bumps their fencing tokens while
  preserving cursors, so a cold backfill resumes from its last committed checkpoint
  immediately instead of waiting for the fixed `LEASE_TTL` or clearing state. This
  is not a normal `Busy` recovery path for live in-process contention.
  `Engine::recover_interrupted_ops` is its outbox half and is called beside it. A write the
  dead process left in flight is due again at once when it had not yet been handed to the
  server. One that had may have been made, so it is not repeated: a send or a draft save awaits
  confirmation, and any other change is let go (`engine_store::interrupted_outcome`,
  `store-and-sync.md` → "A write survives its process"). The call returns how many it recovered,
  not which: `outbox` lists those that are due or held, and the next sync shows what became of a
  change that was let go. Without the call the same is decided later, by whichever write path
  meets the attempt once its lease has lapsed.
- **The outbox answers for every send until the host does.** `Engine::outbox` lists what has
  not settled and every send that settled `Failed`, payload included (`queued_draft`), so a
  message that could not be sent stays in front of the user. A host offers three verbs on a
  row: `retry_pending_op_now` ("Send now", and "Send again" on a failed send),
  `cancel_pending_op` (withdraw, which is also how a failed send is dismissed) and, on a send
  awaiting confirmation, `confirm_pending_op` with `Confirmation::Delivered` ("it was sent")
  or `NotDelivered` ("send it again"). A send whose copy syncs into a Sent mailbox is
  confirmed without asking.
- **What a host says about a write nobody can vouch for** depends on what it was:
  - **Awaiting confirmation is not always a send.** Read the row's `kind` before asking "was this
    sent?". A `MailDraftPut` there is a draft whose words may be in the outbox alone. It is not
    queued: nothing saves it until someone decides, so the question is "save again or give up?".
    `NotDelivered` saves it again (at worst a second draft), `cancel_pending_op` gives it up,
    `Delivered` says it was found on the server, and the next save of the same draft replaces it
    without asking.
  - **Any other change is let go.** The call that made it fails with `ApiError::may_have_applied`,
    or a drain reports `AwaitingConfirmation` for it, and from then on `outbox` does not list it.
    A keyword, label or category stays shown until a sync says what the server holds, and may then
    change back by itself. Nothing is to be retried: the user looks, and makes the change again if
    it is missing.
  - **An older change a newer one replaced is withdrawn** without being sent, and leaves `outbox`
    too: a folder renamed twice while offline gets its last name alone, a message moved twice out of
    one mailbox goes to the last one alone. That is no failure. A drain lists them in
    `DrainReport::withdrawn` (`WithdrawnOp` has every case), and such a pass is not idle.
- **A write can be queued behind an older one.** Writes to one message, draft, folder tree or label
  list are made in the order they were asked for, so one asked for while an older one waits is not
  sent at once. `edit_mail` answers `MailEditSent::Queued`; every other mail write, a send included,
  fails with an error whose `ApiError::is_queued()` is `true`. It is no failure and must not be
  asked for again: the next `drain_outbox` makes both. Drain once the network is back, before new
  writes pile up behind the old ones. The op id both answers carry is that of the write asked for.
  What it waits behind is the oldest row of `outbox` with the same `resource_key`: `next_attempt_at`
  says until when, `failure_class` why. After a throttle that can be as long as the server asked for;
  `retry_pending_op_now` tries sooner, `cancel_pending_op` gives it up.
- **What a host has to handle around writes**, in one list:
  - *Queued.* `MailEditSent::Queued`, or an error whose `ApiError::is_queued()` is `true`, from
    `submit_mail`, `put_draft`, `report_message`, `edit_mailbox` and `edit_label`. `SyncError` is
    `non_exhaustive`: a host that matches `SyncError::Outbox(_)` as "queued" reads `Queued` as a
    refusal, so ask `is_queued()`.
  - *Awaiting confirmation that is not a send.* Look at the row's `kind`: a draft save is held too,
    and its question is "save again or give up?".
  - *A change let go.* `ApiError::may_have_applied()`: not listed, not retried, shown by the next sync.
  - *Withdrawn work.* Take the ops in `DrainReport::withdrawn` off any list of what is to be sent;
    `is_idle()` is `false` when there are any. A write made at once withdraws the same ones and
    names none, and a pass that ends in an error has no report, so read `outbox` again after either.
  - *The newer change refused.* A message or a label then has neither change: the older was
    withdrawn before the newer was sent. Say that nothing was changed, and show what the next sync
    brings. For a folder the older change is still made, by the next drain.
  - *A report withdrawn by a move.* Junk reported while offline, then moved: the message is moved and
    the provider is never told the verdict.
  - *Moves in a chain.* A→B waits and B→C is asked for: both are made. The message ends in C on
    JMAP, Gmail and Graph. On IMAP the second is a `Conflict` and the message stays in B, because
    the first gave it a new key; "not junk" and then a move out of the Inbox ends in the Inbox. On
    JMAP and Gmail A→B, B→C, A→D ends in C and D (#518).
  - *A second move of a message whose first is on its way, or not synced yet.* Sync before offering
    it. The host still names the old place: on JMAP and Gmail a move out of it leaves the message in
    both destinations, on IMAP it is a `Conflict` (#519).
  - *Recovery.* `recover_interrupted_ops` returns a count of what it recovered, made or not; `outbox`
    shows what is due or held.
  - *Permanent delete on IMAP without UIDPLUS* fails as `InvalidState` before anything is sent: move
    the message to Trash instead.
  - *A change to a message that is no longer there* is a `Conflict` on JMAP and IMAP (on IMAP also
    where it only left the folder its key names) and `Permanent` on Gmail and Graph. Nothing was
    changed: sync, and ask again on the key the message has now, if it has one. A permanent delete of
    a message that is gone is done instead, except on IMAP, which cannot tell gone from moved.
  - *Permanent delete on JMAP* takes the message out of Trash alone while it is filed elsewhere too,
    and is a `Conflict` if it has left Trash. IMAP deletes it from the folder its key names, and is a
    `Conflict` where it has left that; Gmail and Graph delete it wherever it is.
  - *A move with a source* (`MailEdit::move_from`) keeps the message's other mailboxes; *without one*
    (`MailEdit::move_to`) the destination replaces them all. "Delete" that is to put a message in
    Trash everywhere is a move without a source.
- **A call the runtime cancelled is not a failure.** When a host drops the engine's runtime
  with work queued, each store call that never ran fails with `StoreError::ShuttingDown`,
  and `ApiError::is_shutting_down()` says so, so a host reports the process ending rather
  than a failed sync. Nothing ran and nothing was written; the next launch does the work.
- **Re-export signature types.** Types that appear in the facade's own signatures
  (`AccountId`, `MailboxId`, `TimeZoneId`, `Horizon`, the sync reports, `Provider`, and the
  streaming vocabulary — `StreamTuning`, `SyncObserver`, `SyncCommit`, `IgnoreCommits`,
  `AccountProgress`, `ProgressSnapshot`, `SyncScope`, `SyncWindow`, `MailboxWindows`,
  `CalendarDate`, and `MessageMetadata` and `RawMime` for a draft's save and a message's
  source) are re-exported so a host depends on `engine-api` alone. The concrete provider still
  comes from the adapter crate. So are the capabilities a host reaches through `Provider` and
  drives itself: an account's mail rules and reply (`MailRules`, `Vacation`, the
  `engine_core::rules` and `engine_core::vacation` models, `plan_rules`, `RuleSetVersion`,
  `RawRules`, and `ProviderError`, which each of their calls fails with). Likewise the free/busy
  vocabulary (`FreeBusy`, `Rooms`, `FreeBusyQuery`, `FreeBusyReport` and its entries, `UtcRange`,
  `BusyKind`, `BusyPeriod`, `normalise_periods`): the host reaches `Provider::free_busy` and
  `Provider::rooms` like `Vacation`, and the facade has no method of its own for them.
- **Display-side timezone resolution.** `resolve_instant` / `resolve_instant_in` /
  `is_supported_zone` / `available_zones` / `primary_zone` (with `ExpandError`) are
  re-exported from `engine-recurrence`
  so a host can resolve a stored event's start to its absolute UTC instant for
  local-zone display (`resolve_instant`), get a total-order sort key for a
  mixed-kind agenda in a chosen display zone (`resolve_instant_in`), and validate a
  picked/device zone before adopting it (`is_supported_zone`, then `primary_zone` so it
  matches an `available_zones` entry) — without depending on
  `engine-recurrence` or bundling tzdata itself (`calendar-semantics.md`). `series_end` gives
  when a series' last occurrence ends, or `None` when a rule recurs forever: the end of a
  `MeetingRequest` for a series, worked out from a draft's or a stored event's start, duration
  and recurrence without expanding it over a horizon of the host's own.

## Slice plan

Step 6 lands in small, tested slices. Order and status:

1. **Lifecycle + provider-driven sync — _done_.** `open`/`open_in_memory`,
   `sync_mail`, `sync_calendar`, `SystemClock`, and `ApiError`.
2. **Per-account search — _done_.** `StoreRead::account_scopes(account)` enumerates
   an account's scopes (a `SELECT … WHERE account = ?` over `sync_scope`, each JSON
   `scope_key` decoded back to a `SyncScope`; contract-tested in `engine-store`, so
   both the in-memory store and `store-sqlite` satisfy it). `Engine::search_mail` /
   `search_calendar` parse the DSL, filter the account's scopes to the queried
   domain via `SyncScope::search_domain` (so the facade never hard-codes a
   provider's scopes nor branches on protocol), and run them through the store's
   executor — returning `SearchResults` with coverage. A malformed query string is
   `ApiError::Query`.
3. **Writes / outbox — _done_.** `Engine::submit_mail` drives `engine-sync`'s outbox
   `submit_mail` (durable op → claim → provider send → record), returning a
   `SubmitOutcome` (sent key, `Message-ID`, op id, what became of the Sent copy and
   what of the draft's `sent_copy_metadata` it carries; `Engine::put_draft` takes the metadata a
   stored draft should carry and its `PutDraftOutcome` says which it does; a provider that keeps a
   keyword only as a named category needs a `KeywordName`, re-exported here, and one that keeps them after the
   send (`Capabilities::sent_copy_keywords_deferred`) reports none and has the outbox record a
   `MailEdit::SetKeywords` a later `drain_outbox` applies); a failed send is recorded
   `Failed` / `NeedsConfirmation` *before* surfacing as `ApiError::Sync`, so the
   outbox never blind-retries. `Engine::pending_op_state` exposes
   `StoreRead::pending_op_state` for polling an op's lifecycle (e.g. confirming an
   ambiguous send). `Engine::edit_mail` rides the same outbox for mail mutations —
   it takes a caller-minted idempotency key and a `MailEdit` (mark-read/flag, labels, move,
   or permanent delete; `MailEdit::set_labels` gives the edits for a change of labels, one
   per axis, each queued under its own key; `MailEdit::move_from` names the folder a message is
   moved out of, so a Gmail move keeps its labels) and returns a `MailEditSent`: `Applied(MailEditOutcome)`
   (resolved key + op id), or `Queued` when the server refused for now and the outbox
   will retry. Only a refusal that settles the op (e.g. a stale-target `Conflict`, or the
   last attempt), or an edit that may have been made and is never repeated, surfaces as `ApiError::Sync`. It is `Engine::queue_mail_edit` then
   `Engine::send_mail_edit`, which a host calls separately to show the edit first: a
   change of keywords, label mailboxes or categories is in every read of the message from
   the moment it is queued, and is
   taken back only when refused for good, or by the sync after one whose answer was lost
   (`store-and-sync.md`). `Engine::create_calendar_event` / `patch_calendar_event` /
   `delete_calendar_event` ride the same outbox for calendar mutations — a caller-minted
   idempotency key plus an `EventDraft` (the event you want), or the event **as you read
   it** plus a `PatchTarget` + `EventPatch` (what changed, and on which occurrence), or an
   `EventDeletion` — returning a `CalendarWrite` / `CalendarDelete`. These carry **intent**: the host never assembles
   iCalendar, mints an href, or touches an `ETag`, and the same call drives CalDAV and JMAP
   (`providers.md`). The write types are re-exported from `engine-api`.
   `EventDraft::meeting` carries the organiser and required or optional invitees for a new
   meeting. `EventPatch::invitees` carries whole-series roster upserts and removals. The
   adapters preserve existing response state and provider fields while applying that intent.
   - **Read `Capabilities::calendar_write_guard()` before writing.** `WriteGuard::Enforced`
     (CalDAV) means a stale edit is refused — a `412` surfaces as a `Conflict`, to be
     recovered by re-syncing and re-applying, never a blind retry. `WriteGuard::Absent`
     (JMAP) means the transport **cannot** refuse one: a stale edit silently wins, so a
     successful write does not imply no concurrent edit was lost, and a host that cares must
     detect it itself (`jmap.md`).
   - **Read `Capabilities::calendar_scheduling()` before offering an RSVP, and
     `scheduling_submission()` before composing an iMIP message** (issue #105). The first
     says whether the *server* delivers the iTIP the answer implies — discovered on CalDAV,
     constant elsewhere; the second says whether this transport can send one itself.
     Together they answer "can this account answer an invitation at all?", which no single
     flag does: on a plain CalDAV calendar, `rsvp_calendar_event` stores the right
     `PARTSTAT` and the organizer learns nothing. A host that reads neither ships the exact
     silent success the RSVP verb was designed to prevent.
   - **`put_calendar_document` can create, not only replace.** `EventWrite::creating(…)`
     asks the server to store the document **only if nothing is there** (`WritePrecondition::IfAbsent`),
     so putting an invitation that arrived as mail onto the calendar is a guarded create: a
     resource that appeared in the meantime is a `Conflict`, never a silent overwrite. The
     address comes from `provider.new_event_id(calendar, uid)` (`CalendarWrites`), the
     adapter's own naming rule, never a host's copy of it. This
     is the path for an inbound invitation because only the received raw document preserves
     its organiser, participant response states, sequence and extensions. `EventDraft::meeting`
     is instead the organiser-authored path for creating a new invitation.
   - **A calendar write reconciles the store before it returns** (issue #65). A write's
     response is a *receipt*, not a document (a CalDAV `PUT` answers with an `ETag` and no
     body; a JMAP `/set` with an id and no object), so the driver alone would leave the row
     holding the **pre-write** projection, `raw_ical` and revision. Each facade write
     therefore runs `engine_sync::reconcile_calendar_events` — an **event-scope delta** of the
     calendar the write touched, one round trip, the same primitive a sync reads through —
     the moment the write lands. A create reconciles its draft's calendar and an edit the
     calendars of its base event; a write that names only an event id finds its calendars in
     the store, and reconciles every listed calendar when the store does not hold the event. The
     store then holds what the **server** holds, a delete is tombstoned locally, and an edit
     that moved the event moves its occurrence rows. That is what makes "edit, re-read, edit
     again" work: the second edit's guard is the revision the *server* reported, not the
     superseded one it wrote over. Proven live against Stalwart (CalDAV + JMAP) and SabreDAV.
     - **A write is never told what the UI is showing.** The reconcile re-expands over the
       window the *store* holds (`ExpansionWindow`), so the write methods take no `horizon`
       or `host_zone`, and a write can neither widen nor narrow what the host has expanded.
       `Engine::expand_horizon` owns the window; see `store-and-sync.md`.
     - **Never store our own bytes instead.** The reconcile must re-read from the server:
       Stalwart *reserializes* what it stores, so an optimistic local copy would put a
       `RawIcal` in the store the server does not have — and would **mask a server that
       silently dropped a property** (`caldav.md`). Body and revision also cannot move
       independently: a row claiming a revision whose bytes it does not hold lets a host
       patch a stale body under a valid guard and silently revert its own edit.
     - **A write that did not reconcile is still a write.** The reconcile is a *local* step
       after a write the server already accepted, so it can never fail the write: it is
       reported as `Reconciled::{Applied, Busy, Failed}` on the outcome, never as an error.
       The write methods pause between attempts with `tokio::time::sleep`, so they panic
       outside a Tokio runtime with its timer enabled (their `# Panics` docs say so).
       `Busy` means a concurrent pass held the event scope past a short retry. The pass
       holding it may have read before the write, so the engine records the debt and every
       `sync_calendar`, `reconcile_calendar_events` and `reach_calendar` of this engine ends
       by re-reading what is owed (`engine/owed_rereads.rs`). Only a pass of another process
       or a restart leaves it to the next sync; re-read with `Engine::reconcile_calendar_events`
       (also the batch path for a host driving the low-level `engine_sync` drivers itself) —
       **never** by re-issuing the write. Contact writes follow the same rule:
       `ContactReconciled::Busy` is settled by the end of `sync_contacts` / `sync_contact_cards`.
4. **Mail sync — _one entrypoint, and the engine owns the fan-out._**
   `Engine::sync_mail(providers, account, tuning, observer)` takes the account's mail
   providers — one per folder wherever the mail delta is per-folder (IMAP, and **Graph**,
   whose `email_scope` names a `GraphFolder`), a single element where one serves the
   account (JMAP, Gmail) — and runs the whole pass: the folder-list container once, the
   account-level store steps once, then the folders **concurrently, bounded, Inbox
   first**.

   This page said "a single element ... (JMAP, Gmail, Graph)" until #216, and the error
   mattered. A 56-folder Graph account passes 56 providers, all addressing one mailbox
   that Exchange Online rate-limits as a single thing; read as one-provider-per-account,
   the fan-out looks incapable of multiplying a per-mailbox ceiling, which is exactly
   what it was doing. The **request** bound is not the fan-out — it is
   `engine_http::RequestGate`, one per account (`http-throttling.md`).

   Each folder commits **chunk by chunk** under its own lease, reporting a `SyncCommit
   { scope, fetched, total, upserted, widening }` after each committed chunk, so a UI shows
   progress and recent mail before the sync finishes. Its lists follow `Engine::watch_mail`, which
   is told of every write and not only a sync's (`store-and-sync.md`). An additive pass checkpoints the cursor per chunk, so a
   mid-stream crash resumes where it stopped; a reconcile re-snapshot holds the cursor
   until its tombstoning final chunk (`store-and-sync.md`). `StreamTuning` sets the
   per-sync depth `window` and decouples the fetch batch (round trips) from the chunk
   size (commit granularity).

   **Widening is the window, not a verb.** `sync_mail` with a wider `StreamTuning::within(..)`
   widens: each scope whose recorded depth falls short runs its delta, then fetches only what
   the wider window adds (a band, where the adapter can; a reopen over the new window where it
   cannot), and a widening killed mid-way, band or reopen, is continued by the next sync. A host does **not** call
   `clear_mail_cursors` to widen or to deepen a mailbox, and builds the window with
   `SyncWindow::months_back(n, today)` rather than date arithmetic of its own. A commit of a
   band carries `widening: true`, its `fetched`/`total` counting the band alone, and
   `FolderSync::reached_window` says whether each folder's mail now reaches the window asked;
   the depth is complete when every folder's is (`docs/design/windows-and-widening.md`, §7.1).
   `clear_mail_cursors` stays for a forced re-snapshot, and for narrowing until the prune
   lowers the recorded depth itself. **Rolling back** past this version needs no clear: the
   widening record is written so an older engine reads the same covered depth and hands its
   provider the same cursor (`StampedCursor`, `docs/design/windows-and-widening.md` §12).

   The observer also receives the pass's **lifecycle** — `account_sync_started(folders)`
   once the denominator is known, `folder_sync_finished` per folder, and
   `account_sync_finished` — which is what a host renders "syncing, 5 of 10" from. All
   three default to nothing, so an observer that only splices rows implements
   `committed` alone. `sync_calendar` takes an observer too, for one word:
   `calendar_list_synced(calendars)`, once the list is stored and before any events are
   fetched, which is when a host can draw a new account's calendars. A closure is a `SyncObserver` via the blanket impl, and
   `IgnoreCommits` is the no-op sink.

   `FolderSync::withheld` counts the messages the server holds and gave no content for, which the
   pass went on past (`store-and-sync.md`), so that a host can log a warning.
   Each `FolderSync` also carries a `SyncTiming` — how long that folder spent **fetching**
   (the network), **deriving** (projecting rows) and **storing** (the apply). They do not
   sum to its `elapsed`; the remainder is the scope lease and the bookkeeping between
   chunks. Reported rather than logged, for the reason in `AGENTS.md`: a log line is the
   host's product surface, a duration is a fact, and this is the same seam
   `ConnectObserver` uses.

   **It returns a `MailSyncReport`, not a `Result`**, because a partial failure is the
   ordinary case: `account_steps` (a **store** fault, never a network one), `mailboxes`,
   and one `FolderSync` per folder with its own result and elapsed time. Collapsing
   those into one error loses what a caller needs to tell an outage from an expired
   sign-in from a scope another pass is holding — `SyncError::is_busy` names the last.

   **Why one and not four.** There used to be a whole-account convenience, a streaming
   variant, and the two halves a host drove itself; the shipping client used only the two
   halves. So anything account-level had to be written into functions that never call
   each other, and work put in the convenience ran in the tests and nowhere else — which
   is exactly how the thread-index repair came to be unreachable in the product while
   every test passed.

5. **Targeted refresh — `Engine::refresh_folders(providers, account, tuning, observer)`.**
   Syncs exactly the folders given and **discovers nothing**: no folder-list sync, no
   repair, no recipient backfill, no coverage record, and `mailboxes` in the report is
   `None`. For a caller that already knows which folder changed — an `IDLE` push, a
   webhook, a folder the user just opened.

   It is a **different operation, not a second way to run a pass**, and that distinction
   is what keeps it from re-creating the problem above: its contract is that it does no
   account-level work, so anything that must happen once per account goes in `sync_mail`
   and only there, beside the repair and the recipient steps.

   It exists because discovery is most of what a targeted refresh would otherwise pay.
   Measured on a steady-state single-folder pass against a live server, the folder list
   was **57%** of the work with `LIST-STATUS` and **86%** without — and in round trips,
   which is what a remote server charges for, a server that cannot answer `LIST-STATUS`
   is asked for a `STATUS` **per folder**: one extra trip becomes fourteen on a
   thirteen-folder account, on the path whose job is making new mail appear at once.
5. **Bindings.** `bindings-uniffi` (Kotlin/Swift) and `bindings-ffi-c` (C ABI)
   over `engine-api`. These need `unsafe`/codegen, so they override the workspace
   `unsafe_code = "forbid"` lint locally (isolated + documented, per `AGENTS.md`),
   and they pick concrete provider/clock types — `engine-api` stays idiomatic Rust.

When a slice migrates the CLI onto the facade, reconcile `engine-cli`'s docs (its
lib already anticipates *"When `engine-api` lands, the CLI will consume that stable
facade"*).

## Invariants for the next agent

- **Keep it provider-agnostic.** No protocol branching, no naming a concrete
  provider crate in a dependency or signature. New provider behavior belongs in a
  provider crate behind the `Provider` trait.
- **Keep it a thin composition.** If a method grows real logic, that logic
  probably belongs in `engine-sync`/`engine-search`/`engine-core` with a test
  there; the facade just calls it.
- **Errors wrap, never restring.** `ApiError::Store`/`Sync` carry the underlying
  engine error unchanged so its `source()` chain (provider failure class, store
  backend detail) stays inspectable. A host asks a failed write one question,
  `ApiError::may_have_applied()`: `true` for a `ProviderError` that
  `requires_confirmation` (the outcome is unknown) and for `SyncError::Unrecorded` (applied,
  not recorded), `false` for every other failure, which means the write was not applied
  (`providers.md`). It means the same for every write on every provider, so a host never asks which
  one it was; a server error answers `true`. `ApiError::is_queued()` tells apart the one "not
  applied" that needs no message: the write waits its turn in the outbox. A failed read of one item asks
  `ApiError::item_unavailable()`: `true` only for a `ProviderError::item_unavailable`, an item
  the provider stored but can never serve, so a host may stop asking for it. Any other
  permanent failure may be about the account or the request, and says nothing about the item.
  Whether no credential could be had, and why (`ProviderError::is_credential_failure` and
  `credential_failure`, a `CredentialFailureKind`: the source failed or did not answer, the
  credential would leave TLS on the configured address or where the server led it, the host's policy
  refuses the origin, it cannot be presented in its form, or it names another account) is a provider
  fact a host that drives adapters reads directly, for its reconnect rule and its wording; through
  the facade it is reachable on the `ProviderError` inside `ApiError::Sync`, and the facade adds no
  accessor for it until a host needs one.
  The one deliberate exception is `ScopeHeld`,
  which `map_sync_error` classifies as `ApiError::Busy` (a retryable race, not a
  failure) — classification, not restringing. Add similar classifications there if
  another error class deserves a distinct host signal.
- **Not every facade method needs the store.** `sender_identities`/`set_sender_name`
  (`providers.md`) touch neither the store nor the outbox: a sender name is a *host
  preference*, not synced PIM state, and the `From` a send carries is assembled from the
  caller's `Draft`. `calendar_user_addresses` sits beside them: it is the server's answer,
  read when a host asks. What the engine owns there is the protocol.
  Passing a call straight to the provider is legitimate when the answer is not ours to
  keep; reach for the outbox when a side effect must survive a crash.
  `list_shared_accounts`/`resolve_shared_account` are the second pair: which stores — shared
  mailboxes, delegated calendars — a credential can open, and which of those domains each
  offers (`SharedAccount::domains`), is the server's to say, and a discovered store becomes an account only
  when the host onboards it — under an `AccountId` of its choosing, with a provider bound to
  the returned handle through the adapter that produced it. Read
  `Capabilities::shared_accounts()` first: `Enumerable` affords a list to pick from,
  `ByAddress` needs the user to type an address, `Unsupported` means neither verb answers.
  The re-exported `SharedAccount`, `SharedAccounts`, `SharedAccountId`, `StoreDomains`,
  `SearchDomain` and `MailboxAccess` are everything a host names along the way
  (`tests/shared_accounts.rs` imports nothing else). The seam was called "shared mailboxes"
  until calendars joined it; it was renamed, not doubled, so a host has one onboarding flow.
- **Reject host input at the facade, before any request.** `set_sender_name` refuses a
  name carrying a control character or longer than 128 characters, as
  `ApiError::InvalidInput`. The RFC 5322 assembler refuses the same bytes, but by then
  the user has a mailbox that cannot send and no idea why — and the error message names
  the offending codepoint rather than echoing it, since an error travels into logs and
  dialogs and would carry the injected payload with it.
  `resolve_shared_account` applies the same rule to the address a user typed: anything that is
  not one `local@domain` of at most 254 octets, free of whitespace and control characters, is
  `InvalidInput` before any request. A shape check, not a grammar — an adapter may refuse more
  (Graph refuses the path separators it re-parses) — but nothing that fails it reaches one.
- **The clock is a wall clock, not monotonic.** `now()` is whole-second and can
  step backward (NTP); do not write code or tests that assume monotonic `now()`.
  Lease safety across a step rests on the TTL + `StaleLease` reclaim in the sync
  loop, not on the clock.

## Verification

The crate's deterministic tests cover it without the Stalwart harness: an
end-to-end `tests/sync.rs` opens an `Engine` and syncs mail+calendar through a
**cursor-aware** fake `Provider` (snapshot first, delta after), the same way a host
would. From the returned reports it asserts: a first snapshot upserts; a resync
after reopening a file-backed store is an *empty delta* (proving the cursor — and
data — persisted, since a lost store would re-snapshot and upsert); a delta that
drops a key tombstones it; a provider failure surfaces as `ApiError::Sync` and a
bad path as `ApiError::Store`; and two concurrent syncs of one scope resolve to
`ApiError::Busy` (a `tokio::sync::oneshot` gate holds one sync's lease while the
other races, deterministically — no timing). The same file's search tests then
exercise per-account search over the synced data: a DSL query finds the matching
mail/event with complete coverage, a malformed query is `ApiError::Query`, and an
unsynced account returns an empty answer. A `SubmittingProvider` then exercises the
outbox facade: a successful `submit_mail` commits the op `Succeeded` (read back via
`pending_op_state`), a failed send surfaces as `ApiError::Sync`, and an unknown op id
reads back `None`. A `sync_mail` with a closure observer then asserts
one `SyncCommit` lands with `fetched == total == 2`. Run the standard gate (`AGENTS.md`):
`scripts/ci/fmt.sh --check`, `cargo clippy --workspace --all-targets --all-features -- -D
warnings`, `cargo test --workspace --all-features`, `cargo doc`. `engine-api`'s own
lines are 100%-covered by these tests (no live provider needed).

The fake `Provider` and object builders in `tests/sync.rs` are a third copy of a
pattern `engine-sync` and `engine-provider` also hand-roll as crate-private test
code. Promoting one shared fake + builders behind a `test-support` feature/module
(so the `Provider` trait has a single fake to update) is a worthwhile follow-up,
deferred here to avoid refactoring three crates' tests in this slice.

[`Engine`]: ../../crates/engine-api/src/engine.rs
[`SystemClock`]: ../../crates/engine-api/src/clock.rs
[`SqliteStore`]: ../../crates/store-sqlite/src/lib.rs
