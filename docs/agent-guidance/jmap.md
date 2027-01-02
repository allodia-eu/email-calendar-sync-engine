# JMAP Client Guidance

This document is authoritative for the **JMAP provider client** — build-order
step 4 (`north-star.md`). It covers the three crates the step added and the JMAP
specifics they implement against the Stalwart fixture. Read it before touching
`engine-provider`, `provider-jmap`, or `engine-sync`, alongside `providers.md`
(the Provider Contract), `store-and-sync.md` (the apply/lease model),
`modeling.md`, `calendar-semantics.md`, and `stalwart-harness.md` (the fixture).

## Driving a real server by hand

`tools/jmap-client` (its own README) is the JMAP counterpart of `tools/graph-oauth` and
`tools/google-oauth`: it prints a session, runs one method call, downloads a blob, and sweeps
body-download concurrency. Reach for it to capture a fixture from observed bytes, or to answer
"what does this server actually do" before changing the adapter to match a guess.

## The three crates

- **`engine-provider`** — the minimal, provider-neutral trait surface. Adapters
  return a normalized [`ScopeSync`] (a `SyncUpdate` + opaque next cursor) or stream
  one email pass as [`EmailChunk`]s, expose their post-connect facts as one
  [`ConnectionInfo`] (capabilities + negotiated transport versions — `providers.md`),
  and classify failures
  with [`ProviderError`] over the engine-neutral `FailureClass`; what a refusal answered is `ProviderError::cause()` (`providers.md`, "What a refusal answered"). The `Provider` trait
  is **shaped by JMAP** and kept small: only `connection_info` is required. Every
  data-domain method is **default-able** and gated by capability, so an adapter
  implements just the domains it serves — mail providers override `sync_mailboxes`
  + the **streaming** `stream_email` (plus `default_sync_window`,
  `mailbox_scope`/`email_scope`); a calendar-only provider (`provider-caldav`)
  overrides `sync_calendars`/`sync_events` (on the `CalendarSync` supertrait, with the
  calendar scopes) and leaves the mail methods at their
  unsupported defaults. `sync_email` is a drain over `stream_email` (one streaming
  method gets both incremental streaming and whole-fetch); `submit_email` defaults to
  unsupported. `SyncPage`/`PageToken`/`SyncKind` survive as provider-**internal**
  paging helpers (each adapter re-chunks its own page fetch with `split_page`), not
  trait surface. Depends only on `engine-core`; no network or runtime. Callers never
  switch on provider kind.
- **`provider-jmap`** — the JMAP/HTTP adapter implementing `Provider`. reqwest +
  rustls (pure-Rust TLS, mobile cross-compile) on tokio, built from the shared
  per-account `TlsClientConfig` in `JmapConfig` (`tls.md`). Layers: `transport`
  (auth + HTTP), `request` (the `{using, methodCalls}` envelope, `#id`
  back-references, typed responses), `session` (discovery + URL policy),
  `fetch` (the `MemberPass` `stream_email` re-chunks, and the `Foo/changes` page),
  `walk` (a snapshot's anchored walk over `Foo/query`), `fetch_scope` (whole-scope
  queried/container sync, bounded by
  `maxObjectsInGet`), `mail`/`calendar`/`json` (normalizers),
  `submit` (sending), `provider` (the trait impl) behind an `Executor` seam.
  The client primitives under all of that are public (below), so a host never carries a JMAP
  client of its own.
- **`engine-sync`** — the per-scope loop: `claim → fetch → project/derive →
  apply → release`, with `StaleLease` re-claim-and-recompute and container-
  before-member ordering. `sync_mail`, `sync_calendar` (project + `expand`
  occurrences), and the outbox-mediated `submit_mail`. `sync_mail` is the responsive
  path: it commits each email chunk as
  it lands — an **additive** pass (cold backfill or delta) checkpoints the cursor
  per chunk (resumable), a **reconcile** re-snapshot holds it until the tombstoning
  final chunk — and notify a `SyncObserver` with a `SyncCommit { scope, fetched,
  total, upserted, widening }` so a host shows a live "downloaded Y of X" and announces
  recent mail; its lists follow `Store::watch_mail`. `StreamTuning` decouples the fetch batch (round trips) from the
  commit chunk (granularity) and carries the per-sync depth `window`;
  `AccountProgress` folds per-folder commits into one account-level figure. The full
  cross-scope orchestrator (dependency-ordered fan-out, outbox workers, tzdata
  fan-out) is a later step; this is deliberately the minimal driver that proves the
  cycle.

## The public client

`provider-jmap` exports the primitives it is built from, for a host that needs JMAP the
`JmapProvider` verbs do not wrap (a server's extension, Sieve scripts) and for the
store-less facade the design note `docs/design/query-and-engine-direct.md` describes. One
protocol, one client: a host's own envelope, session parsing, back-references and URL templates
are what this replaces.

- **`Request`** builds the `{using, methodCalls}` envelope. `Request::new` takes any URNs (the
  `capability` constants, or an extension's own), and `invoke` returns a **`CallId`**, a newtype,
  so a call id cannot be mixed up with a method name or an object id.
- **`ResultRef { of, name, path }`** is the one way to write a back-reference (RFC 8620 §3.7):
  `set_on(arguments, "ids")` writes `#ids` and removes a plain `ids`, which the RFC refuses
  beside it.
- **`Response`** is keyed by `CallId`. A method error reads as `JmapError::Method { call_id,
  error_type }` carrying the call that caused it, and an unanswered call as
  `JmapError::MissingResponse(call_id)`. Measured live (`tests/live_client.rs`): Stalwart answers
  a call to an unknown account `accountNotFound` under that call's id and runs the calls after it.
  `result_named(call, name)` reads a method that answers more than once under one id (the
  implicit `Email/set` after `EmailSubmission/set` with `onSuccessUpdateEmail`), and
  `session_state()` the `sessionState` that says when the session must be fetched again.
- **`JmapProvider::fetch_events(ids)`** reads events by id, whole, for a host that keeps no
  store: the base it hands a write, and the series it expands itself. Each is normalized as
  `CalendarSync::sync_events` normalizes it (`tests/live_calendar_fetch.rs` holds the two equal
  on the harness's seed when the harness runs). An id the account no longer has is absent, an id
  named twice is read once, and the ids go `maxObjectsInGet` at a time. It is on the adapter, not on `CalendarSync`, until a second
  store-less host needs it from another protocol.
- **A `JmapError` shows codes only.** `Status` displays as `JMAP HTTP <status>`, plus the
  problem-details `type` where the body is one; the body is a `ServerText`, whose `Debug` shows
  its length and whose text only `as_str` gives, since a server's error text can echo what the
  request carried. The conversion to `ProviderError` inherits that.
- **`JmapClient::execute`, `upload`, `download`, `download_stream`.** Every request goes through
  the one transport: authenticated, inside the account's `RequestGate`, throttled by the shared
  funnel. `upload` answers the stored `BlobId`. `download_stream` answers a `BlobDownload` read a
  piece at a time, each read under `Deadlines::stall`, so a large blob is never whole in memory.
  **A blob request goes only to the origin of the session's own template** (`downloadUrl` for a
  download, `uploadUrl` for an upload); anything else is `JmapError::Refused` before a byte is
  sent, because the request carries the account's credential and the session is the only party
  that names where it may go. Where blobs live on an origin of their own (Fastmail's
  user-content domain), that origin gets the credential and the API origin does not.
- **The credential is asked for, per request.** `JmapConfig::from_credential_source` takes the
  account's `engine_provider::CredentialSource`, and the transport asks it for every request it
  sends (session discovery and each redirect hop, method calls, blob download and upload, the
  EventSource stream) through one `engine_http::AuthenticatedClient`, whose own client follows
  no redirect and sends each request whatever built it; `JmapConfig::new` wraps its
  `Credentials` in a `FixedCredential` of its own. So a host whose token is refreshed builds the
  client once and never rebuilds it to present a new token (`docs/design/credential-source.md`).
  Two behaviours came with it:
  - **No credential over plaintext HTTP except to loopback** (`localhost`, `127.0.0.0/8`,
    `::1`) **from an account configured on loopback**, and none to an origin the source does not
    `permits`: whether configured, reached by a well-known redirect, or advertised by the session
    (`apiUrl`, `downloadUrl`, `uploadUrl`, `eventSourceUrl`), the request fails as `Permanent`
    (`JmapError::Credential`) before anything is sent. An account configured over `https` never
    sends its credential to `http://127.0.0.1:…`, even where its session names one, since
    whatever listens on the machine's loopback would read it. The harness is configured on
    `127.0.0.1`, so nothing there changed. Such an account's client also ignores the
    environment's proxies (`engine_http::AuthenticatedClient::new`): reqwest applies `HTTP_PROXY` to loopback
    unless `NO_PROXY` names it, and a proxy would see the credential in cleartext. Every other
    account keeps the environment's proxies.
  - **A `401` the source can answer is replayed once.** The Basic/Bearer re-framing below runs
    first; only a `401` whose challenge offers the scheme used, or offers none, refuses the
    credential, and then the source is asked once to `replace` it and the request goes once more
    with the replacement. One `401` gets one or the other, never both. A `403`, a failed
    exchange and a second refusal are never replayed. Stalwart's `401` (v1.0.2) carries two
    challenges, `Bearer realm="Stalwart Server", resource_metadata="…"` and then
    `Basic realm="Stalwart Server"`, in separate headers, so a wrong password is a refusal and
    is not re-framed; a tool that prints only the first header shows `Bearer` alone. Proven live
    with a wrong password and with a revoked token minted by the harness's own OAuth endpoints
    (`tests/live_credential_source.rs`).

  A credential JMAP cannot present (`Credential::ActingAs`: HTTP carries no authorization
  identity) is refused before anything is sent. **A `401` whose challenge offers only schemes
  the credential cannot be framed under (Basic alone, to a token) asks for no replacement,
  deliberately**: another token would be refused the same way, and every request would refresh
  the token against a server that never takes Bearer. A re-framing is latched only when it is
  sent: a second one, which the funnel does not send, leaves the latch alone. A source's own failure reaches the host with
  the class the source gave it.
- **`blob::download_url` and `blob::upload_url`** fill the templates in, percent-encoding every
  substitution. Before this, a draft's upload URL substituted the account id raw; both now go
  through the one encoder.
- **`Session`** answers the templates (`download_url`, `upload_url`, `event_source_url`) and each
  domain's account as a **`JmapAccountId`** (`mail_account_id`, `submission_account_id`,
  `calendar_account_id`, `contact_account_id`), a newtype distinct from the engine's `AccountId`.
  It serializes as the bare string, so it goes into a call's arguments as it is.
  `has_capability(urn)` says whether the server speaks an extension (Sieve, a vacation
  response), and `account_for(urn)` which account its calls address, by the one rule the domain
  accessors use: the `primaryAccounts` entry, or the bound shared account where it lists the URN.
  The `capability` module names `VACATION_RESPONSE` and `SIEVE` beside the domains the adapter
  speaks; the out-of-office reply itself is a `JmapProvider` verb (below), so a host reaches it
  through `Provider::vacation` rather than building the request.

Kept internal: `Walk` and the sync passes, the normalizers, and the `Executor` test seam.

## The JMAP `Account`

`JmapAccount` is a `JmapProvider` as an `engine_provider::Account` (`providers.md`, "One account,
explicit endings"). Its cursors are the ones `stream_email` stores, a widening's place included,
so a host changes between the two without a new sync. The feed (`feed.rs`) is also what
`JmapProvider` answers to `Provider::mail_feed`, so **`engine-sync` reads JMAP mail through it**.
`stream_email` serves the default `sync_email`, a host that drives the stream itself, and one whose
wrapper does not forward `mail_feed`; `widen_email` serves both. `feed_sync_tests.rs` syncs the same
scripted servers both ways and holds them to the same store and the same requests, and
`feed_stored_tests.rs` continues every recorded cursor.

- **The feed ends explicitly.** Each delta page's `newState` is a point to resume from (RFC 8620
  §5.2) and is checkpointed. A `cannotCalculateChanges` on the first page falls back to a snapshot;
  past it the pass is `CutShort` at the last page.
- **`hasMoreChanges: false` does not end a delta by itself.** The RFC makes `newState` the current
  state then, but Stalwart fixes a paged walk's end when the walk begins (STALWART-20 in
  `spec-deviations.md`). The `Email/get`s of the same request carry the state they were read at, so
  where that is another one the pass walks once more from the end it reached. That second walk
  begins inside the pass, so it holds everything from before it, and an account in constant change
  still lets a pass end. `stream_email` does the same (`MemberPass`), because the cursor it resumes
  may be one a feed's pass broke off at, whose walk ends before what the server did since.
- **A server whose `Email/get` state never equals the `newState` of `Email/changes` costs one more
  request a pass**, and through the feed one more empty commit: the second walk is all that tells it
  from a server that is behind. RFC 8620 makes both the state of the type (§5.1, §5.2), so no
  conforming server does so.
- **A guarded edit sends `ifInState`**, and each edit of a batch is guarded by the `newState` the
  one before it left. An edit whose answer names none, or was lost, leaves the old guard, so the
  next is refused rather than sent on a state nobody read. A permanent delete reads the message's
  mailboxes first (`mail_delete.rs`); under a caller's guard it does not read again when the
  account has moved, and answers stale.
- **A list page is one request** (`account_queries.rs`): `Email/query` on the mailbox, newest first,
  with `Email/get`, `Mailbox/get` (id and role) and, for conversations, `Thread/get` by
  back-reference, so a page holds at most `maxObjectsInGet` rows. The other members of its
  conversations are read after it, 5,000 a page shared evenly among them, each conversation's
  newest first in line. A mailbox count over one `/get` is refused alone (`requestTooLarge`), and the
  mailboxes are then read by the pages of a sync. A row or member that cannot be read is named, not
  the page's failure. A page after a row is `anchor` with `anchorOffset: 1` (RFC 8620 §5.5), which
  Stalwart honours with `collapseThreads` too (observed, `tests/live_list_from_a_place.rs`): it
  finds the anchor among the collapsed rows. `anchorNotFound` asks once more, from the top
  (`ListPage::from_top`). In a list of conversations that is also the answer when the anchor's
  conversation got newer mail, since its row is then another message.
- **`JmapProvider::from_client`** wraps a client the host connected, so a process that serves many
  users builds a provider per request over a `JmapEndpoint` binding, whose session is cached.
- **"No such account" is an answer of its own**, `JmapError::NoSuchAccount` (`Permanent`), apart from
  a session that cannot be read (`JmapError::Session`). It is given only from a session read for
  that connect: a cached one that does not list the bound account is read once more first, because
  the account may have been shared after it was cached. So an id that is not the credential's costs
  one discovery each time (a request for every redirect hop and one for the session), and a host
  that takes ids from its own callers bounds those. The session read again is the one kept; it still
  serves the credential's other accounts. Until it has been read, the cached one stays: a server
  that is away for that moment costs the other accounts nothing.
- **A host with JMAP calls of its own shares two things with the engine.**
  - Its session: `JmapBinding::with_session` takes the document and the URL that served it
    (`SessionDocument`), and connects without a request where the endpoint has none cached. It is
    checked as a session read here is: it must parse, its URL must be one a redirect of the
    discovery could have led to (never off TLS), and every request over it meets the credential's
    origin rules. A cached session wins over it, since the endpoint drops one the server has
    moved on from. The host keeps its own current by the same sign, `Response::session_state`.
  - Its concurrency: `JmapBinding::with_gate` sends the engine's requests through a gate the host
    also takes its permits from, so both stay within one `maxConcurrentRequests`. The host holds
    no permit while it awaits the engine.
