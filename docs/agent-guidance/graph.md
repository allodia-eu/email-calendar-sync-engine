# Microsoft Graph Client Guidance

This document is authoritative for the **Microsoft Graph provider client**
(`provider-graph`) — the first external cloud-mail adapter. Read it before
touching `provider-graph` or the Graph mail sync path, alongside `providers.md`
(the Provider Contract), `store-and-sync.md` (the apply/lease model), and
`modeling.md`.

Graph is the cloud-API counterpart to JMAP (OAuth bearer + JSON over HTTP), but
its mail **sync shape is IMAP/CalDAV-like, not JMAP-like**: there is no
account-wide message delta, so sync is per folder.

## The crate

`provider-graph` implements the `engine_provider::Provider` contract for **mail
(read/sync + submission + writes)** and **calendar (read/sync + writes)** — mail on
`GraphProvider` (folder-bound), calendar on `GraphCalendarProvider` (calendar-bound),
each over its own `GraphClient` on the same token. The mail layers:

- **`error`** — `GraphError` (`Status`/`Json`/`Protocol`/`Transport`) → the
  engine-neutral `FailureClass`. Graph error bodies are a documented
  `{ "error": { "code", "message" } }` envelope; the `code` is captured for
  diagnostics, the HTTP status drives classification (`401`→auth, `429`→rate
  limit, `410 Gone`→`NeedsResync` for an expired delta token, `5xx`→retryable
  for a read; a write is below, "Mail edits"). What a host reads of a refusal is `ProviderError::cause()`, never the body (`providers.md`, "What a refusal answered").
- **`json`/`normalize`** — pure `serde_json::Value` → `Mailbox`/`Message`,
  unit-tested against captured fixtures.
- **`transport`** — a `GraphTransport` seam over bearer HTTP. `HttpTransport`
  (reqwest + rustls, built from the caller-supplied `TlsClientConfig` passed to
  `GraphClient::connect_with_source`/`with_base_and_source`, or `connect`/`for_mailbox`/
  `with_base` for a fixed token — `tls.md`) is production; the
  seam lets the fetch/provider orchestration run offline against fixtures. **The token is
  asked for, not held**: every authenticated request goes through the account's
  `engine_http::AuthenticatedClient`, which asks its `CredentialSource` (`credential-source.md`).
  No redirect is followed; a token goes over plaintext only to loopback from a base on
  loopback, and only to an origin the source permits. A `401` whose challenge offers `Bearer`
  is replaced once and the request sent again (a `sendMail` included: a `401` says it was not
  processed), and so is one with no challenge at all (YAHOO-1), except on the directory's
  delta (`/users/delta`), which Graph answers that way on a personal account with a good token
  (MICROSOFT-2, `spec-deviations.md`): only that read takes a bare `401` as final. Only a token is presented (`engine_http::present_bearer`): a source
  answering a password fails the request as `Permanent` before it is sent. Content URLs keep
  their anonymous client and never ask. `GraphClient` is a cheap clone whose clones share the
  transport, so one client per account serves every folder-bound `GraphProvider`; a token with
  application permissions reaches another mailbox through `with_principal`. There is **no session discovery**
  (the v1.0 root is fixed); requests carry `Prefer: IdType="ImmutableId"`.
  Having no connect-time request, Graph is the one adapter whose
  `ConnectionInfo::http_version` is `None` until its first fetch — the transport
  records it at its single `send` funnel (`providers.md`, `tls.md`). For the same
  reason it takes **no** `ConnectObserver` and emits **no** `ConnectStep`: there is no
  connect exchange to observe, and `GraphClient::connect` performs no I/O at all. That
  absence is documented, never faked with a synthetic step.
  `GraphClient::with_base` overrides the API origin (a forward proxy, a regional/
  sovereign endpoint, or the test replay server), **rebasing** the absolute
  `@odata.nextLink`/`deltaLink` URLs Graph returns onto that origin so
  link-following stays on the chosen endpoint.
- **`fetch`** — folder-list resolution and the message snapshot/delta + re-fetch
  paging.
- **`submit`** — mail submission via `POST /me/sendMail` in **MIME format** (see
  **Submission** below). Adds a `post` verb to the `GraphTransport` seam.
- **`mutate`** — mutating mail writes (`edit_mail`: mark-read/flag, move, delete) via
  the `patch`/`post` verbs (see **Mail writes** below). Account-level like submission,
  keyed by the message's immutable id, so any folder-bound provider can edit any
  message.
- **`mail_pass`**: one pass over a folder's mail and how it ended. `stream_email` and the feed
  read the same pass, so a rule about what a listing proves holds for both.
- **`account`**: `GraphAccount`, that mail as a feed ("The Graph `Account`").
- **`provider`** — `GraphProvider`, bound to one folder for email; submission and
  writes are account-level, so every bound provider advertises them.
- **`rules`/`rules_read`/`rules_write`/`rules_apply`, `vacation`** — the inbox rules and the
  automatic replies (see **Mail rules and the out-of-office reply** below).

## Graph specifics implemented

- **Per-folder mail delta.** `/me/messages/delta` returns `400` — there is no
  account-wide message delta. Message delta is rooted at a folder
  (`/me/mailFolders/{id}/messages/delta`) with a per-folder `@odata.deltaLink`
  cursor. So a `GraphProvider` is **bound to one folder** (its `email_scope` is
  `SyncScope::GraphFolder`), the folder list syncs under the per-account
  `SyncScope::GraphFolderList`, and the **cross-folder fan-out is the
  orchestrator's job** — the same shape as `provider-imap`.

  ⚠️ **A Graph account therefore passes `Engine::sync_mail` one provider per folder — 56 of
  them on a mailbox this was measured against — and they all address one mailbox that
  Exchange Online rate-limits as a *single* thing.** That is not the IMAP shape after all:
  an IMAP folder provider holds its own socket, so its ceiling is per connection, while
  every one of these shares the mailbox's. `engine-api`'s docs said Graph passed a single
  account-level provider until #216, and the fan-out was quietly multiplying the ceiling by
  five. What bounds requests is the account's `engine_http::RequestGate`, narrowed by
  `HttpTransport::new` to `MAX_CONCURRENT_SOURCE_FETCHES` — not the fan-out
  (`http-throttling.md`).
- **Immutable ids are the `ProviderKey`.** `Prefer: IdType="ImmutableId"` yields
  ids that are stable across folder moves and URL-safe (Graph's default ids
  change on move). A message's single-folder membership comes from
  `parentFolderId` (Graph mail is one-folder, like an IMAP copy — not the
  multi-membership JMAP/Gmail shape).
- **The folder list is a tree, and one request sees one level of it.**
  `GET /me/mailFolders` returns the children of `msgfolderroot` and nothing below them,
  so `fetch::folder_tree` walks the rest: every folder whose `childFolderCount` is not a
  stated `0` is asked for its `childFolders`, breadth-first, each level draining its own
  `@odata.nextLink`. Without the walk a nested folder is invisible to the host, and so is
  every message in it — the mail is reachable only through a `SyncScope::GraphFolder` for
  a folder the folder list never named. A well-known role alias that 404s (unprovisioned
  on the account) is still skipped rather than failing the whole list.

  Two traps. **`$expand=childFolders` is not a shortcut**: it caps at ten children unless
  the expand carries its own `$top`, offers no `@odata.nextLink` to page past whatever cap
  it does have, and silently ignores a nested `$expand` — three ways to answer `200` with a
  short tree. And **`childFolderCount` counts hidden folders that `childFolders` does not
  return** (Conversation History has one), so a folder can promise a child and answer with
  an empty page; that is ordinary, not a failure.
- **A folder's size rides the folder list.** Every level of the walk carries
  `$expand=singleValueExtendedProperties($filter=id eq 'Long 0x0E08')`
  (`PR_MESSAGE_SIZE_EXTENDED`, `normalize::FOLDER_EXPAND`), which Graph answers as a decimal
  string on each folder; it becomes `Mailbox::size`. It measures the MAPI store, not MIME, so
  it is close to, not equal to, what an IMAP copy holds. Graph documents this expand on
  `mailFolders`, unlike `PR_MESSAGE_SIZE` on the message **delta** endpoint, which `400`s
  (`normalize::estimated_size`); `live_mail_folders_include_the_nested_ones` checks it on both
  levels. It does not change the default projection, so the counts still ride along.
- **Roles resolved by id, never by name.** A `mailFolder` has a **localized** `displayName`
  (e.g. Dutch "Postvak IN"), and `wellKnownName` is not in v1.0's schema: selecting it `400`s
  on the personal account and the work/school tenant we test with. (The default projection
  of the folder list does carry it on both, observed November 2026; an undeclared property
  is not something to build on, so the adapter does not read it.) The provider `GET`s the
  well-known aliases (`/mailFolders/{alias}?$select=id`) to learn their ids and matches by id;
  `msgfolderroot` is resolved to null the parent of top-level folders. `outbox` has no role.

  | Alias | Role | An alias that answers… |
  |---|---|---|
  | `inbox`, `archive`, `drafts`, `sentitems`, `deleteditems`, `junkemail` | `Inbox`, `Archive`, `Drafts`, `Sent`, `Trash`, `Junk` | not found: no role; anything else fails the listing |
  | `syncissues`, and under it `conflicts`, `localfailures`, `serverfailures` | `ServerRecords` | not found or `403`: no role; anything else fails the listing |
  | `conversationhistory` | `ChatHistory` | the same |

  `ServerRecords` is Exchange's own bookkeeping: Outlook's logs of failed synchronisations
  and the copies a sync conflict left behind. `ChatHistory` is Conversation History, the
  chats Exchange stored as messages: records of chats, not mail. The visible folder mainly
  holds Skype for Business conversations; Microsoft 365 keeps its copies of Teams chats in a
  hidden folder under it, which `childFolders` does not return (Conversation History counts
  one child and lists none: `tests/fixtures/mail/mailfolders_children_hidden.json`), so
  neither the folder list nor this role reaches them. Gmail's chats (`CHAT`) are the same
  thing and do **not** behave alike: the Gmail adapter treats `CHAT` as a label that files
  nothing, so a chat appears only in the synthetic archive home (role
  `Archive`) and nothing marks it as a chat. A host that leaves `ChatHistory` out still copies
  Gmail's chats. They are two roles, not one, because a host may treat stored chats
  differently from bookkeeping and cannot tell them apart by their localized names
  ("Synchronisatieproblemen", "Gesprekgeschiedenis"). Over IMAP the same Exchange folders
  are listed with no SPECIAL-USE attribute (unverified here), so `provider-imap` gives them
  no role: only a name would tell, and names are localized.

  The five are information about a folder, so a folder list never fails for want of one:
  an alias answering not found or `403` (the folder is absent, or not the caller's to see)
  leaves its role unassigned. "Not found" is one predicate,
  `mailbox_write::is_not_found`. The six standard aliases keep failing the listing on a
  `403`, which there is the credential's grant falling short of the mailbox.

  Observed on a personal account and one work/school tenant, November 2026: the personal
  account has Conversation History but no Sync Issues, and answers those four aliases `404
  ErrorFolderNotFound` (`tests/fixtures/error/syncissues_not_found.json`); the tenant
  answered all five. Other folders Exchange keeps, such as `scheduled`, `searchfolders` or
  RSS Subscriptions, have no role: none of them was surveyed.

  ⚠️ **Unverified: whether reading an alias creates its folder.** The `404` for Sync Issues
  carries an Exchange trace saying the default folder "cannot be created by XSO (it does not
  have CanCreate behavior)", which implies that some default folders *are* created when
  they are first accessed. Both test accounts already had Conversation History and an
  Archive, so whether a `GET` on `conversationhistory` or `archive` (asked on every folder
  listing) creates a missing one was not observed, and was not provoked. If it does, a
  folder listing writes to the mailbox it reads, which matters for a source a migration
  host promises to leave untouched.
- **Snapshot = the initial delta enumeration** (full objects): drain
  `@odata.nextLink` pages, ending at the `@odata.deltaLink` that becomes the
  persisted cursor. `$top` does **not** paginate consumer delta; the page size is asked for
  with `Prefer: odata.maxpagesize` on every request (**Page size**, below).
- **Page size.** Without the header a delta page holds **ten** messages on both a personal
  account and Exchange Online, so a folder's first sync is one sequential round trip per ten
  messages. The adapter sends `odata.maxpagesize` set to the stream's `fetch_batch` (`0` asks
  for the most, `MAX_DELTA_PAGE`), on the first page, every `@odata.nextLink` continuation
  and every deltaLink, because neither link carries it: a continuation followed without the
  header drops back to ten. Measured on an Exchange Online folder, 1,500 messages, two
  alternating rounds: no header 22–29 messages/s, 50 → 69–80/s, 100 → 85–96/s,
  250 → 104–111/s, 500 → 127–136/s. Asked for 1,000, Exchange answers **512** a page without
  an error, which is why `MAX_DELTA_PAGE` is 512. The rate flattens past 250 while each page
  waits longer (500: about 4 s), so a host weighing first rows against throughput chooses
  through `fetch_batch`; the response carries no `Preference-Applied` for the size, so the
  only evidence it was honoured is the page itself.
- **Listing detail: the recipients are the cost.** A 512-message delta page that selects any
  recipient field (`toRecipients`, `ccRecipients`, `bccRecipients`) takes Exchange 2.5–3 s
  longer, apparently because it reads each message's recipient list; `from`, `sender`,
  `subject`, `bodyPreview` and the attachment-size `$expand` cost 0.1–0.5 s each at most.
  Measured on a 23,000-message Exchange Online folder, alternating rounds, every shape
  served 512 a page: the full select 2.8–7.3 s a page, identity and state with the expand
  0.41–0.85 s. A host that copies or compares mail sets
  `with_message_detail(MessageDetail::Identity)`, which selects identity, state and the
  attachment sizes only (`normalize::MESSAGE_IDENTITY_SELECT`): live, the first 1,101
  messages of an inbox in 1.4 s instead of 17.1 s, every promised field equal
  (`tests/live_message_detail.rs`). The changed-id re-read follows the same detail. A delta
  link keeps the `$select` it was opened with and does not show it, so the cursor records its
  detail (`mail_cursor`: a full-detail cursor is the link itself, an identity one carries a
  mark), and a listing handed a cursor of another detail starts over as a snapshot.
- **A stored cursor that holds no link starts its listing over** (`delta_link`), for mail, contacts
  and calendars. A mail or calendar snapshot that Graph ends without an `@odata.deltaLink` stores a
  placeholder. A request for a string that is no URL fails before it is sent, as retryable, so
  Graph can never answer `410` and the listing would fail on every pass
  (`tests/live_cursor_without_link.rs`). The cost: a folder or calendar that never gets a link is
  listed whole on every pass, and the mail stream and the calendar sync do not report that to the
  host. The mail feed fails such a listing ("The Graph `Account`"), and a contact pass that ends
  without a link is an error.
- **An expired cursor restarts a pass once.** A snapshot that is itself answered `410` ends the
  pass as `NeedsResync`, for mail, contacts and calendars (`delta_link_tests.rs`, one test each).
