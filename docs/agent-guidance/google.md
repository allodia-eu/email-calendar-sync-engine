# Google (Gmail + Calendar) Client Guidance

This document is authoritative for the **Google provider client**
(`provider-google`) — the Gmail + Google Calendar adapter. Read it before touching
`provider-google`, the Gmail/Calendar sync paths, or the OAuth/capture tool under
`tools/google-oauth/`, alongside `providers.md` (the Provider Contract),
`store-and-sync.md` (the apply/lease model), `modeling.md`, and — for the calendar
half — `calendar-semantics.md`.

Google is the cloud-API counterpart to Graph/JMAP (OAuth bearer + JSON over HTTP),
and, like `provider-graph`, one crate houses **both** mail (Gmail) and calendar
(Google Calendar) behind one shared HTTP transport. Two facts make Google *simpler*
than Graph:

- **Gmail mail sync is account-global.** Gmail's `historyId` is one account-wide
  incremental cursor (JMAP-like), not per-folder (Graph) or per-mailbox (IMAP), so all
  of an account's messages sync under one scope — **no per-label fan-out**.
- **Google Calendar is IANA-native** and returns recurring **masters with an RFC 5545
  `RRULE`** — no Windows-zone table, no pre-expanded `calendarView` (contrast Graph).

The adapter stays **OAuth-agnostic**: a host supplies the account's `CredentialSource`
(`GoogleClient::connect_with_source`), or a fixed bearer token (`connect`); acquiring and
refreshing the token is the source's job (`north-star.md`, `credential-source.md`), which a host can
build on `engine-oauth` (`oauth.md`). `tools/google-oauth` is a
standalone dev helper (outside the workspace gates) that drives the interactive
Auth-Code+PKCE loopback flow and captures fixtures — the exact mirror of
`tools/graph-oauth`.

## The crate

`provider-google` implements the `engine_provider::Provider` contract for **mail
(read/sync + on-demand source + writes + submission)** on `GmailProvider` and **calendar
(read/sync + writes)** on `GoogleCalendarProvider` (every calendar), each over its own
`GoogleClient` on the same token. The mail layers:

- **`error`** — `GoogleError` (`Status`/`HistoryExpired`/`Json`/`Protocol`/`Transport`)
  → the engine-neutral `FailureClass`. Google error bodies are a documented
  `{ "error": { "code", "message", "status", "errors": [{ "reason" }] } }` envelope; the
  machine `reason` (or canonical `status`) is captured. What a host reads of a refusal is `ProviderError::cause()`, never the body (`providers.md`, "What a refusal answered"). The HTTP status drives
  classification, with **one status the code alone cannot classify**: a `403` is a
  **rate limit** when its reason says so (`rateLimitExceeded`/`userRateLimitExceeded`/…)
  and an insufficient-permission **permanent** failure otherwise. `401`→auth, `409`/`412`
  →conflict, `410`→`NeedsResync` (Calendar's expired `syncToken`), `429`→rate limit,
  `5xx`→retryable for a read. A write answered with a `5xx` or a `408`, or whose answer was lost,
  is unconfirmed and never repeated (`GoogleError::into_write_error`, `providers.md`). People's expired `syncToken` is a `400 FAILED_PRECONDITION` whose
  `ErrorInfo` reason is `EXPIRED_SYNC_TOKEN`, and is the one `400` that is `NeedsResync`.
- **`base64url`** — the URL-safe base64 codec Gmail's `raw` message field uses **both
  ways** (`send` takes it, `get?format=raw` returns it). Unlike the other adapters, which
  either assemble (encode-only, `engine-rfc5322`) or fetch raw bytes (Graph's `$value`),
  Gmail needs a codec on both sides, so it lives here with its parser.
- **`json`/`normalize`** — pure `serde_json::Value` → `Mailbox`/`Message`, unit-tested
  against captured fixtures.
- **`transport`** — a `GoogleTransport` seam over bearer HTTP. `HttpTransport` (reqwest +
  rustls, built from the caller-supplied `TlsClientConfig` passed to
  `GoogleClient::connect_with_source`/`with_base_and_source`, or `connect`/`with_base` for a
  fixed token — `tls.md`) is production; the seam lets the
  fetch/provider orchestration run offline. **The token is asked for, not held**: every
  authenticated request goes through the account's `engine_http::AuthenticatedClient`, as on
  Graph (`graph.md`, "The crate"); a `401` whose challenge offers `Bearer` (Google's says
  `error="invalid_token"`) is replaced once and the request sent again, only a token is ever
  presented, and content URLs (People photos) keep their anonymous client. `GoogleClient` is a
  cheap clone whose clones share the transport, its request gate and its quota pacing. There is **no session discovery** (the API
  root is fixed) and **no immutable-id preference header** (unlike Graph). Like Graph,
  having no connect-time request, Google's `ConnectionInfo::http_version` is `None` until
  its first fetch, recorded at the transport's single funnel. Google returns opaque
  *tokens* (`nextPageToken`/`nextSyncToken`/`historyId`), not absolute URLs, which the
  fetch layer threads back as query params it builds itself — so, unlike Graph's `@odata`
  links, **there is no URL to rebase**; `with_base` (a proxy, a regional endpoint, or the
  test replay server) is reached because the client roots every path there.
- **`fetch`**: the label list, a backfill page (`messages.list` → per-id
  `messages.get`, fanned out `MAX_CONCURRENT_GETS` at a time), the history delta
  (`history.list`), and the raw-source fetch.
- **`cursor`**: where a message sync stands between passes: synced, backfilling from a page
  token, or due its reconcile.
- **`pass`**: the pass each cursor calls for: a delta, a backfill a page at a time with a
  delta before each page, or the list-only reconcile.
- **`label_counts`**: a mailbox's `total_count`/`unread_count`, from `users.labels.get`
  (`messagesTotal`, `messagesUnread`; the list call returns neither). One `GET` per listed label
  on every folder-list pass, sent at the fan-out width (20) and not as a batch (see the batch
  note under Backfill), `fields`-limited to the two counts and costing 1 quota unit each: 60
  labels are 60 requests in three rounds. A failed `get` leaves `None` for that label and does not fail
  the list, so a transient `429`/`5xx` that outlasts the retries makes that label's badge vanish
  until the next pass (a flicker, accepted over carrying a stale count); only an authentication
  failure fails the list, as `labels.list` would. The label id is percent-encoded as a path
  segment. The workspace has no logging facade, so the dropped failure is not logged. The synthetic archive home is not asked (it is no label, and "all mail less
  what is filed" is no figure Gmail reports). Fixtures `mail/label_get_*.json`;
  `tests/live_label_counts.rs`.
- **`quota`**: what each Gmail call costs, and the pace that keeps an account under the
  per-user quota (`http-throttling.md`).
- **`imap_pass`**, **`imap_cursor`**, **`imap_labels`**, **`imap_mail`**: the message sync
  read over IMAP, when the host connects it (below).
- **`mutate`/`submit`** — `edit_mail` (label deltas) and `submit_email` (`messages.send`).
- **`labels_write`**: `edit_mailbox`, the folder changes (below).
- **`rules`**, **`rules_query`**, **`rules_read`**, **`rules_write`**, **`rules_apply`**,
  **`rules_apply_support`**, **`vacation`**: the filters and the vacation reply (below).
- **`provider`** — `GmailProvider`, the `Provider` impl.

## The base URL

The single base `https://www.googleapis.com` serves **both** `gmail/v1/…` and
`calendar/v3/…`, and every method the provider calls. Note (a captured finding):
`messages.insert`/`import` are **not** on the normal path — they require the `/upload/`
endpoint and 404 with HTML on both `www.googleapis.com` and `gmail.googleapis.com`. The
provider never inserts (it uses `send`/`modify`/`trash`/`delete`), so this does not
affect it; only fixture creation avoids `insert` (it uses `messages.send`).

## Scopes

Four `SyncScope` variants (`engine-core/src/sync/scope.rs`) mirror the shape:

- **`GmailMessages { account }`** — the **account-global** message scope (cursor =
  `historyId`). Unlike `GraphFolder`, not per-label, so no cross-folder fan-out.
- **`GmailLabelList { account }`** — the label-discovery container (snapshot each pass,
  no cursor), applied before the messages that reference its labels.
- **`GoogleCalendarList { account }`** / **`GoogleCalendar { account, calendar }`** — the
  calendar-discovery container and the per-calendar event scope (cursor =
  `nextSyncToken` behind a version prefix; a cursor without it syncs its calendar afresh).

## Gmail label → model mapping (the crux)

Gmail labels drive all three of the message's independent axes (`modeling.md`):

- **Membership** = a message's `labelIds`, minus the keyword-only and the unfiled labels.
  A **user** label (`type: user`) is a `MailboxKind::Label`: it files the message like a folder
  and is also what a person calls a label (`modeling.md`). System labels are `Folder`.
  Gmail is **multi-membership** (a message is in `INBOX` *and* `SENT` *and* a custom label at
  once), exactly the shape `engine-core` was built for. A message with no place label (an
  archived message) falls back to a **synthetic `ALL_MAIL` mailbox** so the non-empty
  `Memberships` invariant holds; the label list emits that mailbox, **presented as Gmail's
  archive** (name `Archive`, role `Archive`; see Roles below).
- **Unfiled labels** (`normalize::is_unfiled_label`) mark a message without filing it: the
  inbox categories (`CATEGORY_*`), `CHAT`, and the superstars (`YELLOW_STAR`, `RED_BANG`, …).
  They are **excluded** from membership and **never emitted as mailboxes**, and they carry no
  state either. A message in an inbox tab still holds `INBOX`, so it is in the Inbox; one
  archived from a tab keeps its category and is archived, as Gmail shows it. `IMPORTANT`
  is not one: it has a role.
- **Keywords** = `UNREAD`/`STARRED` are *state*, not a place: `$seen` is the **absence**
  of `UNREAD` (an inversion — setting `$seen` *removes* `UNREAD`), `STARRED` → `$flagged`,
  and `DRAFT` sets `$draft` (while also being the Drafts place). Keyword-only labels are
  **excluded** from membership and are **never emitted as mailboxes**.
- **Nesting** is in the **name**, and nowhere else. Gmail has no parent field: a nested label
  is one whose name is a `/`-joined path (`Work/Clients`), and `users.labels.list` says
  nothing more about the shape. `normalize::nest_labels` reads it back out over the whole
  list, because only the rest of the list says which prefixes of that path are labels, and
  rewrites the name to the segment the label keeps. Ids are untouched (`Label_17`, never a
  name), so nothing a message's `labelIds` points at moves.

  ⚠️ **Gmail will list a child with no parent.** Creating `Fixture Orphan/Child` does *not*
  create `Fixture Orphan` (live-verified, and the fixture holds both cases). So the
  **nearest existing** ancestor is the parent, and a path naming no label at all is one
  label with a slash in its name: filing it under an invented parent would put a row in a
  folder pane that opens nothing. `A/B/C` with an `A` but no `A/B` therefore sits under `A`,
  keeping `B/C` as its own name.
- **Roles** (label list): `INBOX`→Inbox, `SENT`→Sent, `DRAFT`→Drafts, `TRASH`→Trash,
  `SPAM`→Junk, `IMPORTANT`→Important, plus the synthetic `ALL_MAIL`→**Archive**; a user's label
  is a roleless mailbox.

  **The synthetic home is the archive, not Gmail's All Mail** (#318). It holds exactly the
  messages with no place label, which is what archiving leaves behind (removing `INBOX`), so a
  host's archive action lands there; Gmail's own All Mail view also holds the inbox and every
  labelled message, so naming the home "All Mail" with the `All` role put two different
  things under one name beside a host's own whole-mailbox view. The id stays `ALL_MAIL`
  (stored memberships and the label-write refusals key on it); only the presentation changed.
  Two consequences: a rule that files into the `Archive` role (which the filter writer
  already turns into "skip the inbox") now names this folder, so `RuleMailbox::for_folder`
  returns `Role(Archive)` for it and the label round-trips through a filter; and an account
  that has also made a label called `Archive` lists two rows with that name (different ids).

- **A label standing for a keyword** is neither. Gmail stores no free-form keyword, so a host
  that wants one kept registers a `KeywordName` (`GmailProvider::with_keyword_names`): the name
  to create the label under and every name it may already exist under. A label under any of
  those names, ignoring case, is left out of the label list and out of every message's
  membership, and the message carries the keyword instead (`crate::named_labels`). The adapter
  learns the ids from each label-list read, or from a read of its own before the first one, and
  a move leaves such a label on the message, since it is state rather than a place.

`threadId` → the provider-assigned thread (`ThreadProvenance::ProviderAssigned`), never
re-grouped by local derivation. The `Message-Id` header (mixed-case in the wire, so
lookup is case-insensitive) is preserved bracket-stripped as a threading **hint**, never
identity — the Gmail message `id` is identity. `internalDate` (epoch-millis) →
`received_at`; the `Date` header (RFC 5322) → `sent_at`, through `engine_mime::date`. The IMAP
pass reads the same header off `ENVELOPE` with the same parser inside `provider-imap`, so a
message says it was sent at one instant whichever pass read it (`modeling.md`). A date or a
`Message-Id` that cannot be read is left out; only an unusable `id`, `threadId` or label id fails
the read.

## Sync (backfill, reconcile, history delta)

Where a sync stands lives in the cursor (`src/cursor.rs`), and each pass is the one it calls
for (`src/pass.rs`). A bare `historyId` is a synced account; `backfill;h=…;p=…` is a backfill
part way; `reconcile;h=…` is a backfill finished and not yet reconciled.

- **Backfill** (no cursor, or `backfill;…`): capture the account `historyId` from `profile`
  **before** enumerating, then page `messages.list`, fetching each id full (`format=metadata` with a
  fixed `metadataHeaders` set for a minimal, deterministic payload, `Importance::HEADERS` among
  it, since a metadata read returns no header it does not name; it returns every occurrence of one
  it does, in the message's order, and the importance rule reads the last). `format=metadata` carries no
  parts tree, so these rows arrive with `has_attachment` false; the flag is settled when the
  message's source is read, by an open or the warming pass (`store-and-sync.md`, "The source
  answers the row's paperclip"). Reading the tree here would be `format=full`, three times the
  quota (60 units against 20). Over IMAP (`with_imap`) the list-time flag comes from
  `BODYSTRUCTURE` instead. `GmailProvider::with_message_detail(Identity)` narrows each get to
  `metadataHeaders=Message-Id` and a `fields` mask without `snippet` (`format=minimal` has no
  headers, so `metadata` stays); `normalize::metadata_headers` is the one place that decides the
  headers. Over IMAP the pass reads at the same detail (`GmailMail::messages_at`). Those per-id gets are
  the pass's whole cost — `messages.list` returns bare `{id, threadId}` and Gmail offers no
  companion batch-get — so a page fetches them **concurrently**, `MAX_CONCURRENT_GETS` in
  flight. **20 is not Gmail's concurrency ceiling.** Gmail has one — salvos of W simultaneous
  `messages.get`s, rested between widths and run in randomised order, are clean through 48 and
  refuse from 64 upward with `429 "Too many concurrent requests for user."`, the share climbing
  with width. It is simply nowhere near 20. The figure this line used to carry, "20 clean, 30
  occasional, 50 throttles a tenth", was a *rate* result wearing a width's clothes: a fixed
  width of 5 goes 0% → 21% → 82% refused across three consecutive unrested blocks, because the
  quota emptied and nothing about the width changed. The limit an unpaced pass meets is that
  quota: Total Query Cost, 6,000 units per minute per user and 20 of them per message fetched,
  announced as `403 rateLimitExceeded`. So the client paces every Gmail call to it through the
  account's gate (`src/quota.rs`). Both refusals are captured under `tests/fixtures/error/`, and
  `http-throttling.md` has the sweep and the pace. 20 stays as the fan-out width because it is a sensible
  amount of work to have outstanding, not because Gmail refuses 21. The batch endpoint is not used: a batch of n counts as n
  requests, is no faster at equal width (both shapes cost one round trip), costs ~25% more
  bytes for the multipart envelope, and answers `200` while individual members carry their
  own `429` — so it buys nothing and adds a parser. `tests/live_batch_vs_concurrent.rs` is
  the gated probe that keeps that decision honest. That same 20 is what the adapter narrows
  the account's `engine_http::RequestGate` to (`http-throttling.md`), so the ceiling now
  bounds everything the account does at once rather than one page's fan-out at a time — a
  body warm overlapping a backfill used to be able to exceed it. A `SyncWindow` floor windows
  the enumeration to `q: after:<epoch>`. A label the host holds further back (`MailboxWindows`)
  is a listing of its own, after the account's: `labelIds=<label>` with
  `q: after:<its floor> before:<the account's>` (`window_listing.rs`), so only that label's
  older mail is fetched. The backfill cursor names the listing it is in
  (`backfill;h=…;l=<label>;p=…`), and the reconcile lists every listing. Observed: an
  unknown `labelIds` lists nothing rather than failing, and `after:` and `before:` both
  include a message dated exactly on their epoch, so the boundary is listed twice rather
  than missed. The IMAP pass searches each listing in every folder, a label by the name
  `X-GM-LABELS` gives it with `SINCE` and `BEFORE`, and Spam and Trash as their own folders
  (`store-and-sync.md`).

  It is **additive** and checkpointed after every page with the token of the next, because at
  20 units a message a large mailbox takes many passes (about 270 messages a minute under the
  pace), and an app is suspended or quit long before it is done. The token is the only
  position that can resume it: `messages.list` is not ordered strictly by date (3 of 193
  messages out of order on the test account, one by 13 days), so a date boundary skips mail.
  A token Gmail cannot read answers `400 Invalid pageToken` and the backfill starts again from
  the top; a well-formed one it does not recognise answers the first page by itself
  (`tests/fixtures/error/invalid_page_token.json`). Before every page but a fresh backfill's
  first (its `historyId` was captured a moment before) a **delta** from the cursor's `historyId`
  runs (2 units), so mail arriving during a backfill of hours is not held
  back until it ends, and changes to what is already stored keep arriving. A pass killed
  partway (`tests/live_backfill.rs`) loses at most the page it was on.

  Widening the sync depth clears the cursor in the host, so the backfill fetches again what is
  already stored inside the old window: the adapter cannot see the store, and a fetch costs
  20 units whether the message is new or not.
- **Reconcile** (`reconcile;h=…`): the window's ids listed and nothing fetched, at 500 a page
  for 5 units, so the store tombstones what the server no longer has; it ends on the bare
  `historyId` the backfill reached, and the delta after it replays everything since. A pass of
  its own because a pass is one mode throughout, and a backfill must be additive to be
  checkpointed.
  It reads no history, so mail that arrived and changes made since that `historyId` are not in it,
  and its last chunk is marked `with_unproven`: the bridge ends it as `Listed` (`providers.md`). A
  first sync ends so too, having lost nothing. After an expired `historyId`, what was deleted
  between it and the `historyId` taken when the backfill restarted is in no pass; what is deleted
  later comes by the deltas. The cursors of such a backfill carry `;lost` after the `historyId`
  (also when it expired before a first sync's backfill was done), and the end is
  `Listed` after `LostCheckpoint`. A host reads `Progress` from the backfill first, and `Listed`
  from the pass that resumes it. `Provider`'s sync does not read the mark: its store tombstones by
  the listed ids.
- **Delta** (cursor `Some`): `history.list?startHistoryId=…` returns
  `messagesAdded`/`labelsAdded`/`labelsRemoved` — whose message objects are **partials**
  (id + labelIds only) — and `messagesDeleted`, which tombstones. This is an **additive**
  pass.

  A partial's `labelIds` is the message's **resulting** label set, and in Gmail that set is
  the whole of a message's mutable state: labels are both its keywords (`UNREAD`, `STARRED`)
  and its filing (`INBOX`, and every folder-like label). So any label change — a mark-read, a
  star, an archive, a send — is already answered by the page and becomes a `MailStateChange`
  costing **no further request**. Only `messagesAdded` is re-fetched full, because nothing in
  a history record carries a subject, a sender or a body. A record whose `labelIds` is
  *absent* is re-fetched too: absent is not empty, and reading it as empty would mark unread
  mail read (`keywords_from_labels` reads the absence of `UNREAD` as `$seen`).

  That is also how a message *becomes sent* here: `drafts.send` adds `SENT` to the message the
  draft already had, so the send arrives as a `labelsAdded` record for a key the store is
  holding and never as a `messagesAdded` — which is why the recipient observations read an
  update's state changes and not only its whole objects (`store-and-sync.md`). Pinned live in
  `live_a_label_change_comes_back_as_state_not_a_whole_message`.

  A `404` (the
  `startHistoryId` aged out of Gmail's window) → `GoogleError::HistoryExpired`
  (`NeedsResync`) → the pass captures a fresh `historyId` and backfills the window again from
  the top, in the same additive pass; the reconcile after it tombstones what is gone. Only
  before the first history page is passed on. Gmail always returns the latest `historyId`, so
  the cursor always advances.

## Mail read over IMAP

`GmailProvider::with_imap` takes a `provider_imap::GmailMail` (from `ImapAccount::gmail`,
offered only on a session advertising `X-GM-EXT-1`) and moves the message sync and every body
read onto IMAP. **Both halves sign in as the same credential subject.** A host gives the
`ImapConfig` the source the client asks (`ImapConfig::from_credential_source`), answering the
token with the account's address (`Credential::bearer_for`: SASL needs it, the API ignores it),
and `with_imap` refuses a reader that signs in as another credential subject
(`GmailMail::credential_subject`) as `InvalidState`, before anything is read: another account's
reader would write its mail under this one. The check is the subject, not the source object:
two sources naming one subject are one account's by the subject contract, and are accepted.
With one source, a token replaced after either half's refusal is the one the other presents
next (`tests/live_credential_source.rs`). Labels, writes, drafts, sending, reports and identities stay on the API. The
reason is the quota: the API bills a message's metadata 20 units and its body 60 against 6,000
per user per minute, about 270 messages a minute, and IMAP bills nothing per message.

- **One store, the API's ids.** All Mail, Spam and Trash are read together, each message with
  `X-GM-MSGID`, `X-GM-THRID` and `X-GM-LABELS`. In hex the first two are the API's message and
  thread ids, so both modes write the same keys and threads, and an account moves between them
  without a resync of its rows.
- **The API's labels, rebuilt.** `imap_labels` turns what IMAP says into the label ids the API
  would list (a system label from its backslash name, a user label from its name through
  `labels.list`, `UNREAD` and `STARRED` from the flags, `SPAM` and `TRASH` from the folder) and
  hands them to `memberships_of` and `keywords_from_labels`, so a label means one thing in both
  modes. IMAP does not show the inbox categories as labels, and need not: they are unfiled
  labels, which the API pass drops as well.
- **Cursor and delta.** The cursor is `imap;a=…;s=…;t=…`, each folder's validity, `UIDNEXT`,
  mod-sequence and count. A cursor of the other mode starts this one afresh. A delta reads
  what arrived (UID at or above the last `UIDNEXT`) and what changed (`CHANGEDSINCE`, CONDSTORE).
  Gmail has no `QRESYNC`, so a folder holding fewer messages than it should is what reveals a
  removal, and that pass reconciles the window.
- **Limits.** `connection_info` reports four body reads in flight and fifty sources a request.
  Google documents a 2,500 MB daily IMAP download limit for Workspace accounts and none for
  personal ones. Neither is enforced at that figure (measured 2026-11-01): a personal account
  downloaded 7.9 GB in 34 minutes and a Workspace account 6.8 GB in 13, each refused nothing,
  so no body read is paced against it.
- **Parity is a live test.** `tests/live_imap_parity.rs` syncs one account both ways and
  compares every message's key, thread, memberships and keywords.

## Writes + submission

- **`edit_mail`** → `messages.modify` (label deltas), `messages.trash`, `messages.delete`.
  `SetKeywords` translates the keyword axis to state labels (the `$seen`↔`UNREAD`
  inversion; `$flagged`→`STARRED`); keywords Gmail has no label for are skipped. A `MoveTo`
  that names its `source` (`MailEdit::move_from`) is Gmail's own move: one `modify` taking off
  the source label (and `INBOX` when the destination is the archive), adding the destination,
  and keeping every other label, a person's labels included; no read first. `SENT`/`DRAFT`/`CHAT`
  and the archive are no label to take off. Live-verified (`tests/live_labels.rs`: archiving out
  of the Inbox keeps the label). A second move from the same source, asked for before the first is
  synced, takes off a label that has gone and adds its own destination beside the first one's, so a
  host syncs before it offers one (#519). A `MoveTo` without a source
  honours the neutral "ends up in exactly the destination" contract (matching JMAP's
  `mailboxIds` replacement): because Gmail is multi-membership and `modify` takes deltas,
  the current place labels are fetched (`format=minimal`) and all bar the destination, the
  keyword-state labels, the unfiled labels, and the system labels `modify` cannot touch
  (`SENT`/`DRAFT`/`CHAT`) are removed while the destination is added. A `MoveTo` to `TRASH` uses `messages.trash`.
  Every move's `moved_key` is the target: Gmail's message `id` is immutable.
  Which labels each write takes off is also `MailRemoval::takes_out_of`, for a list that shows the
  write before the answer (`store-and-sync.md`): change both together.
  **A `MoveTo` to the synthetic `ALL_MAIL` (the `Archive`-role mailbox) is the archive, and adds no label at all**:
  Gmail has no Archive place — archiving *is* the absence of `INBOX` — and `ALL_MAIL` is an
  id this adapter reserves for the mailbox it synthesizes (`normalize::ALL_MAIL_ID`), so
  sending it back as a label would be a `400` on a name Gmail has never heard of. The
  removals alone do the work. Nothing offline can catch getting this wrong (the fakes answer
  canned bytes regardless of the request), so it is pinned by a request-body assertion
  (`mutate_tests`) **and** a live round-trip (`live_archive_to_all_mail_…`).
  `Delete` is a **permanent** delete past Trash — enabled by the full `mail.google.com`
  scope. A `412` is a `Conflict` the outbox resolves by refetch-and-retry.
  `SetMailboxes` is the label delta itself: `addLabelIds`/`removeLabelIds` naming exactly the
  given labels, so the message keeps every other label and stays where it is filed. That is how
  a label is applied and removed (live-verified, `tests/live_labels.rs`). `SetCategories` is
  refused (`InvalidState`): Gmail has no categories.
- **A `messages.send` that loses its answer needs confirming.** It goes through
  `GoogleClient::submit`, which waits the `submission` bound for the reply. Once the request
  may have reached Gmail, a failure (a timeout or a dropped connection) is
  `ProviderError::needs_confirmation`, never a retry; before it (connect, handshake, a body
  Gmail stopped taking) it is `Retryable` (`deadlines.md`). A `5xx`, a `408` or a success with no
  body needs confirming too (`providers.md`), whatever reason the `5xx` names: Google documents
  its rate-limit reasons under `403`, which refuses, and a reason added to that list for a `403`
  must not widen what a send repeats. The person settles such a send: the
  sent copy carries the `Message-ID` Gmail gave it, so a sync cannot match it to the draft.
- **`submit_email`** → `messages.send` with the whole RFC 5322 message as a base64url
  `raw` field, assembled through the shared `engine-rfc5322` (filed variant, keeping the
  `Bcc` header on the Sent copy). **Gmail rewrites the caller's `Message-ID` on send** (a
  captured finding), so reconcile-by-`Message-ID` would not match — but `send` **returns
  the sent message's id** in its response, so the receipt uses that directly (no reconcile
  round-trip, unlike SMTP/Graph `sendMail`, which return nothing). Its hand-over is
  recorded before the last piece of the request body, the point of no return
  (`providers.md`), and a `2xx` that reads and carries no usable `id` falls back to the placeholder key
  rather than failing a send Gmail has accepted.
  With that id in hand, a keyword the draft asks for on its filed copy
  (`Draft::sent_copy_metadata`) is kept as the label standing for it: an existing label under
  any of the keyword's names, else one created under `KeywordName::create_as` with
  `labelListVisibility: labelHide` and `messageListVisibility: show`, then one
  `messages.modify` adding it. A `409` on the create (another device won by a moment) reads
  the list again. Nothing in it fails the send; what was kept is in
  `SubmissionReceipt::sent_copy_kept`.

- **`put_draft` / `delete_draft`** → the `users.drafts` collection. Gmail is the **one
  transport in this workspace with a draft object of its own**, so this is the only
  adapter where a re-save is an in-place replacement rather than a create and a delete:
  `drafts.create` (`POST`) for the first save, `drafts.update` (`PUT
  /drafts/{draftId}`) after that, `drafts.delete` to discard. `drafts.update` is why the
  `GoogleTransport` seam has a `put` verb at all; it is a full replace, not a `PATCH`.
- ⚠️ **The key is the *draft* id, not a message id, and the two are not
  interchangeable.** `drafts.update` keeps the draft id and replaces the message
  underneath it: captured live, `r-3587310113811252119` stayed put while its message went
  `1a0b3e0689acae42` → `1a0b3e06ad26a21b`. So the synced message carries a different id
  than the key `put_draft` returned. That is safe only because the two draft verbs are the
  sole consumers of that key: nothing else addresses a message by it. Keying by the
  message id instead would have forced create-and-delete here too, for no gain.
- **A draft's keywords are hidden named labels on the message under it**, as a Sent copy's
  are, and the adapter advertises `draft_keywords` once a `KeywordName` is registered. The save
  answers with that message's id, and one `messages.modify` labels it. Google's guide says a
  draft's message takes no label; live, the label is put on and the draft carries it, and the
  next `drafts.update` replaces the message and the label with it, so **every save labels the new
  message again**. A save asking for none costs no request, and a refused modify leaves the draft
  saved and the keyword out of `DraftReceipt::kept`.
- ⚠️ **Gmail rewrites the `Message-ID` on `drafts.create`, not only on send.** A draft
  written with `<local@test.local>` comes back as `<CALRU+…@mail.gmail.com>`
  (live-verified). This is the same behaviour as the send finding above, and it has a
  consequence a host feels rather than the adapter: **a saved Gmail draft cannot be
  correlated with a local copy by `Message-ID`**, so anything matching the two has to use
  the key `put_draft` returned. `tests/live_drafts.rs` pins the rewrite itself, and
  identifies drafts by subject for exactly this reason. The `Date` header is replaced too,
  with the moment of the save; every other header comes back as written, each occurrence of a
  repeated one in order (`tests/fixtures/mail/message_metadata_importance*.json`).
- ⚠️ **`drafts.create` refuses an empty `To` group.** `To: undisclosed-recipients:;`, the
  header a Bcc-only *send* carries, answers `400 invalidArgument` "Invalid To header", so a
  draft saved before anyone is addressed failed on every autosave (observed through a host).
  A stored draft therefore names only the recipients it has: `assemble_draft_message` writes
  no `To` header when there are none, and every adapter that stores MIME drafts uses it.
  `tests/live_drafts.rs` saves one with no recipients.
- **A whole-account snapshot costs about two thirds of a minute's quota.** Gmail meters a
  "Total Query Cost" of 6000 units per minute per user and a `sync_email` snapshot fetches
  every message at 20 units apiece. The client paces itself under that budget, but each live
  test builds its own client and so its own budget, so two run at once can still draw
  `403 rateLimitExceeded`, which reads like a permissions problem and is not. The draft live
  tests take one snapshot per phase and reuse it. The engine **classifies** that `403`
  correctly (`src/throttle.rs`) and,
  where the refusal names its quota window — about a third do, measured — reports the instant
  it clears through `ProviderError::retry_after`. It does not sleep through it: a quota window
  is tens of seconds, and parking a task on one holds a lane of the account's gate against a
  limit that is Gmail's alone (`http-throttling.md`). So a caller that honours the instant
  recovers; a caller that ignores it sees the scope fail as it always did. The live suites
  here are callers of the second kind, which is why they still have to be run rested and one
  at a time — `tests/live_quota_throttle.rs` is the one that plays the host properly.
- **A `404` from `drafts.delete`, and from `messages.delete`, is a successful delete** where its
  reason is `notFound` (`GoogleError::says_gone`): Google's front end answers paths it does not
  serve with a `404` that has no reason. (Graph needs a second shape for a draft; Gmail does not.)
- **A store answered without a readable draft `id` is unconfirmed**: the status says it was made,
  and the id is the only key to it.
- **The full `mail.google.com` scope covers the collection**, so no separate
  `gmail.compose` consent is needed. An account whose token lacks it fails at the call,
  which no capability could have predicted (`Scopes` above).

## Folder changes (labels)

`edit_mailbox` (`labels_write`) works on the raw label list, by **full** name, because the
nesting lives in the name alone (above):

| Edit | Gmail |
|---|---|
| create | `labels.create` named `<parent's full name>/<name>`; a label already of that name is the result |
| rename / move | `labels.patch {name}` on the label **and every label beneath it**, those first and the folder last, so a cut-short attempt leaves the folder under its old name and making the change again finishes it. Every new name is checked against the list before anything is written: a clash found halfway would split the tree |
| trash | Gmail cannot nest a label under `TRASH`. Each message in the subtree that is filed nowhere else goes to Trash (`messages.batchModify` `addLabelIds:["TRASH"]`, a thousand ids per call: `TRASH` is documented as manually applicable, and one call per thousand beats one `messages.trash` each against the query-cost quota), then `labels.delete` each label, deepest first, which unlinks it from every message. "Filed elsewhere" means `INBOX`, `SENT`, `DRAFT`, or a user label outside the subtree; `IMPORTANT`, the categories and the state labels are not places. `messages.list` leaves out Trash, so making the change again goes on from what is left |
| delete | `labels.delete` of the subtree, deepest first; a `404 notFound` is removed. Mail is not destroyed: Gmail keeps it in All Mail |

Label ids never move, so every receipt names the id the edit started with, and a trash names
none. A create's or rename's name that is empty, or that carries a `/`, which Gmail would read
as nesting and so make a label nobody asked for, is refused as `InvalidState` before any
request, the label list included, and so is a name Gmail itself refuses (`400 invalidArgument`,
"Invalid label name": over 225 characters, or a system label's name in any case) from
`labels.create` and `labels.patch`. Both carry `TargetRefusal::NameRefused` (live:
`live_mailbox_writes.rs`). A system label, a system parent and the synthetic archive home
are refused as `InvalidState` too, after the label list is read and before any change is
sent. A label gone from the list is a `Conflict`.

**A tree is changed one label at a time.** A refusal for now (a rate limit) of the first request is
retried. Any failure after a request was carried out ends the change unconfirmed and the engine does
not run it again (`Steps`, `providers.md`), so some labels may have the new name and others the old
one; the next listing shows which.

No create gives a label a role: Gmail's role folders are its system labels, which exist already,
and a user label is never one. So `mailbox_create_role` is `false`, and a create that asks for a
role is refused as `InvalidState` (`CreateRoleError::NotSupported`, `providers.md`) before any
request, the label list included.

⚠️ **Live verification is pending.** The request shapes are pinned offline through the recording
fake (`labels_write_tests`), from the documented API, not from captured replies.
`tests/live_mailbox_writes.rs` drives create, rename, move, trash and delete on a throwaway label
tree, but it cannot reach the trash branch that sends mail to Trash: the only message it can make
is one sent to itself, and `SENT` is a placement.

### Labels (`MailLabels`)

`GmailProvider::mail_labels` (`labels_list`) answers for the user labels of `labels.list`, reusing
`labels_write` for the changes. A label is a mailbox id (`LabelId::Mailbox`); its name is the whole
`/`-joined path, so `LabelSupport` says nesting `'/'`, rename in place, names of at most 225
characters (the limit above).

| Change | Gmail |
|---|---|
| list | the `type: user` entries with `color.backgroundColor` and `color.textColor`; a label without a colour has none |
| create | `labels.create` of the whole name with `color`; a user label of exactly that name in the colour asked for is the one asked for; a name another label has (a system label in any case, a user label differing in case or colour) is a `Conflict`, and so is Gmail's `409` |
| rename | `labels.patch {name}` of the label and every label beneath it, as a folder rename |
| recolour | `labels.patch {color}`; `None` sends `"color": null` |
| delete | `labels.delete` of the label **alone**: its sublabels stay, with their names (the folder pane's `MailboxEdit::Delete` still deletes the subtree); the mail stays in All Mail; a label already gone is deleted |

The palette is Gmail's fixed set of label colours (`labels_list::BACKGROUNDS`). A colour matches it
by its **background** (`LabelColours::Palette`): Gmail takes a background and a text colour each
from the allowed list, so the text colour given is sent when it is in the list, and otherwise black
or white by luminance. A colour listed from Gmail's own UI is therefore always accepted back.
Clearing a colour with `"color": null` is verified live. `tests/live_label_list.rs` (needs
`GOOGLE_ACCESS_TOKEN` and `GOOGLE_TEST_ADDRESS`) creates, lists, renames, recolours, clears, labels
a probe message and deletes the label, removing both whatever fails.

A label under any name of a registered keyword (`with_keyword_names`) is the keyword's hidden
label, not one of the account's labels: the list leaves it out, matching as `named_labels` does
(ignoring case and surrounding whitespace). `keyword_guard` refuses with `InvalidState`: a create,
or a rename or folder edit giving a label such a name; a recolour or delete of such a label (a
`LabelChange::Delete` takes the label alone); and a rename, folder `Update`, `Trash` or `Delete`
that reaches one beneath its target, or that would give a label beneath it such a name (a parent
renamed so that `Parent/X` becomes a keyword's name). A label under the name is read back as the
keyword, so it would vanish from the list, and changing the hidden label would lose the keyword.
One `labels.list` read serves the refusal and the change. `tests/live_label_keyword.rs` (needs `GOOGLE_ACCESS_TOKEN`) lists a label
with and without its name registered.

## Google Calendar

One `GoogleCalendarProvider` serves every calendar of the account (like
`GraphCalendarProvider`): `event_scope(account, calendar)` names that calendar
(`GoogleCalendar`) and `sync_events` reads its `events.list`; the calendar list syncs under
the per-account `GoogleCalendarList`. A Google event id is unique within its calendar only
(one meeting has the same id in every calendar it shows in), so the engine's `EventId` is
`<calendar>/<event>` (`cal_id`): a create goes to the draft's calendar, and a patch, RSVP or
delete to the calendar its id names, with or without the stored event. A calendar is named by
its listed id; the `primary` alias is refused, being a second id for the default calendar,
whose listed id is the account's address. It advertises calendar
read/sync **and** writes guarded by `If-Match` (`WriteGuard::Enforced`).

- **IANA-native** (`cal_normalize`): event `start`/`end` are `{ dateTime, timeZone }` with
  an IANA zone (the wall clock is the RFC 3339 value stripped of its offset, paired with
  the `timeZone`) — **no Windows-zone table**. An all-day event is `{ date }`. `location`
  and `description` are plain strings; `conferenceData` (else `hangoutLink`) → one
  `Conference` with every entry point and its codes (`cal_conference`,
  `calendar-semantics.md` → "Conferences"); the raw event rides `Event::extended` under
  `"google/event"`.
- **RRULE strings → the shared parser.** `recurrence` is an array of RFC 5545 `RRULE`
  strings, parsed through `engine_core::calendar::parse_rrule` — the one shared
  RRULE-string parser (CalDAV delegates to it too). Google returns recurring events as
  **masters with an `RRULE`** (`singleEvents=false`), the master + rule + local-expansion
  model the engine wants — cleaner than Graph's pre-expanded `calendarView` (no
  data-loss). A per-instance override (`recurringEventId` set) is dropped (deferred —
  `calendar-semantics.md`); a `status:"cancelled"` entry is a tombstone. An entry that cannot be
  read is named and the rest is read, an occurrence's under its series (`recurringEventId`;
  `providers.md`, "One event that cannot be read").
- **Sync** (`cal_fetch`): `events.list` with a per-calendar `nextSyncToken`. The window
  (`timeMin`/`timeMax`) applies only to the initial snapshot (a `syncToken` request cannot
  also carry a window). Google takes it as optional, but the provider advertises
  `windowed_events` and the engine always names one (the `window` of `sync_events`): the
  host's horizon at the first sync, or the union a `reach_calendar` reopens over. The provider
  takes no window of its own. **A `syncToken` taken after a bounded list reports changes past
  its bounds**: undocumented (`events.list` only forbids `timeMin`/`timeMax` beside a
  `syncToken`), and measured in `tests/live_calendar_window.rs`, with an event created inside
  the bounds as the control. Unlike a Graph `deltaLink`, which does not. It still never lists an
  event that existed past the bounds and did not change, so the engine reopens the cursor over
  the union rather than relying on the feed. A `410` on a stale `syncToken`
  classifies as `NeedsResync` → snapshot restart (the same mechanism as Gmail's
  history-expiry; here the error classifier maps `410` directly, no special case).
  **A subscribed holiday calendar never syncs incrementally.** Its snapshot carries a
  `nextSyncToken`, and the first request with that token is answered `410
  fullSyncRequired`, so every pass over such a calendar costs the refused delta and a
  full snapshot (a national holiday calendar holds about 200 events, in one page).
  Correct, and bounded by the calendar's size; nothing to fix in the adapter.
- **Writes** (`cal_write`): `events.insert` (create), `events.patch` (a partial merge —
  the neutral `EventEdit` intent → a partial event JSON, never re-serializing the
  projection; a start/end move that would change the time *form* is refused),
  `events.delete`. All `If-Match`-guarded (`412` → `Conflict`). Delete idempotency:
  Google signals **already-gone as `404` with the reason `notFound`, or `410` with `deleted`**
  (`GoogleError::says_gone`; its documented error bodies, neither recorded live), and only those
  are success; a `412` on a
  still-existing event is a real conflict (surfaced, not swallowed). A *guarded* re-delete
  returns `412` (the deleted event is left cancelled with a new ETag, failing the stale
  `If-Match`), so the live test does not assert re-delete idempotency — the `404`/`410`
  path is proven offline.
  A meeting create adds the complete `attendees` array with each new response set to
  `needsAction`. A roster edit rebuilds that array from the preserved raw event, retaining
  response status, additional guests and unknown fields. It refuses an event marked
  `attendeesOmitted`, because replacing a partial list would remove unseen guests. The
  organiser and one occurrence cannot be edited through the roster. Create, ordinary patch
  and delete all send `sendUpdates=all` as a query parameter so invitation changes are
  delivered. More than 200 guests remains a valid request, but Google does not propagate
  response status to guests above that threshold. Google derives the organiser from the target
  calendar; callers use the synced `Calendar::owner`, and the write does not attempt an
  organiser override the API cannot express.
- **Both scheduling capabilities are constants here** (issue #105).
  `Capabilities::calendar_scheduling` is `true` — the service sends the iTIP
  `REQUEST`/`REPLY`/`CANCEL` a write implies, with no opt-out a client can reach (the
  notify controls above choose *whom* it tells, not whether it is the one telling them), so
  unlike CalDAV there is nothing to discover. `Capabilities::scheduling_submission` is
  **also** `true`, from the mail side: this adapter submits assembled RFC 5322 bytes through
  `engine-rfc5322`, so it owns every `Content-Type` parameter including the `method=` that
  makes an iTIP object a scheduling message. It is therefore usable as the *sending*
  transport for an account whose **calendar** lives on a plain CalDAV server (`providers.md`).
- **RSVP** (`cal_write::rsvp_event`): a one-element `attendees` array carrying the matched
  address' `responseStatus` (+ `comment`), guarded by `EventRsvp::guard` (the intent's
  revision, **not** `base`'s), with **`sendUpdates` as a query parameter** — in the body it
  is silently ignored and the organizer is simply never told. Live findings
  (`tests/live_calendar_rsvp.rs`):
  - **As an attendee, the one-element array does not truncate** the guest list: Google
    applies only the caller's own status and leaves the other attendees alone. **As the
    organizer it replaces the array** and the other guests are dropped — the known gap, now
    pinned by a test rather than assumed. A host should answer as an attendee.
  - **`participants` merges the organizer with their `attendees[]` entry** (one participant
    per address, roles as a set, the attendee entry's status winning). Google names the
    organizer twice, and the pre-merge projection reported both — a self-organized event
    read back as `accepted` no matter what had been answered. See `calendar-semantics.md`.
  - `events.list` is **read-your-writes** for an answered `responseStatus` (an immediate
    re-list shows it; no poll needed), unlike People's sync tokens.
  - Answering an address the event does **not** yet carry is accepted, not rejected: Google
    creates the attendee at that status. That is how a self-organized event gets its own
    attendee entry at all.
  - The live suite seeds a *genuine* invitation with **`events.import`** — an event whose
    `organizer` the account is not, and which preserves the caller's `iCalUID` (unlike
    `events.insert`, which mints its own). Nothing is mailed. That is the only way to get a
    real `needsAction` invitation on a single test account.

- **Editing one occurrence uses the same derived id as removing one**, unguarded for the same reason: the `ETag` the caller read belongs to the series, not to the occurrence. The response echoes the *occurrence*, whose id is not the series', so the receipt keeps naming the event the caller holds rather than reporting an id the store has never seen.
- **Removing one occurrence: the id is derived from the original start in UTC.**
  `<eventId>_<YYYYMMDDThhmmssZ>` for a timed series, `<eventId>_<YYYYMMDD>` for an all-day
  one. The UTC half is why the neutral `Occurrence` carries a resolved instant beside the
  wall clock: no other transport needs one, and no adapter carries tzdata. Measured — the
  derived `DELETE` answers `204`, and the cancelled instance then appears in `events.list`
  as a `status: "cancelled"` entry carrying `recurringEventId`, which `cal_fetch` already
  reports as a removal. So unlike Graph, the cancellation *is* visible to a delta sync. An
  instant the rule does not produce answers `404`, which an idempotent delete reads as
  already-gone where it names `notFound`. That is why the live test asserts on the delta's removal
  set, never on the call succeeding.

- **A changed occurrence arrives as an entry of its own, and is folded onto its series.**
  With `singleEvents=false` a series is the master **plus** one entry per occurrence somebody
  touched: `recurringEventId` names the master, `originalStartTime` names which occurrence,
  and a deleted one carries `status: "cancelled"` as well. None of them is an object this
  engine stores — they are exceptions *of* the series — so `cal_override` collects them and
  folds them into the master's `Recurrence::overrides`, the same map CalDAV's `RECURRENCE-ID`
  components and JSCalendar's `recurrenceOverrides` land in.

  Three things that decide the shape of that code:

  - **The key is `originalStartTime`, never the instance's current `start`.** Keying by where
    it was moved *to* would override an instant the rule does not produce and leave the
    occurrence the user moved still drawn at its old time.
  - **A cancelled entry is read as an exclusion and nothing else**, even though Google still
    sends it with the `start`, `end` and `summary` it had (captured — see
    `events_series_with_overrides.json`). RFC 8984 makes that structural: an excluded override
    carries no patch.
  - **The folding waits for the whole pass.** An entry names its master by id and nothing
    orders the two, so the master may be on any page. A delta that changes an occurrence
    carries its master too — measured: overriding one and cancelling another bumped the
    master's `updated`, and all three arrived in the next `syncToken` response — so an entry
    whose master is nowhere in the pass is dropped rather than chased. The recovery, if that
    is ever seen, is `events.get` for the master's `iCalUID` and then
    `events.list?iCalUID=`, which does return the master and every override (measured).
- **The `recurrence` array is raw iCalendar, `EXDATE` and `RDATE` included.** A calendar
  synced into Google over CalDAV leaves its exclusions there rather than as cancelled
  instances, so both are read — through `engine_ical::parse_recurrence_dates`, because the
  engine has exactly one iCalendar parser and a second one here would eventually disagree
  with it. An `EXDATE` value becomes an excluded override; an `RDATE` becomes an override that
  patches nothing, which is JSCalendar's way of saying "this instance happens as well".

### `accessRole` → `CalendarAccess`: five roles, four different grants

Google documents five values for a `calendarList` entry's `accessRole`, and collapsing any two
tells a host it may do something the API refuses — or, for `freeBusyReader`, that it may read
events it may only see the busy times of. The adapter used to map `writer` to `owner()` and
`freeBusyReader` to `reader()`, which did both.

- `owner` — everything, including "the additional ability to see and modify access levels of
  other users": sharing, and deleting the calendar.
- `writer`, `writerWithoutPrivateAccess` — read and write **events**, but neither re-share nor
  delete the calendar, which stay the owner's. They differ only in whether a private event's
  details are visible, which `CalendarAccess` does not model.
- `reader` — see the events, change nothing.
- `freeBusyReader` — busy times only (`CalendarAccess::free_busy_only`).

An absent or unknown role reads as `reader`: visible and immutable, hiding a capability
rather than inviting a rejected write.

**All five are live-verified**, and against behaviour rather than the label. `owner` and
`reader` are roles the throwaway holds on its own calendars (`live_calendar.rs`). The other
three only exist on *another* account's calendar, so `live_calendar_roles.rs` takes a second
account (`GOOGLE_SHARER_ACCESS_TOKEN`, calendar scope only). It shares one calendar per role
with the throwaway and then tries, as the throwaway, everything the engine's answer makes a
claim about. What Google allowed (2026-09-23):

| Role | Read an event | Busy time | Add an event | Re-share | Delete the calendar |
|---|---|---|---|---|---|
| `writer` | yes | yes | yes | no | no |
| `writerWithoutPrivateAccess` | yes | yes | yes | no | no |
| `reader` | yes | yes | no | no | no |
| `freeBusyReader` | **no** | yes | no | no | no |

Three things the run found that a spec reading would not:

- **A free/busy reader's `events.get` answers `200`**, with the times alone: no summary, no
  creator. So "may read" is judged on seeing the event's details, not on the status; a probe
  keyed on `200` would have called `freeBusyReader` a reader.
- **A grant reaches event reads after the calendar list shows it.** One run was refused an
  event on a `writerWithoutPrivateAccess` calendar that the next run read at once, and one read
  the fresh subscriptions back missing from `calendarList`. The test therefore waits for the
  list to settle, and probes each calendar until two rounds agree. It keeps any success it
  sees, because nothing is revoked mid-run: a success is never an artefact, a refusal can be.
- **A writer's entry names the owner** (`dataOwner`); a reader's does not.

Restoring the old mapping fails the live test on `writer: share`. The captured entries are
`tests/fixtures/calendar/calendars_shared_roles.json`, pinned offline in `cal_normalize_tests`.

**Provenance** (`Calendar::provenance`, `calendar-semantics.md`, "Calendar provenance") reads the
calendar's id and role: `primary` is own; `…@import.calendar.google.com` is a calendar added by
its `.ics` URL (subscribed); `<name>#<kind>@group.v.calendar.google.com` is one Google makes
(holidays, birthdays: generated); `owner` is own; a lesser role is shared in. An `owner` role
another user granted reads as own, which the entry cannot tell apart. Pinned offline in
`cal_provenance_tests`; no account here held an import or a holiday calendar, so those ids are
the documented shapes, not captures.

## Shared mailboxes: Gmail has no usable mechanism

`GmailProvider` advertises `SharedAccounts::Unsupported`, and that is a decision rather than
an omission. Gmail delegation is a real product feature, but a user credential cannot reach it:
the API route that would serve it, `users/{userId}` for another user, needs a **service
account with domain-wide delegation** — a different credential model from the user bearer
token this adapter is given. Advertising anything else would offer a host an onboarding flow that
could only fail, so both discovery verbs keep their rejecting defaults (`providers.md`). A host
holding domain-wide delegation needs nothing from this: its source mints a token for each user,
and each user is an account of its own (`credential-source.md`, "Administrative credentials").

`GoogleCalendarProvider` advertises `Unsupported` too, for the calendar half of the same
question (`SharedAccounts`, `providers.md`). A calendar shared with the user arrives **in the
user's own `calendarList`**, with its rights in `accessRole` (above, five roles live-verified),
so it already syncs under the user's own account. What has no route is the other shape, a
calendar opened as part of **another user's store**: like Gmail's `users/{userId}`, reaching
another user's calendars needs a service account with domain-wide delegation, not a user
token. So there is nothing to bind, and a host never needs to ask.

## Filters and the vacation reply

`GmailProvider` implements `MailRules` (`rules`, `rules_query`, `rules_read`, `rules_write`,
`rules_apply`, `rules_apply_support`) and `Vacation` (`vacation`), and answers `Some` from
`mail_rules()` and `vacation()` on every account: whether the token may read or write them is a
scope, known only by asking. The mapping is the Gmail column of
`docs/design/filters-and-out-of-office.md` §5; what follows is what the adapter adds.

- **Where.** Filters are `users.settings.filters` (`list`, `create`, `delete`; there is no
  update), the reply `users.settings.vacation` (`getVacation`, and `updateVacation`, a `PUT` of the
  whole setting, so a part left out is cleared). Writing either needs `gmail.settings.basic`. An
  account with no filters answers `204` with no body (observed), which the transport reads as
  `null`, an empty listing.
- **Criteria are searches**, read typed only where every part is in a small subset
  (`rules_query`): `from` and `subject` holding a word, a quoted phrase, or several as `a OR b`,
  `(a OR b)` or `{a b}`; and in `query` the terms `from:`, `subject:`, `has:attachment`, `larger:`
  and `smaller:` (bytes: observed through the same search on mail), joined by spaces. `from:` and
  `subject:` read as what Gmail matches, a word match (`TextOp::Words`), `from:` over the sender's
  name and address (`AddressPart::WithName`): exact here, and held by no other target, so such a
  rule is not kept on Sieve or Graph rather than carried wider or narrower. Anything else keeps its
  criterion whole, as a native condition: `to` (it matches `Bcc` too), `me` bare or quoted, any
  other term or operator. A `negatedQuery` of terms joined by ` OR ` is the rule's exceptions; one
  whose terms must all hold stays native. A `query` of terms joined by ` OR ` beside no other
  criterion is an any-of rule.
- **Labels.** A user label (`Label_n`) a filter adds, where it leaves `INBOX` alone, reads as
  `Action::AddLabels` of `LabelId::Mailbox` (the vocabulary's label axis is Mailbox); with `INBOX`
  removed it reads as a move (`FileInto`). A written `FileInto { Id, copy: true }` is held and
  written as the same `addLabelIds`, and reads back as `AddLabels`. The writer refuses a label that is not a user's own, or that stands for a
  keyword (`NamedLabels`). An archive beside a label would read back as a move, so the vocabulary
  holds none (`NoArchiveWithLabel`): a host writes the pair as a move.
- **Written back**: a subject that *contains* a value is approximated as a word search, which
  matches less, so it is held as a condition only, never as an exception (`ExactExceptions`); an
  address alone, the recipients, a subject that *is* a value, a body and a domain are not held,
  since each would widen the rule. A native part puts its keys back first; a typed condition whose
  criterion is taken goes into `query`, after a native query held there in brackets (`(…) term`,
  stored as sent, observed), and the exceptions likewise into `negatedQuery` (`(…) OR term`).
- **Actions are label changes.** A user's label added files the message, moved where `INBOX` is
  removed; `TRASH` and `SPAM` added are Trash and Junk; `INBOX` removed with nothing else to file
  into is the Archive role; `STARRED` added and `UNREAD` removed are `$flagged` and `$seen`; a label
  standing for a keyword (`named_labels`) is that keyword, held only for a keyword the host named;
  `IMPORTANT` added or removed marks the importance high or low (Gmail's own marker,
  approximated); `forward` is a redirect that keeps the message. Every other label change is a
  native action that sends no mail, and so is an action key Gmail may add later: Gmail documents
  three, `forward` is the one that sends, and a Gmail action carries to Gmail alone.
- **What Gmail refuses, the plan sees** (`RuleLimit`s of `rules::vocabulary`): a word match on an
  address other than the sender with its name (`WordsOnSubjectAndSender`), two of the user's
  labels on one filter (a folder and a keyword label alike; `400`, observed), a filter with no
  criteria (`400`, observed), a second forward (a native one included), a value no search spells,
  a native condition in an any-of rule or as an exception, an importance neither high nor low,
  filing into a role other than Trash, Junk and the archive, or a copy into one.
- **No name, stop or disabled filter, and the order approximated.** Gmail applies every filter
  that matches, so without a stop the label changes and forwards come out the same in any order: a
  set read from Gmail plans whole against its own vocabulary, and a set from elsewhere loses its
  stops, not its order. The listing is sorted by id, and the version is a SHA-256 of it
  (`engine_provider::RuleListing`, shared with Graph).
- **Written filter by filter** (`rules_apply`). A changed rule is created as a new filter, and the
  old one is deleted only once the new one is stored. A rule whose filter Gmail already holds (the
  one it was read as, one no rule claims, one this write created) is not sent: Gmail refuses a
  filter identical to one it holds (`400 failedPrecondition`, observed). **A rule that is not
  written, because the plan does not keep it or the server refuses it, leaves the filter it was
  read as where it is**, and the receipt names it (`RulesReceipt::left_as_read`); only the filters
  no rule names are deleted, last. A forward to an address the account has not verified
  (`settings.forwardingAddresses`, `accepted`), typed or Gmail's own, is held back as
  `ForwardNotAllowed` before anything is sent. A base is the listing read when its version is that
  of its raw form as the adapter parses it, so a host that stored the raw form and handed it back
  re-encoded is still understood (`RuleListing::of_base`); sent anyway, Gmail refuses it
  (`400 failedPrecondition`, observed). A label made for a keyword of a filter then not stored is
  deleted again, where a read of it shows it still holds no message (`messagesTotal: 0`; a label
  just made reads so, observed): another device's keyword write may have put it to use since, and
  then it stays. That narrows the race to one round trip and does not close it: a keyword write
  between the read and the delete, or a `messagesTotal` that lags, can still lose such a label.
  `left_as_read` is conservative: a rule whose write failed with its outcome unknown is left out of
  it even where the failure came before the filter was sent, though its filter is then untouched.
  A success whose body does not read counts as done.
- **Guards.** Both are `Absent`: a filter and the reply carry no ETag. A write reads again and
  refuses a base that moved as `Conflict`, which narrows the race and does not close it, and
  neither receipt carries a version. Gmail showed every write on the next read (no lag observed).
- **The reply.** `startTime` and `endTime` are milliseconds, written with the start rounded up and
  the end down, so the window is never wider than asked. `responseSubject` is put before the
  answered message's subject rather than in its place. **One body**: where text and HTML are both
  sent, Gmail keeps the HTML and drops the text (observed), so the vocabulary is
  `ReplyBodies::One` and a reply with both is refused before sending. `restrictToContacts` is
  Contacts, `restrictToDomain` Organization, both ContactsInOrganization; the domain restriction is
  a Workspace account's alone, so the vocabulary asks the affiliation (`userinfo.email`); a token
  whose grant falls short (a `Permanent` failure) gets the personal vocabulary, as does one that no
  longer signs in (`Authentication`) when only the vocabulary is asked; a write limited to the
  organization surfaces `Authentication`, so the host asks the user to sign in again. A throttled
  or failing ask stays an error, and a write asks only for a reply limited to the organization.

Live: `tests/live_rules.rs` (reads), `tests/live_rules_writes.rs` and `tests/live_reply_writes.rs`
(writes, each behind a gate of its own, `GMAIL_RULES_WRITES=1` and `GMAIL_REPLY_WRITES=1`), all
run on the throwaway account on 2026-11-24, every claim marked observed above asserted there; the
write suites leave every filter they did not create and the reply byte for byte as they found them.

## Testing (3-tier, mirroring Graph — `AGENTS.md` offline-mock caveat)

1. **Offline** (always green): normalizers + error mapping against scrubbed captured
   fixtures; a fixture-routing fake drives snapshot/history-delta/tombstone orchestration.
2. **Capturing-server** (offline, no token): the real reqwest transport at a
   request-capturing server asserts the exact `messages.modify`/`send` **request shapes**
   (the fakes serve canned bytes regardless of request, so these assertions are mandatory).
3. **Live** (gated on `GOOGLE_ACCESS_TOKEN`, skipped otherwise, excluded from coverage):
   the real snapshot→delta cycle, source fetch, send round-trip, and every edit verb
   against the test account. See `crates/provider-google/tests/fixtures/README.md` for the
   captured real-behavior findings (the `Message-ID` rewrite, the `/upload/`-only insert,
   the history-window `404`, IANA-native calendar times).

Google occasionally answers a transient `500 backendError`; it is `Retryable` for a read, a write
needs confirming, and live-test cleanup is best-effort.
Push is **poll-first** — no Pub/Sub/webhook infra;
when wanted, it slots behind the existing `Watch` seam (Gmail `users.watch`, Calendar
`events.watch`).

## Google People

**People is not served from `www.googleapis.com`.** Gmail (`gmail/v1/…`) and
Calendar (`calendar/v3/…`) share the universal API host, but People does not:
both `www.googleapis.com/v1/people/…` and the service-prefixed
`www.googleapis.com/people/v1/…` answer an **HTML `404`**. Contact paths are
therefore rooted at `https://people.googleapis.com` via
`GoogleClient::people_url`, while `GoogleClient::url` keeps mail and calendar on
the universal host. A client built with a custom base (replay server, proxy)
still wins for both, so offline tests are unaffected — which is precisely why
this was invisible offline: the fixture fakes and the replay server set a custom
base, so every contact URL resolved to the test origin regardless of host.
Verifying a People request shape requires the gated live test.

The People API must also be **enabled per Cloud project**; until it is, every
call answers `403 SERVICE_DISABLED` from `people.googleapis.com` (a JSON
envelope, distinct from the HTML 404 above — the two are worth telling apart when
diagnosing).

`GoogleContactProvider` binds independently to owned Connections, Other
Contacts, Workspace directory people, or contact groups. Each source has its own
scope, token lifecycle, source class, and permission degradation. A sync token
expires seven days after the sync that issued it; People answers `400
FAILED_PRECONDITION` with an `ErrorInfo` reason of `EXPIRED_SYNC_TOKEN` (not `410`),
and the source restarts as a snapshot. Optional-source permission failures do not
fail owned contacts. Contact groups normalize to the same
provider-neutral group-card kind as JMAP and vCard.

**A People page with nothing to report omits its collection key entirely** — a quiet
incremental sync answers exactly `{"nextSyncToken": "…"}`. An absent collection is
read as "no entries" only when the page still carries a cursor; a page with neither
is malformed and must not advance a cursor, so a token-less source
(`contactGroups`) stays strict and a bad page can never empty the store.

Each source's field mask is its own. `otherContacts.list` accepts **only**
`names`, `emailAddresses`, `phoneNumbers`, `photos`, `metadata`; any other field
fails the whole request with `400 INVALID_ARGUMENT`. Optional sources degrade to
`Unavailable` on `403` or `400 FAILED_PRECONDITION` (a consumer account has no
Workspace directory) but **never** on `400 INVALID_ARGUMENT` — masking that would
turn a wrong request into a silently empty address book. A stale-etag write is
also `400 FAILED_PRECONDITION`, classified `Conflict`, not `412`.

`contactGroups.list` has pagination but no sync token, so group sync is always a
snapshot. OAuth capture defaults include
`https://www.googleapis.com/auth/contacts`,
`https://www.googleapis.com/auth/contacts.other.readonly`, and
`https://www.googleapis.com/auth/directory.readonly`; the Workspace directory
scope/source may be unavailable for consumer accounts.

Only owned Connections are writable. The source `etag` is retained in
`RevisionTokens`, copied into update payloads, and carried as the transport
precondition; the adapter advertises `WriteGuard::Enforced`. Other Contacts,
directory entries, and groups are read-only. Group mutation and photo upload
remain deferred; photos are authenticated on-demand reads.

`PropertyId`s are `{field}-{index}`, **never** `metadata.source.id`. That field
identifies the source *record* — every email, phone, address, and organization
of one person carries the same value — so keying a `BTreeMap` on it collapsed
each multi-valued field to its last entry. An offline fixture that omits
`metadata.source` cannot catch this; the fixtures now carry the shape a real
account returns.

Continuation tokens (`syncToken`, `pageToken`, `startHistoryId`) are opaque
server strings and go through `transport::encode_query_value` before being
spliced into a query, in mail and calendar as well as contacts. Unencoded, a
token containing `&` or `=` re-parameterizes the request and the client fetches
a page the server never named.

## Contact photos and their size

`photos[].url` is served from `googleusercontent.com`, a different origin from the
API, so the fetch is unauthenticated (`providers.md` → "Credentials and remote-content
URLs"). A person with no picture has only a `default: true` entry — Google's generated
monogram — which the normalizer drops, so a card either advertises a real photo or
advertises none.

**The size is a path suffix, `…=s240`, and `?sz=` is a silent no-op.** The CDN accepts
the query parameter and answers `200` with the *original* bytes, so a caller using it
gets a plausible image and no signal that nothing happened. Measured against a real
contact photo:

| URL | Result |
|---|---|
| bare | 512x512, 65 KB |
| `?sz=240` | 512x512, 65 KB — ignored |
| `=s240` | 240x240, 17 KB |

`photos[].url` arrives already carrying a suffix (`=s100`, sometimes with flags like
`-c`), so the suffix is *replaced*, not appended. Nothing offline can distinguish a
working size request from an ignored one — both are a successful fetch of a valid
image — so `live_a_contact_photo_arrives_at_the_size_we_asked_for` asserts the returned
image's **pixel dimensions**. The card keeps the original URL, so the cache key is
unaffected.

A person with no picture still gets a `photos[]` entry — flagged `"default": true`, serving
Google's own generated monogram. The normalizer drops those, so a card either advertises a
real photo or advertises none; publishing one would put a *Google* avatar next to a sender
in place of the host's own. Pinned offline against `contacts/connections_photos.json`,
whose URLs keep their real `=s100` suffix so the replacement path is the one exercised.

## Reporting a message (junk / not junk)

`users.messages.modify`, in `crate::report`. Gmail has no report endpoint: its filter
learns from the `SPAM` label, so **the label is the report**, not a move that accompanies
one. Three behaviours, all verified live and none of them documented:

- **Adding `SPAM` files the message by itself.** The server drops `INBOX` without being
  asked (`["UNREAD","SENT","INBOX"]` → `["UNREAD","SENT","SPAM"]`), so there is no separate
  move to make and no way to report without moving.
- **Removing `SPAM` does *not* put the message back.** It leaves it in no place label at
  all — archived, and gone from the folder the user was looking at. The not-junk direction
  therefore adds the destination explicitly; that is the one reason
  `MessageReport::destination` is read here rather than ignored as it is on Graph.
- **There is no phishing verdict.** The system label set has no member for it and
  `messages.modify` answers `400 Invalid label: PHISHING`. The adapter advertises
  `ReportVerdicts::without_phishing`, and `label_delta` refuses the verdict *locally* as
  well — a guard that lives only in the capability check upstream is one refactor from
  being skipped.

A junk report leaves the message where the engine can still see it, but only because the
snapshot asks for it — see "Spam and Trash are not optional" below. Without that flag the
not-junk direction would be unreachable from a synced row: the message the user has to
press "not junk" on would not be in the account the engine shows.

`keyword_label_delta` is the other half of this. A keyword Gmail has no label for is an
error, not a silent drop — a `$junk` write that reported success and did nothing is exactly
the shape this mapping invites — and for the three junk keywords the error names
`report_message` as the way to say it.

## Personal or Workspace (`GoogleClient::affiliation`)

The Google side of the neutral `engine_core::affiliation::Affiliation` (Graph's is in
[`graph.md`](graph.md)): a Workspace domain has a directory and Gmail does not, and a host decides
what to offer before it reaches either. `GET /oauth2/v3/userinfo`:

- **A Workspace account's reply carries `hd`**, the hosted domain, answered as
  `Affiliation::Organization`, named by that domain: the only name the reply gives the
  organization.
- **A personal account's reply has no `hd`**, the answer `Affiliation::Personal`.
- **`userinfo.email` alone is enough**, observed live on both kinds of account with a token
  narrowed to that scope. `hd` is the field Google documents on the ID token; `userinfo` carries
  it too, and needs no `openid`.
- **A token without `userinfo.email` gets `401`** ("Invalid Credentials"), which says nothing about
  the account and stays an error, so a host never stores "personal" for a grant that could not ask.

Rejected: the ID token's `hd` (only issued when `openid` was granted at sign-in), and the People
API's own-profile `DOMAIN_PROFILE` source (it names no organization, and needs a People scope a
calendar-only account does not hold).

✅ **Live-verified** (`tests/live_affiliation.rs`) against a personal Gmail account and a
Workspace account in one run, both with tokens narrowed to `userinfo.email`; shown red with the
two tokens swapped. Fixtures: `identity/userinfo_workspace.json`,
`identity/userinfo_personal.json`, `error/userinfo_without_scope.json`.

## Free/busy, rooms and resource attendees

`GoogleCalendarProvider` answers `Provider::free_busy()` and `Provider::rooms()` with `Some`
(`free_busy.rs`, `rooms.rs`).

- **`freeBusy`**: `POST /calendar/v3/freeBusy` with `timeMin`, `timeMax` (RFC 3339 UTC) and
  `items[{id}]` ([reference](https://developers.google.com/workspace/calendar/api/v3/reference/freebusy/query)).
  The reference gives `calendarExpansionMax` a maximum of 50, so addresses go 50 to a call.
  Every period is `Busy`: Google grades nothing.
- **No splitting of the range.** The reference documents no longest range, so the adapter does not
  cut one. Google answers a long one with `400 timeRangeTooLong` (`calendar` domain; observed, on
  a personal account: 90 days answered, 121 days refused, so the limit is between), which is read
  as `RangeTooLarge` for every address of the call, a report and not an error. Any other failed
  call is an error.
- **Matched by id**, case-insensitively, never by position. An entry with `errors` is an error:
  Google sends `busy: []` beside it (observed), which is no answer and never free. The `reason` of
  the first error is the only thing kept: `notFound` is `NotFound` (the
  [errors page](https://developers.google.com/workspace/calendar/api/guides/errors) says "never
  existed, or the calendar isn't accessible to the user", and an address no Google account has,
  another provider's address and an inaccessible calendar all answered `notFound`, observed), so
  Google does not say a refusal from an absence and `NotPermitted` is not produced. The listed
  `groupTooBig`, `tooManyCalendarsRequested` and `internalError`, and any reason not listed, are
  `NotAnswered`.
- **The window** is the reply's `timeMin`/`timeMax` ("the interval that was queried") inside the
  range asked, and the range asked where the reply gives none. An entry with no errors answers
  that whole interval.
- **Groups**: not asked for. An address that is a group comes back under `groups`, its members
  expanded into `calendars`; it has no `calendars` entry of its own, so it is `NotAnswered`, and
  the members, which nobody asked about, are ignored.
- **Rooms** list only the rooms in the user's calendar list: entries whose id ends in
  `@resource.calendar.google.com`, named by `summary`, from the `calendarList` read the calendar
  sync uses. Listing every room needs an administrator's scope (the Admin SDK Directory's
  `resources.calendars.list`), so the list is `RoomCoverage::VisibleOnly`. No capacity.
- **Resource attendees on writes** (`cal_invite.rs`): `ParticipantKind::Resource` and `Location`
  are both written as `resource: true`, on create and for an attendee the patch adds. Google
  takes the flag only when an attendee is first added (its reference says later changes are
  ignored), so an upsert of one already on the event does not send it. Google's attendee cannot
  say a room from equipment: both read back as `Resource`, and a `Location` does not survive a
  round trip.

✅ **Live-verified** (`tests/live_free_busy.rs`, a personal account): the account's own answer over
exactly the range asked, `notFound` for an address nobody has, `timeRangeTooLong` as
`RangeTooLarge`. **Not verified**: the room listing against a Workspace calendar list that holds
rooms (the Workspace token's refresh is refused and needs an interactive sign-in), a room asked
like a person, and the resource attendee write (a write invites someone).

## Sender identities (send-as settings)

`users.settings.sendAs` backs the neutral `sender_identities`/`set_sender_name` verbs
(`providers.md`), and Gmail is one of the two transports that advertise
`IdentityControls::Writable`.

- **Reading needs no scope beyond the mail one; writing does.** Measured against a real
  account holding `https://mail.google.com/` and nothing from the settings family:

  | Call | With `https://mail.google.com/` alone |
  |---|---|
  | `GET …/settings/sendAs` | **200** |
  | `PATCH …/settings/sendAs/{addr}` | **403** `ACCESS_TOKEN_SCOPE_INSUFFICIENT` |

  So a host can *seed* a "your name" field from Gmail for free, and only pushing a change
  back costs `gmail.settings.basic` and the re-consent that adding a scope forces on every
  existing grant. That split is worth preserving: it is the difference between a feature
  every current user gets silently and one that interrupts all of them. Do not read the
  documented scope list as the answer here; the docs list the settings scopes for both
  verbs, and the read plainly does not require them.
- **A token short the settings scope fails on the write and nowhere else**, which is why the
  refusal surfaces as a classified error rather than an empty list: an account whose token
  cannot write must not look like an account with no identities.
- **The list is genuinely a list.** Gmail returns every send-as alias, verified or not,
  where the Graph adapter's is always one entry. A caller finds the account's own
  identity by matching an address, never by taking the first.
- **The resource is keyed by the address**, so `SenderIdentityId` *is* the send-as
  address and it becomes a path segment on the write. It goes on the wire
  percent-encoded (`encode_query_value`): an address may legally carry `+` or `/`, which
  spliced raw would reshape the path.
- **The patch names `displayName` alone.** Naming `sendAsEmail` would ask Gmail to change
  which address the alias *is*.

- **The percent-encoded path segment is accepted.** Measured: both `allodia…%40gmail.com`
  and the fully-encoded form `encode_query_value` actually emits (`.` → `%2E`) resolve to
  the same resource and answer 200. The encoding is not cosmetic, an address may carry `+`
  or `/`, so this had to be confirmed rather than assumed.
- **`displayName` is present and empty on a mailbox nobody has named**, not absent. The
  normalizer treats empty as "no name", which is what lets a host tell *ask* from *we
  already know*; a check for the property's absence alone would report a blank name.

✅ **Live-verified, both verbs** (`tests/live_identity.rs`, against a throwaway account): the
read, the path encoding, the response shape, and a rename that reaches Gmail and is put back.
Each was proven able to fail; patching a property Gmail does not accept on that resource is
rejected outright rather than silently ignored, so a wrong patch cannot pass as a success.

## Spam and Trash are not optional in the listing

`messages.list` omits `SPAM` and `TRASH` unless `includeSpamTrash=true`. `history.list`
takes no such flag and reports their label changes regardless. The two therefore disagree,
and not symmetrically: **the reconcile tombstones every key absent from its listing**, so it
wins by deleting what the delta had just filed correctly. Which one the store believes comes
down to whether the last pass happened to be a reconcile, and a `historyId` aging out is
enough to bring one about.

So `fetch::list_url` always sets the flag — including on the windowed `q=after:<epoch>`
shape, which excludes them just as the unwindowed one does (verified live; an explicit
`q=in:trash` does *not*, which is why reading the flag's docs is misleading here).

Two consequences worth knowing before touching this:

- **A backfill fetches every spam and trash message full**, one `messages.get` each, the
  same as any other. Gmail purges both after 30 days and the sync-window floor bounds it
  further, but an account with a large Trash pays for it on every backfill.
- **Spam and Trash are ordinary place labels here**, so `memberships_of` files a message
  in them like any other folder and the roles are already mapped (`SPAM` → `Junk`,
  `TRASH` → `Trash`). A message with only keyword labels still falls through to the
  synthetic archive (`ALL_MAIL`), which is why spam does not appear there — matching
  Gmail's own All Mail, which excludes both.

`live_spam_trash.rs` drives a first sync and a delta over one message and asserts they agree;
it fails on the first sync alone if the flag is dropped.