- **The evidence** comes from `JmapError::Unconfirmed` alone, which `executor::write` sets. The same
  failure of a delete's read is `NeverSent`: no write followed it.

## Labels (`MailLabels`)

`JmapProvider::mail_labels` (`keyword_labels`) is the keyword account: `LabelSupport::keywords()`,
no list (`list_labels` is empty), names and colours on the device. Create answers the keyword
`keyword_for_label(name)` mints and sends nothing; rename and recolour send nothing and answer the
same label. **Delete takes the keyword off every message carrying it**: `Email/query` under
`filter: {hasKeyword}` sorted by `receivedAt`, pages of `maxObjectsInGet` asked for until a page
comes back **empty** (a server may clamp `limit` without saying so), then `Email/set` with
`keywords/<kw>: null`, `maxObjectsInSet` messages to a call, every batch run. A `notFound` is a
message gone meanwhile and counts as done, `forbidden` (a read-only shared mailbox) is left as it
is, and any other refusal, of a message or of a whole batch, fails the delete once every batch has
run; a batch that got no answer ends it there. Once a message lost the keyword, or may have, the
failure needs confirming (`Steps`, `providers.md`). A second delete finds nothing to change. A keyword the protocol uses itself (`$seen`, `$junk`, `junk`, ...) is no label:
`LabelChange::check` refuses it. Live:
`tests/live_keyword_labels.rs` (two probes in different mailboxes lose the keyword, a control keeps
its own, all stay).

## Import (`Email/import`)

`JmapProvider` implements `engine_provider::import::MailImporter` behind the `import` feature
(`src/import/`), and `Provider::mail_importer` answers it wherever the account takes mail writes
and a message's bytes: an `uploadUrl`, or the blob extension (`providers.md` → "Import"). An
account with neither could send no message, so it imports nothing.

- **The bytes travel inline where they fit.** RFC 9404 `Blob/upload` in the same request as the
  `Email/import` that references each blob as `#b<n>`. On Stalwart this is not an optimisation:
  as shipped it takes about 1,000 requests per account a minute, and one upload per message met
  that wall within seconds, where inline batches imported 10,000 messages in 541 requests
  (measured on Stalwart 1.0). A message goes to the `uploadUrl` instead, at most
  `maxConcurrentUpload` at once, only when it cannot go inline: the account lacks the blob
  extension, the message is larger than `maxSizeBlobSet`, or its base64 does not fit a request.
- **A request is sized in its bytes on the wire**, base64 included, against `maxSizeRequest`,
  since a request over it fails whole (`400`, `limit: maxSizeRequest`), and each call holds at
  most `maxObjectsInSet` messages (`plan.rs`). Stalwart states `maxSizeBlobSet` as 7,499,488, so
  that the largest blob's base64 still fits its 10 MB request. The offline suite sweeps message
  sizes and checks every request it sends is within the limit and leaves no room for another
  message beyond the budget's fixed slack.
- **A batch leaves in its order.** Creation ids are the message's position in ten digits
  (`m0000000002`), because the `emails` map is written sorted by key as text, where `m10` comes
  before `m2`. Requests go one after another, so on a server that works in the order it is sent,
  what a request carried out in part stored is the first messages of the batch, less those it
  refused. RFC 8621 §4.8 promises no order, so a host still looks for what landed
  (`live_import_order.rs` reports the order the harness's server keeps). The other
  `create` maps of this adapter hold one object each, and its many-object `update` maps are
  keyed by the server's ids and change each object alone, so no order matters there.
- **A server may hold requests to less than it states** (Stalwart v1.0.2 did, at about its
  `maxUploadSize`: STALWART-13, resolved on v1.2.1; a limit may also change after the session
  is read). A refused request (`400`, `limit: maxSizeRequest`) ran nothing, so it is
  sent again smaller, not failed: the rest of the batch is packed to half its cost, and a single
  message refused inline lowers the ceiling to just under its own cost. Messages queued over the
  ceiling then go to the `uploadUrl` up front, so a large mailbox costs a few refused requests,
  not one per message; one refused even by URL, or with no `uploadUrl`, is `item_unavailable`.
  Other batch paths do not pack by size: reads are bounded by `maxCallsInRequest` and
  `maxObjectsInGet`, and mail, mailbox, contact and event writes send one object per request.
- **Importing the same message twice stores it twice on Stalwart**, which answers `created` for
  the second copy. `alreadyExists` is a MAY in RFC 8621 §4.8, so a host that needs idempotence
  keeps its own record and never relies on the server.
- **The limits are the session's.** `mail_import_limits` states `maxSizeUpload` (or, with no
  `uploadUrl`, `maxSizeBlobSet`) and `maxMailboxesPerEmail` (`null` is no limit, RFC 8621
  §1.3.1); `MailImportLimits::check` refuses a message over either before anything is sent.
- **Each message is answered on its own** (`wire.rs`): `created` is stored, with the keywords and
  `receivedAt` asked for kept (RFC 8621 §4.8 stores both as given; Stalwart keeps the time to the
  second, the engine's precision); `alreadyExists` with its `existingId` is already there, a link
  (RFC 8621 allows a server to refuse duplicates; **Stalwart never does**, so this arm is offline
  only), and without the id it may be there (`requires_confirmation`: find it, do not resend);
  `invalidEmail`, `tooLarge`, `tooManyMailboxes` and `tooManyKeywords` are `item_unavailable`;
  the target's own state is its named `TargetRefusal` (`overQuota`, as a `SetError` or a method
  error, is `StorageFull`; `invalidProperties` naming only `mailboxIds` is `NoSuchContainer`;
  `forbidden` is `ReadOnlyContainer`); `blobNotFound`, and an `invalidProperties` that
  names only `blobId`, is retryable; a message named nowhere, or
  a `serverPartialFail`, may be stored (`requires_confirmation`).
- **A refused blob is its message's cause.** RFC 9404 refuses a blob on its own (`notCreated`),
  and Stalwart then fails the whole `Email/import` with `invalidResultReference`. Only that
  error says the other messages of the call were not stored, so only then are they answered
  retryable; any other failure of the call (a `serverPartialFail`, a missing answer) says they
  may be. An upload that names a blob in neither map, or is missing or partly done, refuses
  nothing: the import's own answer decides. Stalwart refuses a malformed `Blob/upload` as a whole method (`invalidArguments`,
  captured in `email_import_blob_refused_response.json`), so then every message of the call
  carries that refusal.
- **The upload quota is a throttle that ends the batch.** A blob's `overQuota` from `Blob/upload`
  is the upload quota, `RateLimited` (unlike `Email/import`'s, which is the account's storage),
  and so is a `429` from the `uploadUrl`. Either reaches every message after it, as a refused
  credential does: the uploads stop, nothing more is sent, and every message not yet answered
  is `engine_provider::import::not_sent`, which carries the wait.
- **A request that fails whole ends the batch.** Its messages may be stored
  (`requires_confirmation`) where it may have reached the server and no refusal came back, a
  `5xx` included (`providers.md`), and every later message by `not_sent`. An upload that fails stored no
  message, whatever the transport says. A failure's detail names its status or method error,
  never the server's text.
- **A guarded batch sends its bytes first** (`guarded.rs`): `Blob/upload` in a request of its own,
  then an `Email/import` that holds blob ids and `ifInState` alone. Stalwart compares the state
  when the call starts and stores later (STALWART-18), so the call is kept short. The answer's
  `newState` guards the next request. A `stateMismatch` ends the batch as a conflict; an answer
  that is lost, or names no state or leaves a message out, ends it with nothing to guard by; any
  other refusal stored nothing and keeps the guard. A refused blob is then its message's alone,
  since the import does not name it.
- **The import cursor is the account's `Email` state**, read in one request beside a
  `Mailbox/get` that says the mailbox exists (`TargetRefusal::NoSuchContainer` when it does
  not, as on IMAP). A delta from it lists what was stored in any mailbox. Its failure names its
  code, never the server's text.
- **Mailboxes are created by `MailboxWrites::edit_mailbox`**, the one `Mailbox/set` path; the
  importer files into ids it is given.
- **Stalwart's upload quota** (1,000 blobs or 50 MB per account, counted for an hour, blobs
  imported or not) is not in the session. Past it, the `uploadUrl` answers `429` with a
  `Retry-After` to the oldest blob's expiry, which reaches the host as `RateLimited` with that
  wait: the shared funnel absorbs only stated waits up to five seconds. Its `RateLimit-Policy`
  (`blob-upload-*` against `requests`) is not read: both are `RateLimited` with the server's own
  wait, and naming which limit would need a neutral vocabulary every adapter shares.

Live: `tests/live_import.rs` runs the shared conformance check as the scratch account `carol@`,
then one message into two mailboxes with a custom keyword, a 7.6 MB message by the upload URL, a
message refused for a mailbox that does not exist beside them, and one over
`maxMailboxesPerEmail`, all read back from the import cursor and byte-compared. The 7.6 MB message
would count against Stalwart's upload quota for an hour as shipped (about six runs an hour); the
harness raises that quota (`stalwart-harness.md`), so the suite can be run again at once.

## Out-of-office (`VacationResponse`)

`JmapProvider` implements `engine_provider::Vacation` (`src/vacation.rs`; `providers.md` →
"Out-of-office"), and `Provider::vacation` answers it where the session addresses an account with
`urn:ietf:params:jmap:vacationresponse`: `Session::extension_account`, the one lookup for an
extension (the server lists it, and a call for it is addressed), used for Sieve too. A client
bound to a read-only share (which lists none) has no reply, and one bound to a group share has
the group's.

- **Read**: `VacationResponse/get` with `ids: ["singleton"]`; the type's `state` is the
  `VacationVersion`, and the object's JSON is kept as `RawVacation`. A missing or non-string
  `state` is a protocol error, since a reply without one could only be written unguarded; so is a
  missing `isEnabled`, a date that is not a `UTCDate`, or a text property that is neither a string
  nor `null`. Each names the property, never its value.
- **Vocabulary**: a window with either end, a subject, a text and an HTML body, everyone, one
  reply. The same for every account, so asking sends nothing.
- **Write**: one `VacationResponse/set` updating the singleton with all six properties (a part the
  reply leaves out is sent `null`, so it is cleared), `ifInState` set to the read reply's version
  under `VacationPrecondition::IfUnchanged`, and none only under an `Unconditional` the caller
  spelled out. Stalwart enforces it: a stale state is the method error `stateMismatch`, a
  `Conflict`, and the write does not land. A `SetError` names its type and properties; an answer
  naming the singleton nowhere, or a request that failed once it may have reached the server, is
  `requires_confirmation`.
- **The rules effect is observed in the same request.** Where the account also has JMAP Sieve,
  the write is sandwiched between two `SieveScript/get` calls asking only `isActive`. The effect
  is read only where the first listing's `state` is the write's `oldState` and the second's its
  `newState` (one counter for both types, as on Stalwart), so nothing came between them. Then a
  script active before and present but inactive after is `RulesEffect::Deactivated` while the
  reply goes on; while it goes off, that script is the reply's own, and if nothing runs after
  though the account has other scripts, it is `StillDeactivated`. A listing that fails, states
  that do not bracket the write, or no Sieve, is `Unknown`, and never fails the write.