- **What Graph answers to a link it refuses depends on the token.** One it can read but not follow
  (another listing's, for example) is `410 SyncStateInvalid`, and the listing starts over. One it
  cannot read (cut short, or a character changed) is `400 BadRequest`, "Badly formed token.", and
  the listing starts over too, under the same limit of one restart a pass. Measured on a personal
  Microsoft account, for its mail, calendars and own contacts, which answer alike
  (`tests/live_refused_cursor.rs`).
  - **What is matched** (`delta_link::is_refused`): the status, the code and that exact message; the
    answer holds nothing narrower. The status and code alone would be too wide: `BadRequest` is also
    what Graph says of a call an account does not support, and a snapshot would hide that. Should
    Graph reword the message, such a listing fails on every pass; the live test sees it.
  - **Every other `400` to a stored link stays `Permanent`**, and so does this one to a first
    listing or to its later pages. Graph says the same of a `$skiptoken` it cannot read.
  - **A refused later page of a delta**, `410` or this `400`, fails a mail or calendar pass: a
    restart is only for the first page. Contacts are handed on whole at the end of their pass, so
    theirs starts over until a page has held a changed card (`refused_page_tests.rs`).
  - **Organisational contacts and directory users** read a `400` as a permission they lack. This
    one, to a stored link, restarts them first; if the new listing is refused as well, the source is
    unavailable. What Graph answers these two to such a token was not measured: another wording
    still reads as a missing permission.
  - **A link that lost its whole token is not recovered.** Mail and contacts answer it `200` with a
    first listing, which is read as a delta, so what was deleted since the last pass stays stored. A
    calendar answers `400 ErrorInvalidParameter`, since a first listing needs its time window, and
    fails on every pass.
  - **Nothing bounds restarts across passes**, after a `410` or this `400`. The refused cursor stays
    stored until the new listing has ended, so where that fails on a later page, or where Graph
    refuses each new link in turn, every pass lists the scope from its first page. A sync report
    says that contacts started over (`cursor_recovered`), and nothing of a mail folder or calendar.
- **Incremental delta: full objects, except lightweight changes.** Microsoft's
  [delta-query-messages](https://learn.microsoft.com/graph/delta-query-messages)
  guidance says a changed entry is a *full* object — and it is for substantive
  edits (verified live: a flag change returns every selected field + `@odata.etag`).
  The exception, **not in the docs** and observed on consumer mailboxes, is a
  *lightweight* property change (notably `isRead`): it returns only the changed
  property + `id`, with **no** `@odata.etag`. So the adapter uses the entry
  directly when it carries `@odata.etag` (the common case) and resolves an
  etag-less partial as a **state change** through the narrow `MESSAGE_STATE_SELECT`,
  but only when every property it names is one that select reads, or its folder
  (`normalize_state::names_only_state`). An etag-less entry naming anything else,
  `importance` or a draft's `subject` above all, is read whole: Exchange changes
  content under a stable id (a draft's `PATCH`, Outlook's importance on a received
  message), and treating that as a state change would lose it. Observed November 2026,
  an importance-only and a subject-only change to a draft and an importance change to
  a received message each came back as a full entry, while an `isRead` change came back
  full in one capture and lightweight in `live_provider.rs` the same day. Nothing
  promises either form for any change, so both are handled for every one.

  That narrow read cannot ask for the etag: `@odata.etag` is an OData *annotation*,
  not a property, so naming it in a `$select` is an error — whether a `$select`ed
  single-entity `GET` answers with one is the service's choice. It does
  (live-verified, captured as `tests/fixtures/mail/message_state.json`, where
  `@odata.etag` is `W/"{changeKey}"` verbatim), and both the offline test and
  `live_an_is_read_change_comes_back_as_state_not_a_whole_message` assert it, because
  the etag is the token an `If-Match` quotes and nothing in the request asks for it.
  If it ever stops, the store keeps the stored token rather than blanking it
  (`RevisionTokens::or`, `store-and-sync.md`), so the failure degrades to a stale
  guard instead of to none. A
  removal is `{ id, @removed: { reason } }` → an inline tombstone. An answer may name one
  message several times ([delta query overview](https://learn.microsoft.com/en-us/graph/delta-query-overview)),
  which also says to assume no order. Entries are read in the order they came, and a page is
  netted before it is split into chunks (`fetch_net.rs`): removed and then whole again is only a
  change, whole and then removed only a removal, whole twice is the later one, and a state change
  after a whole entry is read into it. Pages are not netted against each other: the sync applies
  them one after the other. So a message that the pass removed and that comes back by a state change
  alone is read whole, since its reader has dropped the row the state belongs to; a `404` to that
  read leaves it removed. The merged update of `sync_email` is not netted across pages. (JMAP differs
  again: `Foo/changes`→`Foo/get` always yields full objects.) The rest of the flow
  follows the doc verbatim: initial `messages/delta` with `$select`, drain
  `@odata.nextLink` to the terminal `@odata.deltaLink` (the persisted cursor),
  following the returned URLs as-is since the token encodes the `$select`.
- **Streaming + sync-depth window.** `stream_email` streams the folder's mail as
  `EmailChunk`s: each `messages/delta` page is fetched whole over HTTP and re-chunked
  with `split_page` — a first-sync snapshot into `Reconcile` chunks (whose accumulated
  `present` set tombstones absent rows at end of pass), a delta into `Additive` chunks —
  and a final marker chunk carries the `@odata.deltaLink` cursor. A consumer delta is
  not cheaply resumable mid-pass, so intermediate chunks **hold** the cursor and a crash
  re-runs the pass. A `SyncWindow { since }` passed **per sync** bounds the initial
  snapshot via a `receivedDateTime ge` `$filter`, so a large folder syncs only recent
  mail (its documented cap is below). A delta cannot carry a filter (the `deltaLink` is
  opaque), so a message moved into the folder is reported however old it is; the engine
  drops it on apply (`SyncWindow::admits`, `store-and-sync.md`), which is where the bound
  holds for every adapter. `GraphProvider::with_since` survives only as the
  `default_sync_window` the whole-scope `sync_email` drain fetches under. The `chunk_size`
  knob is the commit granularity; the `fetch_batch` knob is each delta page's `odata.maxpagesize` (**Page
  size**, above).
- **What a snapshot does not prove.** Microsoft documents that a delta answer can lack a change
  already accepted ("due to replication delays, the changes to the object do not show up
  immediately", [delta query overview](https://learn.microsoft.com/en-us/graph/delta-query-overview)).
  That does not show in the answer, so the snapshot's last chunk is marked `with_unproven` and a
  feed, bridged or its own, ends it as `Listed` (`providers.md`), after `LostCheckpoint` when the
  pass was given a cursor: what was deleted between an expired deltaLink and the start of the
  snapshot is in no pass. A delta that lacks an accepted move or delete still ends as complete, so
  its op leaves `Engine::queued_removals` and the removed row can return for one pass.
- **A filtered snapshot is counted before it removes anything** (`fetch::window`). Microsoft
  documents that a message delta under a `$filter` "returns only up to 5,000 messages", and that
  its order is not guaranteed without `$orderby=receivedDateTime desc`, the one order it takes
  ([messages](https://learn.microsoft.com/en-us/graph/delta-query-messages)). It documents no sign
  of a cut in the answer, and a store that took a cut one for the whole window would remove mail
  the server holds. So every windowed snapshot sends that `$orderby`, and then asks
  `/mailFolders/{id}/messages?$count=true` under the same filter: one request, 0.1 s in a folder
  of 170 messages and up to 0.8 s in one of 23,124. It needs no `ConsistencyLevel` header, which
  is for directory objects.
  - **Any other count than the delta listed:** the adapter lists the window from
    `/mailFolders/{id}/messages`, stores what the delta left out and reconciles against both, at
    one request per page of the window. It does the same where the count cannot be had. A smaller
    count is no proof either: more messages may have been deleted since the delta than it left
    out. What a later page of the delta takes back (`@removed`) does not count as listed. So an
    arrival or a deletion between the delta and the count costs a listing.
  - **Only entries with an `internetMessageId` are compared.** The delta of Deleted Items also
    names items that `/messages` neither lists nor counts, and that answer `404` as messages: 262
    of 1,297 on a work account, 129 of 129 on a personal one. None has the property, as calendar
    items and contacts have none; a message whose header is empty has it, as `<>`. Counted with
    the rest they would hide as many messages the delta left out. In the 63 other folders
    compared, the count and the delta agreed.
  - **The listing pages by date, not by `@odata.nextLink`.** That link is a `$skip` count
    (observed December 2026): a message deleted while the window is read moves another past the
    reader. Each page asks for what was received before the second after the last one's oldest
    message, because a filter `le` the `receivedDateTime` a message reports did not match that
    message (observed), as if a fraction of a second is compared and left out of the answer.
  - **A listing that cannot prove itself whole removes nothing.** That is a full page of 1,000
    within one second with older mail behind it, an answer out of order, a refusal that would meet
    every pass (a `400`, say), or a listing that found a message the delta had not named in a
    folder where the delta did name items `/messages` does not: older items may be missing with
    it. One message that arrives in Deleted Items between the delta and the count is enough for
    that. What can be read is still stored, past a crowded second or an answer out of order by the
    server's own links. The pass ends with an additive chunk, `with_unproven` and
    `with_cut_short`, and **its cursor advances and is recorded as covering the window**. So a
    message it missed is not fetched again, and one the server deleted before it stays stored,
    until the listing starts over: a `410`, a cleared cursor or a widened window. Neither the sync
    report nor a feed says so.
  - **A failure that may pass** (`401`, `408`, `429`, `5xx`, a lost connection) fails the pass and
    leaves the cursor. The exception is a `5xx` on one of the server's own links: that listing can
    prove nothing any more, so a second one in a row ends it.
  - **What the count does not see:** a cut that left out exactly as many messages as were deleted
    between the delta and the count, and one that left out only items `/messages` does not count.
    Both read as whole.
  - **The cap was not observed.** On one Exchange Online mailbox in December 2026 the filtered
    delta returned every message of windows holding 4,902 to 23,124, newest first with and without
    the `$orderby`. Whether the deltaLink of an answer that was cut reports changes to the
    messages left out is therefore not known. `src/fetch_window_live_tests.rs` compares count,
    delta and listing on any mailbox; it stands beside the code because no whole pass reaches the
    listing otherwise.
- **Keyword/revision mapping.** `isRead`→`$seen`, `isDraft`→`$draft`,
  `flag.flagStatus == "flagged"`→`$flagged`; `internetMessageId` is preserved
  bracket-stripped as a threading hint (never identity); `conversationId`→thread
  provenance; `@odata.etag`→`ETag` and (full `GET` only) `changeKey`→`ChangeKey`
  revision tokens; `bodyPreview`→the snippet. A date, an `internetMessageId` or a `conversationId`
  that cannot be read is left out (`modeling.md`): a message with no conversation is grouped by its
  headers. Only an unusable `id` or `parentFolderId` makes a message unreadable: it fails the page
  of `stream_email`, and the feed names it.

## The Graph `Account`

`GraphAccount` offers a mailbox's mail as an `engine_provider::MailFeed` (`providers.md`, "One
account, explicit endings"): a source to copy from. `GraphProvider` answers `None` to
`Provider::mail_feed`, so **`engine-sync` reads Graph mail through `stream_email`**. It offers no
writes. `GraphAccount::new` reads the folder its provider is bound to, and `with_folders` the
folder list the host last read, one scope each.

**Its guarantee is `MayLag`**, for the replication delay above: no pass of it is a `Finished`, so
nothing it leaves out is proof that a message is gone or that a write did not land. That a later
pass reports the rest holds for a change that is late. It does not hold for one that the server's
cap cut from a round, and `Progress` is how the feed says that this may have happened.
`stream_email` says it by ending that delta `with_unproven` and `with_cut_short`, so a bridged feed
ends it as `Listed(LostCheckpoint)`.

| The pass | Ends as | Why | A host may conclude |
|---|---|---|---|
| From a stored link, to a new link | `Exhausted`, read as `Stopped::MayLag` | Graph documents that link as the end of the round | What was named is true; a change still on its way comes with a later pass |
| The same, naming 5,000 entries or more | `Progress` | A link keeps the `$filter` it was opened under and does not show it. The filtered delta's cap is not documented to spare later rounds, nor to leave a sign | What was named is true. The checkpoint is past whatever was cut, so no later pass names that: list again (below) |
| A first listing, windowed or not | `Listed(NoCheckpoint)` | The listing may lack a message already accepted | Record it; delete nothing |
| A windowed listing the cap cut | the same, what was left out read from `/messages` | As above, whether the count proved it whole or not | As above; one not proven whole may have missed messages, and the outcome does not say so |
| A listing in the place of a stored cursor: `410`, "Badly formed token.", another detail's cursor, one without a link | `Listed(LostCheckpoint)` | What was deleted since the cursor is in no pass | Its copy may hold messages that are gone |
| A last page with no link, of a delta or a listing | `PassFailure`, retryable, with no checkpoint | Graph did not say that the round ended, and gave nothing to go on from | What was named is true. Ask again from the baseline, after a wait; the pass repeats what it named |
| A page that fails | `PassFailure`, with no checkpoint | Graph documents the link that ends a round as the one to save, and says nothing of how long a page's link lasts | Start again from the baseline; the pass repeats what it named |

- **After `Progress`, only a new listing closes the gap.** The next pass goes on from the new link
  and may well end as `Exhausted`, which speaks for its own interval and not for the round before
  it. So a host records what the pass named, drops the scope's checkpoint and lists the folder
  again. That names every message the folder holds, as far as a listing can, and removes none: a
  deletion that was cut is in no pass, so the host takes the messages it holds and the listing did
  not name for doubtful, and asks for each before it relies on it. A host that puts the listing off
  notes that its copy may be incomplete.
- **A round without a link is a failure, not a `CutShort`.** The checkpoint of a `CutShort` lies
  behind what the pass named (`providers.md`), and here only the baseline is left. A host waits
  between attempts as after any retryable failure. If the same baseline keeps failing, it may drop
  it and list the folder, as after a lost checkpoint. `stream_email` ends such a delta at the
  cursor it began from, and such a listing at a placeholder.
- **A folder whose listing never gets a link can be read, not followed.** `Collected::read` hands
  over nothing of a pass that fails without a checkpoint. A host copies the folder with
  `PagedPass`, which hands on every page before the failure, or through `stream_email`. Either way
  it has no checkpoint to go on from, and lists the whole folder again to see what changed.
- **Its cursors are those of `stream_email`**, both ways. It reads that placeholder as a checkpoint
  it cannot continue, and hands on none itself.
- **A message named several times** is netted as for `stream_email` (above). Read and then unreadable
  is only `unreadable` within a page; across pages it is `changed` and then `unreadable`, since the
  first was handed on.
- **A window bounds a listing alone.** A link keeps the window it was opened under, so a host that
  wants more drops its checkpoint and lists the folder again.
- **A move is two passes' news.** The key stays the same (immutable ids): the folder left names it
  in `removed`, the folder it came to in `changed`, in either order. A host that keys messages by
  account removes one only from the folder whose scope reported it.
- **A message that cannot be read is named** in `unreadable`, and in a listing in `present` too,
  since the server holds it. It counts as listed when the window is checked, so it costs no listing
  of its own. An entry without a usable `id` cannot be named, and fails the pass.
- **A link that lost its whole token** is answered with a first listing (above), which reads as a
  delta here as well.
- **To sync through it**, `engine-sync` would need a rule for a feed that proves no absence: it
  passes over one today. Such a rule has to let a listing the count proved whole remove mail and a
  delta settle a lost answer, as the stream does, and the feed would have to say which listings
  were proven whole.

`account_tests.rs` holds each end and refusal, `account_failure_tests.rs` the passes that fail,
`account_order_tests.rs` a message named more than once, `account_unreadable_tests.rs` the
unreadable ones, and `account_parity_tests.rs` the feed against `stream_email` over one server, and
every recorded cursor. `tests/live_feed.rs` reads the ends a real mailbox gives.

## Submission (mail send)

`submit_email` sends via `POST /me/sendMail` in **MIME format** (`Content-Type:
text/plain`, the RFC 5322 message base64-encoded as the body), *not* the JSON
`message` resource. The reason is the Write Contract (`store-and-sync.md`): the JSON
form lets Graph mint its own `Message-ID`, which breaks reconcile-by-`Message-ID`
when the sent copy syncs back and cannot carry `In-Reply-To`/`References` (Graph's
`internetMessageHeaders` only accepts custom `x-*` headers). The MIME form ships the
whole message the caller assembled — pre-generated `Message-ID`, threading, `Cc`/
`Bcc`, an HTML alternative, attachments — verbatim, exactly like IMAP's SMTP `DATA`.
Its hand-over is recorded before the last piece of that body, the point of no return
(`providers.md`).

- **One shared assembler.** The RFC 5322 / MIME bytes come from **`engine-rfc5322`**
  (`assemble_filed_message`) — the same crate `provider-imap` feeds to SMTP `DATA`,
  hoisted out of `provider-imap` so both adapters share one hardened, tested
  assembler rather than duplicating RFC 5322 correctness. The **filed** variant is
  used (it keeps the `Bcc` header): Graph reads every recipient from the MIME to build
  the delivery envelope and strips `Bcc` before delivering, so the Sent-Items copy
  records whom the sender Bcc'd while no recipient sees it. Graph files the Sent copy
  itself; there is no separate `APPEND` step (unlike IMAP).
- **No returned id, like SMTP.** `sendMail` answers `202 Accepted` with **no body**,
  so there is no server key for the sent copy. The `SubmissionReceipt` carries a
  `Message-ID`-derived placeholder key (`sent:<Message-ID>`, mirroring IMAP's
  no-`UIDPLUS` filing key) and echoes the `Message-ID`; the real sent object
  reconciles by `Message-ID` when Sent Items next syncs. A malformed MIME body is the
  documented `400 ErrorMimeContentInvalidBase64String` (permanent); `401` and `429`
  classify as auth and rate limit through the shared status mapping.
- **A `sendMail` that loses its answer needs confirming.** It goes through
  `GraphClient::submit`, which waits the `submission` bound for the `202`. Once the request
  may have reached Graph, a failure (a timeout or a dropped connection) is
  `ProviderError::needs_confirmation`, never a retry; before it (connect, handshake, a body
  Graph stopped taking) it is `Retryable` (`deadlines.md`). A `5xx` or a `408` needs confirming
  too (`providers.md`), whatever code it names: neither `ErrorServerBusy`, nor a `507`, nor a
  throttle says that the message stayed. A sender has reported messages delivered although
  `sendMail` answered `ApplicationThrottled`, `CommandConcurrencyLimitReached` or `UnknownError`
  (<https://learn.microsoft.com/en-us/answers/questions/5629476/graph-api-sendmail-succeeds-but-guzzle-throws-requ>).
  The sent copy settles it when Sent Items syncs.
- ⚠️ **The same report casts doubt on a `429` to `sendMail`.** It names the code and not the
  status, and `ApplicationThrottled` is what Graph's `429` carries. The send funnel replays a `429` whatever the method
  (`http-throttling.md`), because a `429` says the request was turned away; nothing captured here
  shows Exchange sending a message it answered `429` for. A duplicate that follows a `429` is the
  evidence that would change this.
- **Live-verified.** A self-addressed send against the real account is confirmed to
  come back into the Inbox carrying the *exact* pre-generated `Message-ID` — proving
  Graph preserves it in the MIME form (`tests/live_provider.rs`, gated on
  `GRAPH_ACCESS_TOKEN`). The `Mail.Send` delegated scope is required.

### Keywords on the filed copy, as categories

Graph stores no free-form keyword. The nearest thing is `categories`, a list of names on each
message that Outlook shows the person. So a keyword a draft asks for on its filed copy
(`Draft::sent_copy_metadata`) is kept only when the host registered a name for it
(`GraphProvider::with_keyword_names`, taking `KeywordName`s), and only then does the adapter
advertise `sent_copy_keywords` (`crate::categories`).

- **After the send, never inside it, and not while the send waits.** `sendMail` answers `202`
  and files the copy a moment later, with no id, so the adapter keeps nothing within the send:
  the receipt's `sent_copy_kept` is empty and the adapter advertises
  `sent_copy_keywords_deferred`. The outbox queues a `MailEdit::SetKeywords` on the copy's
  `sent:<Message-ID>` placeholder key behind the send (`engine-sync`'s `sent_keywords`), and the
  drainer applies it once the send is known to have gone, however that was found out. The adapter resolves a placeholder by looking the copy up in Sent Items by the
  `internetMessageId` the MIME carried (`$filter=internetMessageId eq '<…>'`; a live mailbox shows
  it within about three seconds), answers **retryable** while it is not there, so the outbox tries
  again on its own backoff, and gives it the category with a `PATCH {categories}` that keeps any
  the person set. That `PATCH` can meet `412 ErrorIrresolvableConflict` though it sends no
  `If-Match`: Exchange is still writing the copy a moment after it appears (live). The categories
  it read are then stale, so that is retryable too. The edit resolves to the copy's own id. The
  same `SetKeywords` sets or clears a named keyword on any synced message, beside
  `$seen`/`$flagged` in one `PATCH`; a keyword without a registered name is still refused.
- **One category per keyword, whatever the device's language.** Before its first tag an adapter
  asks Sent Items for a message already carrying any of the keyword's names
  (`categories/any(c:c eq '…') or …`) and settles on the name it finds, creating the category
  under `KeywordName::create_as` only when none is in use. The master category list
  (`/me/outlook/masterCategories`) would answer directly, but reading it takes
  `MailboxSettings.Read`, which a mail client has no other use for. A category set on a message
  is **not** added to the master list (live-verified), so Outlook shows it without a colour.
- **Read back through sync.** `categories` is in both `$select`s (`MESSAGE_SELECT` and
  `MESSAGE_STATE_SELECT`), and a category matching a registered name, ignoring case, is reported
  as the keyword. Any other category is the person's own and is reported as a category
  (`Message::categories`, `MailState::categories`): a state read without the `categories`
  property says nothing about them (`None`). A category change arrives in the folder's
  `messages/delta` (live-verified).
- **Live-verified** (`tests/live_sent_copy_categories.rs`): the receipt keeps nothing, the edit
  on the placeholder answers retryable until the copy is filed and then resolves to its id, the
  Sent copy syncs back carrying the keyword, and a second adapter registering the names the other way
  round tags its copy with the category the first created. The copy delivered to the Inbox
  carries none.

### Labels (`MailLabels`)

`GraphProvider::mail_labels` answers from the mailbox's master category list,
`{root}/outlook/masterCategories`, `{root}` the client's principal: the signed-in user's own list,
or a shared mailbox's own (live-verified: create, recolour and delete there change that list and no
other). A label is a category **name**; the list gives it a colour (`color`: `preset0` to
`preset24`, or `none`; `crate::labels_palette` maps each to the swatch Outlook draws, and the
palette is those 25). Names match ignoring case. No name length is limited: Graph documents none.

- **A name a registered keyword claims is not a label.** A master entry under any name of a
  keyword given to `with_keyword_names` (matched ignoring case and surrounding
  whitespace, as sync reads a message's categories) is left out of the list, since messages carrying it are read as the keyword. A
  create or rename to such a name, and a rename, recolour or delete of such an entry, is
  `InvalidState`. `tests/live_label_keyword.rs` lists an entry with and without its name
  registered.
- **Rename never sends `displayName`.** `PATCH` of it answers `200` and changes nothing
  (`MICROSOFT-3` in `spec-deviations.md`). A rename creates the new name in the old colour,
  re-tags every item carrying the old one, then deletes the old entry; a delete strips the name
  from every item, then deletes the entry. A name still carried by an item but not in the list is
  drawn uncoloured, which is why the items are stripped first.
- **Items are messages (all folders), events (every calendar) and contacts (the default folder and
  every contact folder, children included).** Each collection is asked
  `$filter=categories/any(c:c eq '…')&$select=id,categories` (a quote in the name doubled), read to
  its end, then each item is written back with only that name changed under its `@odata.etag`
  (`412` reads the item again, three times at most; `404 ErrorItemNotFound` is an item gone). The filter works on all
  three kinds (live).
- **Any failure after the first change ends the run unconfirmed**, a refusal and a failed read
  included, and the engine does not run it again (`Steps`, `providers.md`): the label is left on
  some items and off others, which a listing shows, and the user may make the change again.
- **Made again, it goes on from what is left.** Nothing is remembered: it re-queries and finds only the items still carrying
  the old name, a create that meets the same name in the same colour is the label it made, and an
  entry already gone is deleted. A rename onto a name another label has in another colour is
  `Conflict`; in the **same** colour the adapter cannot tell it from its own half-made rename and
  merges the items into that label, so a host refuses a rename onto an existing name before it
  queues one. A change of case alone (`A` to `a`) is refused as `InvalidState`: Microsoft keeps
  names ignoring case, so it is the same label.
- **Where it stops.** The new entry exists before the sweep starts, so a rename that fails midway
  leaves both names in the list until it is made again; a delete strips first, so a failed delete leaves the
  entry as it was. An item that keeps changing is `Retryable` after three reads, where nothing was changed before it. A listing of
  calendars or contact folders answered `403` or `404` is skipped: the account cannot reach those
  items, so it can change none. An item answered without an `@odata.etag` is read again, and never
  written without one.
- **Not swept:** a recurring event's exception tagged on its own (not queried
  separately) and To Do tasks, which carry their own `categories`. Either keeps the
  old name, drawn uncoloured.
- **The shared mailbox's items need `Mail.ReadWrite.Shared` (and the calendar and contact
  equivalents)**; a rename or delete there fails as the server answers if one is missing.

## Drafts

`put_draft` stores a draft with `POST /me/messages` carrying the **same base64 MIME**
`/sendMail` takes, so one assembler serves both and a saved draft is byte-identical to
what sending it would have delivered. Graph files it into Drafts and sets `isDraft`
itself: nothing in the request names a folder, which is live-verified rather than
assumed (`tests/live_drafts.rs`). Graph advertises `mail_drafts`.

- **A draft's keywords are named categories**, as a Sent copy's are, and Graph advertises
  `draft_keywords` once a `KeywordName` is registered. After the save the stored draft is given
  the category of each keyword the save asks for and has none of another registered keyword's
  names, keeping the person's own, in one `PATCH {categories}`, sent only when that changes
  anything. The save's own answer (the create's, or the rewrite's `PATCH`) says which categories
  the draft holds; one that does not is read again. A rewrite in place keeps the message and its
  categories (live), which is why a keyword the save no longer asks for has to be taken off. A
  refused `PATCH` leaves the draft saved and the keyword out of `DraftReceipt::kept`.

- **Importance is the message's `importance` property**, in `MESSAGE_SELECT`. Exchange reads it
  from a message's MIME by the rule `Importance::from_headers` copies, observed for thirty header
  shapes in `tests/fixtures/mail/importance_header_shapes.json` and checked against the engine's
  rule by `importance_shapes_tests.rs` (MICROSOFT-1 lists where it departs from RFC 5322). A
  draft created from MIME takes it from the `Importance` header the assembler writes; a re-save's
  `PATCH` sends it every time, normal included, or lowering it would never reach the stored draft
  (`tests/live_importance.rs`). A change to it arrives as a changed message, never as state
  (above).
- **A re-save rewrites the stored message in place: `PATCH /me/messages/{id}`.** A
  draft's `subject`, `body`, `from` and recipient collections are writable while
  `isDraft` is true (they are read-only once it is not), so a text edit is **one
  request**, the message keeps its id, it keeps its `internetMessageId`, and it keeps its
  place in the Drafts folder instead of jumping on every save. That is the shape a
  repeatedly-saved draft actually takes, so it is the one worth optimising.
- **`PATCH` does not touch the attachment collection, and it does not have to.** A
  patched draft keeps exactly the attachments it had (verified live), but an attachment is
  a resource of its own: `POST /messages/{id}/attachments` adds one and
  `DELETE /messages/{id}/attachments/{id}` removes one, so a draft that gains or loses a
  file sends just that file and **keeps its message**. `crate::drafts_attachments`
  reconciles the collection after the `PATCH`, and only when there is something to
  reconcile: the `PATCH` response's `hasAttachments` spares the listing entirely for a
  text-only draft that never had one.
  - **Unchanged attachments are left alone**, which is the point: re-uploading a large
    file on every save would make a draft carrying one expensive to keep. The listing asks
    for base properties only (`$select=id,name,contentType,size,isInline`), so it does not
    drag `contentBytes` down the wire either; Graph returns those by default.
  - ⚠️ **`contentId` cannot be named in that `$select`.** It lives on `fileAttachment`
    rather than on the base `attachment` type, and naming it fails the whole request with
    `BadRequest: Could not find a property named 'contentId'` rather than being ignored.
  - **An attachment is matched by name, media type and inline-ness**, which is what the
    cheap listing can see, and matched by **count**, so two files sharing a name are
    handled. The residual: a file swapped for a *different* file of the same name and
    media type reads as unchanged and the stored draft keeps the earlier bytes. Closing it
    would mean downloading every attachment on every save, because Graph's `size` is the
    encoded part size and not comparable to a local byte length (measured: an 11-byte
    payload reports 191, a 1000-byte one 1192, the overhead growing with the file name).
- **The replacement path survives for one shape only: a draft carrying an iTIP part.** A
  body part with `method=` is not a message-resource property, so only the MIME assembler
  can write one; that save creates and purges, and the key **moves**.
- **A `PATCH` that 404s means the draft was deleted from another device**, and the save
  stores a fresh copy rather than failing: losing what the user still has open would be
  the worse answer. A `PATCH` that fails any other way propagates, so a throttled save
  does not quietly become a second draft. Once the `PATCH` was made, a failure among the
  attachments leaves the save unconfirmed (`ProviderError::after_a_step_was_made`): repeating it
  would write the words over whatever was changed since.
- **Graph preserves the `Message-ID` we wrote**, through the MIME create and through the
  rewrite (live-verified). Gmail does **not** (`google.md`), so the header is a usable
  join between a host's own copy and the stored draft here and not there.
- **`delete_draft` is `POST /me/messages/{id}/permanentDelete`, not `DELETE`.** The plain
  `DELETE` only moves the message to Deleted Items (Finding 14), so using it would leave a
  discarded draft recoverable on Graph and gone on the other three adapters, and a host
  would have to know which provider it was talking to before it could say what it had
  done. Needs `Content-Length: 0` like every bodyless Graph `POST`.
- ⚠️ **Graph says "gone" two different ways, and which one depends on the endpoint.**
  Both observed against a real mailbox:

  | call | on a message that is not there | code |
  |---|---|---|
  | `POST …/permanentDelete` (again) | `404` | `ErrorItemNotFound` |
  | `DELETE /me/messages/{id}` on an already-moved message | `403` | `ErrorCannotDeleteObject` |

  The `404` is the shape this verb meets in practice; the `403` was observed from the purge path
  too, during the retention window. For a draft both mean done (`drafts::already_gone`). **For
  `MailEdit::Delete` only the `404` does**: `ErrorCannotDeleteObject` can also mean that the message
  may not be deleted, and a person who asked for its destruction must not be told it is gone while it
  stays. Both bodies are pinned as fixtures (`tests/fixtures/error/draft_delete_*.json`). The match
  is on the error **code**, not the status (`GraphError::says_item_gone`): a permission failure is
  also a `403`, and `404 MailboxNotEnabledForRESTAPI` and `404 ErrorInvalidUser` are about the
  mailbox, not the item. The same check decides "already gone" for folders, events, contacts,
  categories and attachments.

## Mail writes (mark-read/flag, move, delete)

`edit_mail` applies a neutral [`MailEdit`] to an already-synced message, keyed by its
immutable id — so, like the IMAP adapter, one folder-bound provider can edit a message
in **any** of the account's folders (the target's mailbox comes from its key, not the
bound folder). Graph advertises `mail_writes`. The neutral edits map onto different Graph
shapes (Graph models mail state as typed properties, not a keyword set):

- **`SetKeywords` → `PATCH /messages/{id}` `{isRead, flag}`.** `$seen`→`isRead` (bool),
  `$flagged`→`flag.flagStatus` (`flagged`/`notFlagged`). These are the **only** two
  writable keyword-like properties Graph exposes, so any other keyword is **rejected**
  (`InvalidState`), never silently dropped — `$draft` is read-only, and a category is
  written only as a named keyword on a sent message's filed copy (see "Keywords on the
  filed copy, as categories"). Both sides empty is a no-op (no request). The edits are
  **unconditional** (no `If-Match`): the `MailEdit` shape carries no ETag guard, like
  IMAP `UID STORE` and JMAP `Email/set`.
- **`SetCategories` → `GET ?$select=id,categories`, then `PATCH {categories}` under the read's
  `If-Match` (`crate::categories_set`).** Graph writes the list whole, so the edit writes back what
  the message carries with only the given names changed, matching ignoring case, keeping every
  other category in place (a keyword's named category included) and sending nothing when nothing
  changes. A `412` is retryable: the next attempt reads the list again rather than writing over
  another client's change. A name set on a message is not added to the master list.
  Live-verified (`tests/live_categories.rs`), `If-Match` with the message's `@odata.etag`
  accepted.
- **`SetMailboxes` is refused** (`InvalidState`): a Graph message is in one folder.
- **`MoveTo` → `POST /messages/{id}/move` `{destinationId}`.** Immutable ids are stable
  across a move (live-verified: the `201` echo keeps the id, updates `parentFolderId`),
  so the receipt key is the **unchanged** target and the destination folder reconciles
  the new membership on its next sync — the JMAP shape, not IMAP's synthesize-a-new-key.
  `moved_key` is the `id` in the answer, and `None` where the answer carries none: Microsoft
  documents that a move to an archive mailbox changes the immutable id.

  A consequence worth knowing before writing a read: because the id survives and mail sync
  is **per folder**, one provider key is legitimately held by **two** scopes between the
  destination folder's delta creating it and the source folder's delta reporting it
  `@removed`. Nothing in the store forbids it — its key is `(scope, key)` — so an
  account-wide read must not assume a key resolves to one row. `Engine::compose` composes
  such a key once, keeping the row with the later `last_modified`; see `engine-api.md`.
- **`Delete` → `POST /messages/{id}/permanentDelete`.** The neutral `Delete` is a
  **permanent**, irreversible delete (a Trash *move* is `MoveTo(trash)`), so it uses
  `permanentDelete`, not `DELETE /messages/{id}` (which only soft-deletes to Deleted
  Items). The bodyless `POST` **must** send `Content-Length: 0` or Graph returns `411
  Length Required` (reqwest omits the header for an empty body, so the transport sets it).
  A message that is not there (`404 ErrorItemNotFound`) is success; `403 ErrorCannotDeleteObject`
  is reported, although a purged item can answer it too while it lingers (above).
- **An edit whose answer was lost, or is a `5xx` or a `408`, is unconfirmed and never repeated**
  (`GraphError::into_write_error`), and so is every other mail write: reports, drafts, folders,
  categories and the master list. Where only the status matters, a success whose body does not read
  is done (`optional_answer`); a draft or folder create needs the id its body names, so one without
  it is unconfirmed. A folder renamed and then not moved is unconfirmed too, whatever stopped it.

**Live-verified.** `tests/live_provider.rs` sends a self-addressed message, then
mark-reads + flags it (asserting the re-sync reflects both keywords), moves it to Archive
(asserting it leaves the inbox), and permanent-deletes it — all against the real account.
The `Mail.ReadWrite` delegated scope is required.

## Folder writes (create, rename, move, trash, delete)

`edit_mailbox` maps the neutral [`MailboxEdit`] onto the `mailFolder` verbs
(`crate::mailbox_write`), and the mail provider advertises `mailbox_writes`. Folder writes
are account-level, so any folder-bound provider makes them.

| edit | request |
|---|---|
| `Create` | `POST /mailFolders/{parent}/childFolders {displayName}`; the top level is the well-known `msgfolderroot`, which the parent slot accepts |
| `Update` | `GET /mailFolders/{id}?$select=id,displayName,parentFolderId`, then `PATCH {displayName}` if the name differs and `POST …/move {destinationId}` if the parent does |
| `Trash` | the same rename-then-move, into the Deleted Items id the host resolved |
| `Delete` | `POST /mailFolders/{id}/permanentDelete` |

- **A folder id does not move.** Containers take no part in immutable ids, "but their
  regular IDs were already constant" (outlook-immutable-id). The receipt still names the
  id the move answered with.
- **The rename goes first.** On `Trash` the name was chosen to be free in Deleted Items, and
  the folder's own name may already be taken there.
- **`Delete` is `permanentDelete`**, which removes the folder and its items and does not
  place the folder in Purges; the docs leave `DELETE` saying only that the folder is
  deleted, and Outlook's own delete is a move to Deleted Items, which `Trash` already is.
  `permanentDelete` is served on the global cloud only. A `404 ErrorItemNotFound` is success.
- **No create gives a folder a role.** Graph's role folders are its well-known folders
  (`archive`, `sentitems`, … and `msgfolderroot`), which every mailbox has; no request makes
  another or names an existing folder as one. So `mailbox_create_role` is `false` and a create
  that asks for a role is refused before any request, by the provider's own capability
  (`InvalidState`, `CreateRoleError::NotSupported`, `providers.md`), rather than making an ordinary folder a host would take for
  its Archive. A host that mirrors a role onto Graph resolves the well-known folder instead.
- **Names are the server's to judge.** The adapter refuses none itself, a trash's included,
  and makes no claim about which characters Exchange holds, which Graph decides (below).
- **A name Graph refuses is `NameRefused`** (`providers.md`) when it answers a create or a
  rename, whose body carries only `displayName`, with `400` and the code
  `ErrorFolderSavePropertyError`; the same code on any other request, or another status or
  code, keeps its class. Measured 2026-12-03 by the owner on a work account, a delegated token,
  with `tests/live_folder_name_refusal.rs` (ignored, owner-run; it prints only status and
  code): a name of 1,006 and one of 262 characters (`PROBE-` and 1,000 or 256) both answered
  `400 ErrorFolderSavePropertyError`; a name with a control character, with a backslash and
  with a slash each answered `201`, so Graph takes those and the server decides what a name
  holds. The probe's folders were deleted. The adapter reads only the code, so
  `error/folder_save_property_error.json` holds the code alone.
- **A duplicate create is answered with the existing folder**: on `409` or
  `ErrorFolderExists` the parent's `childFolders` is read and a folder of **exactly** that
  name is the folder asked for. One differing only in case is a `Conflict`, as are a
  `404` on an update or trash and a duplicate on a rename or move.

**Live verification is pending.** The offline tests assert every request's method, path and
body, over response bodies that follow the documented shapes and are marked as not observed;
`ErrorFolderExists` in particular is the code Exchange is known to use, not one captured
here. `tests/live_mailbox_writes.rs` covers every edit and cleans up after itself, and has
not run against a mailbox yet.

## Shared mailboxes (the multi-mailbox model)

The neutral seam is `SharedAccounts` (`providers.md`). The mail provider's Inbox probe reports
a store with `StoreDomains` mail; the calendar provider's calendar probe (below) reports its
calendar. A host wanting both asks both providers and onboards the store once.

One signed-in user (one OAuth credential) can access several mailboxes: their own
and any shared/other mailbox they hold delegate access to — Graph addresses the
latter as `…/users/{address}/mailFolders('Inbox')/messages`, using the user's
token plus the `*.Shared` delegated scopes (an Exchange Online / work-school
feature; the `tools/graph-oauth` helper already requests them).

The engine models this **without any `engine-core` change**, because it is already
multi-account:

- **Each mailbox is a separate `AccountId`** — its own folders, `GraphFolder`/
  `GraphFolderList` scopes, cursors, search, and threading, exactly like any other
  account. A shared mailbox reuses the entire existing machinery; nothing about it
  is special at the store/sync/search layer.
- **The credential is shared.** Credentials live outside the store (host-owned —
  `north-star.md`), so several accounts can map to the same token. The host's
  account onboarding owns the credential → accounts mapping; the engine answers
  which mailboxes that credential can open (below).
- **The provider differs only by a `MailboxPrincipal`.** `GraphClient::for_mailbox`
  roots every request at `/me` (`MailboxPrincipal::Me`) or `/users/{address}`
  (`MailboxPrincipal::User`); the rest of the provider — folder list, role
  resolution, snapshot/delta, re-fetch — is principal-agnostic. This stays in
  `provider-graph`: a Graph-specific URL detail does **not** belong in generic
  `engine-core` types (AGENTS hard rule).
- **Unified "all my mailboxes" views are host-composed**, not storage joins
  (`north-star.md`). Search/threading remain per-account.

So adding a shared mailbox is, for the engine, just another account pointed at a
`User` principal. **Live-verified** against a real Microsoft 365 tenant
(`tools/graph-oauth --profile m365`, `tests/live_shared.rs`, gated on `GRAPH_SHARED_MAILBOX`
so it skips for the personal account the rest of the live suite uses — and so no real
address is ever written into the repository).

### Onboarding: `resolve_shared_account`, and only that

- **There is no list route.** Nothing in Graph answers "which mailboxes have been shared with
  me", so the adapter advertises `SharedAccounts::ByAddress`, leaves `list_shared_accounts`
  at its rejecting default, and a host asks the user to type an address. The resolver probes
  `GET /users/{addr}/mailFolders/inbox?$select=id` — a mail-folder read, needing only the
  `Mail.Read*.Shared` scope a sync of that mailbox needs anyway.
- **Binding is `MailboxPrincipal::shared(&handle)`**, the handle being the address the probe
  succeeded for. It re-checks the handle rather than trusting it, since a host stores it
  between the two calls.
- **Graph will not say that a mailbox exists but is not shared with you.** A real tenant
  answered three different `404`s — `ErrorInvalidUser`, `MailboxNotEnabledForRESTAPI`,
  `ErrorItemNotFound` ("Default folder Inbox not found", which #89 recorded for a group) — and
  never `403`: #89 probed every mailbox of a tenant, unshared ones included, so an unshared
  mailbox is a `404` too. So `Permanent` means **not resolvable by
  you**, never "does not exist". `403 ErrorAccessDenied` is the credential's *grant* falling
  short of the route and classifies `Authentication`, because a re-consent fixes it. A
  throttle or outage keeps its own class: a probe whose whole answer is a status code must
  never read a `429` as "no such mailbox".
- **The caller's own mailbox is refused, under any address.** `/users/{own address}` answers
  `200` like any shared mailbox — as does any alias — and a host would onboard the signed-in
  mailbox a second time. Addresses cannot be compared (an alias is another string), but
  **Inbox ids can**: probed live, the Inbox id was identical through `/me`,
  `/users/{own upn}` and `/users/{own address in upper case}`, and different for the shared
  mailbox. So the resolver reads `/me/mailFolders/inbox?$select=id` too and refuses a match;
  a credential with no mailbox of its own (`404`) stands the check down.

### The shared mailbox's calendar

Probed live on a work tenant (2026-11-10 and 11), a delegate with Full Access, token with
`Calendars.ReadWrite.Shared`; pinned in `tests/live_shared_calendar.rs`:

- **Not in the delegate's `/me/calendars`.** A shared mailbox's calendar is reachable only
  under its own principal, so it is onboarded like its mail: `GraphCalendarProvider` advertises
  `SharedAccounts::ByAddress` and resolves with `GET /users/{addr}/calendar?$select=id`
  (`crate::shared::resolve_calendar`). Same address check, same `404` = not resolvable by you
  (an unknown address is `ErrorInvalidUser`; a group, `ErrorItemNotFound` "Default folder
  Calendar not found"), same `403` = a grant shortfall.
- **The own-store check compares calendar ids.** The default calendar's id differs between the
  shared mailbox and the delegate's own, and is the same through `/me` and
  `/users/{own address}` in any case, so the resolver refuses a match with
  `/me/calendar?$select=id`, as the Inbox probe does with Inbox ids.
- **Everything else is the provider under `/users/{address}`, unchanged.** The default calendar
  lists `canEdit` and `owner.address` the shared mailbox (read into `Calendar::owner`);
  `calendarView/delta` ends in a `deltaLink`; create, `If-Match` patch and delete work, a stale
  `If-Match` being `412 ErrorIrresolvableConflict`; a meeting made there is organised by the
  shared mailbox and its Teams meeting (`isOnlineMeeting`) is the calendar's own; and
  `POST /users/{shared}/events/{id}/accept` answers for the shared mailbox, the organiser's copy
  turning accepted. An event id is per mailbox: the shared one's is `404` under `/me/events`.
- **The calendar user is the shared mailbox**: `calendar_user_addresses` reads the principal's
  identity (`crate::identity`), which is the bound mailbox — where the delegate may edit its
  default calendar. Bound, the provider first reads that calendar's `canEdit` and answers
  `NotEnabled` when it is `false`: a read-only delegate schedules as nobody there
  (`engine_provider::calendar_user`). Live, Full Access reads `canEdit: true`; the `false` case is
  the documented field, unobserved, like the read-only delegate below.
- **Two oddities, pinned rather than relied on.** The delegate's own copy of a meeting they
  made from the shared calendar reads *accepted* before anyone answered — every run since
  2026-11-10. And once (not reproduced since) the shared mailbox received two acceptance
  replies for it, the sent copy of the invitation naming the delegate's X.500
  `legacyExchangeDN`, not an SMTP address, as `sender`.
- **A standalone Teams meeting is the delegate's.** `TeamsMeetings` posts to
  `/me/onlineMeetings` on the global root whatever principal its client is rooted at, since
  Graph makes online meetings for the signed-in user alone; live, one made through a client
  bound to the shared mailbox was found and deleted by the delegate's own. An event-attached
  Teams meeting (`isOnlineMeeting`, above) is the shared mailbox's.
- **Not verified**: a delegate granted the calendar alone, or granted it read-only. The test
  tenant has no such share yet, so what `/calendar` and `canEdit` answer there is unobserved.

### The shared mailbox's contacts

Probed live on a work tenant (2026-12-08), a delegate with Full Access, token with
`Contacts.ReadWrite.Shared`; pinned in `tests/live_shared_contacts.rs`:

- **Reached as the calendar is.** A personal `GraphContactProvider` advertises
  `SharedAccounts::ByAddress` and resolves with
  `GET /users/{addr}/contactFolders/contacts?$select=id`, the default contacts folder by its
  well-known name (`crate::shared::resolve_contacts`). An unknown address is `404
  ErrorInvalidUser`. The directory and organisational sources are the tenant's, the same
  whichever mailbox the client is rooted at, so they advertise nothing and refuse to resolve.
- **The own-store check compares the default folder's id**, which differs between the shared
  mailbox and the delegate's own and is the same through `/me` and `/users/{own address}` in
  either case.
- **Everything else is the provider under `/users/{address}`, unchanged**: the folder list,
  `contacts/delta` (ending in a `deltaLink`), create and delete. A card made there is in the
  shared mailbox's delta and not in the delegate's own.
- **No `canEdit`.** A `contactFolder` carries `id`, `displayName`, `parentFolderId` and
  `wellKnownName`, nothing that says whether the delegate may write, so a bound provider
  offers a destination and a read-only delegate learns otherwise from a refused write.
- **Not verified**: a delegate granted the contacts folder alone or read-only, and what a group
  address answers on this route; the test tenant has neither to probe.

### An address is a URL path segment: validate, then encode

The address is user input, and every request the client makes splices it into a path.
Probed against a real tenant on 2026-09-22:

- **Graph decodes the segment once and re-parses the path**, so percent-encoding does not
  contain a slash: `/users/a@b.example%2FmailFolders%2Fsentitems/mailFolders/inbox` answers
  `400 "Resource not found for the segment 'mailFolders'"`. `%252F` arrives as a literal
  `%2F` (one decode), and `%3F`, `%23`, `%3C`, `;` all come back as data inside an
  `ErrorInvalidUser` message.
- **`..` segments are refused by Graph today** (`400 "The request URL must not contain '..'
  path segments."`, every encoding tried) and `/users/me` is `400
  TargetIdShouldNotBeMeOrWhitespace`. The predecessor of this code (PR #89) recorded
  `/users/..%2Fme/mailFolders/inbox` answering **`200` with the signed-in user's own Inbox**.
  The guard is Microsoft's and recent, which is exactly why the adapter does not rely on it.

So `MailboxAddress::new` (behind both `MailboxPrincipal::user` and `::shared`) refuses `/`,
`\`, whitespace, control characters and anything that is not one `local@domain`, and
`MailboxPrincipal::root` percent-encodes the rest — `@` and `+` stay literal, as Graph's own
documented URLs carry them, and the `#` in an Entra guest UPN (`user_partner#EXT#@tenant`)
travels encoded as data. `MailboxPrincipal::User` holds a `MailboxAddress`, which has no
public constructor but the checking one, so no path splices an unchecked address.

### Submission sends as the mailbox it posts to

`sendMail` posts to the client's principal, so a client bound to a shared mailbox sends *from*
that mailbox whatever the draft's `From` says. A draft whose `From` names another mailbox is
refused before the request rather than resolved silently on the server — how Exchange treats
the mismatch is not something to rely on (and not something to probe by sending real mail).
Sending as the shared mailbox is what the client is for.

**Live-verified once (2026-09-23, `live_shared_send.rs`)**, with the one real email a run costs.
`POST /users/{shared}/sendMail` with the MIME body answered `202`. The copy was filed in the
**shared mailbox's** Sent Items, with `from` the shared address and the `Message-ID` preserved;
the signed-in user's own Sent Items got no copy. So the receipt's `sent:<Message-ID>` key
reconciles within the shared account, which is the one that syncs that folder. The message the
recipient got carried `From:` the shared mailbox **and** `Sender:` the signed-in delegate, with
the `Message-ID` still the one generated (read from the delivered message's source). That is
"on behalf of" on the wire. A client that displays `Sender:` shows it as such, but the
recipient's client in this test showed `From` alone, so a host should not promise the label.
The delegate's Exchange permission, not the engine, decides whether `Sender:` is added.

**`sender` is only an address when the recipients are selected too.** Read with
`$select=from,sender` (or `sender` alone), the same Sent Items copy's `sender.emailAddress.address`
was the delegate's X.500 `legacyExchangeDN` (`/O=EXCHANGELABS/…/CN=RECIPIENTS/CN=…`). Add
`toRecipients` to the select and it was the delegate's SMTP address. `MESSAGE_SELECT` selects the
recipients, so the normalizer gets an address; a narrower select would put a DN in
`Envelope::sender`.

- **This refuses a `From` that is an alias of the bound mailbox**, which Exchange would
  accept: telling an alias from a mistake needs the mailbox's `proxyAddresses`, a directory
  read. The exact workaround is to bind a client to the alias — `/users/{alias}` resolves to
  the same mailbox, and then endpoint and header agree.
- **A client on `/me` is unchecked**: it does not know its own address without a directory
  read, and a delegate with *Send As* legitimately sends a shared address through their own
  mailbox.

### Delegated `mailboxSettings` is self-only (settled, do not re-litigate)

`mailboxSettings` carries `userPurpose`, Graph's shared-vs-user-vs-room discriminator, and has
**no `.Shared` scope variant**. With `MailboxSettings.ReadWrite` granted, `/me/mailboxSettings`
answers `200` (and does carry `userPurpose`) while `/users/{shared}/mailboxSettings` answers
`403 ErrorAccessDenied` even with Full Access — re-observed 2026-09-22, and reported upstream
with the identical symptom in
[OfficeDev/office-js#6057](https://github.com/OfficeDev/office-js/issues/6057). So the engine
has no mailbox *kind* on this credential model. The application credential has one
(`GraphClient::list_directory_mailboxes`, below).

An **application** token is another matter (observed 2026-11-24, client credentials with the one
application permission `MailboxSettings.Read`): `/users/{address}/mailboxSettings` answers `200`
for a user's mailbox and for a shared one, `userPurpose` reading `user` and `shared`. That is the
transfer host's path ("Mail rules and the out-of-office reply" below).

Graph grants Full Access all-or-nothing per mailbox and reports no folder rights, so a Graph
folder is `MailboxAccess::owner()` (`modeling.md`). Folder-level Outlook delegation (one
shared Inbox rather than the whole mailbox) is not reported by Graph at all — a documented
limitation, not a silent one.

### Listing a tenant's mailboxes (`GraphClient::list_directory_mailboxes`)

Under an **application** token with `User.Read.All` and `MailboxSettings.Read`, the client pages
`GET /users?$select=id,mail,displayName&$top=999` (`GraphClient::all_values`, the one reader of a
`value` and `@odata.nextLink` collection, which refuses a `nextLink` seen twice) and asks
`GET /users/{id}/mailboxSettings/userPurpose` for each user with a `mail` address. The transport's
gate for the account (four requests) bounds the lookups in flight; the first failure ends the
listing, so no lookup starts after it. The kind is `MailboxKind` (`#[non_exhaustive]`): `user`,
`linked`, `shared`, `room`, `equipment`, `others`, `Unknown` for a value we do not name,
`NoMailbox` for any `404` on the lookup (a guest answered `404 MailboxNotEnabledForRESTAPI`,
observed 2026-11-30), and `NoAccess` for a `403 ErrorAccessDenied` (an application scoped to a group
by an access policy or RBAC for Applications is refused the rest; not observed, the test uses a
captured `ErrorAccessDenied` body). The same code answers a grant without `MailboxSettings.Read`,
so a listing in which no lookup succeeded and at least one was denied fails as `Authentication`
(guests answer `404` whatever the grant is, so they do not count as a success). Giving up earlier would
fail a tenant that scopes the application to a pilot group whose members come late in the
directory; the cost of the setup mistake, one fast `403` per user, is accepted (the deploy guide
prevents it, #446 cuts it). Any other failure ends the listing with its class; a `403` elsewhere, and on
`/users`, is `Authentication`. A bare `401` is an error here, unlike `contact.rs`, where it
means "no directory for this account". Entries without `mail` are left out. `DirectoryMailbox`
redacts its name and address in `Debug`. A `ProviderError`'s detail can carry Graph's body text:
a host shows its class only. It costs one request per user: a large tenant waits for the whole
list. Fixtures: `tests/fixtures/directory/`; live: `tests/live_directory.rs`. `room`, `equipment`
and `linked` were not on the test tenant, so their offline tests use bodies written to the
documented shape.

## Mail rules and the out-of-office reply

`GraphProvider` implements `MailRules` (`rules`, `rules_read`, `rules_write`, `rules_apply`) and
`Vacation` (`vacation`), and answers `Some` from `mail_rules()` and `vacation()` on every
mailbox: whether the credential may read them is known only by asking. The mapping is the Graph
column of `docs/design/filters-and-out-of-office.md` §5; what follows is what the adapter adds.

- **Where.** Rules are `{root}/mailFolders/inbox/messageRules`, the reply
  `{root}/mailboxSettings/automaticRepliesSetting`, written with a `PATCH` of
  `{root}/mailboxSettings`. `{root}` is the client's principal, so `/me` and `/users/{address}`
  read alike. Graph also takes `/users/{object id}` (observed, delegated, for the signed-in user's
  own id), but `MailboxPrincipal` takes an address, so a host names a mailbox by its UPN or SMTP
  address.
- **Permissions.** Reading needs `MailboxSettings.Read`, writing `MailboxSettings.ReadWrite`. A
  delegated token without it answers `403 ErrorAccessDenied` (observed on a personal account
  whose token carried neither; `tools/graph-oauth` now asks for `MailboxSettings.ReadWrite`). A
  `403` is `Permanent`, as every Graph `403`: the credential's grant falls short, and signing in
  again with the scope is the way out. An **application** token with `MailboxSettings.Read` reads
  the rules and the reply of a user's mailbox and of a shared mailbox at `/users/{address}`
  (observed 2026-11-24; the listing it read was byte for byte the one the user's own delegated
  token read), which is what a transfer host holding application permissions uses; `/me` means
  nothing to such a token and is refused.
- **Reading.** The listing is followed through `@odata.nextLink` and sorted by `sequence`, ties
  by id; `$top` is ignored on it (asked for two, got nine, no next link). Each predicate and
  action the model types is read typed; every other one (an Exchange message class,
  `headerContains`, `bodyOrSubjectContains`, `withinSizeRange`, a category list with a blank or
  padded name, `forwardAsAttachmentTo`) is one `Native` part holding that key alone, so it
  goes back as it came. `hasError` and `isReadOnly` are `MailRule::in_error` and `read_only`; the
  rule's id stays in the raw listing and its origin is `RuleOrigin::Listed`, its index there. No
  `fromAddresses` entry of the mailbox read was an X.500 address (checked, 0 of 4).
- **Categories are labels.** `assignCategories` reads as `Action::AddLabels` of
  `LabelId::Category`, every category by its name as written, and `AddLabels` of categories writes
  `assignCategories` (the vocabulary's label axis is Category). A label of another axis is not
  held. `AddKeywords` of a named keyword is still written as a category of its name and reads back
  as `AddLabels`: hosts build `AddLabels` for labels, and `AddKeywords` is for the protocols' own
  keywords. A category named twice in one rule (a keyword and a label, any case) is written once.
- **What Graph holds** is a constant vocabulary with `RuleLimit`s, so `plan_rules` sees every
  limit before anything is written: one test per kind among the conditions (Graph's predicates are
  keys of one object, any-of within a key) and, among the exceptions, one only of a kind with a
  single value (an importance), since tests with values merge there; one move, copy and importance
  per rule; `To` and `Cc` only together; no system keyword but `$seen`; filing only into folders,
  never a virtual collection. The one pair the plan cannot see is a `Native` predicate under a key
  a typed test also writes: the reader makes none (it reads natively only keys the model has no
  type for, or values Graph does not document), and a host-built pair meets the writer's refusal,
  the server's rule left as it was. A domain is not offered: `senderContains
  "@example.com"` also matches `example.com.evil.test`, which would widen the condition. A rule the
  writer still cannot place (a role whose folder the account lacks) keeps the server's rule as it
  was and is a `Permanent` failure.
- **Graph keeps the rules as a list** (observed on a work account, 2026-11-24): `sequence` is a
  rule's position, renumbered on every change; a number past the end is clamped to it; a `PATCH`
  of `sequence` alone moves the rule. So the writer removes left-out rules first, then walks the
  planned rules keeping the server's list as it goes: a new rule is `POST`ed at its position, a
  rule out of place gets a `PATCH` of `sequence` alone, a rule in place is not sent. Inserting or
  moving one rule sends nothing to the others. Removing first keeps the positions those of the
  rules that stay; the cost is that a rule left out is gone even where a later write of the set
  fails, which is what the caller asked for of that rule. It matters where a host replaces a rule
  with one it built (no origin) rather than editing the one it read: the old rule is removed
  before the new one is created, so a create that fails leaves neither, and the receipt lists the
  new rule as not written. A host that wants the old rule kept until its successor exists edits the
  rule it read, which writes it anew in place, new first. The offline tests run against a fake that
  keeps such a list (`rules_fake.rs`), and check the list each write leaves.
- **A `PATCH` clears nothing.** A predicate, an action or `displayName` sent as `null` stays as it
  was, with a `200` (observed). A changed rule that drops none is `PATCH`ed whole, its recipients'
  display names kept; one that drops a part, or sends a list shorter (whether a `PATCH` replaces a
  list is what the second live run asks), is written as a new rule in its place, `POST`ed first,
  and the old one `DELETE`d after. Where the `POST` fails the old rule stays and nothing is
  deleted; where the `DELETE` fails both stay, the new one first, and the rule's outcome says so
  beside the receipt's failure. A host that meets either re-reads the rules and edits from what it
  reads, never replays its old edit, which would write the rule a third time.
- **Every rule has a name.** A `POST` without `displayName` is accepted and Graph names the rule
  itself (observed). An edit that removes a rule's name leaves the old name, and the outcome reports
  the name as not written.
- **No ETag, and no read to trust straight after a write.** A `messageRule` carries no
  `@odata.etag`, in the listing or read alone, and a `PATCH` with a stale `If-Match` lands
  (observed), so both guards are `WriteGuard::Absent`. The version is a SHA-256 of what was read
  (the listing in order; the reply's setting without `@odata.context`, which names the mailbox),
  and a write reads again first and refuses a moved base as `Conflict`. That narrows the race and
  no more, because **Graph answers a write before it applies it** (observed): the rules' listing
  did not yet show a rule `POST`ed a moment earlier, so a base read before it passed the check;
  and of two `mailboxSettings` writes a few seconds apart, the reads straight after the second
  showed it while reads minutes later showed the first. So neither receipt carries a version: the
  next write reads first, and a host that needs to know a write landed reads until it holds. After a
  rule written anew, a read soon after may still list the old rule beside the new one, or neither;
  a removal retried then may meet a `404`, which counts as done.
- **Ids are percent-encoded path segments**: every byte outside RFC 3986's unreserved set, so a
  base64 `=` goes as `%3D` (observed to work) and a `+` as `%2B`. An id holding a `/` is never
  written to, and a `404` for one is never counted as done: Graph re-parses a decoded `%2F`
  (`principal.rs`), none has been seen (0 of 9 ids read, 0 of the test's own), so it is unproven.
- **Every failure lands in the receipt and on the rule's outcome.** An `isReadOnly` rule is never
  sent: changing it, moving it out of place or removing it is a `Permanent` entry in `failures`, as
  is every request that fails, and the rest go ahead. The rule's outcome then says
  `LossReason::NotWritten`, not kept where the rule itself was not stored and reduced where only
  its place was not.
- **An edit that is not kept does not apply.** A rule the plan does not keep, or whose write
  failed, leaves the rule it was read as where it is, as it was, and the receipt names it
  (`RulesReceipt::left_as_read`); nothing is removed for it. A rule whose write may have landed
  (a timeout, a server error) is not named there: its edit may have applied. Before this the writer removed the
  rule a not-kept edit was read as. Proven offline with the Graph fake (`rules_apply_tests.rs`);
  no live Graph write was run for it. A rule written anew whose old copy could not be removed is
  `LossReason::LeftBeside`: both run until the old one goes.
- **The reply** is canonical on read (`vacation.rs`): `disabled` is off with no window, even where
  Graph keeps a schedule beside it; `scheduled` is on within its two ends, each
  `dateTimeTimeZone` read as the instant it names; one HTML string per message; an external
  message equal to the internal one, or one nobody outside gets (`externalAudience: none`), is no
  outside reply. A wall time the zone skips or repeats names two instants: the start takes the
  later and the end the earlier, so the window never widens; a zone the engine cannot resolve is
  `item_unavailable`, never a guess. Written, a text body is escaped into HTML, an off reply keeps
  its window, and a message the model does not hold is not sent: with no outside reply and an
  audience of the organization, `externalReplyMessage` is left out. Both accounts read so far store
  their schedule in `UTC`. For a reply that is not scheduled, Graph reports a schedule of its own:
  from the top of the current hour to exactly a day later, moving every hour (observed on the work
  account, confirmed with an app-only token). The raw form keeps it; the version leaves it out
  unless `status` is `scheduled`, or a guarded write would meet a conflict nothing caused.

**Live status.** Reads are proven live: delegated at `/me`, application-only for a user's and a
shared mailbox (`tests/live_rules.rs`). Writes are proven live on the delegated work mailbox, only
on rules each test created, every other rule byte for byte as before after every run:

- the first run settled the facts above, and showed a reply write and its restore landing out of
  order (restored by hand with one verbatim `PATCH`, read back unchanged for fifteen minutes);
- `tests/live_reply_writes.rs` (gate `GRAPH_REPLY_WRITES=1`) wrote a reply scheduled for 2099,
  settled it over five minutes, restored the setting and settled that, and found 0 fields differing
  five minutes later;
- `tests/live_rules_writes.rs` (gate `GRAPH_RULES_WRITES=1`) created five rules after the user's,
  rotated three of them, shortened a list by hand and by the engine (written anew in place), renamed
  one in place, saw a stale base refused once the listing had settled, and removed them, each write
  settled by three reads ten seconds apart. It refuses to start unless the user's rules are numbered
  1 to n and every one plans whole, and finds every rule it edits by its marker and tag.

A `PATCH` replaces a list it is sent shorter (observed: two addresses sent as one read back as
one), where it keeps a part sent as `null`. The writer still writes a shortened list anew, which is
proven too; sending it as a `PATCH` instead is a follow-up.

## Known limitations (documented, not bugs)

- **A message Exchange cannot give back as MIME.** Exchange converts a message to its own
  format on arrival and rebuilds the MIME for `$value` from that. When the conversion fails on
  arrival, it keeps the message with an attachment of its own naming the cause, and every
  `$value` for it, v1.0 and beta alike, answers `500 ErrorMimeContentConversionFailed`. The JSON
  read of the same message and its attachments works. Seen on two meeting cancellations whose
  MIME `method=` said `REQUEST` while the iCalendar said `CANCEL`, which RFC 6047 §2.4 forbids
  ("The value MUST be the same (ignoring case) as the value of the "METHOD" property"); Exchange's
  attachment read "Inbound Mime method and ICAL method mismatch". Other messages answered it
  once during a run and fetched normally minutes later, so the engine classes it retryable (`ProviderError::unconvertible_source`, `error.rs`), never as an
  item the provider can never serve. A host that has asked again and still gets it may ask for a
  rebuild (`Provider::message_rebuilder`, `rebuild.rs`): the addressing, subject, `Message-ID`,
  threading headers and date, the body (or `uniqueBody` where Graph answers an empty one), the file
  attachments and the iCalendar object as the message's calendar part, with the `METHOD` the object
  declares, assembled by `engine-rfc5322`. Transport headers are not rebuilt, and a message
  attachment or a link attachment is left out; `RebuiltSource::left_out` says which. A `$select` on
  `attachments` naming `contentId`, and an `$expand` with its own `$select`, answer `400`, so the
  rebuild lists attachments by their base properties and reads an inline one's `contentId` from the
  attachment itself.
- **A contact or calendar item among a folder's messages.** A deleted contact or calendar item
  stays in Deleted Items, listed among its messages, with no `internetMessageId`; `$value`
  answers `200` with its vCard or iCalendar object. `fetch_message_source` answers
  `ProviderError::not_a_message` for a source that starts with `BEGIN:VCARD` or
  `BEGIN:VCALENDAR`, in any case and after an optional byte order mark: no mail starts so. Delta lists such an
  item with `@odata.type` `#microsoft.graph.message` like any other, and a plain `/messages`
  listing leaves it out, so the listing cannot tell it; the bytes do. Only Graph has this
  failure; Gmail, IMAP and JMAP list mail only.
- **Editing one occurrence: the same derived id, and Graph flips its `type` to `exception`.** `PATCH /me/events/OID.<seriesMasterId>.<date>` applies to that occurrence alone — measured: `200`, and the series keeps its own subject. The `ETag` the caller read is the *series'*, so it is not sent; the occurrence's own revision is not something a base of the series carries.

  ⚠️ **The patch makes `id` opaque, but `occurrenceId` keeps the derived form.** Once an
  occurrence has been edited its `id` is a normal Graph id with no date in it, so nothing can
  be parsed back out of it. The delta entry carries `occurrenceId` — still
  `OID.<master>.<original date>` — beside `seriesMasterId`, and that is what the read keys on
  (`cal_override`). Measured: an occurrence moved to the *previous day* still reads its own
  original date there, so the key is the recurrence id rather than wherever it landed.
- **Removing one occurrence: the id is derived, and reading it back costs one request.**
  Graph addresses an occurrence as `OID.<seriesMasterId>.<YYYY-MM-DD>` — the shape it uses
  itself in the series master's `cancelledOccurrences` — so a removal needs no `/instances`
  lookup at write time. Measured against the real account: `DELETE` on that id answers `204`,
  the occurrence leaves `calendarView`, and it appears in `cancelledOccurrences`; a date the
  rule does not produce answers `404 ErrorItemNotFound`, and so does a date already removed.

  The delta re-sends the series and its surviving occurrences rather than a `@removed` entry
  (measured), so the master's `cancelledOccurrences` is the only thing that says an
  occurrence is gone — and it reaches no collection response. Measured: `$select`ing it on
  `/events` or on the delta returns everything *but* that property, while the same `$select`
  on a single event returns it. So each `seriesMaster` on a page is re-read on its own
  (`cal_fetch::read_master`). A cancel and an edit both re-send the master in the next delta,
  measured, so the read fires on the passes that matter.

  The `OID` id encodes a **date**, so it cannot name two occurrences on one day. Irrelevant
  while the expander has no sub-daily frequencies, and the reason that stays a stated limit.
- **Tier-1 metadata only.** The body/MIME and Graph `uniqueBody` are fetched on
  demand in a later store sub-step, not materialized here.
- **No cross-folder orchestration yet.** The provider is folder-bound; syncing
  every folder is the orchestrator's job (the live test binds the inbox alias).
- **Per-id delta re-fetch (and role resolution) are sequential GETs.** A changed id
  is re-fetched with one `GET` each, and the 11 role aliases + `msgfolderroot` are
  resolved with one `GET` each per folder-list pass (12 before the folder list itself);
  both could collapse to a few round-trips via `$batch` (≤20 sub-requests) — a follow-up
  optimization. A
  changed-id re-fetch that `404`s (deleted/moved in the race since the delta) is
  skipped, so a single vanished message cannot wedge the pass.
- **National clouds aren't auto-rebased.** `with_base` rebasing rewrites only the
  commercial-cloud origin (`graph.microsoft.com/v1.0`); links a national-cloud
  endpoint (e.g. `graph.microsoft.us`) returns would be followed verbatim — fine
  for the replay server and a same-origin proxy, a gap for true national clouds.
- **Snapshot order is delta-defined**, not newest-first (consumer delta has no
  `$orderby`). A streaming newest-first snapshot via the list endpoint is a
  possible later refinement.
- **Mail read/sync + submission + writes (`GraphProvider`).** The provider advertises
  `mail` + `message_source` + `mail_writes` + `submission` (see **Submission** and **Mail
  writes** above). A source is one `GET /messages/{id}/$value` per message, at most
  `MAX_CONCURRENT_SOURCE_FETCHES` at once; the capability holds for the adapter, not every
  message: a message Exchange cannot render as MIME answers `item_unavailable` (above).
  Both submission and writes are account-level (keyed by immutable id), so they need no
  per-folder config. Calendar is a separate provider (see **Calendar** below), not this one.

## Calendar (implemented)

`GraphCalendarProvider` implements the calendar read/sync **and** write spine for every
calendar of the mailbox: each calendar's events under a `SyncScope::GraphCalendar` of their
own, with the calendar list under the per-account `SyncScope::GraphCalendarList`, the same
shape as the mail folder/folder-list split. A create goes to the draft's calendar; a patch or
delete addresses the event by its mailbox-wide id.
Layers: `cal_fetch` (calendar list + `calendarView/delta` paging), `cal_normalize`
(event/calendar JSON → model) + `cal_recur` (`patternedRecurrence` → `Recurrence`) +
`cal_override` (changed/removed occurrences → `Recurrence::overrides`), `windows_zones`
(Windows→IANA), `cal_write` (create/patch/delete), `calendar` (the provider). It advertises
`calendars` **and** `calendar_writes(WriteGuard::Enforced)`.

- **A calendar's write access is its `canEdit`.** The calendar list reports, per calendar,
  whether the signed-in user may change its events: false on a calendar shared read-only and
  on a subscribed one. `false` maps to `CalendarAccess::reader()`, so a host offers no event
  there; a calendar without the field keeps the owner's access.
- **`calendarView/delta` is the source, masters + local expansion.** Event delta is
  `GET /me/calendars/{id}/calendarView/delta?startDateTime=…&endDateTime=…` (v1.0's only
  windowed delta; `/me/events` has no v1.0 delta). It returns the series `seriesMaster`
  (with `patternedRecurrence`), standalone `singleInstance`s, the server's pre-expanded
  `occurrence`s, and per-instance `exception`s, ending at an `@odata.deltaLink`. The
  engine stores a master + rule and expands **locally**, so the adapter stores only
  `seriesMaster`/`singleInstance` and **drops `occurrence`** (re-expanded from the master).
  An `exception` is not an object of its own here — it is folded onto the series it names
  (`cal_override`). This reuses the mail delta machinery
  (`@odata.nextLink`/`deltaLink`/`@removed`, `410`→snapshot restart).
- **An event's `UID` is `uid`, not `iCalUId`.** Graph reports both, and they are different
  values. `uid` is the iCalendar `UID` (RFC 5545 §3.8.4.7): the organizer's own, kept
  verbatim when the meeting was organized outside Exchange, and one value for a whole series.
  `iCalUId` is Exchange's `PidLidGlobalObjectId` in hex, which **re-encodes** that identity —
  an outside `UID` is wrapped in a `vCal-Uid` structure, and each occurrence and exception is
  stamped with its own date. Measured, on an invitation a CalDAV server mailed to an Exchange
  Online mailbox:

  ```text
  uid      6ca67e6b-fab4-4bbb-b2b5-6fb84dfd2ab7
  iCalUId  040000008200E00074C5B7101A82E008…310000007643616C2D5569640100000036…
  ```

  Reading the wrapper gives one meeting two identities — one in the iMIP message that
  announced it, another in the calendar that filed it — and scheduling reconciliation keys on
  exactly that value (RFC 5546 §2.1.5), so an answer to the mail finds no event to write to.
  `cal_normalize::cross_system_uid` reads `uid` and keeps `iCalUId` as the fallback; the write
  receipt reads the same helper, so the two halves cannot end up on different fields.
  ⚠️ **`uid` is not selectable**: a `$select` naming it comes back without it, the same trap
  `cancelledOccurrences` has. It *is* on a `calendarView/delta` page for the `seriesMaster`
  and `singleInstance` entries the adapter keeps (a lightweight `occurrence` entry carries
  neither field, and is dropped before normalization) and on a create/patch echo. Proven live
  in `tests/live_calendar_uid.rs`.
- **A series master is re-read on its own, in its own zone.** One
  `GET /me/events/{id}?$select=start,end,cancelledOccurrences` per `seriesMaster` per page,
  fanned out `MAX_CONCURRENT_MASTER_READS` at a time. It carries
  `Prefer: outlook.timezone` set to the master's **`originalStartTimeZone`**, not the display
  zone, and its `start`/`end` replace the delta's. The reason is that Graph names an
  occurrence by its date in the zone the series was *authored* in, and that name does **not**
  follow the header while `start` does — measured, a 23:30 Amsterdam series read in
  `Pacific/Auckland` starts on the 6th while its own ids still say the 5th, so keying
  overrides off the display-zone reading would miss by a day for any series near midnight.
  Also measured: the header accepts the name Graph itself reported, IANA or Windows
  (`W. Europe Standard Time`), and an all-day series' date does not move under any zone.
- **Time-windowed, per calendar.** The mandatory date range is the `window` the engine names in
  `sync_events` (the provider advertises `windowed_events`): the host's horizon at the first
  sync, or the union a `reach_calendar` reopens over. The provider takes no window of its own.
  The `deltaLink` encodes the
  range, so it applies only to the request that opens the cursor, and **a delta reports
  changes only inside it**: an event created past the window never arrives through it
  (measured, with an event created inside it at the same moment as the control,
  `tests/live_calendar_window.rs`). That is why the engine reopens rather than lists a further
  range beside the cursor; a reopened cursor reports changes across the whole union.
- **Authoring-zone times via `Prefer: outlook.timezone`.** A plain read returns UTC,
  which expands a recurring master DST-incorrectly. The provider sends `Prefer:
  outlook.timezone="<display_zone IANA>"` (the host's home/display zone) on every
  `calendarView` request, and every entry is read as that zone's wall clock (the next point
  says which ones Graph answers that way). Windows zone names (a read without the header)
  still map through the CLDR `windowsZones` table (`windows_zones`, CLDR 49); an unknown
  or `tzone://Microsoft/Custom` zone is preserved as a custom zone, never guessed.
- **Most entries of a delta page come in UTC, whatever `Prefer` names.** Measured on 2 January
  2027 on a personal and a work account, with `Europe/Amsterdam`, `Pacific/Auckland` and `UTC`
  asked for:

  | Entry | `dateTime` | `timeZone` |
  |---|---|---|
  | `occurrence` | `2027-03-10T00:30:00.0000000`, in the zone asked for | its Windows name |
  | `seriesMaster`, `singleInstance`, `exception`, timed | `2027-03-09T23:30:00.0000000Z`, the instant | `tzone://Microsoft/Utc` |
  | the same, all-day | `2027-03-12T00:00:00.0000000Z`, the event's own date | `tzone://Microsoft/Utc` |

  `originalStartTimeZone` still names a timed event's authoring zone. A single
  `GET /events/{id}`, the plain `calendarView` and the echo of a create follow the headers and
  carry no `Z`; so do `getSchedule` and `automaticRepliesSetting`, which are read in UTC. A delta
  page can also give every entry in the zone asked for (`tests/fixtures/calendar/events_delta.json`,
  July 2026), so both forms are read. **The rule is in one place, `cal_zone::read_as_asked`**,
  which `events_page` runs over each entry before anything reads it: a `dateTime` ending in `Z` is
  an instant in UTC and is rewritten to the display zone's wall clock, the form asked for, in the
  raw event as well. An all-day event keeps its date. Where the display zone's clock cannot name
  the instants (the hour a DST change repeats) they stay in UTC.
  `tests/live_calendar_entry_forms.rs` compares a page's entries with what was read from it.
- **An event that cannot be read is named and the rest of the page is read** (`providers.md`, "One
  event that cannot be read"). An exception names its series, by `seriesMasterId`, and so does a
  master whose re-read came and cannot be read; a re-read that fails fails the pass. A change that
  reads such an entry raises `GraphCalendar`'s `SyncScope::reader_version`, so every Graph calendar
  is read afresh once.
- **A timed event is stored in the zone it was authored in.** Every endpoint is read in
  the display zone, whatever zone the event was written in, so `event_from_json` (and an
  exception, which shares `cal_zone::parse_span`) moves a timed event to the same instants in its
  `originalStartTimeZone` when the bundled tzdb places that zone (Graph's own UTC name, a
  Windows name through `resolve_zone_name`, an IANA name). The end follows the start into that
  zone, so the duration is measured on one zone's wall clock; `originalEndTimeZone` is not
  used. Nothing is requested for it. The endpoints stay as read for a zone the tzdb cannot place
  (a legacy `tzone://Microsoft/Custom`, an unknown name), for one with the same offsets as the
  zone read in (a Windows name is one IANA zone of its territory: `W. Europe Standard Time` is
  `Europe/Berlin`, and an Amsterdam host keeps `Europe/Amsterdam`), and for an all-day event.
  A series master is re-read in its own zone (below), so it already agrees.
- **Bodies as text via `Prefer: outlook.body-content-type="text"`.** The delta carries it
  beside the zone. Exchange then renders each body itself: whole, line by line, each link's
  target kept as `label<url>`. Without it an HTML body (every body Outlook writes) reaches the
  description only as `bodyPreview`, cut at 255 characters, and a notes edit written back from
  that loses the rest. On a Teams meeting it loses the meeting: Exchange keeps
  `isOnlineMeeting` only while the body still holds Teams' block, and a text body that keeps
  the block keeps the meeting (measured on a work tenant, both the rich block a meeting made
  with an HTML body gets and the line-by-line one a text body gets;
  `tests/live_calendar_conference.rs`). The write stays `contentType: text`, so an edit
  flattens the formatting of the notes it replaces. Written out as iCalendar
  (`calendar-semantics.md`, "Writing an event as iCalendar") that text is the `DESCRIPTION`,
  a plain `TEXT` value; Graph's HTML is not read, so its formatting is not carried.
- **A reminder is an alert, importance a priority.** `isReminderOn` with
  `reminderMinutesBeforeStart` is one display alert that many minutes (absolute, not calendar
  days) before the start, after it when negative, and to the second when fractional;
  `importance` `high` is priority 1, `low` 9, and `normal` none (0).
- **An exception is read whole.** An `exception` entry states the whole occurrence, so its
  override carries what the occurrence is beyond its time, title, notes and room: its
  attendees with each one's answer for it, `showAs`, `sensitivity`, `importance`,
  `categories` and reminder (`OverrideBuilder`, `calendar-semantics.md`). An invitee who
  declined one occurrence of a series they accepted reads that way.
- **A window spans at most a hundred years.** `calendarView/delta` opens a cursor over a window
  whose end is at most 100 calendar years after its start: `2000-03-01T12:00:00Z` to
  `2100-03-01T12:00:00Z` opens, one second more answers `500 ErrorInternalServerError`, on a work
  tenant and a personal account alike (measured November 2026). The limit is calendar years,
  not days: 36,525 days from `2000-03-01` is past it. A `500` reads as a passing fault, so
  `sync_events` refuses a wider window before sending it (`cal_fetch::MAX_WINDOW_YEARS`). A
  host that wants a whole calendar, as a migration does, opens a hundred years round it.
  1990 to 2040 drained a work calendar of 13,716 entries in 64 pages with no cap met. The limit
  is on opening a cursor, so it is checked only when none is passed (a cursor's link carries the
  window it was opened with) and when an expired one restarts the pass; from 29 February the
  last day is 28 February a hundred years on. (Plain
  `calendarView`, which the adapter does not use, refuses more than 1,825 days with `400
  ErrorInvalidRequest`.)
- **A series in a legacy custom zone is read in UTC, with its zone as `source_zone`.** Graph
  refuses `Prefer: outlook.timezone="tzone://Microsoft/Custom"` on the master re-read with `400
  TimeZoneNotSupportedException` (measured; `tzone://Microsoft/Utc` is accepted), which failed
  the calendar's whole pass. Such a series' recurrence pattern (`daysOfWeek`) and its occurrence
  ids are in that zone, and nothing here can read them there. The master is read in UTC, where
  its instants are exact (`/instances` in UTC agrees with the weekly rule at the master's UTC
  time). When the first occurrence is on the same date in both (`range.startDate` against the UTC
  start), its weekdays, last date and occurrence ids are the same days in UTC, so the series is
  stored in UTC with the zone it was authored in as `Event::source_zone`; it expands. It repeats
  at one UTC time of day, so across a daylight-saving change of that zone a later occurrence is
  an hour off in local time, and one near midnight can land on the previous or the next local
  day. When the date differs, the start and end keep the custom zone's name: the expander refuses
  a zone it cannot place (`UnsupportedZone`), the series is stored with no occurrences, and the
  sync report carries it in `unexpandable` (the contract's item-level channel,
  `calendar-semantics.md`) while every other event of the calendar syncs. An all-day series
  keeps its own dates and is never read in UTC. The iCalendar writer refuses the Custom form, and
  writes the UTC one with `timeZone` in `left_out`. A time or rule edit of a series with a
  `source_zone` is refused (`InvalidState`), since it would write UTC into the user's series;
  other edits go through. `tzone://Microsoft/Utc` is UTC, not custom.
- **A calendar cursor records its reading.** A `calendarView/delta` cursor starts with
  `utc-series ` before Graph's link (`cal_cursor`), as a mail cursor records its detail. A
  delta changes only some events, so a cursor taken by an older reading is not followed and the
  scope starts over as a snapshot, which re-reads every series; no stored cursor of another
  scope is touched.
- **Which calendars are the account's own.** Provenance (`calendar-semantics.md`, "Calendar
  provenance") is decided from `isSharedWithMe`, `owner` and `canEdit`. Measured on a work tenant and a personal account:
  `/me/calendars` lists the user's own calendars with `owner` set to the user's own address and
  `canEdit: true`, and an internet calendar subscription (an `.ics` feed added in Outlook) with
  `owner: null`, `canEdit: false`, `isRemovable: true`. Neither account listed a Birthdays or
  holiday calendar. The calendar group (`groupClassId`) is where the user filed it, not what it
  is. The adapter keeps the owner's address as Graph gives it, so a host tells a calendar
  shared in by someone else by an owner that is not the account's address.
- **Recurrence mapping.** `patternedRecurrence` `pattern`+`range` → one `RecurrenceRule`:
  `daily`/`weekly`/`absoluteMonthly`(BYMONTHDAY)/`relativeMonthly`(BYDAY+`index`)/
  `absoluteYearly`/`relativeYearly` → `FREQ`+`BY*`; `range` `noEnd`/`numbered`/`endDate`
  → unbounded/`COUNT`/`UNTIL`. Graph's full weekday names map to the engine `Weekday`.
- **Writes — the server does the surgery (like JMAP).** `create_event` `POST`s to
  `/me/calendars/{id}/events` (Graph assigns id **and** `UID` — a client `UID` is not
  accepted, so the receipt carries the server's id/uid); `patch_event` translates the
  neutral `EventEdit` intent into a **partial** event `PATCH` (never re-serializing the
  projection); `delete_event` `DELETE`s. All are `If-Match`-ETag guarded — a stale one is
  a `412` → `Conflict` — so Graph advertises `WriteGuard::Enforced` (unlike JMAP). A start
  move is rejected if it would change the time *form* (`has_same_form`). The raw Graph
  event JSON is preserved beside the projection in `Event::extended`
  (`"microsoft.graph/event"`), since Graph is neither iCal nor JSCalendar.
  A meeting create adds the complete `attendees` array, sets `responseRequested: true`, and
  uses the draft UID as `transactionId` so a retry can be recognised. Graph permits at most
  500 attendees, which the adapter validates before sending. A roster edit replaces the
  complete array from the preserved raw event, retaining response and unknown fields. It
  cannot edit the organiser or one occurrence. Exchange derives the organiser from the target
  calendar; callers use the synced `Calendar::owner`, and the write does not attempt an
  organiser override Graph cannot express.
  - **The ETag a create echoes is current, so guarding the next write on it is sound.** Measured
    on both mailbox kinds a host meets, an outlook.com account and an Exchange Online tenant
    mailbox: create an event, read it straight back, and `@odata.etag` is byte-identical. Worth
    knowing because a `412 ErrorIrresolvableConflict` on the patch in
    `tests/live_calendar.rs` was once put down to the echo being stale on a work mailbox. It is
    not: that suite passes five runs running against a tenant mailbox, and again beside the
    recurrence and survival suites, and the read-back above says the echo was never the
    explanation. If the `412` returns, read the event back at the point of the failure and compare
    the two ETags before suspecting the guard.
- **Both scheduling capabilities are constants here** (issue #105).
  `Capabilities::calendar_scheduling` is `true` — the service sends the iTIP
  `REQUEST`/`REPLY`/`CANCEL` a write implies, with no opt-out a client can reach (the
  notify controls above choose *whom* it tells, not whether it is the one telling them), so
  unlike CalDAV there is nothing to discover. `Capabilities::scheduling_submission` is
  **also** `true`, from the mail side: this adapter submits assembled RFC 5322 bytes through
  `engine-rfc5322`, so it owns every `Content-Type` parameter including the `method=` that
  makes an iTIP object a scheduling message. It is therefore usable as the *sending*
  transport for an account whose **calendar** lives on a plain CalDAV server (`providers.md`).
- **RSVP** (`cal_write::rsvp_event`): `POST /me/events/{id}/accept|tentativelyAccept|decline`
  with `{comment, sendResponse}`. Proven against two real accounts, because Graph cannot fake an
  invitation: an event created in a mailbox always has that mailbox as organizer, and a mailbox
  cannot answer its own meeting. Two suites, for the two organizers an invitation can have:
  `tests/live_calendar_rsvp.rs` answers one Exchange itself organized and reads the reply out of
  the organizer's copy, and `tests/live_calendar_uid.rs` answers one that arrived by iMIP from
  outside Exchange, which is the case the `UID` above decides and the one that was broken. Live
  findings:
  - **`sendResponse: true` really schedules the reply** — the *organizer's* copy shows
    `tentativelyAccepted` within seconds. Unobservable from the answering mailbox, whose own
    copy changes either way, which is why the test reads the counterparty's mailbox.
  - **An invitee's copy lists the organizer twice** — as `organizer` *and* as an
    `attendees[]` entry — while the organizer's own copy omits them from `attendees`.
    `cal_normalize::participants` merges the pair into one participant (roles unioned), and
    deliberately does **not** take that entry's status: Graph writes `"none"` there because
    it never records a response from an organizer, so adopting it would report the person who
    called the meeting as not having answered. `"none"` on a real guest still means
    "has not responded". Google is the mirror image (it *does* track the organizer's own
    status) — `calendar-semantics.md`.
  - **`WriteGuard::Absent` is observed, not cautious.** The action endpoint has no working
    precondition: a matching `If-Match` is accepted and ignored (`202`), and a malformed one
    is a `500 ErrorInternalServerError` rather than a `412`. So `rsvp.guard` cannot be sent,
    answering from a stale read is not refused, and the live test asserts that.
  - **Declining removes the event from the invitee's calendar** (Outlook's default), so a
    declined event cannot be re-read or re-answered — a subsequent `GET` is
    `404 ErrorItemNotFound`. Any test answering more than once must decline last.

### Calendar limitations (documented, not bugs)

- **Windowed coverage.** Sync covers the window the cursor was opened over; events outside
  it are not synced until a host reaches them (`Engine::reach_calendar`, which reopens the
  cursor over the union and records it). The window does not roll forward by itself: a host
  whose horizon moves on reaches the new range, or the cursor keeps the window it opened
  with.
- **No `SEQUENCE`, and a write sets no reminder.** Graph exposes no iTIP `SEQUENCE`, so it
  reads as 0. The reminder is read (above), not yet written. `create_event` rejects a
  floating-time start (Graph has no floating events).
- **What iCalendar has no peer for stays in the raw event.** `showAs` `tentative`, `oof` and
  `workingElsewhere` read as busy (JSCalendar and iCalendar know free and busy alone);
  `hideAttendees`, `allowNewTimeProposals` and `responseRequested` are not projected.

## Testing

- **Offline (always green, no network):** the normalizers and error mapping are
  driven by **scrubbed real Graph responses** captured from a throwaway account
  (`tests/fixtures/`, with a `README.md` recording provenance + the scrub). A
  fixture-routing fake transport (`test_support`) exercises the folder/snapshot/
  delta/re-fetch/tombstone/pagination orchestration; a blocking mock HTTP server
  exercises the real reqwest transport and the status/transport classification.
  For the calendar slice, the same fake transport drives the calendar-list /
  `calendarView`-delta orchestration (masters/singles kept, occurrences dropped,
  exceptions and the master's `cancelledOccurrences` folded onto the series, the zone the
  master is re-read in, `@removed` tombstones), the `patternedRecurrence`→`Recurrence` and Windows/
  IANA-zone normalizers, and the create/patch/delete body shapes + form guard + `409`/
  `412` conflict mapping. The MIME `sendMail` request shape is asserted by a **capturing**
  mock server that decodes the posted base64 (`test_support::capturing_server`); the same
  capturing server asserts the mail-write shapes — the `PATCH {isRead,flag}` body, the
  `POST …/move {destinationId}` body, and the `POST …/permanentDelete` verb with its
  `Content-Length: 0` — since the fixture-routing fake ignores request bodies.
- **End-to-end replay (deterministic, runs in CI, no token):** a fixture-replay
  HTTP server (`test_support::replay_server`) serves the captured responses over
  real HTTP, and `GraphClient::with_base` points the real client at it. Tests drive the
  **whole stack** — reqwest transport + `@odata`-link rebasing + orchestration — without
  a token, for both the mail folder/snapshot/delta path and the calendar event snapshot.
- **Live (gated on `GRAPH_ACCESS_TOKEN`, skips otherwise):**
  `tests/live_provider.rs` checks folder role resolution, the snapshot→delta
  cycle, a **self-addressed `sendMail`** whose exact pre-generated `Message-ID`
  is polled back out of the Inbox (proving Graph preserves it in the MIME form), and a
  **calendar cycle** — list calendars, snapshot+delta the events, then create→patch
  (asserting the ETag advances)→delete a throwaway event — all against a *real* account,
  an occasional drift check against the actual API, not the CI gate. Two calendar suites need
  a **second** mailbox as well (`GRAPH_ORGANIZER_ACCESS_TOKEN`), because the thing under test
  only exists once an invitation has crossed between two accounts: `tests/live_calendar_rsvp.rs`
  (the answer reaches the organizer) and `tests/live_calendar_uid.rs` (a meeting keeps the `UID`
  its mail carried, and can then be answered on it). There is no CI harness (no live account in
  CI); the token
  is obtained with `tools/graph-oauth` (a standalone PKCE-loopback login + refresh
  helper, outside the engine workspace). Excluded from the offline coverage metric
  via the `ci.yml` `--ignore-filename-regex`, like the other providers' live tests.

## Contacts

`GraphContactProvider` is source-bound independently from the mail/calendar
providers. Personal root/folder contacts use per-collection delta links and are
writable; contact folders are discovered recursively. Organizational contacts
and directory users use global Graph endpoints and degrade to source-level
`Unavailable` on missing optional permission, so personal contacts still sync.
Every normalized card preserves raw JSON and `changeKey`. Personal contacts are read with every
property of v1.0's `contact`; what each becomes, and the vCard a migration writes from it, is in
`contacts.md` → "vCard".

**The tenant sources do not answer `403` on a personal account.** A personal MSA
refuses them by *shape*, not by permission: `/contacts/delta` answers
`400 BadRequest` ("This API is not supported for MSA accounts") and `/users/delta`
answers `401` with an empty message. The degradation rule therefore treats
`400`/`401`/`403` as "source unavailable" **for the optional sources only**.
Swallowing `401` there cannot hide an expired token, because the same credential
drives the personal source, which is never optional and still surfaces the
failure. Captured in `tests/fixtures/error/contacts_*.json`.

Two normalization rules the captured fixtures pin, both invisible to hand-written
JSON. **`birthday` reads back as a full timestamp** anchored near local noon
(`"1815-12-10T11:59:00Z"` from a date-only write), so only the date part becomes
`Anniversary.date` — that field is JSContact date text, which the Google and
CardDAV adapters fill with `YYYY-MM-DD`. **`categories` maps to neutral
keywords** in *both* directions; `contact_write` already emitted it, so the read
mapping is what keeps the round-trip lossless for a field Graph advertises as
supported.

Graph contact writes deliberately advertise `WriteGuard::Absent`: the current
contact update contract documents no enforceable per-object conditional guard.
Personal-contact create/patch/delete are supported and the engine refetches the
canonical contact after a successful outbox write. Organization contacts and
directory users remain read-only. Photos are fetched only on demand.
Birthday and homepage are retained on reads but are not writable capabilities:
Graph exposes one scalar for each while the neutral model permits multiple
anniversaries and links, so choosing one would silently lose intent.
`businessHomePage` is the **only** web address a Graph `contact` carries — the
resource has no personal-homepage counterpart, so there is nothing to pair it
with. (A second mapping here once read `personalNotes`, the notes field, and
republished any note beginning with `http` as a URL resource.)

The capture helper defaults include delegated `Contacts.ReadWrite`,
`OrgContact.Read.All`, `User.ReadBasic.All`, and `ProfilePhoto.Read.All`.
Directory permissions can require administrator consent and must never become a
prerequisite for personal contact sync.

## Contact and directory photos

A Graph card never says whether an image exists, so the contact normalizer emits a
photo `ContactResource` with an **empty** URI and the fetch derives the URL from the
card id. Whether it resolves is only knowable by asking, and the answer is cached —
including the negative (`contacts.md` → "Absence is an outcome, not a failure").

**The sized route belongs to `user`, not to `contact`.** `/users/{id}/photos/240x240/$value`
is valid; `/me/contacts/{id}/photos/240x240/$value` is `400 RequestBroker--ParseUri`
("Resource not found for the segment 'photos'"). A contact has only the singular
`photo/$value`. So only the directory source asks for a size — which is also where it
matters. Measured against a real tenant directory user:

| Route | Bytes | Pixels |
|---|---|---|
| `/photos/240x240/$value` | **13.7 KB** | 240x240 |
| `/photo/$value` | **799 KB** | 2454x2453 |

58x, for a picture drawn at avatar size. A fallback to the unsized route still returns a
valid photo, so `live_directory_photos` asserts the returned image's **pixels** — nothing
weaker distinguishes the two.

**`User.ReadBasic.All` is enough to read a colleague's photo; `ProfilePhoto.Read.All` is
not needed.** That matters because the latter requires **admin consent**, so if it were
required, tenant directory avatars would be gated behind an administrator for every
customer. Verified live against a work/school account whose token's `scp` claim was first
asserted *not* to carry `ProfilePhoto.Read.All` — the app registration holds admin consent
for it in its home tenant, so without that control a successful read would have proved
nothing.

One incidental measurement worth keeping: 13 directory users were asked before one had a
photo. Most people in a tenant have none, and each miss costs two requests (sized, then
unsized), which is the case the negative cache exists for.

**Every relevant failure here is a 404, separated only by `code`:**

| Code | Means | Seen on |
|---|---|---|
| `ImageNotFound` | the resource exists, there is no image | `user` |
| `ErrorItemNotFound` | the same, for a personal contact | `contact` |
| `ErrorInvalidImageId` | **the requested size is not one Graph offers** | `user`, with a bad size |

The third is the dangerous one: a mis-set size is indistinguishable by status from
every contact simply lacking a photo, so it would blank every avatar and fail nothing.
Keep the size on Microsoft's documented list; the fallback to the unsized resource
bounds the damage to an extra request. The first and third bodies are captured in
`tests/fixtures/error/photo_image_not_found.json` and `photo_invalid_size.json`.

`@odata.mediaEtag` is Graph's documented cache key for a photo, and is **not** used: it
lives on the photo *metadata* resource, so reading it costs a second request per contact
during sync, while the cache key is computed from the card before any fetch happens.
Photos are invalidated by the card's revision instead — and for a **personal contact**
that is enough. Measured, not assumed:

- `changeKey` **does** move on a photo-only change (`PUT …/photo/$value` with no other
  edit: `…AAImXDTo` → `…AAImXDTs`), and
- that change **is** delivered by `contacts/delta` — replaying a drained `deltaLink`
  returned zero entries before the upload and exactly one, carrying the new `changeKey`,
  after.

So a saved contact's new picture arrives on the next contact sync with no extra request
and no special handling: a different `changeKey` is a different fingerprint, which is a
cache miss.

⚠️ **A directory user's photo is invisible to every change signal Graph offers.** Three
findings, each measured against a real tenant, and the third with both arms:

1. `/users` returns neither `@odata.etag` nor `changeKey`, and the photo resource the
   normalizer emits carries an empty URI — so every fallback in the fingerprint chain is
   exhausted. Nothing on the card tracks the photo.
2. `/users/delta` **cannot** carry photo information: `$select=id,displayName,photo` is
   rejected outright (*"Invalid request for delta query: for this entity set,
   $expand/$select…"*). `photo` is a navigation property; delta carries scalars.
3. **A photo-only change does not appear in `/users/delta` at all.** Changing a user's
   profile photo moved its `@odata.mediaEtag`
   (`W/"c8325ba8…"` → `W/"316d8d65…"`) while a saved `deltaLink` replayed **0** changed
   entries — immediately, and again after a delay, with the cursor provably live (HTTP
   200, fresh `deltaLink`). The **positive control** rules out a dead cursor: renaming
   the same user through the same link returned **1** entry carrying the new
   `displayName` and `surname`.

So a directory user's *details* refresh normally through delta, and their *picture* has no
signal whatsoever. This is the opposite of a personal contact, where a photo-only change
both moves `changeKey` and arrives through `contacts/delta` — same provider, two sources,
genuinely different behaviour, which is why the engine derives this per **card** from the
fingerprint rather than declaring it per provider.

**Reported upstream**, with this reproduction:
<https://feedbackportal.microsoft.com/feedback/idea/4a6c7737-8a9c-f111-a3d0-7c1e52cf64f0>.
If Graph ever fires the delta on a photo change, or allows `$select=photo`, or honours
`If-None-Match` against the media ETag, the age bound below stops being the only option —
check that item before assuming it is still the state of the world.

`@odata.mediaEtag` on the photo *metadata* resource (`GET /users/{id}/photo`, no
`/$value`) is the only true photo revision Graph exposes. It is not used as the cache
validator because reading it costs a request per photo per check, where the cache's
purpose is to make that zero — a max age on an unrevisioned entry costs nothing until it
expires. It remains the obvious basis for a future conditional refresh: ~200 bytes of JSON
to decide whether to spend 13.7 KB on the image.

**Two saved contacts are kept on each Microsoft test account and should not be deleted:**
one with a profile picture and one without. The engine never *writes* a contact photo, so
a live test cannot create the thing it needs to read — the present direction is only
coverable against a contact someone set up by hand. `live_a_saved_contact_with_a_picture…`
walks whatever the account has rather than naming them, so renaming is fine; removing the
one with a picture is what would silently uncover the path.

## Personal or organization (`GraphClient::affiliation`)

One credential is either a personal Microsoft account or one an Entra tenant administers, and
the difference decides surfaces a host offers before it reaches them: a colleague directory
(`/users`), a shared mailbox. `GraphClient::affiliation` answers with the neutral
`engine_core::affiliation::Affiliation`, from `GET /organization?$select=id`:

- **An organization's account gets its tenant back** (`value[0].id`), as
  `Affiliation::Organization(OrganizationId)`.
- **A personal account is refused with `400 BadRequest`**, "This API is not supported for MSA
  accounts". That refusal is the answer `Affiliation::Personal`, matched on the status *and* the
  envelope's `BadRequest` code. Anything else (`401`, `403`, `429`, a `5xx`, another `400` code)
  is an error, never a guess, so a host retries rather than storing a wrong answer.
- **Asked at the root, never under a principal**: a shared mailbox belongs to the organization of
  whoever opens it.
- **`User.Read` is enough**, which every Graph account here grants.

Rejected alternatives, each of which also tells the two apart on today's accounts: the access
token's `tid` claim (Microsoft documents access tokens as opaque to clients, and a personal
account's is not a JWT at all), the id token's `tid` (needs `openid` on every sign-in), and the
shape of `/me`'s `id` (16 hex digits on a personal account, a GUID in a tenant; observed, not
documented).

✅ **Live-verified** (`tests/live_affiliation.rs`) against an outlook.com account and an Exchange
Online tenant in one run, so an adapter stuck on either answer fails it; shown red with the two
tokens swapped. Fixtures: `organization/organization.json`,
`error/organization_msa_unsupported.json`.

Google has the same split (Gmail against a Workspace domain), answered from `userinfo`'s `hd`
([`google.md`](google.md)).

## Free/busy, rooms and resource attendees

`GraphProvider` answers `Provider::free_busy()` and `Provider::rooms()` with `Some` on every
mailbox: the accessor is synchronous and the account can be told apart only by asking.
`GraphProvider::require_work_account` asks `GraphClient::affiliation` once and caches it on the
provider (`tokio::sync::OnceCell`); a personal account's `busy_times` and `list_rooms` fail with
`ProviderError::invalid_state`, because Graph supports neither for a personal Microsoft account.
Both are asked at the provider's root, so a provider bound to a shared mailbox asks as
`/users/{address}/...`.

- **`getSchedule`** (`free_busy.rs`, `free_busy_wire.rs`):
  `POST {root}/calendar/getSchedule` with `schedules`, `startTime` and `endTime` in UTC and
  `Prefer: outlook.timezone="UTC"`
  ([reference](https://learn.microsoft.com/en-us/graph/api/calendar-getschedule)). The `Prefer`
  value goes through `GraphTransport::post_with_prefer`. Items are read only in UTC: an item in
  another zone leaves its person unknown rather than being guessed.
- **Limits** ([Limits and error conditions](https://learn.microsoft.com/en-us/graph/outlook-get-free-busy-schedule)):
  up to 20 entities per call, so addresses go 20 to a call; the period "must be less than 62
  days", so a longer range is asked in consecutive pieces of at most 61 days and stitched, at most
  eight pieces (longer is `RangeTooLarge` for everyone, with no request). A person is answered only
  when every piece was.
- **Matched by `scheduleId`**, case-insensitively, never by position; an address Graph leaves out
  of its answer is `Unknown(NotAnswered)`. The window of an answer is the range asked: the reference
  states no narrower reading.
- **Statuses**: `busy` is `Busy`, `tentative`, `oof` (`OutOfOffice`) and `workingElsewhere` are
  their kinds, `free` is dropped, and `unknown` or a status not known here is `Busy`. Compared
  case-insensitively (the reference's own two pages differ in case). A zero-length item is dropped;
  an item that cannot be read leaves the person unknown. `workingHours` is not read.
- **`error.responseCode`** (`freeBusyError`) is the only thing kept, never its `message`, and only
  when token-shaped. The reference lists no values; `5006` (more than 1000 calendar entries) is the
  one it names, and is `RangeTooLarge`. Exchange's `ErrorMailRecipientNotFound`,
  `ErrorInvalidSmtpAddress`, `ErrorNonExistentMailbox` are `NotFound` and `ErrorAccessDenied` is
  `NotPermitted`
  ([`ResponseCodeType`](https://learn.microsoft.com/en-us/exchange/client-developer/web-service-reference/responsecodetype)).
  **Observed live** (an Exchange Online tenant, 2026-12-09, not documented): `5009` ("Unable to
  resolve e-mail address ... to an Active Directory object") for an address in no directory is
  `NotFound`; `5016` ("Proxy web request failed") for both a missing mailbox in the tenant's own
  domain and an address in another organisation names neither, so it stays `NotAnswered`. Any other
  code is `NotAnswered`.
- **A `400` from `/organization` is cached as Personal** for the provider's lifetime, as
  `GraphClient::affiliation` reads any such refusal as the personal answer (`Personal or
  organization`, above). A provider that met one stays refused until it is rebuilt.
- **`findRooms`** (`rooms.rs`): `GET /beta/{root}/findRooms`
  ([reference](https://learn.microsoft.com/en-us/graph/api/user-findrooms), delegated work or
  school, `User.Read`). **Beta only**: under v1.0 both `/me/findRooms` and
  `/users/{id}/findRooms` answered `404 Request_ResourceNotFound`, and both answered `200` under
  beta (observed 2026-12-09, work token). The answer is a list of `emailAddress` (`name`, `address`), so a room has no capacity.
  It is "up to the first 100 rooms in the tenant" and leaves out a room hidden from the address
  list, so the list is `RoomCoverage::VisibleOnly`, never `Complete`.
- **Resource attendees on writes** (`cal_invite.rs`): an invitee with `ParticipantKind::Resource`
  or `Location` is written as attendee `type: "resource"`, on create and on the invitee patch. It
  takes the place of `required` or `optional`, which a resource does not have. Graph's attendee
  cannot say a room from equipment, so both kinds write the same and **read back as `Resource`**
  (`type: "resource"` is `Participant.kind = Resource`, `cal_normalize.rs`); a `Location` does not
  survive a round trip.

✅ **Live-verified** (`tests/live_free_busy.rs`, a personal account and an Exchange Online tenant in
one run): the personal refusal on both calls, the tenant account's own answer over a two-day range
in UTC, `5009` and `5016` for the two unanswerable addresses, and the empty `findRooms` answer of a
tenant with no rooms. **Not verified**: a room's own free/busy and a populated `findRooms` (the
test tenant has no rooms), and the resource attendee write (a write invites someone; no test does
so from here).

## The mailbox's sender identity (read-only)

`GET {principal}?$select=displayName,mail,userPrincipalName` backs the neutral
`sender_identities` verb (`providers.md`). Graph is the one transport that advertises
`IdentityControls::ReadOnly`, and not because this adapter is unfinished: a mailbox's
display name is a **directory attribute a tenant administrator owns**, so an account
holder changing it is not a smaller version of the same operation. There is no
`set_sender_name` path here at all.

- **One identity, never a list.** The principal *is* the mailbox, and a shared mailbox
  the signed-in user also reaches is a separate engine account with its own provider, so
  a `/users/{…}` principal correctly reads *that* mailbox's name rather than the
  delegate's. That also means it needs the directory-read scope the shared-mailbox setup
  already grants.
- **`mail` is null on a mailbox the tenant gave no SMTP address**, so the read falls back
  to `userPrincipalName` — the same fallback the rest of this workspace already applies
  to a Graph address, so the two agree.

- **`$select` is acknowledged and not applied**, at least on a personal (MSA) account.
  `GET /me?$select=displayName` comes back with `@odata.context` naming
  `#users(displayName)/$entity` and a body carrying all twelve default `user` properties
  anyway: `ageGroup`, `businessPhones`, `givenName`, `preferredLanguage`, `surname` and the
  rest. Measured; a bare `GET /me` returns the same twelve. So the `$select` documents intent
  and may narrow a work/school response, but **nothing may assume the payload is narrow**:
  the normalizer picks its three properties out of whatever arrives, and the captured
  fixture is the full response precisely so an offline test shows that.
- **`User.Read` is enough**, the scope every Graph account here already grants. Reading the
  mailbox's own name therefore costs a host no new consent.

✅ **Live-verified** (`tests/live_identity.rs`, against a throwaway personal account): the
read returns the mailbox's own address with a directory `displayName`, and the rename is
refused locally rather than attempted.

## Reporting a message (junk / not junk / phishing)

`POST {beta}/messages/{id}/reportMessage`, in `crate::report`. Four facts, each
established by driving a real personal account on 2026-08-21, and **three contradict the
published documentation** — an adapter written from the docs alone is broken in three
places:

- **There is no v1.0 endpoint.** `markAsJunk`/`markAsNotJunk` are deprecated and stopped
  returning data on 2025-12-30; `reportMessage` — the action Microsoft's own deprecation
  notice points to — is beta-only. So `GraphClient::beta_url` exists for this one call and
  nothing else. This is not reaching for a preview feature; it is the only door.
- **The response is not a `message`.** The docs say the action returns a message object. It
  returns `{"properties":[{"key":"Status","value":"Success"}]}` — a
  `reportMessageCommandResult`. `check_reported` reads that `Status`, because a `200` whose
  status is not `Success` is otherwise a silent success. A missing body or missing `Status`
  is accepted rather than invented into a failure.
- **`IsMessageMoveRequested: false` does not keep the message in place.** It moves to Junk
  regardless. Both the JSON boolean and the string `"false"` (the form the doc's own example
  uses) were sent, so this is the flag being ignored rather than the wrong type — which is
  the only way that claim could have been made. The adapter therefore sends `true`.
- **Only three of the five documented `reportAction` values exist.** `unknown` and
  `unknownFutureValue` are both `400 RequestBodyRead`.

Two more, both load-bearing:

- **The sender is not blocked.** After three junk reports and one phishing report against
  the same external sender, six subsequent messages from it landed in the Inbox. Its
  deprecated predecessor `markAsJunk` explicitly *did* block. Caveat this honestly: the
  blocked-senders list has no Graph surface (`/me/mailboxSettings` and
  `.../messageRules` both `403` on a personal account, whose token lacked `MailboxSettings.*`;
  neither lists blocked senders anyway), so this is behavioural evidence,
  not the list read back.
- **The immutable id survives the move**, so the receipt carries the unchanged target —
  but only because every request sends `Prefer: IdType="ImmutableId"`. A probe without
  that header saw the id `404` the instant the message reached Junk.

Only a **personal** Microsoft account has been tested. A work/school tenant may honour the
move flag, may route reports to Defender, and may apply tenant reporting policy; a run
against one is owed before the capability claims to describe every Graph account.