- **What Stalwart does underneath** (live, `tests/live_vacation.rs`; the design note's "Settled
  by live tests"): the reply is a Sieve script of the server's own that the first write creates
  and activates, named `vacation` before 1.2 and `managed` from 1.2, where it also holds the
  account's server-side rules (`x:MailRule`) and keeps a reply switched off under `if false`;
  `VacationResponse` and `SieveScript` share one state; turning the reply on deactivates the
  user's own script, unless from 1.2 that script includes the reply's, and turning it off does not
  reactivate it; `isEnabled` reads whether the reply's script is the active one, and from 1.2 also
  whether the active script includes it; that script cannot be updated through `SieveScript/set`
  but can be destroyed once inactive (`spec-deviations.md`, STALWART-3); its `toDate` test is
  inclusive (STALWART-4), in UTC.
- **While the user's rules run, the reply runs through them** (`src/vacation_include.rs`). Stalwart
  keeps the reply in a script of its own and runs one script at a time, so the server's own flag
  would switch the rules off. Where a script of the user's runs, a write lists the scripts first,
  then sends `VacationResponse/set` with the words and the flag as asked, where that is on a
  `SieveScript/set` making the rules script the active one again, and a `SieveScript/get`; then,
  in a second request guarded by the state the first left, updates the rules script with its
  `include` of the reply's script, by the name that listing gives it, added (on) or taken out
  (off). The flag is written as asked because from 1.2 Stalwart holds a reply switched off under
  `if false`, which an include runs as nothing; before 1.2 an included reply ran whatever its flag
  said. Two requests, because Stalwart ignores a result reference for `ifInState`
  (`docs/spec-deviations.md`, STALWART-7). If the first lands and the second does not, the words
  are stored and the include is as it was: `requires_confirmation`; where the rules script is not
  the active one again after the first, the same, saying so. A read lists the scripts in the same
  request and answers on where the reply's script runs, active or included by the running rules
  script, and does not hold the reply off: `sieve_scripts::reply_runs`, the one answer the reply
  and the rules share. A rules write keeps the include wherever the server's script runs
  (`sieve_scripts::server_script_runs`), which keeps Stalwart's own rules in it running too.

  **The condition**, checked on every request, not by server name, gates *adding* an include:
  where it fails, a reply turned on is written with the server's own flag, as without rules, and
  the receipt reports what that did to them (`RulesEffect`). Keeping an include, or taking one
  out, needs only the script: the second write is guarded by the `SieveScript` state the script
  was composed at (the words' `newState` where the two are one counter), so turning the reply off
  never answers success through the flag while the running script still includes it, and a script
  that includes the reply and cannot be read or rewritten is refused before anything is written.
  A read, and a rules write, take "the running script includes the reply" as on, whatever the
  counters, because that is what the server does at delivery.

  | Fact | How it is checked | On Stalwart v1.0.2 and v1.2.1 | Where it does not hold |
  |---|---|---|---|
  | A script of the user's runs | the listing | when the user has rules | the flag: nothing to keep running |
  | The account lists `include` | the session's `sieveExtensions` | yes | the flag |
  | `VacationResponse` and `SieveScript` are one counter | both states, read in one response, equal | yes (live) | the flag |
  | The running script can be read, and rewritten where the reply's state changes | its blob downloads as UTF-8, and the dialect can write it | for scripts it can split | the flag |
  | The reply's script is named `vacation` or `managed` | **not checkable**: the constant `REPLY_SCRIPTS`, observed, pinned by `live_rules_reply` | yes (live: `vacation` on v1.0.2, `managed` on v1.2.1) | a server that names it otherwise: the include names nothing (`:optional`). Its reply script, while active, is taken for the user's rules: `replace_rules` writing over it is refused `forbidden` (RFC 9661 §4; `Permanent`), and `set_vacation` lands its words, then has the include refused, answering `requires_confirmation`. Nothing is lost, Stalwart is unaffected, and `live_rules_reply` turns red on a rename |

  The same surface on the other transports, for the "provider-neutral" survey: ManageSieve (slice
  3) keeps the reply and the rules in one script the engine writes, so there is no second script
  to include; Graph and Gmail keep the reply apart from the rules, so neither stops the other. The
  include is JMAP's answer to a reply kept as a script of its own, and the neutral types
  (`RulesEffect`, `ReplyEffect`) describe the effect, not the provider.

  **What the include path rewrites.** It writes over whatever user script is running, another
  client's included, adds `include` to its `require` (and keeps it there when the reply goes off:
  a require never drops a name), and when the reply goes off removes every top-level
  `include :personal` of a reply's script it finds, under either name, a hand-written one too.

  **What another client sees.** Before 1.2, on such an account `VacationResponse/get` answers
  `isEnabled: false` while the reply runs, and switching it off there does nothing: the include,
  not the flag, runs it; switching it on there activates the reply's script and switches the
  user's rules off, as without the engine. From 1.2 the server follows the include: it answers
  `isEnabled: true`, switching the reply off there holds it off, and switching it on there
  switches no script. Rendering the reply into the rules script instead
  would show another client the same, so this did not decide between the two; the include keeps
  the reply's words in the one object every JMAP client reads.

Live: `tests/live_vacation.rs` runs as the scratch account `carol@`. It:
- writes a reply and reads it back;
- is refused with a stale version and accepted with the current one;
- writes a reply with no subject, only a start and no HTML over a full one, and reads each part
  back cleared;
- plants a script of the user's, turns the reply on and off over it through the include, and sees
  the user's script keep running; then turns the reply on with the server's own flag, as another
  client would, and sees the receipt report the user's script still off after it goes off;
- restores Carol's reply and scripts whatever happens, and fails if they differ afterwards.

Fixtures: `vacation_get_response.json`, `vacation_set_response.json`,
`vacation_set_deactivates_response.json`, `vacation_set_off_response.json`,
`vacation_set_stale_response.json`, `vacation_set_clears_response.json`,
`vacation_get_cleared_response.json`.

## Free/busy, rooms and the participant kind

`provider-jmap/src/free_busy.rs` and `principals.rs` implement `FreeBusy` and `Rooms`
(`calendar-semantics.md`, "Free/busy"). Proven against the harness by `tests/live_free_busy.rs`.

- **Reached where the session lists `urn:ietf:params:jmap:principals:availability`**, with the
  principals and calendars it builds on, in one account (`free_busy::scope`). `rooms()` needs
  only `urn:ietf:params:jmap:principals`. A bound shared account that lists neither has none.
- **An address becomes a principal id first.** `Principal/query` on `calendarAddress` is asked
  for every address, each followed by a `Principal/get` of its ids that is matched on the
  address again exactly (a server may read the filter as "contains"). Stalwart refuses the query
  to an ordinary user (`forbidden`) and the filter even to an administrator
  (`unsupportedFilter`), so on `forbidden`, `unsupportedFilter` or `unknownMethod` the addresses
  are matched against one `Principal/get` with `ids: null`, case-insensitively (STALWART-15).
  Only the lookups the server refused go on to the listing; an answer or another error for an
  address stands. No principal is `NotFound`; `mayGetAvailability: false` is `NotPermitted` and
  is not asked; an address more than one principal holds is `NotAnswered`, since whose busy
  times they would be cannot be told.
- **`Principal/getAvailability` is one call per person and piece, with explicit ids.** Stalwart
  does not resolve `#id` (STALWART-16). The calls fill requests of up to `maxCallsInRequest`
  calls; an error answers its own call only (`notFound`, `forbidden`, `tooLarge` and the rest
  map to `NotFound`, `NotPermitted`, `RangeTooLarge` and `NotAnswered`, and the kept
  `server_status` is the error type alone).
- **A range over the account's `maxAvailabilityDuration` (`P52W1D` on the harness, a duration
  with weeks) is asked in consecutive pieces**, at most eight (`free_busy_wire::MAX_PIECES`);
  longer is `RangeTooLarge` for everyone with nothing sent. A person is `Answered` for the
  range only if every piece was, and a failed piece makes them unknown with its reason. Each
  piece's periods are clipped to the piece, and one that spans a seam is one period after
  `normalise_periods`. The cost is one call per person and piece: at most 100 people (the
  query's cap) times 8 pieces, so up to 800 calls in as many requests as `maxCallsInRequest`
  allows, against a server's own rate limit (the harness: 100 availability calls a minute).
- **`busyStatus`** `confirmed` is `Busy`, `tentative` `Tentative`, `unavailable` `Unavailable`;
  anything else, or none, is `Busy`. An unreadable period leaves the person `NotAnswered`.
- **Rooms are the `location` principals** that have a `calendarAddress`, `VisibleOnly`. A
  `resource` (a projector, a vehicle) is not listed: the host invites a room as `location`, and
  a place to hold a meeting is what the room listing is for. `capacity` is asked for.
  Stalwart v1 cannot create a `location` principal (its accounts are `User` and `Group`), so the
  live suite proves the empty, `VisibleOnly` list and the shapes of a room come from the draft.
- **The participant `kind`** is written on a create and on an invitee patch as given
  (`location` for a room, `ParticipantKind::as_str`), and none is written for a person; a patch
  that states no kind leaves the one the server holds, so a patch cannot clear a stored kind. It is read back into `Participant::kind`.
  Stalwart stores and returns `kind: "location"` (`live_free_busy.rs`).
- Fixtures: `principal_get_directory_response.json`, `principal_lookup_refused_response.json`
  (three calls: the query, the get whose reference cannot resolve, the next query),
  `principal_availability_response.json` (three calls, the third `notFound`) and
  `principal_availability_too_large_response.json`, captured on v1.2.1 (the availability
  answers carry events the scratch seeding added for Bob, which the default harness does not).

## Mail rules (JMAP Sieve)

`JmapProvider` implements `engine_provider::MailRules` (`src/rules.rs`), and `Provider::mail_rules`
answers it where the session addresses an account with `urn:ietf:params:jmap:sieve`. The account's
`sieveExtensions`, `maxNumberRedirects` and `maxSizeScript` are read from the session
(`src/session_sieve.rs`) into the dialect's vocabulary (`engine_sieve::dialect::vocabulary`).

- **One script holds the rules** (`sieve_scripts::Scripts::rules`, by the function every adapter
  uses, `engine_sieve::dialect::scripts::rules_script`, the reply's script known by its name;
  the include helpers are `engine_sieve::dialect::include`): the one running; else, where
  none of the user's runs, the engine's own `rules` script, or the one script besides the reply's;
  with several and none of them running or named `rules`, the engine starts its own rather than
  pick one for the user. A first write creates `rules` and activates it. Read: `SieveScript/get`
  (`name`, `isActive`, `blobId`), then the script's blob from the download URL; the type's
  `state` is the `RuleSetVersion`, the text is `RawRules`, and the include of the reply is no rule
  of the user's.
- **Write**: `plan_rules` in edit mode first, then the dialect writes the kept rules over the
  script read (a rule the caller did not change is copied byte for byte), with the reply's include
  first where the reply runs, so no rule's `stop` or `discard` keeps the reply from running
  (proven by delivery). The script is uploaded to the upload URL, then one `SieveScript/set`
  updates (or creates) and activates it, with `ifInState` set to the read version; a listing at a
  newer state is a `Conflict` before anything is sent. A script over `maxSizeScript` is
  `item_unavailable` before sending.
- **Where the rules are written.** In place, running or not as they were: a write never switches
  a stored script on or off (`RuleSet::activation` says which it is). Only an account with no
  script to edit gets `rules`, created and made the active one (`RulesStored::CreatedRunning`).
  What a write would copy unchanged, and whether the reply runs, come from the server's script:
  `base`'s raw form stands for it only where `base` was read at the state just listed, and is
  downloaded otherwise. Where the reply ran and the written script cannot include it (the
  condition above fails), the receipt says `ReplyEffect::Stopped`.
- **Refusals.** `invalidScript`/`invalidSieve` and `tooLarge` are `item_unavailable`; `overQuota`
  is `refused_by_target(StorageFull)`, the account's own state, which waiting does not clear.
- **No validate before set.** `SieveScript/set` refuses an invalid script whole, proven live both
  ways: an invalid create asking to be activated stores and activates nothing and leaves the
  state, and an invalid update of the running script leaves its bytes and its flag. So
  `SieveScript/validate` would add a round trip and no safety, and on Stalwart it cannot see a
  blob uploaded in the same request anyway (STALWART-6). `invalidScript` (Stalwart, STALWART-5) and `invalidSieve` (RFC
  9661) are the same refusal, `item_unavailable`, naming the type and never the description, which
  quotes the script.
- **Order matters on delivery.** A flag set after a `fileinto` misses the filed copy on Stalwart,
  as RFC 5232 §3 says (live); the writer puts `addflag` and `addheader` first.
- **The receipt says whether the rules run** (`RulesReceipt::activation`): `Inactive` where the
  rules script is stored and not the active one, `Running` where it is, or where the write created
  it.
- **Import** (`src/import/rules.rs`, the `import` feature): `RulesImporter` through
  `engine_provider::import::append_rules` and `import_reply` (`providers.md`, "Importing rules and
  the reply"), answered by `Provider::rules_importer` wherever the rules are. What JMAP adds:
  - **The target's folders.** The host's `FolderMap` gives each source folder its target id; the
    mapped ids the rules need are asked of the server (`Mailbox/get`, `ids` exactly those,
    `properties: ["id"]`, as many to a call as `maxObjectsInGet` allows), and a pair whose target
    the server answers `notFound` is dropped, so the rule loses that action as `MissingMailbox`
    rather than being written as `fileinto :mailboxid`, which would file into the inbox (RFC
    9042's fallback). No request where no rule names a folder by id.
  - **Never stopping what runs.** The import writes through `ImportTarget`, this adapter's rules
    and reply with `WhenItStops::Refuse`: the edit's own write paths (`rules::replace`,
    `vacation::set`), refusing before anything is sent where the edit would write and say so. A
    rules import that would create and switch on `rules` while the server's reply script runs and
    the include condition fails (`ReplyEffect::Stopped` for an edit) is `item_unavailable`; so is a
    reply import that would go on by the server's flag while a script of the user's runs
    (`vacation_include::Path::Flag { rules_running: true }`, `RulesEffect::Deactivated` for an
    edit).
  - An include of a reply that does not run, in a rules script that is switched off, is left out
    by the write, as an edit leaves it: an included script runs even where it is not the active
    one.
  The reply's import refuses an account without `urn:ietf:params:jmap:vacationresponse`.

Live: `tests/live_rules.rs` (rules written, read back typed, guarded both ways, refused whole,
the vocabulary the server's), `tests/live_rules_import.rs` (a Graph-shaped set imported after a
rule of the account's own, which stays byte for byte; the redirect disabled and on the preflight
list; a folder the server does not have lost; a reply imported, again for nothing, refused over
another) and `tests/live_rules_reply.rs` (the reply's script named `vacation` or `managed`;
rules and reply running together, proven by delivering mail through a rule that stops, one that
discards and one that files; the reply on and off through the include) run as `carol@`, Bob
sending, and restore both.

Fixtures: `sieve_get_rules_and_reply_response.json`, `sieve_set_create_rules_response.json`,
`sieve_set_update_rules_response.json`, `sieve_set_stale_response.json`,
`sieve_set_invalid_response.json`, `vacation_set_kept_off_response.json`,
`mailbox_get_rule_folders_response.json` (a held and an unknown folder id).

## JMAP specifics implemented

- **The session's `maxConcurrentRequests` is a number the server states, so it is
  honoured.** `JmapClient::connect` narrows the account's `engine_http::RequestGate` to it
  once the session resolves — the one adapter whose ceiling is read rather than measured.
  RFC 8620 §2 scopes it to the API endpoint and names no companion for uploads or downloads;
  a server may apply one number more widely, and **Stalwart applies it to uploads alone**
  (measured: 300 simultaneous API calls and 300 simultaneous blob downloads all answered
  `200`, 16 simultaneous uploads drew six refusals). The refusal is a **`400`** carrying
  `urn:ietf:params:jmap:error:limit` with `limit: maxConcurrentRequests`, which reads as a
  bad request and is not one; `JmapThrottles` is what tells the shared send funnel to wait it
  out (`http-throttling.md`). Because connect narrows the gate, this adapter alone cannot
  reach the limit — it takes a second client of the same account, which is what
  `tests/live_concurrency_limit.rs` sets up. What servers do *past* the number differs, and is
  why the gate covers downloads as well: a hosted Stalwart (Thundermail) refuses the
  downloads beyond it with that `400`, where the harness's did not; Fastmail says 10, refuses
  nothing, and paces an account's downloads at about 25 a second whatever the width (5 to 100
  in flight, HTTP/2 or HTTP/1.1, all measured at 25), so width past the number buys nothing
  there either.
- **Stalwart also limits requests per account over time**, separately from concurrency: as
  shipped and on Thundermail it answers `429` after about 1,000 requests in a minute (the harness
  raises the limit, and `live_concurrency` sets it back to measure it), with a
  problem-details body ("try again in a few seconds") and **no `Retry-After`**, so the funnel
  falls back to its own backoff. Measured on Thundermail: 4,000 downloads at the session's
  width of 4 were throttled at requests 996, 1,999, 3,027 and 4,059, and averaged 19 a second
  against about 40 unthrottled. A warm at one request per message therefore cannot pass about
  1,000 messages a minute there; `Blob/get` (below) needs a 25th as many requests.
- **Session discovery + URL policy.** The session is fetched (well-known →
  redirect handled), then capabilities, account ids (per `primaryAccounts`, *not*
  assumed), and the core limits are read. **A domain is offered per account, not per server**
  (RFC 8620 §2): mail, submission, calendars and contacts each count only when the server lists
  the capability, `primaryAccounts` names an account for it, and that account's
  `accountCapabilities` lists it too. Each domain is read from its own primary account, which
  may differ from mail's. An account object missing the (required) `accountCapabilities` map is
  taken at the server's word, and a capability with no primary account is not offered, since
  every call for it is addressed to that account. `JmapClient::connect` reports the phase to
  the config's `ConnectObserver` (`providers.md`): one `ConnectStep::Redirected` per
  hop it resolves itself (both sides fully resolved, so a host sees the hop it could
  replay), `ConnectStep::Authenticated` when the session responds `2xx` with the
  account's credentials attached, and `ConnectStep::Discovered` naming the resolved
  `apiUrl` that will serve every method call. No `TlsEstablished` — an HTTP adapter
  learns its TLS version from a *response*, which is after the connect phase, so it has
  nothing to report at that step; it lands in `ConnectionInfo::tls_version` instead
  (`tls.md`). Under `RebaseToConnection` every one of
  those URLs derives from the connection base, so userinfo on the base would propagate
  into each step; `ConnectStep`'s constructors scrub it. Stalwart advertises absolute URLs to its
  configured public host (`https://mail.test.local/`) while a client connects to
  a different origin (the loopback fixture, a reverse proxy); `SessionUrlPolicy`
  resolves this — `RebaseToConnection` (default) keeps the advertised path but
  forces the connection origin, `TrustAdvertised` is RFC-literal for genuinely
  cross-origin providers. **A redirect is never rebased, and the chain's endpoint
  becomes the base.** `SessionUrlPolicy` governs what a server *advertises about
  itself* in a document it generated, where a public hostname it is not reached at is
  a known misconfiguration. A `Location` is not that: it is the server saying where the
  resource is, resolved against the URL that issued it (RFC 9110 §10.2.2, via
  `engine_provider::redirect_target`). Rebasing one discards the move and re-requests
  the URL it came from, which presents as `too many session redirects` — the live
  failure on a provider whose apex redirects to its mail host. `fetch_session`
  therefore returns the URL that served the document, and the session's advertised URLs
  resolve against **that**, not against the domain discovery started from: after an
  origin change the advertised `apiUrl` belongs to the new host, and rebasing it onto
  the old one aims every method call at a server that never had the session. The same
  helper refuses a hop that leaves TLS, since every discovery request carries the
  account's credentials; one to the same host and port is taken over TLS
  instead.

  ⚠️ **Know what that trust buys and what it costs.** The JMAP transport authenticates
  every request, with no `same_origin` gate (CalDAV has one, for URLs named by card
  *content*), and a host that sets no `CredentialSource::permits` narrows nothing, so
  whoever controls the web server at the user's own domain can point `/.well-known/jmap`
  at any `https` origin and be handed the account's password or bearer token on the first
  request. That is inherent to RFC 8620 §2.2
  discovery rather than something this adapter chose: the apex is the authority for its
  own domain's mail, and a client that would not follow it cannot connect a hosted
  provider at all. It is written down because it used to be bounded by accident. While
  redirects were rebased onto the connection origin a credential structurally could not
  leave it, and removing that (a bug: it made such providers unconnectable) removed the
  bound with it. TLS is now the floor (plaintext only to loopback), and a host holding
  OAuth tokens narrows it with `permits`, so a change that would let a chain leave it,
  or that widens what a `Location` may name, is a decision and not a detail. **The rebase is scoped to the session's own advertised
  origin.** A session may legitimately span two: Fastmail serves `apiUrl` from
  `api.fastmail.com` and `downloadUrl` from `www.fastmailusercontent.com`, a separate
  cookie-less origin for untrusted user content. A public-hostname mismatch applies
  uniformly to one server's own origin and cannot explain a second, so a URL whose
  origin differs from the advertised `apiUrl`'s is kept **verbatim** — rewriting it can
  only aim the request at a path the connection host does not route. It did exactly
  that: every Fastmail message-source download hit a catch-all `302` to a marketing
  page, so no JMAP body ever cached.
- **Generic queried/container fetch.** Queried types (`Mailbox`, `Email`,
  `CalendarEvent`, `ContactCard`) snapshot by `Foo/query`→`Foo/get`. Containers
  (`Calendar`, `AddressBook`) snapshot with one `Foo/get`, having no `/query`. Both
  delta by `Foo/changes`→`Foo/get`. Each page's ids are fetched in the same request via
  an `#ids` result back-reference. The only per-type difference is the method-name
  prefix, the capability set, and the normalizer.
- **No request asks for more than `maxObjectsInGet` ids.** A server refuses a larger
  `/get` outright with `requestTooLarge` (RFC 8620 §5.1, including `ids: null` once the
  type holds more than the limit); it does not truncate. Fastmail (9,808 events against
  a limit it enforces) and the Stalwart harness (500) both answer it. So every
  whole-scope pass pages: a snapshot walks `Foo/query` with `limit` = `maxObjectsInGet`,
  and every delta pages `Foo/changes` by `maxChanges` = `maxObjectsInGet`, so each
  page's `/get` fits.
- **A snapshot walk stays correct while other clients change the account** (`walk.rs`).
  The account is live between the requests of a multi-page snapshot, so:
  - Each page is anchored after the last id the previous page returned (`anchor`,
    `anchorOffset: 1`, RFC 8620 §5.5), never placed at a `position`. A position counts
    from the top, so a destroy above it moves every later id up one place and the walk
    skips an object no later delta names. An anchor that was itself destroyed answers
    `anchorNotFound`, and the walk steps back through the ids it was given (the last
    four, then twice as far each time), or starts again from the top once every one
    tried is gone; an id it is given again is not handed on twice. The pages a step back
    re-reads are allowed for in the page size the server serves, which may be smaller
    than the one asked for.
  - The cursor is the type's `state` read **before** the first page, by a `Foo/get` of no ids
    ahead of the query in the same request, so whatever changes during the walk (a destroy, a
    create above the walk, a flag) is replayed by the next delta. The state of the page's own
    `/get` is too late: a message stored between the query and that `/get` is in neither, and a
    snapshot of one page has no closing listing to find it.
  - A walk of more than one page ends with a listing of the ids, and any the walk did not
    see are fetched by id. The listing fetches no objects, so `maxObjectsInGet` does not
    bound it: it asks for 5,000 ids a page and usually takes one request, which is
    answered at once. An id destroyed before its fetch is answered as `notFound` and
    left out. A server that sends no `queryState` (RFC 8620 §5.5 requires one) gives
    nothing to compare, and its listing is taken as it is rather than never. An object can move from ahead of the walk to
    behind it unseen, and a delta does not name it if it moved without changing.
    `Mailbox`, `CalendarEvent` and `ContactCard` are walked in the server's own order,
    which an update may change (`Order::Server`); there the listing must hold still
    (`queryState` unchanged across it), and one that never does fails the pass as
    `Retryable` (`JmapError::Unsettled`) rather than storing part of the scope. `Email`
    is walked by `receivedAt`, which no update changes (RFC 8621 §4.1, `Order::Fixed`),
    and the listing is taken all the same: **Stalwart lists a message it has just stored
    last and sorts it into place within half a second, without moving `queryState`.** A
    message stored just before the first page is read at the end, moves to the top while
    the walk is on later pages, and is in no delta, since it predates the cursor. A single
    move is caught either way: the walk saw it before it moved, or the listing sees it
    after. `Foo/queryChanges` (§5.6) would not help, since a server that moves results
    without moving `queryState` names nothing there either.
  - Paged changes apply in order, the last page to mention an object deciding whether it
    exists. A `hasMoreChanges` that does not move `newState` is treated as
    `cannotCalculateChanges` (§5.2), so the pass recovers with a snapshot rather than
    paging forever. Past the first page of `stream_email` the same answer ends the pass at the
    last state applied and the final chunk says so (`EmailChunk::is_cut_short`), since the
    cursor it advances to is not the end of the server's changes. Contacts and events are read
    whole, so a delta stuck past its first page recovers with a snapshot instead.
  - A container's one `Foo/get` is refused once a server holds more calendars or address
    books than one `/get` carries; there is no `/query` to page them by.

  Pinned offline against a server fake that refuses an oversized `/get`
  (`bounded_server.rs`, `fetch_scope_tests.rs`, `walk_tests.rs`, which also changes
  the data between two requests, or re-sorts it without a state change) and live against
  Stalwart: `tests/live_scope_limits.rs` fails on unpaged code; `tests/live_snapshot_walk.rs`
  deletes the newest message and the next page's anchor between two pages of a first mail
  sync (position paging loses two messages), and stores a message just before one (a walk
  without the closing listing loses it); `tests/live_account_feed.rs` has another client's
  message stored between the calls of one request.
- **Streaming member fetch (`stream_email` re-chunks a `MemberPass`).** Email streams
  as `EmailChunk`s so a host stays responsive. The JMAP round trip is atomic (a page
  arrives whole), so `stream_email` pulls one `MemberPass` page at a time and re-chunks
  it with `split_page` (a **snapshot** page becomes `Reconcile` chunks, a **delta**
  page `Additive` chunks), then yields a final marker chunk carrying the cursor. JMAP
  is not cheaply resumable mid-pass, so intermediate chunks **hold** the cursor
  (`additive_held`) and a crash re-runs the pass (a widening's band is the exception: it
  checkpoints its place after every page, below). A **snapshot** is the anchored walk
  above, sorted `receivedAt` descending (newest first), with `calculateTotal:true` for
  the progress total; each page's new ids are its `present` share. A **delta** page is
  `Email/changes` bounded by `maxChanges`, paging on `hasMoreChanges` and resuming from
  each page's `newState`; a page past the first that claims more without moving its
  state ends the pass there, so the next pass meets it on its first page and recovers
  with a snapshot. An end that is behind is walked on from once ("The JMAP `Account`").
  The streaming knobs map on: `fetch_batch` is the per-page `limit`
  (clamped to `maxObjectsInGet`; `0` = the server's max), `chunk_size` is how many
  messages `split_page` emits per commit. The pass is held in memory, so no page token
  is encoded or parsed.
- **Listing detail.** `JmapProvider::with_message_detail(MessageDetail)` picks the `properties`
  of every listing `Email/get` (snapshot, delta follow-up and band walk), through the one function
  `mail::email_properties`. `Identity` names `id`, `blobId`, `mailboxIds`, `keywords`, `size`,
  `receivedAt` and `messageId`; `Full` (default) the whole `EMAIL_PROPERTIES`. Stalwart v1.2.1,
  5,000 messages: about 0.9 s a listing at `Full`, 0.4 s at `Identity`.
- **Sync-depth window (JMAP now windows).** `stream_email` takes a `SyncWindow { since }`
  **per sync** and threads it into the snapshot `Email/query` as an `after` filter on
  `receivedAt` (RFC 8621 §4.4.1), so a large mailbox syncs only recent mail — JMAP is no
  longer the "can't window" provider (the depth is no longer baked in at construction).
  `Email/changes` takes no filter, so a delta carries an old message moved into scope; the
  engine drops it on apply (`SyncWindow::admits`, `store-and-sync.md`), which is where the
  bound holds for every adapter. `default_sync_window` (the full history) backs the
  whole-scope `sync_email` drain. The filter is built from the window's bands
  (`MailboxWindows::bands`, `email_window.rs`), one condition each: the account's `{after}`, and
  for a mailbox the host holds further back an `{inMailbox, after, before}` from its own floor
  (no `after` for its whole history) up to the account's, all joined by an `OR`
  `FilterOperator` (RFC 8620 §5.5), so the one `Email` scope fetches that mailbox's older mail
  and no other's (`store-and-sync.md`). `after` is "same or after" and `before` "strictly
  before" on the UTC instant `receivedAt`, so two bands meeting on a day are exact complements,
  cut on the UTC day the engine judges mail by. A mailbox the server does not have matches
  nothing: Stalwart answers an unknown `inMailbox` with the other conditions' ids, not an error
  (observed). `tests/live_mailbox_window.rs` deepens Sent after a first pass and sees its older
  mail arrive on the next.
- **Widening by band (`email_band.rs`).** A pass asked for more than its cursor covers runs its
  delta, then `widen_email`: the widening's bands as one filter (`Widening::bands`), walked by
  anchor as a snapshot is and closed by a listing, as additive chunks that tombstone nothing.
  The cursor keeps the `Email` state it was handed, which predates the walk, so every change to
  band mail during or after it is replayed by the next `Email/changes`. After every page the
  cursor stores the band's place beside that state, `band:<last 8 ids read>\n<state>`. When the
  caller says the widening resumes (`Widening::resumes`), the band continues after those ids
  (`Walk::resumed`), stepping back through them when the last was destroyed and starting from the
  top when none is left, and its closing listing fetches only what the query places after them
  and the resumed walk did not see. That holds because the walk is `Order::Fixed` on
  `receivedAt`; the one known server placement that moves an id behind the walk, Stalwart sorting
  a message it has just stored, concerns a message created after the kept state, which
  `Email/changes` replays. Otherwise the place is ignored: only the caller knows whether a pass
  under a narrower window ran in between. A delta carries the
  place through; a `cannotCalculateChanges` snapshot drops it, since its reconcile may have
  tombstoned what the band stored. `tests/live_email_band.rs` sends `before` to Stalwart for
  the first time, and kills a band mid-walk, destroys its anchor, files a message in the gap,
  and resumes.
- **Delta vs snapshot.** First sync (no cursor) is a snapshot; thereafter a delta,
  recovering to a snapshot on a `cannotCalculateChanges` method error (mapped to
  `FailureClass::NeedsResync`) — recovery happens on the first page, so a recovered
  pass stays a snapshot to its end. Because paging fetches **every** id across all
  pages, a snapshot's accumulated `present` set is complete and tombstones
  correctly; there is no longer a single-page degradation. The orchestrator commits
  intermediate chunks additively (cursor held) and applies the tombstoning snapshot
  only on the final chunk (`store-and-sync.md`).
- **A `sinceState` the server cannot read starts the scope over.** RFC 8620 §5.2 names
  `cannotCalculateChanges` for a state the server cannot calculate from and does not say what a
  string that is no state of its own gets; Stalwart answers `invalidArguments`. The state is the
  only argument of a `Foo/changes` that comes from storage, so `fetch::changes_result` reads both
  as `cannotCalculateChanges` and every kind of object recovers with a snapshot, where it would
  otherwise fail the same way on every pass. It first asks once more from the server's current
  state: a server that refuses that too refuses another argument (`maxChanges: 0`, from a session
  that states `maxObjectsInGet: 0`), and the pass fails with that answer rather than fetch the
  whole scope every time. Offline: `unreadable_state_tests.rs`.
- **An answer that leaves something out is no answer.** `hasMoreChanges`, the three lists of a
  `Foo/changes` and the `ids` of a `Foo/query` are required (RFC 8620 §5.2, §5.5), and one that is
  missing fails the pass (`sync_ops.rs`): read as "no more" or "none", it would end a delta early
  or have a snapshot delete the whole scope. A page with no ids while `total` counts more
  is not believed at once either, though a server's count can be steadily too high: the closing
  listing decides, for a walk of one page too, and a listing that itself stops short of `total` is
  taken once it gives the same ids as the one before it (at most three are asked for). Every id any
  listing named is fetched, so none is left out because a later listing stopped sooner. An empty
  first page the listing contradicts, and listings that never agree, fail as `Retryable`
  (`JmapError::Unsettled`, whose text says what the server did). All of it holds for
  `stream_email`, a widening's band, the whole-scope passes and the `Account` feed alike, since a
  store deletes by most of them and keeps a cursor by all. Offline: `walk_short_tests.rs`.
- **An `Email/changes` `updated` id is a state change, never a content change.** RFC 8621
  §4.1 makes `keywords` and `mailboxIds` the *only* mutable `Email` properties — the bytes are
  immutable, and editing a draft creates a new object — so an id in `updated` cannot be
  reporting a content change. The adapter resolves those ids with an `Email/get` for
  `EMAIL_STATE_PROPERTIES` (`id`, `keywords`, `mailboxIds`) and emits a `MailStateChange`;
  `created` ids are fetched whole. The store then writes the message row and the `membership`
  junction and leaves the payload alone, so a mark-read cannot destroy a field the change had
  no way to send.

  Filing is carried (`MailState::mailboxes` is `Some`) because JMAP moves a message **in
  place**, under a stable id — a keyword-only change would silently lose an archive. It is
  also how a message becomes *sent*: `EmailSubmission/set` moves the draft with
  `onSuccessUpdateEmail`, so the send arrives as an `updated` id for a key the store already
  holds. Both are pinned live (`live_state_delta.rs`, `live_sent_observation.rs`).
- **Identity + membership.** JMAP identity is the account-global object id. The
  IMAP COPY surfaces in JMAP as **one** object with two `mailboxIds` (multi-
  membership), while the duplicate-`Message-ID` pair stays **two distinct**
  objects — `Message-ID` is a hint, never identity.
- **Date-typed fields.** RFC 8620 §1.4 distinguishes `UTCDate` (Z-only) from
  `Date` (a full RFC 3339 `date-time` that may carry a numeric offset). Honor the
  distinction per property: JSCalendar `created`/`updated` are
  `UTCDate` and parse strictly through `json::datetime`; **`sentAt`** is a `Date`
  (RFC 8621 §4.1.1 — the message `Date` header, which servers such as Fastmail
  emit in the sender's local offset), so `json::sent_at` parses it through
  `UtcDateTime::parse_rfc3339` (accepts `Z` **or** `±hh:mm`, normalizing to UTC).
  `receivedAt` is a `UTCDate` too, read by the same lenient rule (`json::received_at`).
- **A message is read as far as it can be.** One property nobody can read degrades alone and never
  fails the page it came on: `sentAt` and `receivedAt` become `None` (a date with an offset is
  read, one without is not guessed at), a keyword outside RFC 8621 §4.1.1's grammar and an empty or
  over-long `Message-ID` are skipped, and the other keywords and ids are kept. IMAP skips the same
  flags and ids. An unusable `id`, `blobId`, `threadId` or mailbox id, or an empty `mailboxIds`
  (which §4.1.1 forbids), leaves no message to hand on, and what then happens depends on whether
  the reader can say so:
  - `JmapAccount`'s feed and list pages normalize through `readable.rs` and name the id
    (`FeedChanges::unreadable`, `ListPage::unreadable`), and read the rest. The id stays in a
    snapshot's present set.
  - `engine-sync` reading that feed fails the pass, `Permanent`, and stores no cursor past the
    message.
  - `stream_email` and `widen_email` fail, `Permanent`. An `EmailChunk` cannot name it, and the
    cursor would pass the message for good: a later `Email/changes` reports it as a state change
    to a message the store never had.
- **An event that cannot be read is named** through the same `readable.rs`
  (`ScopeSync::unreadable`), and the other events are read (`providers.md`, "One event that cannot
  be read"). One without an `id` fails the pass.
- **Drafts.** `put_draft` is the first half of submission and nothing else: the same
  `Email/set` create, into the mailbox carrying the Drafts **role**, with
  `keywords: { "$draft": true, "$seen": true }` plus the keywords `put_draft` is given —
  just no `EmailSubmission/set` after it. One `build_draft` serves both, so a saved draft and a sent one cannot drift apart
  in shape, and a saved draft keeps its Cc, Bcc and threading headers for the resume.
- ⚠️ **There is no way to edit a stored draft, and this was measured rather than assumed.**
  RFC 8621 §4.6 makes `keywords` and `mailboxIds` the only mutable `Email` properties, and
  Stalwart agrees: an `Email/set` `update` naming `subject`, `bodyValues`, `bodyStructure`
  or `to` is refused with `invalidProperties`, while the same request shape updating
  `keywords/$flagged` or `mailboxIds` succeeds. That control arm is the point — an
  "it cannot" recorded without it is the #93 mistake — and it means the protocol's answer
  to editing a draft is deliberately a new object, not an oversight. Graph and Gmail both
  rewrite in place; JMAP does not, and no advertised capability changes it.
- **So a re-save is a create and then a destroy, in two requests.** One `Email/set` can carry
  both, but RFC 8620 §5.3 judges each object by itself: a server may refuse the create (`overQuota`,
  `tooLarge`, `invalidProperties`) and carry out the destroy beside it, which leaves neither copy.
  The destroy therefore follows only an answer that names the new message, and its failure does not
  fail the save: at worst there are two drafts. The key still **moves**. Proven against Stalwart in
  `provider-jmap/tests/live_drafts.rs`, which fails if the `destroy` is dropped.
- **A new object does not mean new bytes: the replacement references the blobs the stored
  draft already carries.** An attachment is addressed by `blobId`, and an `Email/set`
  create may reference one the account already holds, so re-saving a draft with a large
  file costs that file **once**, not once per save (`crate::drafts_blobs`). The adapter
  reads the draft being replaced with `Email/get` `properties: ["attachments"]` and matches
  by name, media type and size before falling back to an upload.
  - ⚠️ **The `blobId` to reference is the one on the stored `Email`, not the one the upload
    returned.** The server re-blobs the bytes when it embeds them into a message, so the
    two differ; only the former is on the draft being replaced.
  - JMAP's attachment `size` is the **decoded** content length, so a file swapped for one
    of a different length is correctly seen as changed. (Graph's `size` is the encoded part
    size and cannot be compared that way, so its matching is weaker — `graph.md`.)
  - The mail sync selects `hasAttachment`, not the attachments collection, so a blob id is
    not visible from a synced `Message`. A live test can assert the attachment survived a
    re-save; how many uploads it cost is counted in the offline suite.
- **A `destroy` the server reports `notFound` is a successful delete**, because the op
  message is gone, which is what was asked. Any other `SetError` surfaces classified.
- **An account with no Drafts mailbox is `Permanent`, not retryable.** No amount of
  waiting grows one, and the caller has to keep the draft itself. The role is resolved
  per save rather than cached, for the same reason the send path resolves it.
- **Submission.** `Email/set` creates the draft, `EmailSubmission/set` submits it
  (referencing the draft by creation id `#draft`), and `onSuccessUpdateEmail`
  files the sent copy (Drafts→Sent, clear `$draft`). Stalwart **requires an
  `identityId`**, so a send first resolves the Drafts/Sent mailbox ids and the
  identity (`Mailbox/get` + `Identity/get`) before the batched create. The
  `onSuccessUpdateEmail` produces an implicit second `Email/set` response sharing
  the submission's call id. The created `Email` is the sender's copy, so it carries
  every recipient header **including `bcc`**, plus `inReplyTo` and `references`, and an
  importance other than normal as `header:Importance:asText` and `header:X-Priority:asText`
  (JMAP has no importance property; `Email/get` asks for every header the importance rule reads
  in the same singular `asText` form, which answers a header's last occurrence as the rule wants,
  live-verified in `tests/live_importance.rs`): RFC
  8621 §7.5 has the server **remove the Bcc header during delivery**, which is the same
  filed-copy shape `engine-rfc5322` gives the other transports. The envelope is sent
  explicitly, `rcptTo` = To + Cc + Bcc deduplicated case-insensitively as SMTP's
  `RCPT TO` is: a Bcc recipient is reached through the envelope alone. Both halves are
  pinned live (`tests/live_submit_recipients.rs`), because the server accepts a create
  naming only `to` without complaint and delivers to nobody else. The keywords of a draft's
  `sent_copy_metadata` are set by an `Email/set` **update of its own, in a second
  request** addressed to the id the send created, and only when it asks for any: the
  create also serves saved drafts, which must not carry them; a keyword refused inside
  `onSuccessUpdateEmail` would fail the whole patch and leave the copy in Drafts; and
  Stalwart answers an update keyed by the creation id `#draft` in the same request
  `notFound` (observed live). The receipt keeps every keyword when the update comes back
  `updated`, and none on `notUpdated`, a method error or a failed request, none of which
  touches the send (`tests/live_sent_copy_keywords.rs`). `SetError`s classify
  through the same `FailureClass` taxonomy. Sending is outbox-mediated by
  `engine-sync::submit_mail`: a durable `PendingOp` (carrying the serialized draft,
  idempotent by `Message-ID`) precedes the provider call; the result is recorded under
  the op lease.
  - **The identity is the one for the draft's `From`, never simply the first.** An account
    holds one identity per address it may send as, and membership of a group mailbox gives
    it the group's — which Stalwart lists **ahead of** the user's own. Taking `list[0]`
    (which this used to do) submitted `From: alice@` under `support@`, and Stalwart
    answered `forbiddenFrom`; the moment the harness grew a group mailbox, four live
    submission tests failed that way. The match is the exact address first, then an
    identity whose address is `*@domain` covering it (RFC 8621 §6), both ASCII
    case-insensitive. A `From` no identity covers is **refused before anything is created**
    (`JmapError::Refused`, `Permanent`): the RFC says the identity's address is the one the
    client MUST use, so sending under another would be the client's violation, not the
    server's call.
- **Sender identities.** `Identity/get` and `Identity/set` (RFC 8621 §6) back the
  neutral `sender_identities`/`set_sender_name` verbs (`providers.md`). They belong to
  the **submission** capability, not to mail, so every request names
  `urn:ietf:params:jmap:submission` and is addressed to the *submission* account id —
  a different `primaryAccounts` entry from the mail one, which happens to coincide on
  the harness and is not required to. The capability therefore rides the submission URN
  and is `IdentityControls::Writable`.

  A rename patches `name` **only**: naming `email` would ask the server to change which
  address the account sends as, which is a different act. Captured from the harness:
  `Identity/get` returns `{id, name, email, replyTo, bcc, textSignature, htmlSignature,
  mayDelete}` and an acknowledged `Identity/set` answers `updated: {"<id>": null}`,
  which the shared `check_set_result_for` already reads as applied. **Nothing in the
  session, and nothing on the object, says whether `Identity/set` is permitted** —
  `mayDelete` is the only "may" property there is — so the write is claimed and a
  refusal arrives as a classified error. An empty `name` is the server holding nothing,
  and reaches a host as `None` rather than as an empty string: that is the difference
  between "we already know it" and "ask the user".
- **Draft attachments.** A draft's attachment bytes are uploaded first (RFC 8620
  §6.1 blob upload — a `POST` of the raw bytes with the part's `Content-Type` to the
  session `uploadUrl` with `{accountId}` substituted), then referenced from the
  `Email/set` `bodyStructure` by the returned `blobId`. Inline (`cid`-referenced)
  parts relate to the body under `multipart/related`; regular files wrap that under
  `multipart/mixed`; the text/HTML values still travel in `bodyValues` while the blob
  parts do not (`crate::submit_body`). A draft with attachments needs a server that
  advertises `uploadUrl` (else a clear session error).
- **Raw source fetch (`fetch_message_source`).** A message's raw RFC 5322 source is
  downloaded on demand through the session `downloadUrl` blob template (RFC 8620
  §6.2): the `{accountId}`/`{blobId}`/`{type}`/`{name}` placeholders are substituted
  (the `blobId` is the one synced onto the object) and the bytes are GET with the
  same credential as every other call. The template's origin is rebased onto the
  connection like `apiUrl` — but only when it *is* the `apiUrl`'s origin (see the
  session bullet above; Fastmail's is not), and **without** URL-parsing it (that would
  percent-encode the `{…}` braces). The `message_source` capability is advertised whenever the
  session exposes mail + a `downloadUrl`. This is what lets a host render a full
  body (and, later, attachments), so JMAP reaches read parity with the IMAP/Graph
  reading path — the source is fetched lazily on first open and cached by the store,
  never synced eagerly.
- **Batched source fetch (`fetch_message_sources`, `blob_batch.rs`).** Where the *mail
  account* advertises the blob extension (RFC 9404: `urn:ietf:params:jmap:blob` in the
  session **and** in that account's `accountCapabilities`), many sources come back in one
  `Blob/get` with `properties: ["data:asBase64", "size"]`, and `sources_per_request` is 25;
  elsewhere it stays 1 and the batch is one download per message. A message over
  `INLINE_MAX` (1 MiB), or of unknown size, is downloaded on its own, since base64 carries a
  third more bytes and past that size the overhead costs more than the round trip saved;
  those downloads are overlapped, up to the session's width, so a batch holding several does
  not hold its request slot for their sum. A
  blob in `notFound` fails that message alone (`Permanent`, as a `404` download does); one
  returned truncated, or with data that disagrees with its `size`, is downloaded instead. A
  call refused for any reason but load (e.g. `unknownMethod`) falls back to downloads; one
  refused for load or lost to the transport fails its messages, rather than answering a
  server that asked for fewer requests with more. **Measured on Stalwart** over a mailbox of
  6,679 messages (1.1 GB) at the session's width of 4: `Blob/get` batches warmed all of them
  in 9.1 s, while one download per message drew `429 Too Many Requests` after 549, because
  Stalwart also rate-limits requests per account and a batch sends a 25th as many. Fastmail
  refuses the extension to an API-token client (`403 unknownCapability`, "Disallowed
  capabilities for this type/client") and grants it to an OAuth-authorised one. It paces an
  account's blob reads at about 25 a second either way: a first warm of 6,733 messages (956 MB)
  through `Blob/get` over OAuth took 268.5 s, the same 25 a second one download per message
  gets, at 3.6 MB/s on a 200 Mbit/s line. On Fastmail a batch therefore saves requests, not
  time.
  Proof: `tests/live_blob_batch.rs`, byte-equal with the download and with a `notFound`
  control arm.
- **Mail writes (`edit_mail`).** The provider-neutral edits (`modeling.md`)
  fold onto **one** `Email/set`: `SetKeywords` → a `keywords/<kw>` PatchObject
  (`true` to set, `null` to clear; the `<kw>` is JSON-pointer-escaped, since a JMAP
  keyword may legally contain `/` and `~`), `SetMailboxes` → `mailboxIds/<id>` patches
  (the message is filed in or taken out of those mailboxes and stays in the rest;
  live-verified on Stalwart, `tests/live_mailbox_writes.rs`), `SetCategories` refused
  before sending (JMAP has no categories: a label is a keyword), `MoveTo` with a `source` →
  `mailboxIds/<id>` patches, so the message leaves the source and stays in its other mailboxes;
  without one, a `mailboxIds` **replacement**, so it ends up in exactly the destination. A JMAP id is
  account-global and **stable across a move**, so the receipt key (and `moved_key`) is unchanged and the
  next sync reconciles the new membership (contrast IMAP, which synthesizes a new
  `(mailbox, UIDVALIDITY, UID)` key). A per-object `SetError` (RFC 8620 §5.3)
  classifies through `FailureClass` — `notFound`/`stateMismatch` → `Conflict`
  (re-sync, then retry), matching the IMAP stale-target contract; on a `destroy`, `notFound` is
  done. **Every mail write goes through `executor::write`** (edits, reports, drafts, folders,
  label deletes, an identity's name), so one whose answer was lost, or names the target in
  neither map, is unconfirmed and never repeated (`providers.md`).
  The `mail_writes` capability is advertised whenever the account exposes mail and is
  not `isReadOnly`. Outbox-mediated by `engine-sync::edit_mail` (`crate::mutate`).
- **`MailEdit::Delete` is decided from the server's mailboxes when it runs** (`crate::mail_delete`),
  because a `destroy` takes the message from every mailbox, the local copy may be behind, and a
  delete can wait in the outbox for days. One request reads the message's `mailboxIds` and the
  account's roles; the write follows from them:

  | The server has the message | The delete |
  |---|---|
  | in Trash and in other mailboxes | takes it out of Trash (`mailboxIds/<trash>: null`) |
  | in Trash alone | destroys it |
  | in other mailboxes only | does nothing: `JmapError::NotInTrash`, a `Conflict` |
  | nowhere | is done |
  | anywhere, in an account without a Trash | destroys it |

  The write carries that read's `state` as `ifInState`, so a mailbox added in between has the server
  refuse it (`stateMismatch`) and the mailboxes are read again, five times at most; then the delete
  is `JmapError::Overtaken`, `Retryable`, and the outbox tries later. A guarded delete
  (`MailWrites::edit`) reads once, and is `JmapError::LeftBehind`, a `Conflict` as every write
  under a state the account has left is. The state is the account's, so
  any other change to its mail costs a read too. The guard does not hold between two calls that
  overlap on Stalwart (STALWART-18). A caller that wants a stored draft gone uses `delete_draft`,
  which destroys. Live: `tests/live_delete_memberships.rs`, with a second client filing the message
  between the read and the write; `tests/delete_memberships.rs` also drains the deletes an earlier
  engine left waiting.
- **Two moves that wait would file the message twice.** A move takes a message out of the `source`
  it names, so a second one asked for before the first was made, and made after it, would leave the
  first one's destination in the set. The outbox makes the second alone (`store-and-sync.md`, "Ops
  on one resource"). One asked for once the first is on its way or made, from a host that has not
  synced since, still adds (#519), and so can the last of three (#518). Live: `tests/live_waiting_writes.rs`.
- **Folder writes (`edit_mailbox`).** One `Mailbox/set` per edit (`crate::mailbox_write`):
  `Create` → `create` with `isSubscribed: true`; `Update` and `Trash` → an `update` of
  `name` + `parentId` (trashing is a move under Trash, so the mail and subfolders go with
  it); `Delete` → a `Mailbox/get` of every `parentId`, then one `destroy` of the subtree
  **deepest first** with `onDestroyRemoveEmails: true`, because RFC 8621 refuses a mailbox
  with children (`mailboxHasChild`). Mailbox ids survive rename and move, so every receipt
  but a create's names the id it was given. Stalwart's answers, measured and pinned in
  `mailbox_set_refusals_response.json`: a sibling of the same name is `alreadyExists` **with
  an `existingId`** (a create resolves to it: the folder asked for is there; an update is a
  `Conflict`); a missing parent and a parent inside the folder are both `invalidProperties`
  (only the cycle names `parentId`), classified `Conflict` unless the error names `name`
  alone; a missing target is `notFound`. Stalwart applies a `destroy` list in array order;
  RFC 8620 does not promise that, so a server that reorders would refuse the parent. A destroy that
  took some of the tree and refused the rest needs confirming (`Steps`, `providers.md`). Names are the server's to judge (RFC 8621 §2 asks only for a non-empty Net-Unicode
  name): the adapter refuses none itself, a trash's included, and an `invalidProperties`
  naming exactly `["name"]` is `InvalidState` with
  `TargetRefusal::NameRefused` (Stalwart's length limit, live on a create and a rename).
  `mailbox_writes` rides the `mail_writes` gate. Live:
  `tests/live_mailbox_writes.rs`, as the scratch account `carol@`.
- **A create with a role** sends `role` in the same `create` (RFC 8621 §2), so
  `mailbox_create_role` rides `mailbox_writes`, and the refusal follows it: a role asked of an
  account that cannot change its folders is `CreateRoleError::NotSupported`, before any
  request. Only a registered role is sent (`MailboxRole::jmap_role`: the IANA attribute names
  and `inbox`); `ServerRecords`, `ChatHistory` and any `Other` are refused before the request
  (`InvalidState`, `CreateRoleError::NoTransportForm`), because `Other` holds whatever some
  server reported and would be a guess on another. A created mailbox's role is read back: from
  `created` where the server echoed it (RFC 8620 §5.3 has it echo only what it set or changed,
  so usually not), else one `Mailbox/get` of that id's `role`; a mailbox without it is
  `CreateRoleError::NotKept`, and a read that fails leaves the create unconfirmed, since the
  mailbox is made by then. RFC 8621 allows one mailbox per role, so a refusal
  (`alreadyExists`, or `invalidProperties` naming `role`) is read against a `Mailbox/get` of
  `name`, `parentId` and `role`, never against the server's `description`: the folder
  `existingId` names (first, since a server may normalise the name), else the one of that name
  and parent, holding the role is the retry of a create that landed and resolves to it; one
  without the role, or another folder holding the role, is a `Conflict` (a create that asked
  for a role never resolves to a folder lacking it); a role nobody holds that the server still
  refuses is `InvalidState`. A create without a role sends no `role` key and reads nothing back,
  byte for byte what it sent
  before. Offline: `mailbox_write_role_tests.rs`. **Verified live on Stalwart**
  (`tests/live_mailbox_create_role.rs`, as carol, whose account holds inbox, trash, junk,
  drafts and sent): a new folder takes `archive` and lists with it, a retry resolves to it, a
  second folder asking for `archive` or for `sent` is a `Conflict` and nothing is made, a
  same-named folder without the role is a `Conflict`, and `ServerRecords` is refused before
  sending. Stalwart's refusal of a held role is `invalidProperties` with `properties: ["role"]`
  (and the prose "A mailbox with role 'sent' already exists.", never read), captured in
  `mailbox_set_role_refusal_response.json`.
- **A submission that loses its answer needs confirming.** The batched `Email/set` +
  `EmailSubmission/set` goes through `Executor::submit`, which waits the `submission`
  bound for its reply. Once that request may have reached the server, a failure there (a
  timeout or a dropped connection) is `ProviderError::needs_confirmation`, never a retry;
  before it (connect, handshake, a body the server stopped taking) it is `Retryable`. The
  context read and the blob uploads before it fail as they always did (`deadlines.md`).
  That request is the point of no return, and its hand-over is recorded before the last
  piece of its body (`providers.md`). A `5xx`, a `408`, an unreadable body, a response missing the
  submission and a `serverPartialFail` need confirming too. A `SetError`, any other method error
  (RFC 8620 §3.6.2: nothing changed) and a request-level problem (§3.6.1: nothing ran), under a
  `5xx` included, are refusals and keep their class. Of these only the `SetError` is the server's
  answer about the message (`ProviderError::refused_the_message`, `providers.md`).
  A refused submission whose draft was created has that draft destroyed again
  (`submit::remove_unsent`): the outbox keeps the send and its next attempt creates the message
  anew, so each refusal would otherwise leave a draft nobody wrote. Where that call fails too, the
  draft stays.
- **Push (EventSource → `Watch`).** `JmapWatcher` holds a **dedicated** long-lived
  `text/event-stream` connection to the session `eventSourceUrl` (RFC 8620 §7.3;
  opened `types=Email,Mailbox&closeafter=no&ping=<secs>`), parses the Server-Sent
  Events frames, and maps them onto the provider-neutral `Watch` stream: a `state`
  event whose `StateChange` names a watched JMAP type → `WatchEvent::Changed`, the
  server `ping` keep-alive → `WatchEvent::KeepAlive`. Like IMAP `IDLE` it carries **no
  data** — a `Changed` means only "run the scope's normal sync", the authoritative,
  idempotent reconciliation — so a coalesced/spurious/missed notification cannot
  corrupt the store and a poll-only host stays correct. Reconnection and the
  push-vs-poll policy live in the host. The `idle` capability is advertised whenever
  the session exposes an EventSource endpoint **and** a syncable domain (mail or
  calendars), so a host never opens a watcher whose `Changed` could not map to a
  synced scope (`crate::watch`). Stalwart also
  advertises a WebSocket push channel (`supportsPush`); EventSource is chosen as the
  simpler RFC-8620-core transport over the existing HTTP client. A stream that says
  nothing for its `ping` interval plus the `reply` bound is a lost connection, `Retryable`,
  so a host reconnects rather than waiting on a dead socket (`watch::quiet_bound`,
  `deadlines.md`).
- **Calendar (read).** `Calendar/get` → `Calendar`; `CalendarEvent/get` →
  JSCalendar `Event`, mapping the time model (`start` + `timeZone` → zoned;
  `timeZone: null` + `showWithoutTime` → all-day date; else floating), recurrence
  (Stalwart emits a **singular** `recurrenceRule`; the plural array is also
  accepted) with overrides, participants, locations, and virtual locations. The
  original JSCalendar payload is preserved as `RawJsCalendar` beside the lossy
  projection.
- **Recurrence property naming — and why the write side is the singular.** RFC 8984 §4.3.3
  defines `recurrenceRules`, an **array**. Stalwart implements the **singular**
  `recurrenceRule`, an object, and on a write that is not merely its preference but the
  only thing it takes: measured against the harness, a `CalendarEvent/set` create carrying
  `recurrenceRules` comes back `invalidProperties` naming that property — with *and*
  without the `@type` discriminators — while the same rule under `recurrenceRule` is stored
  and reads back. So `calendar_rule::render_rule` builds the rule object and the create
  writes it under the singular name, matching the reader, which already accepts either.

  ⚠️ **The plural is therefore untested rather than unsupported.** A spec-conformant server
  that takes only `recurrenceRules` would reject our create, and no JMAP server other than
  Stalwart is exercised here. If Fastmail (or any other) is ever added, this is the first
  thing to re-measure — the reader needs no change, only the writer.
- **A patch pointer may only address what already exists — which gives the override map three
  shapes.** RFC 8620 §5.3 requires every part of a JSON pointer *before* the last to be
  present on the server already, and a pointer that fails that rejects the **whole** update,
  not just its own line. So on a series nobody has overridden yet — no `recurrenceOverrides`
  property at all — every pointer into it (`…/<start>`, `…/<start>/title`,
  `…/<start>/excluded`) comes back `invalidProperties`, measured. The **first** edit or
  exclusion of an occurrence therefore assigns the map, with that occurrence as its sole
  entry. Once the series is overridden anywhere, the first edit of *another* occurrence adds
  its entry whole, as `recurrenceOverrides/<start>`: a `…/<start>/start` pointer into an
  entry that is not there yet is `invalidPatch`, measured, and it was the second occurrence a
  user moved that found it. Only an occurrence that already has an entry is edited through
  `…/<start>/<name>`, the name escaped as one key of the entry (below).
  `calendar_patch::is_overridden` and `has_entry` read that off the base, and the same rule
  already governs `locations`.

  The entry keeps the pointer-keyed names either way: a `recurrenceOverrides` value **is** a
  PatchObject (RFC 8984 §1.4.11), so `locations/<id>/name` inside it addresses the master's
  location exactly as it does at the top level. The same rule binds a pointer inside an entry:
  where the series has no `locations` map, `locations/<id>` inside the entry has nothing to
  address, and Stalwart refuses the override as `invalidProperties`, measured. A first location
  in an entry is the whole map, unless the entry already holds one of its own, which is renamed
  in place (`calendar_patch_location`). An entry that removes the series' locations
  (`locations: null`, or `null` at `locations/<id>`) is given a map of its own too, written as
  below: the series' location is not the occurrence's to rename.

  **Stalwart keeps an entry as a PatchObject against the series**, not expanded. Measured: an
  entry holding `{"locations": {"1": …}}` is stored as `{"locations/1/name": "…"}` once the
  series gains location `1`. So a write into an existing entry addresses the entry's own key,
  escaped (`recurrenceOverrides/<start>/locations~11~1name`): the unescaped
  `…/<start>/locations/1/name` looks for a `locations` map the entry does not have and is an
  `invalidPatch`. The escaped key is accepted in either shape.

  **An edit that writes an occurrence's `locations` itself rewrites its entry whole**: a clear,
  or a map of its own. In a PatchObject `null` removes a key, so
  `recurrenceOverrides/<start>/locations: null` removes a key the entry may not have, and
  Stalwart accepts it with the occurrence's place unchanged, measured. For the occurrence to have
  none, the entry has to hold `"locations": null`. And a map written beside the entry's own
  pointer keys (`locations/<id>: null`) would overlap them, which RFC 8984 forbids. So the edit
  assigns `recurrenceOverrides/<start>`: the entry's other keys copied from the raw, its own
  location keys dropped (`calendar_patch_location::whole_entry`). An entry changed elsewhere
  between the read and this write is replaced, the window `has_entry` already has.

  **A series move writes the map whole** (`calendar_patch_shift`): the keys name each
  occurrence's original slot, a move of the series' start gives the occurrences other slots, and
  a key cannot be renamed through a pointer. Each entry's contents are copied from the preserved
  raw under its new key (`calendar-semantics.md`, `OverrideSurvival`).

  ⚠️ The shape is chosen from the base, so a series that gained its *first* override, or an
  entry for this occurrence, elsewhere between the read and the write loses it. JMAP carries no per-object
  revision to refuse the write on (`WriteGuard::Absent`), so nothing can detect it.
- **There is no JSCalendar version to negotiate. Read the shape, do not ask.** This is the
  durable answer to "which version does this server speak?", and the answer is that the
  question cannot be asked:
  - **The session says nothing.** `urn:ietf:params:jmap:calendars` is an *empty object* in
    the JMAP Session `capabilities`, and its account-level properties
    (`maxCalendarsPerEvent`, `minDateTime`, `maxDateTime`, `maxExpandedQueryDuration`,
    `maxParticipantsPerEvent`, `mayCreateCalendar`) are **byte-identical between
    draft-24 and draft-27**, and again between draft-28 and draft-33 — verified by diffing
    each pair in full. Nothing in the session distinguishes them, by design rather than
    oversight.
  - **The only in-band signal is the object's own `version`** (JSCalendar 2.0 /
    jscalendarbis §3.1.2, value `"2.0"`), and it is a property of *one object*, not of the
    server. Do not branch on it: an object without it is 1.0 (jscalendarbis-22 §3.1.2), so a
    server that stores objects from several sources may hold both. Stalwart's handling has
    *moved with every pin*: v0.16.15 rejected a create carrying it with
    `invalidProperties: ["version"]`; v0.16.21 accepted the create and silently dropped it;
    **v1.0.2** (jmap-calendars-33, which makes the server set it on a create that omits it,
    §5.9) keeps the `"2.0"` a create sends and returns `"version": "2.0"` on *every* event,
    including ones written over CalDAV without it (all observed). Three behaviours in three
    pins is the argument for reading the shape: it survived all three unchanged.
  - **What differs in practice is one spelling**, and it is fallback-shaped rather than
    switch-shaped. A participant's address is `calendarAddress` in 2.0 and `sendTo`
    (a map of *method* → URI; `imip` is the mail one) in 1.0 — and 2.0 **reserves**
    `sendTo`, so no server sets both. `calendar::participant_address` reads 2.0 then falls
    back to 1.0, which needs no version detection and survives the draft moving again. The
    same applies to the event's organizer (`organizerCalendarAddress` in 2.0, `replyTo` in
    1.0), which the projection does not read today — the organizer is a participant with the
    owner role.
  - **A create declares `"version": "2.0"`, and otherwise stays on the intersection.**
    jscalendarbis makes `version` required; Fastmail refuses a create without it
    (`invalidProperties`, `properties: version`) and Stalwart accepts it (v0.16.21 dropped
    it; v1.0.2 keeps and returns it). Everything else `calendar_write` sends (`@type`, `uid`,
    `title`, `start`/`timeZone`/`showWithoutTime`, `duration`, `locations`, the singular
    `recurrenceRule`) is what both servers read back. A write that carries participants is
    where the two versions' spellings part, and *that* is when a version decision has to be
    made, from the shape read back rather than from a capability.
  - **Stalwart is the only JMAP calendar server we can test any of this against in CI.** It
    serves 2.0 shapes (`calendarAddress`, `organizerCalendarAddress`) and its docs cite
    draft-ietf-jmap-calendars + jscalendarbis without pinning a number. **Fastmail serves JMAP
    calendars to an OAuth grant and to nothing else.** Its developer page says calendars are
    CalDAV-only until the specification is finalised, and an **API token** indeed has no
    Calendars scope to grant: its session lists no `urn:ietf:params:jmap:calendars` at all.
    But an OAuth client that asks for `urn:ietf:params:oauth:scope:calendars` (which its
    authorization-server metadata advertises) is granted `urn:ietf:params:jmap:calendars`,
    and the session then carries it, observed 2026-10-11 against a real account: the
    capability object is `{}` at session and account level (none of the draft's optional
    limits), `Calendar/get` returns the draft's rights (`mayReadItems`, `mayWriteAll`,
    `mayWriteOwn`, `mayUpdatePrivate`, `mayRSVP`, `mayReadFreeBusy`, `mayShare`,
    `mayDelete`), and an unfiltered `CalendarEvent/query` returned all 9,808 ids at once
    while the `/get` of them was refused `requestTooLarge` (the paging above). Every event it
    serves carries `"version": "2.0"` and the 2.0 spellings (`organizerCalendarAddress`, the
    singular `recurrenceRule`), and a create without `version` is refused (above); an update
    PatchObject is accepted as it is. So the 1.0 fallback above is still **spec-derived
    (RFC 8984 §4.4.6), not observed**, and Fastmail is a second server to observe shapes on by
    hand, through an OAuth grant, never in CI.
- **Calendar writes (`CalendarEvent/set`).** The three neutral write verbs
  (`providers.md`) fold onto one `CalendarEvent/set` (`crate::calendar_write`):
  `create_event` → a `create` of a JSCalendar object under a fixed creation id, whose
  **server-assigned** id comes back in `created` and is the only place the caller can learn
  it; `patch_event` → an `update` PatchObject; `delete_event` → a `destroy`. The
  `calendar_writes` capability is advertised whenever the account exposes calendars and is
  not `isReadOnly`, exactly as `mail_writes` is.
  - **An answer that does not say what became of the object is unconfirmed**, on every `/set`, and
    not a `notFound` conflict: one naming the object in neither `created`/`notCreated` (nor the
    update and destroy pairs), one that is not JSON or lacks the call, and
    `serverPartialFail` (`JmapError::after_write`). A conflict would send a host to refetch
    and create again, and the first create may exist. `ContactCard/set` follows the same
    rule (`providers.md`).
  - **A meeting create first resolves the organiser's account identity.**
    `ParticipantIdentity/get` supplies the participant id whose `calendarAddress` matches
    `EventDraft::meeting.organiser`. A foreign organiser address is refused. The create sets
    `organizerCalendarAddress` explicitly, then emits the organiser with `owner` and `chair`
    roles and invitees with `required` or `optional` roles from JSCalendar 2.0. New invitees
    start at `needs-action` with `expectReply: true`. The account capability's
    `maxParticipantsPerEvent` limit includes the organiser, so the adapter subtracts that
    one slot before validating the invitee roster.
  - **A roster patch replaces the `participants` map from preserved JSCalendar.** It keeps
    opaque participant ids, response states and unknown fields. Address comparison ignores
    scheme and case. The organiser cannot be removed or edited, and invitees can only be
    changed on the series.
  - **The server does the surgery, so this adapter has no serializer.** JMAP's `update` *is*
    a patch — a JSON-pointer PatchObject (RFC 8620 §5.3) the server merges into the stored
    object. Verified live, not assumed (`tests/live_calendar_write.rs::partial_update_is_merged_by_the_server`):
    an `update` of `title` alone leaves `uid`, `start`, `timeZone`, `duration` and the rest
    untouched. So there is **no JSCalendar serializer and no document patcher here**, and
    none should be added: the "round-trip from raw plus targeted patches" invariant
    (`calendar-semantics.md`) is satisfied by the *server*. This is the mirror image of
    CalDAV, whose `PUT` replaces the whole resource and therefore forces the client to do
    fold-aware content-line surgery over the stored `RawIcal` — which is exactly why
    `patch_event_ical` stays in `provider-caldav` while only the *intent*
    (`EventPatch`/`PatchTarget`) is neutral.
  - **Time model on the way out.** `start` is the wall clock (`LocalDateTime`, no offset)
    and the zone is a separate `timeZone`, so a move rewrites `start` and **never**
    `timeZone` — writing the UTC instant instead would move the event for every reader in
    another zone and re-time the series at the next DST boundary. A form change is
    *rejected*, not converted (`CalendarDateTime::has_same_form`). All-day is
    `showWithoutTime: true` with a null zone; JSCalendar has no end, so an end edit is
    re-derived as a `duration` from the start the event will have.
  - **One occurrence** is `recurrenceOverrides/<original start>/…` (RFC 8984 §4.3.3) — the
    server materializes the override from the series itself, so `PatchTarget::Instance`
    needs none of the start/end CalDAV requires to split a `RECURRENCE-ID` `VEVENT` by hand.
  - **Locations are a map, not a scalar.** JSCalendar `locations` is `Id[Location]`, so
    renaming "the location" patches `locations/<its id>/name` — keeping that location's
    coordinates and any others. The id lives *only* in the preserved `RawJsCalendar`, which
    is what the read path's raw is for on the write side. A **create** has no such id yet, so
    it mints the sole entry at a fixed id (`{"1": {"@type": "Location", "name": …}}`) — the
    same id a later location edit reuses when it finds the event already has one, and the
    entry `parse_locations` reads straight back into the projection. An **edit** that gives
    a location to an event with none assigns that same whole map: the event has no
    `locations` to point into, so `locations/1` is an `invalidPatch` (RFC 8620 §5.3),
    measured on Stalwart.
  - **A destroy of an already-gone event is success**, not a `notFound` error: the desired
    end state holds (the same contract CalDAV gets from treating `404`/`410` as success).
  - **`updated: {id: null}` is an acknowledgement**, and a target the server mentions in
    *neither* the applied nor the failed map is unconfirmed (above), never a silent success.
  - There is **no whole-document write verb**: a JSCalendar object is not a file whose bytes
    the client owns, so `Provider::put_event` stays unimplemented here even though the
    adapter advertises `calendar_writes` — that capability covers the neutral spine, not the
    document escape hatch that exists for CalDAV's iMIP RSVP primitive.
  - **A `/set` returns no object, so the write reconciles through the delta** (issue #65).
    `created` carries an id and `updated` an acknowledgement — never the stored event — so
    the store would otherwise keep the pre-write copy. The facade follows every calendar
    write with `engine_sync::reconcile_calendar_events`, which here is one
    `CalendarEvent/changes` + back-referenced `/get`: exactly the read primitive, one round
    trip. That a server re-delivers **our own** write on that delta (and reports our own
    destroy in `destroyed`, and advances `state` so it is not re-delivered forever) is the
    fix's load-bearing assumption and cannot be tested offline — the fake executor would
    "confirm" any delta at all — so `tests/live_calendar_reconcile.rs` pins it against
    Stalwart. There is no `ETag` chain to refresh here (a `CalendarEvent` has no per-object
    revision), so what the reconcile buys on this transport is simply that the store's copy
    still comes from the **server**.
- **There is no lost-update guard on JMAP calendar writes, and the engine says so.**
  `Capabilities::calendar_write_guard()` returns `WriteGuard::Absent` (CalDAV returns
  `Enforced`), so a host reads the truth **before** it writes rather than inferring optimistic
  concurrency that is not there. Two independent reasons, both established rather than
  assumed:
  1. **A `CalendarEvent` carries no per-object revision.** No `ETag`, no `changeKey` —
     `RevisionTokens` is empty for every JMAP object by construction. There is nothing to
     name *this* event's version with.
  2. **`ifInState` is the wrong instrument, not merely a broken one.** RFC 8620 §5.3 scopes
     it to the account's whole `CalendarEvent` **type state**, not to the object. On a
     *spec-compliant* server, guarding an edit of one event with it means the write is
     rejected because somebody added an **unrelated** meeting since our last sync — a
     spurious failure, not lost-update protection. And its value would have to be the sync
     cursor, which is a property of the sync, not of the event being written.

  Stalwart's handling of `ifInState` **changed under us**, and neither state changes the
  decision. v0.16.11–v0.16.13 parsed it and never compared it (a stale-state `/set` was applied
  and returned a fresh `newState`, where RFC 8620 §5.3 requires a `stateMismatch`; a *malformed*
  state string still `400`s, so it was parsed, just never checked). v0.16.14 fixed it, and the
  harness now pins **v1.2.1**, which still enforces it, so enforcement is what our live runs meet: a stale-but-
  well-formed token is refused with `stateMismatch` and the write does not land. That only
  sharpens reason 2 — the probe's state had moved because of an edit to a *different* property
  of a *different* event, which is precisely the spurious rejection a per-event guard must not
  produce.

  **So we send no `ifInState`**, on either vintage. Instead the absence of the guard is
  *asserted live* (`a_stale_edit_is_not_refused`): a write built on a superseded copy lands, and
  the concurrent edit is silently lost.

  Be precise about what that test can and cannot catch. It drives the **adapter**, which sends
  no precondition, so server-side `ifInState` enforcement can never fail it — and did not: it
  passes unchanged on v0.16.15, v0.16.21, v0.16.24, v1.0.2 and v1.2.1. It is a tripwire for *the writes we
  actually send* losing their ability to clobber, which is what `WriteGuard::Absent` claims;
  it is **not** a tripwire for Stalwart gaining a precondition. A host that must not lose a concurrent edit has to detect it
  above the engine. The one thing that must not happen is a neutral write API that *looks* like
  it gives optimistic concurrency on every provider when here it gives none.

  **Reason 2 is demonstrated, not merely argued** —
  `provider-jmap/tests/live_calendar_precondition.rs` sends `ifInState` over the harness's raw
  JMAP seam (the adapter cannot, by design) and shows the real server refusing a write to an
  event **nobody touched**, with `stateMismatch`, because a *different* property of a
  *different* event changed. That is the spurious rejection, against a server implementing
  §5.3 correctly. Two details worth carrying: the refusal is a **top-level method error**, not
  a per-object `notUpdated`, so one unrelated change loses every write in a batched `/set`;
  and a *malformed* token is a `400 notRequest` instead, so "a bad token fails" is **not**
  evidence of enforcement — check *which* error you got before concluding anything.
- **Scheduling is opt-in, and omitting the flag fails silently.** `sendSchedulingMessages`
  (draft-ietf-jmap-calendars §5.9, `CalendarEvent/set`, default **`false`**) is what makes the server derive the
  iTIP message from a `/set`. A request without it is stored and notifies **nobody**: the
  organizer is never told an invitation was answered, and an attendee keeps a meeting the
  organizer cancelled. Nothing in the response distinguishes that from success.

  Meeting creation was written against draft-ietf-jmap-calendars-28 and
  draft-ietf-calext-jscalendarbis-19; the harness's Stalwart v1.0.2 implements -33 and -22,
  and nothing the adapter sends or reads changed between them (diffed in full when the pin
  moved: the capability URIs, `sendSchedulingMessages`, `calendarAddress` and
  `organizerCalendarAddress` are untouched). Stalwart 0.16.15 did not infer
  `organizerCalendarAddress` when participants are supplied, although the JMAP Calendars
  draft requires the server to do so (§5.9); v1.0.2 does (observed: a create naming an owner
  participant comes back with it set). The adapter still sends it explicitly — permitted,
  and what a server that does not infer it needs to deliver the invitation. The live suite
  locks that behaviour.

  The adapter sends it on all four verbs. The RSVP carries the caller's choice
  (`EventRsvp::notify_organizer`); create/patch/destroy send `true` unconditionally
  (`calendar_write::SCHEDULE`), because the neutral write verbs carry no notify control for a
  caller to state and the transports that do schedule — CalDAV's RFC 6638 auto-schedule, and
  Graph — do it unconditionally, so the engine's answer to "does a calendar write reach its
  participants?" does not depend on which transport is underneath.

  This is also why JMAP is the **one** server-scheduled-looking transport that advertises
  `RsvpControls::suppress_notification: true`: the notification is a field of the request
  here, not something the server does on its own. It read `false` until #102 — which was not
  a judgement about JMAP but a description of an adapter that never sent the argument at all,
  and so advertised that it could not suppress the reply while in fact suppressing every one.

  **The trap this came out of is worth more than the fix.** The live suite asserted the
  organizer was never told, and blamed Stalwart, for months — because it only ever sent the
  one request shape the adapter builds, and the CalDAV control arm "worked" (auto-schedule,
  no equivalent opt-in, never comparable). A live server does not rescue you from the
  `AGENTS.md` fake-request-shape trap if you only send one shape. Both directions are now
  pinned (`tests/live_calendar_scheduling.rs`), and each was verified to fail with the flag
  removed.

  **Asking for scheduling is no longer free (v0.16.21).** Stalwart used to ignore
  `sendSchedulingMessages` on an account that could not act on it and store the change
  anyway. From v0.16.21 it resolves the request first, and three outcomes fail the whole
  `/set` entry with a `forbidden` `SetError` carrying a description: iTIP disabled
  server-wide, the account having **no calendar address**, and the account lacking the
  `CalendarSchedulingSend` permission. (A fourth, the event lying in the past, is only
  logged — a past event still writes.) Read from the upstream commit `1e493560`, not
  measured here: the harness accounts can schedule, which is why the whole gated suite
  passes unchanged on both pins.

  This reaches the engine because create/patch/destroy send `true` **unconditionally**, so
  on such an account *every* calendar write now fails — including one to an event with no
  participants, where scheduling was never relevant. `forbidden` maps to `Permanent`, so a
  host sees an unretryable failure and no way forward. The engine also advertises
  `with_calendar_scheduling()` for any writable calendar account, which on that account is
  now wrong. Neither is a harness problem and neither is fixed by this pin; the shape of a
  fix has to be provider-neutral (CalDAV discovers the same fact from `OPTIONS`, per #107),
  so it is tracked separately rather than patched into the JMAP adapter.

## Shared accounts: the session's `accounts` map, asked what each holds

Offered through the neutral `SharedAccounts` seam (`providers.md`). A JMAP provider serves mail,
calendars and contacts, so it reports all three domains, each only where the store answers for it.

RFC 8620 §1.6.2's `accounts` map lists **every** account the credential can reach, the user's
own marked `isPersonal: true`; the rest are stores shared with it (`crate::shared`,
`crate::session_accounts`). On a server implementing JMAP Sharing (RFC 9670) the map holds
the shares the user has **subscribed** to, so a share appears there once accepted.

- **The map says which stores, not what is in them.** Each account lists its domains in
  `accountCapabilities`, and Stalwart v1.0.2 lists mail *and* calendars on every shared
  account, whatever was shared: bob's INBOX-only share refuses `Calendar/get`, dave's
  share of a calendar and an address book refuses `Mailbox/get`, both `accountNotSupportedByMethod` (STALWART-1,
  pinned in `smoke_shared_stores.rs`). So `list_shared_accounts()` **asks**: one request
  carrying a `Mailbox/get`, a `Calendar/get` and an `AddressBook/get` with `ids: []` per shared account, for each
  domain the server serves and the account claims, split only past `maxCallsInRequest`.
  `accountNotSupportedByMethod`, `accountNotFound` or `forbidden` means the domain is not there
  for this credential; any other method error fails the listing, because a server fault is not
  an empty store. Stores keep the order the session lists them in. Enumeration
  used to cost nothing (the map arrives with the session); it now costs that request.
- **What is listed:** accounts with `isPersonal: false` that answer for at least one domain,
  each with `domains` naming those that answered. The user's own is left out (a host already
  holds it). The handle is the account id; the account `name` ("usually the primary email
  address") is offered as the address only when it has an address's shape. `Enumerable` is
  advertised whenever the server serves mail, calendars or contacts and an `accounts` map, whatever the
  client is bound to. Resolving an address reads this list (the trait's default), so it costs
  the same request.
- **Binding is `JmapConfig::with_shared_account(handle)`.** Every domain the bound account
  exposes in its own `accountCapabilities` is then addressed at it — mail, submission,
  calendars, contacts — and a domain it does not expose is simply not advertised, with an
  accessor error that names the reason. The handle is checked at connect, so a withdrawn or
  foreign one fails `connect` rather than every call after it.
- **A bound store's calendar user is its owner.** `ParticipantIdentity/get` answers with the
  **user's** identities on any account: on the group's and on dave's it returns alice and the
  group, never dave (pinned live). So a bound client keeps the identities whose address is the
  account's `name`: the group's address in the group store; **none** in dave's read-only share,
  where alice cannot schedule as dave, which reads `NotEnabled`; and `Unknown` where the name is
  no address, or where the answer was partial (`Including`) and so cannot rule the owner out
  (`participant_identity::for_store`). A meeting created in the group calendar is
  organised as the group and scheduled by the server: the attendee's copy names
  `organizerCalendarAddress: mailto:support@…` (`live_shared_calendars.rs`).
- **A calendar's rights are its `myRights`.** `Calendar.myRights` becomes `Calendar::access`
  (`crate::calendar_rights`), the way a mailbox's becomes `Mailbox::access`: a missing right is
  withheld and a missing object is `owner()`. `may_write` is `mayWriteAll` alone — `mayWriteOwn`
  covers only the user's own events. Before `NORMALIZER_VERSION` 15 no JMAP calendar's rights
  were read, so dave's read-only calendar claimed it could be written. A shared calendar also
  arrives `isSubscribed: false`, read into `Calendar::is_subscribed`, which no host reads yet.
  `isVisible` (JMAP Calendars; Stalwart returns it unasked since v0.16.21) is read
  into `Calendar::is_visible` (`Option<bool>`), apart from `isSubscribed`: a calendar can be subscribed and hidden.
- **A calendar's provenance** (`Calendar::provenance`, `calendar-semantics.md`, "Calendar
  provenance") is shared when the client is bound to an account with `isPersonal: false`, else
  the credential's own. `isSubscribed` says whether the user shows the calendar, not where it
  came from (the own default calendar arrives `false` on Stalwart), so it is not read for this;
  JMAP Calendars has no feed, so `subscribed` and `generated` are never answered.
- **Binding is unchanged by calendars**, and a host dials only the domains `domains` names: the
  bound client's capabilities still come from the overclaiming `accountCapabilities`, so a
  client bound to dave's account advertises mail it will be refused.
- **Rights come from each `Mailbox.myRights`; the account flag cannot answer.** The flag is
  what gates `mail_writes` (as RFC 8620 defines it), and on Stalwart it is coarser than the
  folders. v0.16 reported `isReadOnly: false` for the account bob shares read-only, whose one
  INBOX grants `mayReadItems` alone. v1.0.2 reports `true` for it — so `mail_writes` is no
  longer advertised there — but `false` for a share mixing a writable and a read-only folder
  (observed by hand), so the *folder* is still the only place a per-folder answer lives
  (`modeling.md`). Both directions of the flag are pinned live (`smoke.rs`, `live_shared.rs`).
- **Each account carries its own `accountCapabilities`, and on Stalwart v1 they differ.**
  v0.16 gave every account the same set, shares included, so the per-account narrowing was a
  no-op against it. v1.0.2 drops `submission`, `sieve`, `vacationresponse`, `quota` and
  `emailpush` from the read-only share (the group share keeps them all), so a client bound to
  it advertises no send — exercised offline from the captured session
  (`session_shared_accounts.json`) and live.
- **Sending from a group mailbox works through its own account.** Bound to it, `Identity/get`
  answers the group's one identity and the message leaves as the group (live: the copy bob
  receives is `From: support@`). A share granted read-only offers no send at all on v1.0.2:
  its `accountCapabilities` list no `submission`, so the adapter does not advertise one. On
  v0.16 they did, and `Identity/get` there answered `forbidden`, so a send failed
  `Permanent` — a capability names the door, not that it opens, and a server that lists
  `submission` for an account it will not send from still gets that answer.

## Known limitations (documented, not bugs)

- **JMAP cannot send an iMIP scheduling message, and the adapter refuses rather than
  trying** (issue #105). `Capabilities::scheduling_submission` is `false` here and `true`
  on the three transports that submit assembled RFC 5322 bytes.

  RFC 6047 §2.4 requires a `method=` parameter on the part's `Content-Type`, and §2.4
  note 2 says a `text/calendar` part *without* one is not an iMIP body part at all — it
  arrives as a calendar file the organizer's client never processes. An `EmailBodyPart`'s
  `type` is a media type **without parameters**, so it cannot carry it. RFC 8621 §4.1.3's
  raw `header:Content-Type` looks like the way round, and §4.6 explicitly permits
  `Content-*` fields on a body part (forbidding them only on the `Email`).

  Driven against Stalwart, all three shapes fail, and **all three send successfully** —
  which is why this is a refusal and not a best-effort:

  | `EmailBodyPart` shape | what the server stores |
  | --- | --- |
  | `header:Content-Type` alone | **two** `Content-Type` fields — ours, then a generated `text/plain`. A parser taking the last instance sees plain text. |
  | `type` + `header:Content-Type` | two again — ours, then a generated `text/calendar` with no `method=`. Also breaks §4.6's "MUST NOT be two properties that represent the same header field". |
  | `type` alone | one clean field, and no `method=` anywhere. |

  Pinned in `tests/live_imip.rs`, which issues the three shapes over **raw JMAP**
  (`Harness::jmap_post`) precisely because the adapter has no code path that builds them —
  and which asks for `header:Content-Type:all`, the array form, because the singular form
  returns only the last instance and would hide the duplicate entirely.

  This is a **server** limitation, not necessarily a protocol one: a JMAP server that
  emitted only the client's field would work. But Stalwart is the only JMAP mail server
  this repo can drive (see the Fastmail note above), so shipping a path that is malformed
  on the only server we can verify is worse than refusing. If that test ever goes red
  because a server behaves better, the refusal should be lifted.

- **Raw MIME is fetched on demand, not synced.** Sync ships Tier-1 metadata only;
  the raw RFC 5322 source is downloaded lazily via the `blobId` when a host opens a
  message (`fetch_message_source`, above) and cached by the store thereafter.
  Eager/durable raw-MIME storage *at sync time* is still a later store sub-step.
  Calendar raw (`RawJsCalendar`) *is* preserved (it is a serde field on the object).
- **JMAP calendar writes have no lost-update guard.** See the calendar-writes section
  above: the transport cannot refuse a stale edit, so last-writer-wins is the real
  semantics. This is reported honestly (`WriteGuard::Absent`) rather than papered over,
  and it is a *documented property of the transport*, not a defect in the adapter.
- **A `participationComment` is not carried.** The RSVP itself ships (see **Scheduling is
  opt-in** above), but RFC 8984's `participationComment` is advertised as absent
  (`RsvpControls::comment: false`) and a caller that supplies one is refused: no server we
  run is known to relay it into the `REPLY`, and a note that may go nowhere is worse than one
  never offered. Verify against a server before promising it.
- **Calendar events are not streamed**: only email has a streaming primitive
  (`stream_email`). Events, contacts and mailboxes sync whole through `fetch_scope`
  (walked in pages, delivered as one `ScopeSync`); an event stream would be a
  `MemberPass` over `CalendarEvent` with its own sort.
- **JSCalendar verbatim order.** The preserved payload is re-serialized from the
  parsed value, so object key order may normalize; all data survives.

## Testing

- **Offline (always green, no Docker):** secret-free JMAP transcripts captured
  from the harness drive the normalizers; a **fake `Executor`** replays full
  response documents to exercise the snapshot/delta/back-reference/resync
  orchestration, plus **multi-page snapshot and delta chains** (token continuation,
  short-page termination when the server omits `total`), the **`Email/set` mail-write
  flow** (keyword patch / `mailboxIds` move / `destroy`, each with its `SetError`
  classification), and the **blob-upload attachment path** (the fake serves `blobId`s
  and records the upload URL/type/bytes).
  - **The fake records the requests it was sent** (`FakeExecutor::requests`/`sole_call`).
    It replies with canned bytes *whatever* it receives, so on its own it cannot catch a
    wrong request **shape** — a `CalendarEvent/set` with a bad JSON pointer or a malformed
    JSCalendar object would sail through (`AGENTS.md`). Recording the exact
    `{using, methodCalls}` envelope closes that gap for shape, and the
    `CalendarEvent/set` tests (`calendar_write_tests.rs`) assert the produced JSON
    *literally* — the create's object, the update's pointers, the
    `recurrenceOverrides/<start>/…` prefix, the `null`-removes-a-property patch. What
    offline still cannot prove is that a real server **accepts** it; that is the live suite,
    and it is not optional for a write.
  - **A test can say which requests to expect** (`FakeExecutor::expecting`): each request's
    `(method, arguments)` calls, in order, compared as sent, so a wrong method, argument,
    back-reference or batching fails where it is sent (`free_busy_tests.rs`). The fake also
    fails a `Principal/` call whose capability is not in `using`, as a server answers
    `unknownMethod`.
  The **multipart body-structure** assembly is
  unit-tested directly (`submit_body`), and the **EventSource watcher** is driven over
  a **scripted `ChunkSource`** — SSE frame parsing (split chunks, CRLF, comments,
  multi-`data`), `StateChange` classification, watched-type filtering, and the
  `Changed`/`KeepAlive`/closed-stream event loop — all offline. A **blocking mock HTTP
  server** exercises the real transport, session discovery, and `execute`. In
  `engine-sync`, a store-probing fake proves each streamed chunk is committed and
  host-visible before the next is fetched, a recording `SyncObserver` checks the
  `fetched`/`total` sequence and the upserted rows, and a lease-stealer proves a
  mid-stream `StaleLease` restarts safely (the checkpointed/held cursor makes it
  idempotent). A panic-resistance test
  feeds adversarial JSON through every parser (the `fuzz/` cargo-fuzz counterpart).
- **Live (gated on `STALWART_HTTP_ADDR`, skips otherwise):** `provider-jmap`'s
  `tests/live_provider.rs` (session/mail/calendar/submit, **`edit_mail` flag→move→
  delete on a throwaway message**, **attachment submission** verified through the
  synced-back raw source, and an **EventSource watch** that opens the stream, causes a
  change on a second connection, and asserts a `Changed` arrives) and
  `tests/live_sync.rs` (the full loop through a real `SqliteStore`, asserting the seed
  invariants + search + occurrence expansion, **plus a streamed mail sync** that pages
  the seed three at a time and checks incremental progress). The write tests operate
  on throwaway messages they clean up, so the shared seed the read tests assert on
  stays pristine. Reuses `crates/stalwart-harness`. The `stalwart` CI job runs them;
  all live files are excluded from the offline coverage metric, like the harness probes.
- **Live calendar writes** (`tests/live_calendar_write.rs`) mirror the CalDAV write suite,
  and two of the four carry the load:
  - `partial_update_is_merged_by_the_server` — the **premise of the adapter**. If the server
    replaced instead of merging, retitling an event would silently wipe its zone, duration
    and recurrence, and *no offline test could see it*, because on this transport we hold no
    document to compare against.
  - `a_stale_edit_is_not_refused` — asserts the **absence** of the lost-update guard, so
    `WriteGuard::Absent` is a measured fact rather than a claim. **If this test ever fails,
    that is good news and a required change**: the server started refusing stale writes, and
    `session.rs` must stop advertising `Absent`.
  - `round_trip` (create → patch → destroy, plus the idempotent re-destroy) and
    `recurrence_override_edit` (is a `recurrenceOverrides/<start>/…` pointer accepted?) cover
    the wire shapes, and `live_calendar_overrides.rs` the entry a second occurrence adds
    beside the first. The recurrence test edits the **seeded** series — the only recurring
    event available, and restores it before returning, so the seed the read tests assert on
    is left exactly as found.
- **Fuzzing:** `fuzz/` is a separate cargo-fuzz workspace (`cargo +nightly fuzz
  run jmap_parse`) driving `provider_jmap::fuzz_parse` (behind the `fuzzing`
  feature) over the JSON parse + normalize pipeline.

## JMAP Contacts

RFC 9610's `urn:ietf:params:jmap:contacts` capability supplies a separate primary
account. `AddressBook/get|changes` maps onto a container scope and
`ContactCard/query|get|changes` onto a member scope (paged like `CalendarEvent`, since
an address book can hold more cards than one `/get` may carry), preserving non-empty
multi-address-book membership,
JSContact property-map ids, group cards, rights, extensions, and raw JSContact.

`ContactCard/set` implements create/update/destroy. Update is the server's
PatchObject and does not rebuild the stored document. There is no enforceable
per-object revision guard, so contact writes advertise `WriteGuard::Absent`; an
account-wide `ifInState` is not presented as lost-update protection.
Blob-backed media is fetched through the session download template on demand.
For host-facing writes, connect a source adapter per discovered book and
call `JmapProvider::with_contact_address_book` with that opaque id. Until it is
called the adapter advertises **no** destination at all: there is no well-known
default book, and inventing one (the constructor once used the literal
`default`) let a host's create-validation pass and pushed the failure onto the
wire. Programmatic cards and normalized patch values are encoded back to
JSContact names and property-map metadata. A raw-backed create contributes only
what the engine does not model — vendor `x-` extensions, newer JSContact
properties — while every modelled property, including one the host emptied, is
re-derived from the card; returning raw verbatim shipped the pre-edit values of
any card a host cloned and modified.

## Reporting a message (junk / not junk / phishing)

`Email/set`, in `crate::report`. JMAP has no report action — the report *is* the
IANA-registered keyword (`$junk`, `$notjunk`, `$phishing`; RFC 8621 §4.1.1, RFC 9979).

- **Both halves ride one `Email/set`.** The keyword patch and the `mailboxIds` replacement
  that files the message travel in the same PatchObject, so a report and its move cannot
  land half-applied and cost one round-trip. Verified against Stalwart, which applied both.
  Stalwart before v0.16.24 mishandles exactly this shape when the `mailboxIds` it names is
  the message's current membership: the update succeeds and the message's IMAP UID becomes
  0, so IMAP clients on the same mailbox can no longer address it (reproduced on v0.16.22,
  fixed in v0.16.24). That happens when a host reports a message already in the
  destination, such as a junk report from a search result that sits in Junk. The adapter
  does not work around it: it cannot see the current membership without a fetch, and the
  defect is the server's.
- **The contradicting keyword is cleared in the same patch**, and "not junk" clears **both**
  accusations (`$junk` *and* `$phishing`): the user is vouching for the message, and leaving
  the stronger claim standing against it would be wrong. Leaving a message asserting it is
  both junk and not-junk would also make which one a classifier believes an accident.
- **The evidence is `Convention`, and that is not pessimism.** RFC 8621's "clients SHOULD set
  `$junk` … to help train automated spam-detection systems" is addressed to *clients*; no
  capability advertises whether the server trains, and a server that ignored the keyword
  would answer identically. Stalwart stores and returns all three (verified); what it does
  with them is not observable from a client. This is the same shape as `calendar_scheduling`
  — there is nothing to detect, so the capability says so rather than implying success.
