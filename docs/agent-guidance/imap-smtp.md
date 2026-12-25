# IMAP/SMTP Client Guidance

This document is authoritative for the **IMAP (RFC 9051 / RFC 3501, negotiated) read/sync + SMTP
(RFC 5321) submission provider** — the mail half of build-order step 5
(`north-star.md`). It covers the `provider-imap` crate and the IMAP/SMTP
specifics it implements against the Stalwart fixture. Read it before touching
`provider-imap` (and the submission paths in `engine-provider`/`engine-sync`),
alongside `providers.md` (the Provider Contract), `store-and-sync.md` (the
apply/lease model and `SyncScope`), `jmap.md` (the precedent it mirrors), and
`stalwart-harness.md` (the fixture).

CalDAV/CardDAV is the **other** step-5 slice and is not covered here; `caldav.md`
is authoritative for the `provider-caldav` calendar client.

## The crate

- **`provider-imap`** — a hand-rolled minimal IMAP + SMTP client over a **generic
  async stream**, implementing `engine_provider::Provider`. No third-party
  IMAP/SMTP library: the SMTP per-recipient and post-`DATA` invariants stay under
  our control, and the whole protocol is offline-testable by replaying captured
  transcripts through an in-memory stream (mirroring `provider-jmap`'s `Executor`
  seam and the harness probe). TLS is pure-Rust `tokio-rustls`, with the host
  injecting trust policy — the library bakes in no root store, so mobile hosts and
  the self-signed fixture each supply their own. The injected `TlsConnector` is
  built from the shared `engine_tls::TlsClientConfig::connector()` (`tls.md`).
  Because it drives rustls directly, this is the **only** adapter that can report a
  negotiated `ConnectionInfo::tls_version` (`tls_info.rs`, captured in
  `connect_session`); it describes the IMAP session, not the per-send SMTP dial. For
  the same reason it is the only one to emit `ConnectStep::TlsEstablished` on the
  connect-observer seam (`providers.md`), followed by `ConnectStep::Authenticated` once
  the credential is accepted — and nothing else: IMAP dials a known address and runs no
  discovery, so it has no `Redirected`/`Discovered` step. Both are emitted from
  `finish_session`, the stream-generic half of the dial, so the offline suite asserts the
  exact sequence over a `MockStream`. A rejected credential emits no `Authenticated`. The
  observer rides on `ImapConfig` (`config.rs`), so an `ImapWatcher`'s dedicated
  connection — which shares `connect_session` — is observed too.
- **What a refusal answered** is `ProviderError::cause()`: status and response code (SMTP: reply and enhanced code), never the server's text (`providers.md`, "What a refusal answered").
- **A refused `LOGIN` is not always a bad credential.** `NO` is `ImapError::Auth`
  (`FailureClass::Authentication`), except a `NO` whose text opens with `[LIMIT]`
  (RFC 5530), which is `ImapError::RateLimited` (`FailureClass::RateLimited`): the server
  is refusing sessions for the account and never judged the password. A host that read it
  as `Authentication` would ask the user to sign in again, which cannot help. Observed
  live as `NO [LIMIT] LOGIN Rate limit hit.` on a session opened seconds after five
  others had authenticated with the same credential. The rule is scoped to `LOGIN`:
  RFC 5530's `LIMIT` is any implementation limit, so on `STORE` it can mean too many
  keywords, which is `InvalidState` like any other lasting `NO`. A temporary code (next
  item) did not judge the credential either, and stays the `Retryable` `NO` it is: RFC 5530
  §3's own example of `UNAVAILABLE` is a `LOGIN` refused while the directory that checks
  passwords is down. An `AUTHENTICATE` carrying a token
  is classified the same way, since it is the other way into a session. SMTP `AUTH`, with a
  password or a token, follows the same rule in its own terms: a 4xx is "try again later"
  (RFC 5321 §4.2.1), so it is `RateLimited` too, except RFC 4954's `432` (a password
  transition is needed), which only the user can resolve and stays `Authentication`. Of the
  `5xx` answers only `535` judged the credential (`ImapError::Auth`); `504`, `530`, `534`, `538`
  and `432` are `ImapError::AuthUnsupported`, the same `Authentication` class, which asks the
  credential source for no replacement ("Authentication", below). Nothing in the adapter waits either
  out; the class is the host's cue to back off (`http-throttling.md` covers the HTTP
  adapters, where the engine does the waiting).
- **A refused command is classed by its response code.** A tagged `NO` is `ImapError::No`
  whatever it carries, so every site that tolerates a refusal (an `ENABLE`, a `STATUS`
  probe, `NAMESPACE`) keeps tolerating it. Its class is read from the code RFC 5530 puts at
  the start of the text (`error::opens_with_temporary_code`): `[UNAVAILABLE]`, `[INUSE]`
  and `[SERVERBUG]` say the refusal is temporary, so they are `Retryable`; any other code,
  and none, is `InvalidState`. A `NO` took no effect, so a write the outbox parks on
  `Retryable` and repeats after its backoff cannot apply twice. Without this a host cannot
  tell a server that is briefly short of something from a lasting answer such as a folder
  hidden from IMAP, and has to guess with waits of its own. Proof:
  `transport_refusal_tests.rs`.
- Layers: `dial` (the connect sequence itself: TCP, TLS, authenticate, negotiate; behind
  `ImapAccount::connect` and every connection the account's pool opens after it),
  `credentials`/`sasl` (a password or an OAuth 2.0 access token, and the two SASL
  mechanisms that carry a token — see **Authentication** below),
  `probe` (what a server accepts, read *before* there is a credential to present),
  `transport_auth`/`smtp_auth` (the `AUTHENTICATE`/`AUTH` exchanges those drive),
  `transport` (connect + the tagged line protocol: `LOGIN`/`CAPABILITY`/
  `ENABLE`/`SELECT [(CONDSTORE)]`/`UID FETCH [(CHANGEDSINCE … VANISHED)]`/`LIST`/
  literal handling), `transport_select` (which folder is open, and what the open said of it),
  `transport_uid_search` (`UID SEARCH`, refusing an answer that is not whole), `transport_search`
  (a window or band by date) with `transport_dates` (the same from each message's own date),
  `transport_write` (every command that changes mail or folders but `APPEND`,
  which is `transport_append`'s), `transport_starttls` (the plaintext `STARTTLS`
  preamble + the raw-socket unwrap and greeting-less `resume` for the upgrade — see
  **STARTTLS** below), `parse` (pure response parsers,
  panic-resistant on hostile input), `parse_search` (a search result, and whether it was all
  read), `message_limit` (how a server says it cut an answer), `mail` (normalize rows → `Message`/`Mailbox`),
  `cursor` (the per-mailbox `SyncState` — `UIDVALIDITY`/`UIDNEXT` plus an optional
  QRESYNC `HIGHESTMODSEQ`), `stream` (a pass: whether the cursor can be continued, and the backfill
  when it cannot), `stream_groups` (the parts a backfill reads), `sync` (a delta: `qresync`, flag
  changes and expunges via `CHANGEDSINCE`/`VANISHED`, or `resync`, every flag and key), `unanswered`
  (messages the server holds and gave no content of), `idle`/`watch` (the `IDLE` push primitives +
  the `ImapWatcher`), `smtp` (the submission *conversation*; the RFC 5322/MIME
  message assembly it feeds to `DATA` is the shared `engine-rfc5322` crate — see
  **SMTP submission**), `smtp_stream` (its framing: reading a reply, writing a command
  or the message), `deadline` (how IMAP and SMTP apply the shared bounds on a silent
  server, `deadlines.md`), `pool` + `account` (the per-account connection budget — see
  **Connections** below), `provider` (the `Provider` impl), `feed` (the bound folder as a feed whose
  passes end explicitly, below), `gmail` + `gmail_read` +
  `parse_gmail` (Gmail's mail as one store, below).

## How IMAP differs from JMAP (the shape)

- **Email scope is per mailbox.** JMAP has one account-global `Email` scope; IMAP
  state is per folder (`UIDVALIDITY`/`UIDNEXT`). So an `ImapProvider` is **bound to
  a single mailbox** for email: `email_scope` names that mailbox
  (`SyncScope::ImapMailbox{account, mailbox}`), and `stream_email` streams a
  resumable UID `FETCH` over it (a cold backfill row by row, or a delta, below). The folder list
  syncs under the new per-account
  `SyncScope::ImapMailboxList{account}` (a container scope, applied before the
  email it parents — `store-and-sync.md` referential apply order). The cross-folder
  fan-out (enumerate folders, drive each) is the later orchestrator's job.
- **Identity is synthesized**: a mail object's key is `(mailbox, UIDVALIDITY, UID)`
  encoded `imap:v{validity}:u{uid}@{mailbox}` (injective — the numeric components
  are delimited). An IMAP **copy in another folder is a distinct object** with a
  single membership — the contrast to JMAP, where the same copy is one object with
  two `mailboxIds`. `Message-ID` is a hint, never identity.
- **A UIDVALIDITY reset is a first sync.** When the server renumbers the UID space,
  every prior key is invalid; the next pass backfills the folder afresh, checkpointed like any
  backfill, and tombstones the stale rows, the IMAP analogue of JMAP `cannotCalculateChanges`.

## Connections: one budget per account

- **A host connects an account, then binds folders.** `ImapAccount::connect(&config,
  connector)` dials once — proving the credentials and reading the capabilities every
  folder's `ConnectionInfo` reports — and keeps that connection in the account's pool.
  `ImapAccount::provider(mailbox)` dials nothing; `ImapAccount::watch(mailbox, keepalive)`
  spends one connection for as long as the watcher lives. There is deliberately no
  per-folder connect any more: the old `ImapProvider::connect` / `ImapWatcher::connect`
  each dialled a socket they held for their whole lifetime, so an account's socket count
  was a property of the *type* — one per bound folder, idle or not, all re-dialled in one
  burst on every network drop (measured: 107 connections in four hours on one Android
  device). Two `ImapAccount`s for one account are two budgets; build one. A mail store shared
  with that login is a view of it (`ImapAccount::with_shared_account`, under "Shared
  mailboxes"), not a second account.
- **Why the engine must bound it, not the server.** IMAP has no way to learn a server's
  connection limit, and only some servers say when it was hit: RFC 5530 has no "too many
  connections" code. Yahoo answers with `NO [LIMIT]` at `LOGIN` (`RateLimited`, above);
  Dovecot's `mail_max_userip_connections` (default 10) refuses at `LOGIN` with
  `AUTHENTICATIONFAILED`, which reads as a *wrong password*, and a client that believes it
  tells the user their sign-in expired. Either way the account does not connect, so the
  only defence is never to need the limit. The budget is `pool::DEFAULT_MAX_CONNECTIONS` = 5 (Thunderbird
  desktop's `max_cached_connections`), not host-configurable until a host needs it.
- **Budget arithmetic: sockets, not borrows.** Workers (sync, writes, fetches, filing)
  borrow a connection per call — a streamed pass for as long as the stream lives — and
  wait when the budget is spent. A watch takes one out for good (a connection in `IDLE`
  can only send `DONE`), and `reserve_watch` refuses the one that would leave no worker:
  a budget spent on push is an account that can never sync. The refusal is
  `InvalidState` (poll instead), and `ImapAccount::watch_headroom` lets a host warn
  before offering the choice. A parked connection holds no permit, so the pool dials
  only with nothing parked, and a watch reuses a parked connection rather than dialling
  beside it — otherwise `parked + borrowed + watches` exceeds the ceiling.
- **A dropped command closes its connection.** A future dropped between a command and its tagged
  completion, or inside a line, leaves a reply the next borrower would take for its own. Every
  command marks its connection from its first byte to its completion (`Connection::mid_exchange`),
  and `ImapPool::park` closes a marked one, at the cost of one dial. A streamed fetch dropped
  between two rows is the exception: nothing of it is lost, so its connection is parked and the
  next command reads the rest to the abandoned tag (`pending_tag`). Three cases of it still
  close: a drop inside a row, a line that is neither a row nor the fetch's own completion, and
  whole bodies still asked for (`fetch_batch`, `GmailMail::sources`). Up to 24 messages can be
  left in the first and 49 in the second, usually dearer to read than a dial. The size of what is
  left is not known, so one small body, or a completion that only says the rest were expunged,
  closes the connection too. `Connection::completion` recognises a command's end and clears the
  mark, so a new command waits for its end there; `myrights`, whose tags complete in any order,
  clears it itself. Offline: `pool_cancel_tests.rs`, and `pool_reuse_tests.rs` for each way of
  sending a command, whose connection the next borrower must get.
- **When a connection is proved alive.** A parked connection is checked with `NOOP`
  before reuse once it has rested `pool::VALIDATE_AFTER_REST` (30 s, on the **wall**
  clock — Linux's monotonic clock stops during suspend, so a laptop that slept an hour
  would look like it rested a second). Younger ones are handed out unchecked, because a
  sync pass's back-to-back calls would otherwise each pay a round trip. The two ways a
  young connection can still be dead are closed elsewhere: **any call that fails does not
  park its connection** (`PooledConnection::settle` — a `NO` leaves a usable session, a
  dropped socket or desynchronised reply does not, and telling them apart at every call
  site is more fragile than one extra dial after a rare refusal), and
  `ImapAccount::invalidate` drops every resting connection for a host that has seen the
  network change. **A folder pass or band does tell them apart** (`PooledConnection::end_failed`):
  one that ended in a `NO` or `BAD` read to its completion parks its connection, because a server
  that refuses folder after folder (`[INUSE]`, a throttle, a folder that is gone) would otherwise
  be asked for a login after each; any other failure closes it. Either way that happens before the
  error is yielded, so a caller that stops there hands on nothing unusable. A stream dropped at an
  item parks its connection, with the exceptions above.
- **A dial refused beside working connections waits, and lowers the ceiling.** Five is our
  number, and the server's limit is shared with every other client of the user's. A caller
  whose dial fails while another *worker* holds a connection waits for one to come back
  rather than failing; it fails only once no worker is left. When the server *answered*
  (`LOGIN` `NO`, with or without a code, `BYE` at the greeting) the ceiling also drops by
  that connection, since a `NO` to a credential other sessions are logged in with right now
  is a session limit, not a verdict on the credential; `ImapAccount::invalidate` restores it,
  a new network being a new address. An unanswered dial (the network) lowers nothing.
  A refused **token** first gets its one renewal (**Authentication** below), so an expired
  token that a fresh one replaces never reaches the pool as a refusal; only a fresh token
  refused as well does, and that is the session limit again. Proof: `pool_refusal_tests.rs`,
  `dial_renewal_tests.rs`.
- **The pool re-dials on its own.** A provider holds no socket, so a dead one is replaced
  on the next call rather than failing every call until the host rebuilds the provider.
  Every pool dial reports through the config's connect observer, so a host still sees
  each socket the account opens. SMTP is outside the budget: it dials per send and closes.
- **Proof.** `pool_tests.rs`/`account_tests.rs` count dials over scripted streams. The live
  bound is `tests/live_imap_pool.rs`: twelve folders syncing at once beside a held watch
  log in at most five times against Stalwart. It is an absence claim, so it carries a
  control arm (an account per folder must log in twelve times) and was proved red by
  lifting the ceiling (13 logins).

## IMAP specifics implemented

- **Cursor.** The cursor is `(UIDVALIDITY, UIDNEXT)` encoded
  `v{validity};n{next};g{version}`, with an optional `HIGHESTMODSEQ` appended as
  `;m{modseq}` whenever `SELECT` reported one, `;r` when the pass that wrote it left the
  folder reconciled (see the reconciling delta below), and an optional `;b{low}`
  **backfill watermark** (the lowest UID a still-descending cold backfill has
  committed — see the next bullet) while one is in flight; a foreign/garbage cursor
  decodes to "no cursor" → backfill. **`;g` is the sync's version**
  (`cursor::CURSOR_VERSION`, now 2), and an older one is read in one of two ways:
  - **Version 1 keeps its position and loses its `;r`** ("A cursor of version 1", below).
  - **One without `;g` is read as no cursor**, so its folder is synced afresh once. To have that of
    version 1 too, raise `CONTINUED_VERSION`: when a sync fix leaves stored mail that only a fresh
    sync corrects (mail an older sync never fetched, or state it never read).

  Say in the doc comment of `CURSOR_VERSION` what a bump repairs. It is per folder and IMAP
  only; `NORMALIZER_VERSION` (`store-and-sync.md`) re-syncs every scope of every provider,
  and is for a change in how stored data is decoded.
- **Streaming cold backfill (resumable).** `stream_email` (`stream.rs`) `SELECT`s the
  mailbox once and splits into two paths. A **cold backfill** (a first sync, one that replaces a
  cursor nothing can continue (`continued`: another `UIDVALIDITY`, an older sync's, one without a
  mod-sequence on a session that has QRESYNC now, or a `UIDNEXT` that went back), or one resuming
  below a prior `;b` watermark under the same UID space) is streamed here: it descends
  **newest-UID-first** in
  `fetch_batch`-wide UID groups (`UID SEARCH SINCE` UIDs when windowed, else the
  `1..=UIDNEXT-1` range chunked), and pulls each group's `UID FETCH` **one row at a
  time** (`uid_fetch_stream_start`/`next_fetch_row` in `fetch_stream.rs`), so it yields
  an additive chunk every `chunk_size` messages *within* one batched fetch and a host
  surfaces mail before the whole batch downloads. Each group **checkpoints
  `backfill_low`** = the group's lowest UID into the cursor (`;b{low}`), so a kill
  resumes below the watermark instead of restarting; the last group clears the
  watermark to the steady-state `frontier` cursor (the `UIDNEXT`/`HIGHESTMODSEQ`
  captured when the backfill first started, so mail arriving during it is caught by the
  first delta afterwards). A resumed backfill saw only the rest of the keys, so its last chunk
  is additive and marked `with_unproven`: the store tombstones nothing by it, and a feed ends as
  `Listed` (`providers.md`). Its cursor carries no `;r`, which makes the next pass reconcile, with
  QRESYNC or without. A backfill that replaced a cursor carries `;x` beside
  `;b`, so that end says a checkpoint was lost. Previews are **not** hydrated on this path (reading bodies
  would defeat fast metadata streaming); a host fetches bodies on demand. The
  connection **self-heals** a dropped mid-command streamed fetch: an abandoned tag is
  recorded in `pending_tag` and drained by the next command (`drain_pending`), except in the three
  cases that close the connection ("A dropped command closes its connection", above). A
  **delta** (new arrivals, or a QRESYNC flag/expunge reconcile) is `sync::delta`'s, over the one
  `SELECT`, and re-chunked with `split_page`: it is small, so it is fetched whole first.
- **Sync-depth window (per sync).** The sync-depth floor is now a **per-sync
  argument** — `stream_email(…, window, …)` takes a `MailboxWindows`, of which the bound
  mailbox fetches under its own `window_for` — so a host
  changes depth without reconnecting the provider; `ImapConfig::with_since(date)`
  survives only as the `default_sync_window` the whole-scope `sync_email` drain fetches
  under. Either way it bounds a **snapshot/backfill** to mail delivered on or after
  `date`: `UID SEARCH SINCE <dd-Mon-yyyy>` (`transport_search`, read from the dates above a
  `MESSAGELIMIT`, parsed by `parse_search`, tolerating both classic `* SEARCH` and
  extended `* ESEARCH … ALL`) yields the in-window UIDs, and the sync starts at the **lowest** of
  them (older mail is never fetched), reporting their count as the `total` progress
  denominator. No matches yields an empty snapshot that still tombstones stale rows
  below the window. A **QRESYNC delta** bounds nothing it fetches; the
  orchestrator drops any arrival the window does not admit, which is what stops an old
  message *filed* into the folder (a fresh UID, since IMAP has no in-place edit) from
  re-entering. With no cutoff (the default) the whole mailbox
  syncs. This is how a host implements "configurable sync depth" without an
  account-wide message delta — the cutoff is a host-supplied calendar date, so this
  crate stays free of any depth/duration policy.
- **Snapshot vs delta.** First sync (no cursor) or a UIDVALIDITY mismatch →
  **backfill** of the whole folder, whose last chunk carries `present`. A matching cursor → **delta**.
  On a QRESYNC session with a prior `HIGHESTMODSEQ` baseline the delta is **incremental
  and complete** — flag changes *and* expunges of already-synced messages, plus new
  arrivals, in one round trip (see **CONDSTORE/QRESYNC** below). Without QRESYNC the delta
  **reconciles** the long way (RFC 4549 §4.3; `resync` module): `UID FETCH … (UID FLAGS)`
  over everything below the cursor's `UIDNEXT`, one short line per message, becomes a
  `MailStateChange` each; the arrivals at or above it come whole; and the pass's `present` set is
  every message the folder holds ("What proves a pass whole", below), so the final chunk tombstones
  whatever the server no longer
  holds (expunged, or moved by any client). The state changes ride an intermediate chunk,
  because the final one commits as a snapshot and a snapshot carries no partials. A
  sync-depth window bounds both halves through `UID SEARCH SINCE`, and every `FETCH`
  names at most `fetch_batch` UIDs (see **Message limits** below). CONDSTORE/QRESYNC stay
  optional capabilities, not
  assumptions (`providers.md`); the cost of not having them is one flags line per message
  per pass. Except where the folder has not changed: a server advertising
  `XYMHIGHESTMODSEQ` (Yahoo) reports a per-folder `HIGHESTMODSEQ` on `SELECT` without
  CONDSTORE, and it moves on every arrival, flag change and removal (observed: each of
  those moved it by one, and a change in one folder moved no other). A delta whose
  `UIDNEXT` and `HIGHESTMODSEQ` both match the cursor's returns no changes and reads
  nothing (`resync::unchanged`), provided the cursor carries `;r`: written by a pass that
  left the folder reconciled. A resumed backfill completes without reconciling, so its
  cursor carries none and the folder is read once more first. An unchanged pass then
  takes 0.4 s for a 2584-message Yahoo inbox where reading every flag took about 6 s. A
  `HIGHESTMODSEQ` a server reports without that capability is not trusted for this. Mail
  that aged out of a sync-depth window is dropped on the next pass that finds a change, as
  on the QRESYNC path.
- **Widening a folder by band (`band.rs`).** A pass asked for more than its folder's cursor covers
  runs its delta, then `widen_email`: one `UID SEARCH UID 1:<UIDNEXT−1> SINCE <day before the new
  floor> BEFORE <day after the old floor>` (`SINCE` left out for a band reaching the whole history,
  `transport_search::DatedSearch`), whose UIDs are fetched in the cold backfill's descending groups
  as additive chunks that tombstone nothing. The UID bound is the kept cursor's `UIDNEXT`, so mail
  arriving during the band comes through the next delta. Each group checkpoints a **band
  watermark**, `;w<low>`, beside the kept cursor; the last chunk advances to the kept cursor alone,
  so the `UIDNEXT` and `HIGHESTMODSEQ` the band started from replay every change made to band mail
  afterwards. A band that could not be counted, at its start or again at its end ("What proves a
  pass whole", below), ends on the kept cursor without its `;r` and with `;x`, since no delta
  fetches older mail: the next pass lists the folder and fetches it again. **The band continues
  below a watermark only when the caller says the widening resumes** (`Widening::resumes`);
  otherwise it starts afresh. The watermark rides through every delta on the same UID space, a
  reconciling one (no QRESYNC) included: the orchestrator asks that delta under the depth the band
  widens to, so its reconcile lists, and keeps, every message the band stored, and a band on a
  server without QRESYNC still continues. A `UIDVALIDITY` that moved, or a cursor from before `;g`,
  voids the cursor: the folder is fetched afresh under the wider window.
- **A window is searched one server day past each end.** `SINCE` and `BEFORE` compare the
  server's day of a message's `INTERNALDATE`, and Dovecot reads that day in the server's zone,
  while the engine judges mail by its UTC day (`MailboxWindows::admits`). UTC offsets run from −12
  to +14 hours, so the two days differ by at most one, in either direction: a server ahead of UTC
  dates a message near a floor a day later than the engine, one behind it a day earlier. So every
  window search names the day **before** its floor (`stream::imap_since`, a fresh pass, a reconcile
  and a band alike), and a band's `BEFORE` the day **after** the floor it stops at. What the extra
  day adds is dropped by the window: an additive chunk by the caller's filter, a reconcile by the
  adapter before it is yielded (`stream::within`), its key left present so nothing held is
  tombstoned for it. Measured on the harness image run with `TZ=Pacific/Kiritimati` (UTC+14) and
  `TZ=Etc/GMT+12` (UTC−12) (`live_imap_band.rs`): at UTC+14, a band ending exactly `BEFORE` the
  old floor left out a message the first pass had fetched and the filter dropped; at UTC−12, a
  first pass `SINCE` the floor missed the floor's first message, which the server dates the day
  before.
- **Message limits and UID mode** (RFC 9738, RFC 9586, RFC 9394). A server advertising
  `MESSAGELIMIT=<n>` may refuse or cut short a command over `n` messages. Every sync `FETCH`
  is capped at `n` (`Negotiated::within_message_limit`), including a page whose caller set no
  limit and the arrivals of a QRESYNC delta. That delta's `CHANGEDSINCE` half goes out as one command,
  since it answers what moved, and is asked again in parts of `n` UIDs only when it was cut: it said
  so, returned `n` rows or was refused for its size. Any other `FETCH` the server says it cut fails
  the pass (`message_limit`), since what it leaves out would read as gone.
  A search (`transport_search`) that returns `n` matches, is refused with `NO [LIMIT]`, or says it
  stopped at the limit is read as cut off. RFC 9738 §3.1 has it say so with a `MESSAGELIMIT` code on
  the completion, or on an untagged `NO` where the completion carries another code; the limit counts
  the messages searched, so such an answer can hold any number of matches. One that says nothing of
  a cut is held to the same count as any other ("What proves a pass whole", below), so a cut that
  leaves `n - 1`, or one on a server that advertises no limit, is found too.

  **Where a search is short, each message's own `INTERNALDATE` decides** (`transport_dates`): also
  after an answer with a part that is no UID, one of more UIDs than `MAX_SEARCH_UIDS`, and a refusal.
  Results split over several lines are read together, and a server may send no line when nothing
  matches. Dates are compared by day as `SINCE` and `BEFORE` compare (a message whose date cannot be
  read is in the window and in no band, as the engine admits one whose arrival is unknown), fetched
  `PARTIAL 1:<n>` at a time where `PARTIAL` is advertised, in UID spans of width `n` under a limit
  without it, and in one streamed command where there is no limit; only the UIDs are kept. A short
  `PARTIAL` page is not the last, since a message expunged as it is read leaves one too few, and a
  row above the page's `n` lowest is of a message the server mentioned unasked, so the next page
  starts above the page and not above that row. Without a limit `UID SEARCH ALL` then adds what gave
  no date. A search that names UIDs or a `BEFORE` is not asked at all in a mailbox that holds `n`
  messages or more, nor is one for the mail outside a window where that would be `n` or more. Yahoo
  is why: it answers `UID SEARCH SINCE` with the newest `n` matches by date and a plain `OK`, in
  either mode, and cuts before any other criterion, so narrowing by UID finds nothing more; its
  search `PARTIAL` is ignored, and any range not starting at 1 is `BAD`. Its `FETCH`
  `PARTIAL` works as specified, which is what pages by message count rather than by UID.
  Where `UIDONLY` is advertised the client enables it, because Yahoo documents its default
  mode as showing a folder above `n` only in part. On the account tested it did not: the
  default mode showed all 2584 messages, and UID mode only turned an over-limit `FETCH` into
  `NO [LIMIT]` with partial results. Stalwart offers `UIDONLY` as well, so the harness
  suites run in UID mode. Every command already addresses messages by UID, so the
  only change on the wire is that fetch responses arrive as `* <uid> UIDFETCH (…)`, which
  the fetch, body and `IDLE` parsers read as rows numbered by UID.
- **CONDSTORE/QRESYNC incremental delta** (RFC 7162; `qresync` module). After login the
  client issues `CAPABILITY` (capabilities are advertised only post-auth) and, when the
  server lists `QRESYNC`, `ENABLE QRESYNC` — best-effort, so a server that lists it but
  rejects `ENABLE` stays on the baseline. On a QRESYNC session the sync layer opens the
  mailbox `SELECT … (CONDSTORE)` so the response carries `[HIGHESTMODSEQ n]`, recorded
  in the cursor. A delta with a prior baseline then **splits the UID space at the prior
  cursor's `UIDNEXT`**, because the two halves are worth different amounts of network.
  *Below* it the message is already stored and its content cannot have moved — IMAP has no
  in-place edit, so an edit or a move mints a new UID — which makes `FLAGS` the whole of what
  a `CHANGEDSINCE` row there can be reporting: it is fetched
  `UID FETCH 1:<next-1> (UID FLAGS) (CHANGEDSINCE <modseq> VANISHED)` and each row becomes a
  `MailStateChange` the store applies to that row's state columns. This is the half a "mark all
  read" lands in; it used to return every changed message's `ENVELOPE` and `BODYSTRUCTURE` to
  write a flag bitfield. *At or above* it the message is new to us and comes back with the full
  metadata a first sync needs, as `changed`.

  Two traps guard that second fetch, and they are not the same one. `UID FETCH n:*` matches the
  **highest** UID when nothing reaches `n` (RFC 9051 §6.4.8), so the range is issued only when
  the current `UIDNEXT` has moved, and ends below it, as the cursor the pass writes does: a message
  that arrives meanwhile is the next delta's. Separately, every returned row is floored at
  `uid >= n`, or a whole row the server sends unasked re-maps an already-synced message as an
  arrival and rewrites a payload the pass had no reason to touch. A row that is not a message (no
  `ENVELOPE`, no `INTERNALDATE`) is an unsolicited flag-only `FETCH` the server may interleave
  once CONDSTORE is on (RFC 7162 §3.2) and becomes a state change rather than an empty-envelope
  object. In a listing such a row says only that the server holds the message (another client flagged
  it, or its content did not come): it stores nothing, and the message is asked for again ("Mail the
  server does not give", below).

  `* VANISHED (EARLIER) <set>` rides the first command and lists the UIDs expunged since the
  baseline, which become the page's `removed` keys (the store tombstones them inline:
  `store-and-sync.md` `Delta { changed, removed }`). It names nothing that was gone before the
  baseline. A cursor without `;r` may stand over such mail: a resumed backfill saw part of the
  folder, so a message expunged before it began, and held from an earlier sync, is in no answer. A
  delta from that cursor therefore lists the folder, within the window, and reconciles against that
  ("What proves a pass whole", below): what the server no longer lists is tombstoned, no message is
  fetched again, and the cursor it writes carries `;r`, so the pass after it is the delta alone. An
  import cursor carries `;r` from the start: it stands for what is stored after it, and a delta from
  it lists exactly that. The set is expanded per UID and bounded by a cap (`MAX_VANISHED`, 2²⁰) so a
  hostile range cannot exhaust memory; a set cut there, one with a part that is no UID, or a
  `VANISHED` with no set is not the whole of what went, so that delta ends with the same listing.

  **A cursor of version 1** (`;g1`) may carry `;r` over a folder nobody counted: that version wrote
  it after every delta, and with QRESYNC a delta listed nothing, also where a resumed backfill had
  left expunged mail in the store. So it is read as the same cursor without `;r`. Its `UIDVALIDITY`,
  `UIDNEXT`, mod-sequence, backfill and band watermarks and `;x` hold, and a backfill in progress
  goes on. The first pass of each folder runs its delta from that position, lists the folder and
  counts it, removes what is gone, and writes a version 2 `;r`. No message the store holds is fetched
  again. Once per folder of 100,000 messages that costs:

  | Session | Beside the ordinary delta |
  |---|---|
  | QRESYNC | one `UID SEARCH ALL`, about 0.7 MB, and an `EXAMINE`; in a window, its search and what is outside it |
  | Neither, or `XYMHIGHESTMODSEQ` | nothing but the count: the pass is the resync such a folder gets at any change, a line of flags a message (about 4.5 MB). A folder that has not changed is not skipped that once |

  **What it does not repair:** mail that version 1 never delivered. The listing names such a message,
  and the adapter does not know what the store holds, so it counts as present and is not fetched.
  `Engine::clear_mail_cursors` has the folder read afresh, which fetches it.

  **Rolling back to a build of version 1.** It takes a version 2 cursor for one of its own (it accepts
  any version from its own up), so nothing is synced afresh. It goes on from the position as it always
  did: with QRESYNC a delta that lists nothing, without it a resync. A pass of it writes `;g1`, with a
  `;r` that proves nothing and without the `;x` that said a message may be missing. Back on this
  build, that cursor is a version 1 cursor again, and the folder is listed and counted once more. A
  message behind the forgotten `;x` stays missing until the folder is read afresh. **A widening of it
  is the exception**: its band ends on the cursor it was given, version and all, so
  `v1000;n9;g2;m7;r` comes back as it was and this build trusts it. That `;r` is the one this build
  counted, and what was expunged since is told from the mod-sequence beside it (or found by the
  resync, without QRESYNC), so no stale mail stays. Band mail that build missed stays missing until
  the folder is read afresh. A build from before `;g` cannot read the cursor and syncs the folder
  afresh.

  `CHANGEDSINCE` is asked only from a baseline the mailbox is at or past. Where `SELECT` states
  `NOMODSEQ` the answer would be that nothing changed, so the folder is read as without QRESYNC,
  flags and keys.

  **A `HIGHESTMODSEQ` below the cursor's is a mailbox restored from a backup**, with QRESYNC or
  without: the value never goes back otherwise (RFC 7162 §3.1.2). A message expunged since the
  backup is there again under its old UID. A delta would find it listed, patch the flags of a row
  that is gone and never fetch it, so the cursor counts as lost (`;x`) and the folder is backfilled,
  one in progress from its start. **The price:** behind one address there may be replicas that do not
  agree on the value, and each pass that reaches one further back reads the whole folder again. No
  server observed does that. Nothing tells it from a restore, and missing a restore loses mail. **A
  server without mod-sequences cannot show a restore** whose
  `UIDNEXT` is not lower: mail that came back so is not fetched until the folder is read afresh.

  A stated `UIDNEXT` below the cursor's under one `UIDVALIDITY` may hand out UIDs a second time (a
  restore again), and then a held key names another message. A server that computes `UIDNEXT` as its
  highest UID plus one takes the same step whenever the newest message is expunged. That is no fault
  of the folder's and nothing to fail or retry over, but no answer tells it from the first case. So
  on any session the cursor counts as lost and the folder is backfilled in checkpointed groups,
  which a connection too short for the whole folder can resume. When `UIDNEXT` alone goes back
  during that backfill, or any other, it keeps what it read and goes on from the lower value:
  starting over would never end in a folder whose newest messages come and go. A UID handed out
  again is at or above that value, so the pass after the backfill fetches it, and that pass lists
  the folder.

  The QRESYNC pass is a single page (the changed set is bounded to what moved since the last sync); the new baseline is the SELECT-time `HIGHESTMODSEQ`. So a host "refresh" that must reflect
  server-side flag/move/delete changes no longer needs `Engine::clear_mail_cursors` against a
  QRESYNC server: a plain delta sync reconciles them.
- **The feed of a folder (`feed.rs`).** `ImapProvider::folder_feed(&account)` is the bound folder's
  mail as a `MailFeed` (`providers.md`): one scope, the provider's `email_scope`, and the cursors
  `stream_email` stores, so a host goes from one to the other and back. It hands on the same items
  and says how the pass ended:

  | Pass | QRESYNC | `CONDSTORE` only, or neither |
  |---|---|---|
  | A first sync | `Complete` | `Complete` |
  | From the cursor of a reconciled folder | `Exhausted` | `Complete`, fell back. `Exhausted` where `XYMHIGHESTMODSEQ` says nothing changed |
  | From a backfill's checkpoint | `Listed` | `Listed` |
  | The pass after that | `Complete`, fell back | `Complete`, fell back |
  | From another `UIDVALIDITY`, an older sync's cursor or a `HIGHESTMODSEQ` above the mailbox's; with QRESYNC, also from a cursor without a mod-sequence, or where the changes, the `VANISHED` set or the arrivals did not come whole | `Complete`, fell back | `Complete`, fell back |
  | A stated `UIDNEXT` below the cursor's | `Complete`, fell back; `Listed` when resumed | the same |
  | Any of these where the messages held could not be counted | `Listed` | `Listed` |
  | The connection lost, the folder renumbered, or a `FETCH` cut off by the server, during the pass | fails, resumable from its last checkpoint | the same |

  A cursor of version 1 is one of a folder not reconciled, so its first pass is `Complete`.

  A message the server holds and does not give is in `FeedChanges::unreadable`, before the
  checkpoint that covers it, and the pass goes on to its end. An answer that came and cannot be read
  fails the pass ("Mail the server does not give", below).

  **It reads under the window it is asked for**, and names that window in `Complete`: a reader
  refuses a listing of any other. The depth a provider was built with (`ImapConfig::with_since`) is
  the default of `sync_email` and `stream_email` alone, so asked for everything the feed reads
  everything. A cursor stored under a narrower window covers no more than that window, here as with
  any feed (`providers.md`).

  The end rests on the cursor, not on the stream having stopped: only a pass that left nothing
  below its position unread writes `;r`, and a stream that ends without it is an interrupted pass.
  **`Exhausted` and `Complete` rest on an `EXAMINE` after the last message was read**, and another
  `UIDVALIDITY` fails the pass. The count's own is that one where the folder was counted last, as at
  the end of a backfill of the whole folder. A window is counted before its messages are read, so
  there the feed opens the folder once more, as it does for a pass that lists nothing. A session
  holding a folder that was deleted and made again need not hear of it: observed, Stalwart v1.2.1
  answers `UID FETCH` and `UID SEARCH` there with nothing and a plain `OK`, and Dovecot 2.4.4
  answers the rows it has and then `* BYE FETCH failed: Mailbox was deleted under us`. On a server
  that gives a folder a new `UIDVALIDITY` at every open, no feed pass ends, where `stream_email`
  reads the folder afresh each time: the check cannot tell it from a folder being replaced over and
  over. **Sync does not read this feed.** `Provider::mail_feed` answers `None` for IMAP. Moving IMAP
  sync onto it is that one override, `Some(Box::new(self.folder_feed(account)))`, with the sync
  suites run over it. A host that bounds its sync by `with_since` alone must then pass that depth as
  the window.
- **What proves a pass whole (`whole.rs`).** A host removes what a complete pass leaves out, and never
  asks again below the position a delta ends on. A server may leave a message out of any answer and
  say `OK`, so **no answer is taken for whole by its own shape**: not a search's line, nor its being
  under a limit. One thing settles it, in one function, `Connection::count`: after the listing the
  folder is opened again (`EXAMINE`), and under the same `UIDVALIDITY`

  - the whole folder: the distinct UIDs listed, below that open's `UIDNEXT`, number its `EXISTS`;
  - a window or a band: the UIDs in it and those outside it do. The outside is asked for by what it
    is and never as `NOT (…)` of the window: `BEFORE <day>` for a window, and for a band
    `OR NOT UID 1:<n> OR BEFORE <first day> SINCE <last day>` (`DatedSearch::outside`). With
    `RETURN (COUNT)` where `ESEARCH` is offered, on its own or as part of IMAP4rev2, and `UIDNEXT`
    is stated; else as a plain search;
  - an empty folder: `EXISTS` is stated, and is 0.

  And nothing was expunged since the open before the listing (`EXISTS` and `UIDNEXT` grew by the same
  number), or a message left out and another expunged would make up each other's number. UIDs a server
  passes over look the same, and cost one more count.

  **A message whose date the server cannot read** is in neither `SINCE d` nor `BEFORE d`, so a window
  with one is short of `EXISTS` and is read from the dates, where it counts as in the window. As
  outside of a `NOT (SINCE d)` it would make up the number while missing from the listing, and be
  removed. The price is a date read of the folder on every pass that lists it. A server that files
  such a message under a day of its own, 1970 say, puts it before the window by its own word, and
  nothing tells. Every dated message is on one side of `d`: checked on the days around each bound,
  to the first and last second, on Stalwart and on Dovecot in both dialects (`band_live_tests.rs`).

  A count that fails is taken once more where the folder moved, and from the dates where it did not
  (above). **A backfill and a band count at their start, and once more at their end if that came
  short**: a message only the second listing names is fetched then, if one command holds all of
  those. One that still fails is no proof, and **a pass without a proof ends additively**: nothing
  is removed, its cursor has no `;r`, and `stream_email` marks its last chunk unproven, which the
  feed says as `Listed`. `Proof` has two constructors, the count and the exception below; what a
  proof allows takes one as its `self` (`Proof::settled`, which writes `;r`, and `Proof::last_chunk`,
  which reconciles). So `grep -rn "Proof(())\|of_changes\|\.settled(\|\.last_chunk("` lists
  every conclusive end.

  | Pass | Ends | What is counted |
  |---|---|---|
  | Backfill of the whole folder: a first sync, or from a cursor nothing can continue | `Complete` | What the groups named; short, `UID SEARCH ALL`, which the first group with a UID that answered nothing asks for anyway, once a pass |
  | The same in a window | `Complete` | The window's search and what is outside it |
  | A backfill resumed | `Listed` | Nothing: it saw the rest of the folder. Its groups are checked against a counted listing of what it reads, so a message left out is known |
  | Resync without QRESYNC, whole folder; on a QRESYNC session, of a mailbox that states no mod-sequence, or after a change that named no message | `Complete` | The flag rows and arrivals; short, `UID SEARCH ALL` |
  | The same in a window | `Complete` | The window's search and what is outside it |
  | From a `HIGHESTMODSEQ` above the mailbox's | `Complete` | As a backfill |
  | An empty folder, on any pass that lists | `Complete` | Its stated `EXISTS` of 0, again after the listing. One that states none is not empty |
  | QRESYNC delta from a cursor without `;r`, with a `VANISHED` not read whole, or with a new UID that gave no message | `Complete` | `UID SEARCH ALL`, or the window's search and what is outside it |
  | **The exception:** QRESYNC delta from a cursor with `;r`, that listed nothing (`Proof::of_changes`) | `Exhausted` | Nothing. The server's own account of changes and expunges (RFC 7162 §3.2), from a baseline the folder is at or past, not cut at a limit, `VANISHED` read to its end, every row naming its message, and a message for every UID from the cursor's `UIDNEXT` to the folder's |
  | Any whose count fails twice | `Listed` | |

  A `FETCH` row without a UID, or with one that is no number, is a change nobody can place: in a
  `CHANGEDSINCE` answer it has the pass read every flag as a resync does, and among arrivals the UID
  counts as one that gave nothing. A search line that did not come is settled by the count like one
  that did: a server may say nothing of a search without a match, and the outside then numbers the
  folder.

  **Three cursors carry `;r` without a count of their own.** A folder skipped on `XYMHIGHESTMODSEQ`
  keeps the cursor it had, whose pass had a proof. A band keeps the cursor it began from, and drops
  its `;r` when the band could not be counted. An import's first cursor stands for what is stored
  after it, and removes nothing.

  A `UIDNEXT` the server omits is read from the row that answers `UID FETCH * (UID RFC822.SIZE)`,
  known by its size, and from `UID SEARCH ALL` where none does. Where neither names one the extent is
  not known: it is not 1, the folder is not empty, and the pass ends unproven where its cursor was.

  **The cost** of a proof is the `EXAMINE` (the feed adds one where messages were read after it),
  and for a window the opposite search. Beside it, nothing in a folder whose rows number it, and one
  `UID SEARCH ALL` a pass where a UID is missing on a backfill, which is any folder mail was ever
  deleted from; on a delta without QRESYNC only when the folder changed as it ran: something was
  expunged, or a message arrived, which `EXISTS` then counts and the pass did not read. **Without
  `ESEARCH` the opposite search names every UID outside the window**, on every pass that lists the
  folder: about 1.4 MB for 200,000 of them. **In a folder of `n` messages or more, where `n` is the
  server's limit,** a window of `n` or more, or with as many outside it, is counted from the dates
  of the whole folder, a command per `n` messages, on every pass that finds a change.
- **After an unproven pass.** The next pass lists the folder before anything else, or, where nothing
  was missed that the pass knows of, reads its delta and lists after it.

  **What the first pass missed is fetched.** A backfill from the start whose count fails, and any
  pass with a new UID that gave nothing and that no whole listing explains, end on `;x`: a message
  may be held that no pass delivered. The first whole listing after one backfills the folder afresh
  from it, in checkpointed groups, since a message that was only listed would count as held and
  never be fetched. A backfill that is interrupted records the lowest UID it was not told of as its
  `UIDNEXT`, so the delta after it fetches from there. `;x` without `;b` says the first of these. A
  build of version 1 never wrote that form, and reads it as a cursor without `;r` ("Rolling back",
  above).

  **A folder can stay unproven for ever.** Its new mail and flags keep coming; what was expunged by
  another client stays in the store (with QRESYNC only what went before the cursor), and so do the
  rows of an old `UIDVALIDITY`. When, and what each pass costs then:

  | Server | Stays unproven when | Each pass that finds a change | Each quiet pass |
  |---|---|---|---|
  | QRESYNC | no search and no date names a message it counts in `EXISTS`; or it states no `EXISTS` | the delta, a search or two, an `EXAMINE`, one read of the dates (two where the folder moves) | a search or two, an `EXAMINE`, and the dates in a folder of at most 10,000 messages |
  | `XYMHIGHESTMODSEQ` (Yahoo), above its limit | its `EXISTS` exceeds the rows that give a date | a search, the date read (`EXISTS` / `n` commands), an `EXAMINE` and every flag of the window | the same without the flags, and without the dates in a folder of more than 10,000 messages |
  | No mod-sequences | as with QRESYNC | nothing tells a quiet pass: searches, an `EXAMINE`, one or two reads of the dates and every flag | the same |

  A quiet pass is one whose `UIDNEXT` and `HIGHESTMODSEQ` are the cursor's, on a session where the
  second moves with every change. It reads no flags and leaves the cursor as it is. **What the bound
  of 10,000 loses:** a larger folder whose server was short only for a moment is proven at its next
  change, not at the next pass. Without mod-sequences a pass costs what the resync of such a folder
  always does, and the dates once or twice beside it.

  A server that refuses the search is read by its dates, and one that refuses those as well leaves
  the folder unproven. Neither fails a pass.
- **Mail the server does not give (`unanswered.rs`, `refused.rs`).** A message that `present` names
  and that gave no content, or in a resync no flags, is asked for once more. Two rules decide what
  happens to one still without:
  - **What the server did not give is gone past, and named** (`Ungiven`), on `stream_email`, a band
    (`band.rs`) and the feed alike: a folder that never syncs again is worse than one message
    missing, and mail that is missing unsaid is worse still. The chunk whose cursor moves past it
    has it in `EmailChunk::not_given`, with whether the server gave no answer or refused, unless a
    counted listing shows it gone. `engine-sync` hands it to the host in `FolderSync::not_given`;
    the feed names the key in `unreadable`. It counts as present, so a copy held stays; nothing is
    stored for it, or its state is left as it was; and the cursor moves on. **New content is not
    fetched again until the folder is read afresh**, so it is named once. That holds for a plain
    `NO` too, whatever its reason was: one refused for a passing reason that the server does not
    say, while others are answered, is gone past like one that is damaged. Flags are asked for
    again by the next resync, which names them again if they still do not come.
  - **What the server did give and `parse_fetch` cannot read fails the pass**, `Permanent`, in words
    that name the message ("the server's answer for message UID 7 cannot be read: …"). It is this
    crate's fault and not the server's, so it is never gone past: nothing is checkpointed at or
    beyond it, and a build that can read it fetches the message. Until then the folder stops there
    at every pass. That is a line whose brackets, quotes or literals do not add up, a `FETCH`
    without a list, an item without a name or a value, and a `UID`, `FLAGS`, `ENVELOPE` or header
    section of the wrong kind.

  **Read as the server's, and no failure:** an item left out or `NIL`; a row with flags alone, with a
  UID or without (unsolicited; without one in answer to a `CHANGEDSINCE` it has the pass read every
  flag); a date or a size that is no date or size, where the row is otherwise a message, which is
  then stored without it; a field inside an `ENVELOPE` or a `BODYSTRUCTURE`, which is the sender's
  to write; and any response that is not a `FETCH`, whatever its text holds. A row with a date and
  no `ENVELOPE` is stored with what it has. An unreadable part of a `SEARCH` result or a `VANISHED`
  set leaves the listing unproven instead (`whole.rs`). A structure is read to 256 levels, since its
  depth is the sender's too and Dovecot describes a hundred.

  **A server may refuse a whole group for one message in it**, with a tagged `NO` or by closing the
  session with a `BYE`. The group is then asked for in halves down to that message (`Apart`), on a
  new session after a `BYE`, and the message is treated as one that gave nothing. **A message is
  gone past only while the server answers for others.** One that gives no content at all for now
  refuses each message too, so after every four refusals in a row, and after the last set whichever
  way that one was answered, another message is asked for as a witness, and where that is refused as
  well the pass fails for now. So a folder whose only message is refused fails at each pass until it
  has another. `[SERVERBUG]` is left to the witness as well: Dovecot sends it for a message it cannot
  read, at every pass.

  **A `NO` that says it holds for now** (`[INUSE]`, `[UNAVAILABLE]`, or `[LIMIT]` for a single
  message) is halved like any other, and fails the pass at the one message, as something to try
  again, whoever else is answered. What was settled before it is kept (below). **A server may keep
  that code on one message for good**, and then every pass fails there:
  - In a delta the mail below that message arrives and the mail above it waits, but for what other
    commands of the pass ask for. Changes of flags come. With QRESYNC so do expunges; without it
    nothing is removed, since the pass never ends whole.
  - In a backfill the newer mail is there and the older mail waits.
  - A held message whose flags are refused so holds back no mail. The pass still fails.
  - An attachment flag refused so fails nothing. It reads as absent until the message's source is
    read.
  - `[LIMIT]` is about the account, and fails the pass at flags and structures as well.

  A person sees the folder without the mail that waits, and whatever the host shows for a sync that
  fails and is tried again. It ends when the server answers or the message is gone.

  It takes about `2 log2(n)` commands a message, and one pass opens at most 64 sessions for it, enough
  for about six messages that close theirs. **Past that the pass fails and keeps what it settled**, so
  a folder with any number of them is got through, some six a pass:
  - A backfill or a band asks for them newest first, and checkpoints after each piece (`;b`, `;w`).
  - A delta asks oldest first and ends on a checkpoint whose `UIDNEXT` is the first message not
    settled, with the mod-sequence it began from and no `;r`: the next pass is told the same changes
    again and lists the folder. Where no new message was settled the cursor stays.
  - An attachment flag and a held message's flags are no part of a position. They get about half the
    sessions. The rest are left as they were: a message whose flags did not come is named as above,
    and an attachment flag reads as absent until the message's source is read.

  Meanwhile each of those passes fails as one to retry, and a host shows what it shows for that. The
  mail read so far is there; the rest of the folder comes a step a pass, older mail in a backfill and
  newer mail in a delta. A `CHANGEDSINCE` is one command for the folder and is not halved: refused,
  it fails the pass. A change it leaves out cannot be seen by anyone.
- **A search that decides by absence.** `uid_search` refuses a result that was cut, holds a part that
  is no UID, or did not come and that the opposite search does not explain. `delete_draft` would else
  report a draft gone, `place_if_absent` file a second copy, and `select_message` report a conflict,
  over a message that is there. These three use `uid_search_any`, which takes a cut result that names
  a match. Above a message limit `select_message` also asks for the message itself. For the other two
  a server that cuts without a word (Yahoo, YAHOO-12) can still hide a copy.
- **Listing detail.** `ImapProvider::with_message_detail` (or `ImapAccount::with_message_detail`,
  which its providers inherit) takes `MessageDetail`; a Gmail store is asked per read
  (`GmailMail::messages_at`, which `GmailProvider` calls at its own detail). `Full` is the item list
  below. `Identity` asks `UID FETCH (UID FLAGS INTERNALDATE RFC822.SIZE
  BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])` and never `BODYSTRUCTURE`, so no `ENVELOPE`, no
  second command and no `has_attachment`; `message_from_fetch` fills `envelope.message_id` from
  the header section. `metadata_fetch::fetch_items` is the one place the list is chosen, for the
  backfill, page, QRESYNC, resync, widening and Gmail reads. A solicited row is one that carries
  `INTERNALDATE` or `ENVELOPE` (`FetchRow::is_message`); a flag-only row has neither.
- **Normalization.** `UID FETCH (UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE
  BODY.PEEK[HEADER.FIELDS (REFERENCES IMPORTANCE X-MSMAIL-PRIORITY X-PRIORITY CONTENT-TYPE
  CONTENT-DISPOSITION)])` (safe metadata — none sets `\Seen`). The `References` header is not an
  `ENVELOPE` field, so it rides a separate peek-safe body-header item to feed threading
  (`threading.md`); the headers that state a message's importance, `Importance::HEADERS`
  (`modeling.md`), ride the same item, every occurrence of each, and `header_section` hands the
  rule the last (live-verified, `tests/live_imap_importance.rs`; captured,
  `tests/fixtures/importance_fetch.txt`).
  `BODYSTRUCTURE` is a **second** command, `UID FETCH <set> (UID BODYSTRUCTURE)`, over only the
  rows whose top-level headers do not show one text body (`engine-mime::is_single_text_body`:
  `text/plain` or `text/html`, or no `Content-Type`, and no `attachment` disposition); such a
  message has no other part, so its flag is `false` without asking. A section that repeats
  either field is read from the structure too. The open rows go out in sets of at most 500 UIDs
  (fewer under a `MESSAGELIMIT`), since they are scattered and a set names most of them one by
  one. Yahoo builds
  `BODYSTRUCTURE` at about 25 ms a message, single-part ones included, against under 3 ms for
  the rest of the metadata together, and about half of a typical inbox is one text body. The
  streamed backfill commits every row as it arrives, an open one as having no attachment, and
  once a batch's structure is in sends again only the open rows it shows carry one, before the
  batch's checkpoint. Those sets are shared out over up to three **spare** pooled
  connections (`ImapPool::try_acquire_for` lends only a free permit and never waits), one per 20
  open rows beyond the first 20; a helper that fails is discarded and its share asked again on
  the pass's own connection. On Yahoo this took a 2577-message cold pass from about 45 s to about
  34 s, with no session refused.
  `BODYSTRUCTURE` feeds `Message.has_attachment` without downloading parts, by the rule
  `engine-mime::extract_attachments` applies to the bytes (RFC 8621's classification plus the
  engine's exceptions, `bodystructure.rs`): every leaf counts, named or not, except a
  `text/plain`/`text/html` body part (the first child, a version of an alternative, or an
  unnamed part outside a `related`), an undispositioned `text/calendar` (the invitation
  card), and a non-text, non-message part with a `Content-ID` (a `cid:` resource);
  `Content-Disposition: attachment` always counts. RFC 2231 split/encoded filenames
  (`name*0*`) are recognized, `message/global` is read like `message/rfc822`, and a nested
  message is one part. The two agree on every shape in
  `provider-imap/tests/fixtures/attachment-shapes/` (real Stalwart structures), which a test
  enforces. Once the message's source is read, that answer replaces this one
  (`store-and-sync.md`, "The source answers the row's paperclip"). Flags → keywords:
  `\Seen`/`\Flagged`/
  `\Answered`/`\Draft` map to their `$`-keywords; `\Deleted`/`\Recent` are
  deliberately not keywords (expunge/session model); custom keywords pass through.
  `INTERNALDATE` → `received_at`, a UTC instant (offset applied). `ENVELOPE`'s first field, the
  `Date` header → `sent_at`, through `engine_mime::date` (`mime.md`); an absent or unreadable
  one is `None` (live-verified, `tests/live_imap_sent_at.rs`; captured,
  `tests/fixtures/sent_at_fetch.txt`). `ENVELOPE` → subject, flattened
  addresses, and the `Message-ID`/`In-Reply-To` hints (the body-header item adds
  `References`) — the threading inputs; **RFC 2047 encoded-words** in
  the subject and display names are decoded (`B`/`Q`, UTF-8/ISO-8859-1/Windows-1252 —
  `ISO-8859-1` is read as its CP1252 superset so a `0x96` en-dash is `–`, not `�`, the
  browser convention — with whitespace between adjacent words dropped — `encoded_word.rs`). A quoted string
  carrying **raw UTF-8** (a `UTF8=ACCEPT` mailbox name, or an unencoded display name)
  is decoded as UTF-8, not byte-cast to Latin-1 — the quoted and `{n}`-literal paths
  agree. Folder `LIST` →
  `Mailbox` with role from the `INBOX` name or a SPECIAL-USE attribute (RFC 6154;
  note a provider may tag its Archive folder `\All`, like Gmail's "All Mail" — the
  normalizer reflects the attribute faithfully). Raw MIME is **not materialized**
  (Tier-1 metadata, like step 4).
- **An extended `LIST` returns only the extended data its return options name**
  (RFC 5258 §3), including data the same server volunteers on a plain `LIST`. A server
  is merely *permitted* to offer SPECIAL-USE unasked (RFC 6154 §2), so the moment a
  `RETURN (…)` clause is added for anything else, `SPECIAL-USE` must be in it too or
  every folder silently loses its role — which costs the sidebar its icons and ordering
  *and* misfiles sent copies, since `place.rs` resolves the Sent folder from those same
  attributes. `list_command` builds the clause, and asks for `SPECIAL-USE` only where the
  capability was advertised: an unadvertised return option is a `BAD`, which costs the
  whole folder list rather than only its roles.
- **Unread and total counts** (`Mailbox::unread_count`, `Mailbox::total_count`,
  `listing.rs`/`unseen.rs`). `LIST` carries none, so the folder-list sync asks for `MESSAGES`
  and `UNSEEN` in the same `STATUS` — the total costs no round trip of its own: one round trip via
  `LIST "" "*" RETURN (SPECIAL-USE STATUS (MESSAGES UNSEEN))` where the server advertised
  **LIST-STATUS** (RFC 5819), else one `STATUS <mailbox> (MESSAGES UNSEEN)` per selectable mailbox — capped at
  `MAX_STATUS_PROBES`, so a pathological account cannot turn a folder list into a
  minutes-long stall. `\Noselect` containers are never probed (`STATUS` on one is an
  error, not a zero); a mailbox the server refuses (`NO`/`BAD`) is left uncounted
  rather than failing the whole list; a transport error still propagates, because
  every later probe would go down a dead connection. A mailbox with no answer keeps
  `unread_count: None` and `total_count: None` — **absent is not zero**, and a host must not render it as one.
  Note `UNSEEN` in a `STATUS` response is a *count*, while the same word in a `SELECT`
  response code is the first unseen message's sequence number; only the former is read.
  Both parsers read **untagged lines only** (`Response::untagged`, never `into_all_lines`,
  which exists for a response code that may ride the completion line): Dovecot completes a
  `LIST` with `List completed (0.003 + 0.000 secs).` — four items whose first word is the
  keyword and whose last is a bare `.`, so read as data it invents a mailbox named `.`.


## Authentication: a password, an OAuth 2.0 token, or an administrator acting as an account

`ImapConfig::new(addr, server_name, credential)` takes an `engine_provider::Credential`:
`Password` (IMAP `LOGIN`, SMTP `AUTH PLAIN`), `Bearer` (an access token over SASL, with the
account's username, which both SASL mechanisms carry: `Credential::bearer_for`), or `ActingAs`
(an administrator's password signing in as another account, IMAP only: below). It is the
engine's one credential type, which every adapter now asks for through a source
(`docs/design/credential-source.md`). The posture is the same as Graph and Google: **the engine
stays OAuth-agnostic**: acquiring, storing and refreshing the token is the host's job
(`north-star.md`). `provider_imap::Credentials` remains as a deprecated alias, and its
`password`/`oauth2` constructors still build the same credentials.

**Every dial asks for its credential.** The config holds an `engine_provider::CredentialSource`,
not a credential: `subject()` (who it signs in as), `permits(origin)` (default: yes),
`credential(request)` (what to present now) and `replace(refused, request)` (a replacement after
the server refused one, `None` by default). `ImapConfig::new` wraps a fixed credential in a
`FixedCredential` under a subject of its own; a host whose account signs in with OAuth passes its
token store to `ImapConfig::from_credential_source`. The source is asked once per connection the
account's pool dials and once per SMTP submission, because the pool dials for as long as the host
runs and a token lives about an hour: a pool that presented the token it connected with would
lose every new connection an hour in, while the sessions already open went on working. A session
outlives the token that opened it, so nothing replaces an open one.

- **Each ask says where the credential goes.** The request names the protocol (`Imap` or `Smtp`)
  and the origin: the **TLS server name** (not the dial address, which a loopback fixture maps),
  the port, and RFC 8314's service name as the scheme: `imaps` or `imap` (`STARTTLS`) for IMAP,
  `submissions` or `submission` (`STARTTLS`) for SMTP. A source that does not `permit` the origin
  fails the dial as `Permanent`, and nothing is dialled.
- **Each ask runs under the dial deadline** (`deadlines.md`). A source that does not answer in
  30 s fails the dial as `Retryable`, so a hung token endpoint cannot hang a sync.
- **A refused credential is replaced once, on a fresh connection.** An `Auth` refusal asks the
  source's `replace`; a replacement is presented on a new connection (a server may drop a
  connection after a failed sign-in, and counts the attempt either way). One re-dial at most.
  Only a judgement of the credential is a refusal: a `NO` to `LOGIN` or `AUTHENTICATE` that is
  not `[LIMIT]` or a temporary code, and SMTP `535`. A failure that judged none, such as no
  mechanism the credential can use or SMTP `504`/`534`/`538`/`432`, is
  `ImapError::AuthUnsupported`: still `Authentication`, but no replacement and no re-dial,
  because a fresh credential would meet the same answer. A fixed credential never replaces, so a refused
  password is never sent again: the same secret to the same server gets the same answer, at a
  provider that may be counting towards a lockout. The same rule wraps SMTP, where `AUTH`
  precedes `MAIL FROM`, so a retried submission has sent nothing. The ask-and-replace loop is the
  engine's one helper, `engine_provider::with_credential`; this crate supplies only what counts
  as a refusal. Proof: `dial_renewal_tests.rs`, `dial_credential_tests.rs`,
  `filing_smtp_server_tests.rs`, `filing_credential_tests.rs`, and live on Dovecot and Stalwart
  (`live_imap_credential.rs`).
- **A source that cannot produce a credential dials nothing.** It fails with
  `ImapError::Credential`, classified as the source classified it: a revoked grant is
  `Authentication`, an unreachable token endpoint is retryable. It is not a session refusal, so
  the pool's ceiling does not move. A bearer credential without a username dials nothing either
  (`Permanent`): both SASL mechanisms name the account. As a `ProviderError` it is the source's
  error as it came, its wait included, and `is_credential_failure()` says no credential could be
  had; so does every credential the protocol cannot carry (a missing username, a kind or a byte
  SASL cannot frame, an administrator acting as another account over SMTP or ManageSieve) and one
  for another account than the pool's. A fetch does not dial again after one: a new connection
  would ask the same source at once.
- **Copies of the secret this crate makes are zeroed.** Every buffer the crate builds around a
  password or token is `Zeroizing` and allocated once at its final length (`secret_line.rs`),
  because a `String` that grows frees its old buffer unzeroed: the IMAP `LOGIN` line (built and
  sent raw, not through `command`, whose `format!` would copy it), the SASL blob and its base64,
  the `AUTHENTICATE` line and its SASL-IR-less continuation, the `AUTH PLAIN` bytes and token, and
  every SMTP `AUTH` line, CRLF included (sent with `write_raw`; `write_line` formats a copy and is
  for lines without a secret). Out of reach: the copies the TLS stack makes as it writes, and
  whatever the host holds.

**An administrator acting as another account** (`Credential::acting_as(admin, password,
account)`) signs in with `AUTHENTICATE PLAIN` and an authorization identity (RFC 4616,
`authzid NUL authcid NUL passwd`): how a Dovecot master user works, and what a transfer host
holds where a server grants administrative access. The PLAIN token is built once, in
`sasl::plain_response`, which SMTP's `AUTH PLAIN` uses too (with no authorization identity); a
NUL in any field is refused before anything is encoded, since it would move the field
boundaries.

- **IMAP only.** It needs `AUTH=PLAIN` advertised (`AuthUnsupported` otherwise, naming what was
  offered), and goes inline where `SASL-IR` is advertised and after the `+` prompt where it is
  not. Dovecot (both services) and Stalwart advertise `SASL-IR AUTH=PLAIN` over TLS. A refusal is
  classed as for `LOGIN`: Dovecot answers a wrong master password and an account that may not
  act as the one named with the same `NO [AUTHENTICATIONFAILED]`, `Authentication`. A plain
  password keeps `LOGIN`, which has no field for an authorization identity. SMTP refuses the
  variant before dialling (`Permanent`): submitting as another account is a different grant from
  reading its mailbox, and no server has been seen to take it. An empty account to act as is
  refused too, since an empty authorization identity means the administrator's own.
- **The engine cannot check that the server honoured it.** IMAP has no "whose session is
  this?": `NAMESPACE`, `ID` and `MYRIGHTS` name no account. Stalwart's `GETACL INBOX` names the
  owner, but only where the ACL extension is offered, in an identifier format of the server's
  own (`admin` beside `alice@test.local`); a server without the extension has nothing to ask.
  Stalwart (v1.0.2) ignores the authorization identity and signs the authentication identity in
  to its **own** mailbox with `OK`: alice naming bob gets alice's, its recovery administrator
  naming alice gets the administrator's (`spec-deviations.md`, STALWART-9). Its
  impersonation takes `target%admin` as the username instead, a plain `Password` to the engine.
  So a host uses `ActingAs` only against a server it has verified honours it. Proof:
  `transport_acting_as_tests.rs` (Dovecot's observed lines), and live in
  `live_imap_acting_as.rs`: on both Dovecot services the administrator acting as alice reads
  alice's seeded INBOX and acting as bob reads bob's; a non-master naming alice and a wrong
  master password are refused; on Stalwart the deviation is pinned with its control.
- **An account's connections all sign in as one account.** The first dial that signs in fixes
  it (`credentials::PresentedIdentity`, shared by `ImapAccount::connect` and its pool's dial):
  the account whose mailbox opens, `Credential::authorization_identity` (the username, or for
  `ActingAs` the account acted as). A later credential naming another fails its dial as
  `ImapError::Credential`, `InvalidState`, before anything is opened, so a source answering for
  the wrong subject cannot put another mailbox's session in the pool. Within one dial, a
  replacement must name the account the refused credential named, so a refusal cannot switch
  accounts even on the first dial; a dial whose credentials were all refused fixes nothing. A
  second identity reaching `remember` (two first dials racing) fails that dial too, as
  `ImapError::SignedInAsAnotherAccount` (`InvalidState`, and no credential failure: the server
  took the credential). The
  comparison is exact, byte for byte: `Alice@example.com` and `alice@example.com` are two
  accounts to it, even on a server that folds case. Proof: `dial_identity_tests.rs`.

**The mechanism is negotiated, never configured.** Two SASL mechanisms carry a bearer
token, and providers disagree about which:

| Provider | IMAP advertises | Source |
| --- | --- | --- |
| Gmail | `AUTH=XOAUTH2` **and** `AUTH=OAUTHBEARER` | **observed** |
| Yahoo / AOL | `AUTH=XOAUTH2` **and** `AUTH=OAUTHBEARER` | **observed** |
| Microsoft 365 | `AUTH=XOAUTH2` only | documented |
| Stalwart | both | documented |

⚠️ **Yahoo's row contradicts Yahoo's own documentation**, which presents `OAUTHBEARER`
as *the* mechanism for its IMAP and never mentions `XOAUTH2` there. The server
advertises both. Both real capability lines are captured verbatim in `sasl_tests.rs`, so
the preference order below rests on observed bytes rather than on a vendor page — which
is the difference between a fix and a guess, and here it inverted the answer.

So `sasl::select` reads the server's own `AUTH=` list and picks. Nothing above this
crate knows which provider it is talking to — a host that had to ask would be the engine
leaking its job outward ("Provider-neutral by default", `AGENTS.md`), and there is
deliberately **no knob**, because a caller able to pin a mechanism would be encoding the
provider in its configuration.

**`OAUTHBEARER` wins where both are offered, and the reason is testability.** Every
server this repo can reach offers both, so the preference decides only which of the two
code paths ever runs live — and `OAUTHBEARER` is the one more likely to be subtly wrong:
it is newer (RFC 7628, 2015), it carries a GS2 header and `host`/`port` pairs `XOAUTH2`
does not, and its rejection is acknowledged with `AQ==` rather than an empty line.
`XOAUTH2` is a decade-old de-facto standard whose exact bytes Google publishes. Given one
live proof to spend, it buys more on the standard mechanism. `XOAUTH2` stays the fallback
and is what a server offering only it (Microsoft 365) gets.

Preferring the other way round was the first attempt here, on the reasoning that
`XOAUTH2` is what every deployed client sends and is therefore the better-trodden path.
That is true, and it is the wrong trade: it would have left `OAUTHBEARER` — the riskier
implementation — running against **no** live server at all, since the argument that Yahoo
would exercise it rested on a documentation claim the server disproves.

- **Both protocols carry the same bytes**, which is why `sasl.rs` is protocol-neutral:
  IMAP frames the blob as `AUTHENTICATE <mech> <base64>` and SMTP as
  `AUTH <mech> <base64>` (RFC 4959 / RFC 4954). `OAUTHBEARER` is a GS2 header plus
  `%x01`-separated pairs — `n,a=<user>,^Ahost=…^Aport=…^Aauth=Bearer <token>^A^A` —
  and `XOAUTH2` the flatter `user=…^Aauth=Bearer …^A^A`. The `host`/`port` describe
  **the connection the response rides on**, so an SMTP submission sends its own host and
  port, never the IMAP session's; `port` is dropped rather than invented when the dial
  address carried no parsable one (RFC 7628 §3.1 makes it optional for a bearer token).
  The initial response is only sent inline where `SASL-IR` is advertised; otherwise the
  client names the mechanism, waits for the bare `+`, and sends the blob on its own line
  — the two-step form every server takes.
- **A rejected token answers with a challenge, not an error — and then waits.** Both
  mechanisms describe the refusal in base64 JSON (`{"status":"invalid_token",…}`) and
  will not send the tagged `NO` (or the SMTP `535`) until the client acknowledges: a
  single `%x01`, base64 `AQ==`, for `OAUTHBEARER` (RFC 7628 §3.2.3), and an **empty
  line** for `XOAUTH2`. A client that skips the acknowledgement does not get an
  authentication error, it gets a **stalled connection** — so this is not politeness, it
  is what turns an expired token into a failure a host can act on. The decoded challenge
  travels in the error, because it is the only place the server says *whether* the token
  was expired, wrongly scoped, or issued for another account.
- **A token is never downgraded into a password attempt.** A server advertising no OAuth
  mechanism fails with an `AuthUnsupported` error (class `Authentication`, and no replacement is
  asked for, since no token would be taken) naming what it *did* offer — the usual cause is an
  OAuth credential pointed at an account that only takes a password — and no credential
  reaches the wire.
- **Credential components are screened before encoding.** `%x01` is the key/value
  separator itself, so a token carrying one could append its own `auth=` pair; CR/LF/NUL
  would break out of the command line the base64 rides on. Rejected up front — the same
  guard `smtp.rs` applies to envelope addresses and `engine-rfc5322` to header values. `LOGIN`
  is screened too: its username and password go as quoted strings, which cannot carry CR, LF or
  NUL (RFC 3501 §9), and a CRLF in a password would end the line and send the rest as a command
  of its own. Each is a credential that cannot be presented (`Permanent`, a credential failure),
  refused before anything is written. `OAUTHBEARER`'s GS2 header names the account as a
  `saslname` (RFC 7628 §3.1, RFC 5801 §4), where `,` would end the field and `=` starts an escape:
  both are legal in a username, so they go escaped as `=2C` and `=3D`. `XOAUTH2` frames the name
  with `^A`, which the screen refuses, and `PLAIN` with NUL, likewise refused, so neither splits.
  Stalwart takes the escaped header (`live_imap_oauthbearer_name.rs`), but reads no
  authorization identity from it (STALWART-9), so the escaping is checked offline only; a server
  that reads the field is still needed to prove it live.
- **The pre-auth `CAPABILITY` is a third call, not a duplicate of the other two.** The
  session already asks before `STARTTLS` (is the upgrade offered?) and again after
  authenticating (what does *this* session get — servers advertise a different set once
  they know who is asking, which is why that one cannot be optimized away). An OAuth dial
  adds one in between, because the mechanism list and `SASL-IR` are only knowable before
  the credential is sent.
- **Getting a Yahoo token is the hard part, and it is not a code problem.** Yahoo does
  not self-serve mail scopes: `mail-r`/`mail-w` are granted only after a developer-access
  review (<https://senders.yahooinc.com/developer/developer-access/>). `tools/yahoo-oauth`
  drives the flow once that is approved — authorization code, no PKCE, out-of-band
  redirect, HTTP Basic at the token endpoint, all as Yahoo documents. Its `check` command
  prints the scopes a token actually carries, which is the first thing to look at when
  IMAP answers `AUTHENTICATE` with `NO`: a token minted without approved mail scope looks
  perfectly valid and opens nothing.

### Asking before there is a credential: `probe_imap_auth` / `probe_smtp_auth`

A host setting up an account has to decide **which credential to ask the user for**, and
that decision is only the server's to make. `probe_imap_auth(addr, server_name, security,
connector)` and `probe_smtp_auth(…, ehlo_domain, connector)` (`probe.rs`) dial, read the
pre-authentication `CAPABILITY` / `EHLO`, and return an `AuthOffer`: the advertised
mechanisms verbatim, plus `password` and `oauth`. They share `dial::open_secured` with
the real connect, so a probe is byte-for-byte the dial an account would make, minus the
credential.

- **Nothing is presented, and nothing is recorded against the account.** RFC 7628 §3.2.2
  lets a server describe its OAuth configuration — an `openid-configuration` URL
  included — in the challenge it returns when it *rejects* a token, so a client could
  discover the authorization server by sending a deliberately invalid one. This does not.
  It would leave a failed authentication on the user's account before they had signed in
  once, on the screen where they are most likely to give up, and the field is optional:
  Stalwart answers a bad token with a bare `NO [AUTHENTICATIONFAILED]` and no challenge.
  A host discovers the authorization server over HTTPS instead.
- **On a STARTTLS dial, the reading is the post-upgrade one.** A server commonly withholds
  its mechanism list, or advertises `LOGINDISABLED`, until the link is secured, so the
  cleartext capability describes a session nobody will use. Same on SMTP: the `EHLO` that
  negotiated the upgrade is not the one whose `AUTH` line counts.
- **`LOGINDISABLED` and "no `AUTH=` mechanism" are different answers.** The capability
  withdraws the `LOGIN` *command* (RFC 3501 §6.2.3), not the password: a server may
  disable it and still take `AUTH=PLAIN`, and a server advertising no mechanism at all
  still takes `LOGIN`. Reading either as "no password" hides the only route that works.
  Microsoft 365 is the case where both are true at once, and where the honest answer is
  that a password field would be a dead end.
- **SMTP has no such fallback.** Submission authenticates over SASL or not at all
  (RFC 4954), so an `AUTH` line naming no password mechanism means no password.
- **Every failure means one thing to a caller: the question went unanswered.** A refused
  dial, a bad server name, an unadvertised `STARTTLS` — a host offers what works
  everywhere (a password) rather than a sign-in that may not exist.
- **The `EHLO` domain is screened for CR/LF/NUL in `ehlo` itself**, not in each caller:
  the probe is the first thing a setup screen runs, and it takes the domain straight from
  a host, so the guard belongs where the command line is built (`converse` already
  screened the envelope addresses it owns). One CR would append a second SMTP command
  (RFC 5321 §2.3.8).

## SMTP submission

- **`submit_email`** runs the conversation `EHLO → [AUTH] → MAIL FROM → RCPT TO* →
  DATA`, then files the sent copy. The pre-generated `Message-ID` is on the message
  so the sent copy reconciles by it.
- **Message assembly (`engine_rfc5322::assemble_message`)** lives in the shared
  **`engine-rfc5322`** crate (the Graph adapter reuses it for `sendMail` in MIME
  format — `graph.md`), returning the engine-neutral `ProviderError`; `provider-imap`
  feeds its bytes to the SMTP `DATA` command. It is hardened against header injection:
  every interpolated value (`Message-ID`, addresses, subject, display names, and the
  `In-Reply-To`/`References` threading ids) is **rejected on CR/LF/NUL** (RFC 5322
  §2.2 / RFC 5321 §2.3.8 — otherwise a poisoned draft could inject headers or split
  the command stream), and a **non-ASCII subject or display name is emitted as an
  RFC 2047 `B` encoded-word**, never raw 8-bit bytes, so headers stay 7-bit clean.
  A **`Date` header is generated locally** (RFC 5322 §3.6 requires it; for an IMAP
  `APPEND` — a draft or the Sent copy — no server is in the loop to add one).
  For a reply or forward it also emits the **threading linkage** (RFC 5322 §3.6.4):
  `In-Reply-To: <id>` when `Draft.in_reply_to` is set and `References: <id1> <id2> …`
  (space-separated, each angle-bracketed) when `Draft.references` is non-empty — each
  control-char-guarded like the other ids and omitted when its field is empty, so a
  sent reply threads with its original (`threading.md`). An importance other than normal is
  written as `Importance: high|low` and `X-Priority: 1 (Highest)|5 (Lowest)` in every assembly
  (wire, filed copy, draft); normal writes neither. The body is normalized so a
  bare CR/LF never reaches the wire. Plain drafts emit `text/plain`; drafts with an
  HTML alternative emit `multipart/alternative`; CID-referenced inline attachments
  wrap the body in `multipart/related`; regular attachments wrap the result in
  `multipart/mixed`. Attachment header values are CR/LF/NUL guarded, binary
  attachment bodies are base64 encoded, and non-ASCII attachment filenames use
  RFC 5987-style `filename*` / `name*` parameters. (Long encoded-words are not yet
  folded into 75-octet runs — a later refinement.)
- **Which keywords a folder keeps: one rule, `permanent.rs`.** Every write that sets a keyword
  (the `APPEND` of a Sent copy, a draft or an import; the `STORE` of a report verdict or of a
  copy already placed) asks the folder's `PERMANENTFLAGS` (RFC 9051 §7.1), because a server that
  cannot keep a flag answers `OK` and drops it. A keyword is kept when the list names it, or,
  for anything but the four system flags, when it carries `\*`. With no `PERMANENTFLAGS` at all,
  RFC 9051 §6.3.2 says every flag can be changed permanently, read as every flag `FLAGS` names;
  creating a keyword it does not name is stated only by `\*`, so it is not assumed. One routine
  (`store_message.rs`) applies the rule for every `APPEND`: it opens the folder only when a
  keyword is asked for, once per folder, and a folder that refuses the `SELECT` gets the message
  without the keywords. The answer reports what was kept, never the filing's own flags
  (`\Seen` on a Sent copy, `\Draft \Seen` on a draft). The harness servers all list every
  system flag and `\*` (`tests/fixtures/select_inbox_*.txt`); a folder that names its keywords
  instead is pinned offline.
- **Keywords on the Sent copy.** The keywords of a draft's `sent_copy_metadata` ride the Sent
  `APPEND` as flags, by the rule above. Reading `PERMANENTFLAGS` needs a `SELECT`, which the
  first attempt issues only when the draft asks for keywords, so an ordinary send costs nothing
  extra; the retry reads it from the `SELECT` its probe already makes, and gives a copy it finds
  already placed the keywords with an idempotent `+FLAGS`. A refused `SELECT` or a failed
  `STORE` leaves them out rather than failing the placement. The receipt's `sent_copy_kept`
  names the ones the copy carries. The server stamps the copy's arrival time, so an asked one is
  neither sent nor kept. The repair (`refile`) sets them the same way and returns only the key,
  so what it kept is read from the next sync (`place.rs`, `tests/live_imap_sent_keywords.rs`).
- **Folder resolution.** The sent copy / draft is filed into the account's **real
  folder for the role**, discovered via the `\Sent`/`\Drafts` SPECIAL-USE attribute
  in a `LIST` (so a Gmail `[Gmail]/Sent Mail` or a localized name is honored), and
  only when the server advertises none does it fall back to creating the
  conventional `Sent`/`Drafts` name. This costs one `LIST` per submission (rare path).
  Where the server advertises `CREATE-SPECIAL-USE` that folder is created **with** its role,
  `CREATE "Sent" (USE (\Sent))` (RFC 6154 §3), so the next lookup, this client's or any
  other's, finds it by the role whatever it is called; a refusal of the role falls back to the
  plain `CREATE`, since the copy needs a folder more than the folder needs its role.
- **Three transports.** `ImapConfig::with_smtp(addr)` is **plaintext, no auth** — for
  an MX that accepts local mail (the fixture's port 25). `with_smtp_tls(addr,
  server_name)` is **implicit TLS + `AUTH`** (port 465) using the account credentials and
  the injected connector. `with_smtp_starttls(addr, server_name)` is **STARTTLS + `AUTH`**
  (port 587): the client connects in the clear, `EHLO`s, upgrades the socket with
  `STARTTLS`, re-`EHLO`s over TLS, then authenticates — it **fails** if the server does
  not advertise `STARTTLS` (no cleartext auth). Which `AUTH` runs follows from the
  credential (**Authentication** above): `AUTH PLAIN` for a password, `AUTH XOAUTH2` /
  `AUTH OAUTHBEARER` for an access token. AUTH is only ever attempted once the stream is
  secured (implicit TLS, or after the upgrade), never in the clear — which matters more
  for a token than for a password, since a token grants the whole mailbox and is
  replayable until it expires.
- **`EHLO`'s extensions are read line by line, never from the joined reply.** An
  extension keyword only means anything at the start of its own line, so flattening the
  reply first lets a server's greeting prose answer a question it was never asked — the
  SMTP twin of the `Response::untagged` trap that had Dovecot's `List completed …` line
  read as a mailbox. `read_reply_lines` is the form both the `STARTTLS` check and the
  mechanism list use; `read_reply` (joined) stays for replies whose content is prose. The upgrade is negotiated in `smtp::negotiate_starttls` (greeting
  → `EHLO` → `STARTTLS`), then the caller TLS-wraps the socket and the conversation
  continues over `smtp::send_after_starttls` (which skips the greeting a server does
  not re-send post-upgrade). Data buffered past the `STARTTLS` `220` is rejected — a
  command-injection guard (CVE-2011-0411 class), so injected cleartext never crosses
  the TLS boundary.
- **Per-recipient acceptance/rejection** is captured from each `RCPT TO` reply (a
  `250` accept, a `550` reject). The message still goes to the accepted recipients;
  if none accept, it is a permanent rejection with no `DATA`.
- **A server that stops answering never holds a send** (`deadline.rs`, by the shared
  `Deadlines` of `deadlines.md`). The TCP connect and the TLS handshake are each bounded by
  `dial` (30 s); the greeting and every reply before the end of the message by `reply`
  (1 min); each 8 KiB piece of a write by `stall` (1 min); the reply to the final `.` by
  `submission` (10 min, RFC 5321 §4.5.3.2.6). A bound that fires is an `Io` `TimedOut`, so it
  is classified exactly as a connection lost at the same point: **retryable** anywhere before
  the end of the message, because nothing has been submitted and the outbox may send it
  again, and **ambiguous** after it (below), never retried. Unbounded, a server that accepts
  the connection and never speaks (a paused process behind a port forwarder, a captive
  portal, a dead NAT mapping) holds a send forever, in no queue the host can retry or the
  user can edit. The probes (`extensions`, `negotiate_starttls`) share the same reads and
  bounds, and the IMAP dial (`dial::open_secured`) shares `dial`.
- **The `.` that ends `DATA` is the point of no return.** The message text goes first, then
  the hand-over is recorded (`providers.md`), then the `.` line, written by
  `SmtpStream::write_terminator`, which takes the proof of the record. A record that fails
  drops the connection mid-`DATA` with nothing queued (RFC 5321 §4.1.1.4), and the send is
  retried; a `.` that could not be written is as ambiguous as a lost reply.
- **Post-`DATA` disposition.** `2xx` → delivered; `5xx` → permanent rejection;
  `4xx` → transient (retryable: the message was not queued). Anything else once the message bytes
  are on the wire is **ambiguous**, never a plain transport error, so an already-sent message is
  never reported as a clean failure: a dropped connection, a reply that did not come within the
  `submission` bound, a malformed final reply, one whose lines are of different classes (`250-…`
  then `550 …`; RFC 5321 §4.2.1 requires one code on every line), or one that neither accepts nor
  refuses the message (`1xx`, a stray second `354`, a code outside `2xx`–`5xx`). In the reply to
  any other command the last line's code is the answer, whatever the lines before it say. The
  ambiguous case becomes `ProviderError::needs_confirmation`, which
  `engine_sync::submit_mail` routes to `PendingOutcome::NeedsConfirmation` rather
  than `Failed` — so the outbox never blind-retries and risks a double-send
  (`providers.md`). This is the one cross-crate touch the slice added:
  `engine-provider`'s `ProviderError` gained `needs_confirmation`/
  `requires_confirmation`, and `engine-sync`'s outbox honors it.
- **Sent placement never fails a send, and is never silent.** Delivering and filing are
  two operations here — SMTP dials fresh per send, the `APPEND` rides a pooled IMAP
  connection that may have died since it was last used — so a connection that went stale
  delivers the mail and loses the copy.
  Three rules follow, and the third is the one that was missing:
  1. A delivered send is **never** returned as an error for a filing failure. The mail has
     gone; a caller that saw `Err` would re-send it. So the copy is assembled before the send,
     `Bcc` header included: a value no header can carry refuses the message while it is still here.
  2. The placement is **retried once on a connection proved alive** (`acquire_checked`: a
     parked one that answers `NOOP`, else a fresh dial), because a dead pooled connection
     is the expected cause, not an exotic one — the failed one is discarded, not parked. The retry first asks whether the copy
     is already there (`UID SEARCH HEADER Message-ID`, `place::find_placed_copy`) —
     `APPEND` is not idempotent, and a first attempt that committed but lost its response
     must not become two copies in Sent.
  3. When neither attempt files it, the receipt says so: `SentCopy::Unfiled { detail }`,
     carried through `engine_sync::SubmitOutcome` to the host. **Nothing later can
     rediscover this** — there is no copy on the server to reconcile against — so a host
     that drops the outcome drops the fact for good. A receipt unable to express it means a
     delivered message leaves no trace in the sender's Sent folder while every layer reports
     success.
  4. The host can then ask for the repair: `Provider::file_sent_copy` (→
     `ImapProvider::refile`, reached through `Engine::file_sent_copy`) files the copy of an
     already-delivered message and **sends nothing**. It is what a "try again" control calls,
     so it probes on *every* attempt, first connection and retry alike — a button gets
     pressed twice. It is deliberately **not** outbox-mediated: the outbox exists so a side
     effect is neither lost nor repeated across a crash, and this one is idempotent by
     construction and safe to ask for again.

  With UIDPLUS the `APPEND` returns `[APPENDUID validity uid]` → the receipt carries the
  real Sent key (the same key the next Sent sync synthesizes); without it the receipt key
  is `Message-ID`-derived and the copy reconciles when Sent is synced.
- **A `LIST` name is three things, and they are not the same string.** The **wire form** is
  what the server said, modified UTF-7 on rev1 (RFC 3501 §5.1.3), so `Travel &- Expenses` is
  one folder. The **id** is that name decoded (`utf7::decode`), whole path included: it is
  what `SELECT`/`APPEND`/`CREATE` are given, with `crate::transport` putting the wire form
  back, and what every `imap:v…:u…@folder` key embeds, so a message does not re-key the day a
  server starts offering rev2. **The inbox's id is always `INBOX`**, as is the parent id of a
  folder inside it: the reserved name is case-insensitive (RFC 9051 §5.1) and a host binds the
  inbox by it, so Yahoo's `Inbox` as an id would sync the same mailbox twice under two scopes.
  The folder writes resolve `INBOX` back to the listed spelling for the paths they send. The
  **display name** is the folder's own, the last segment of
  that path, with the nesting carried by `Mailbox::parent` instead. There is deliberately no
  general encoder: no name this crate sends originates from a decoded one.
- **The folder list is a tree, and IMAP is the only transport that spells it in the name.**
  `LIST` gives a flat set of delimiter-joined paths plus the delimiter itself, per row
  (`Archive/2024`, or `INBOX.Archive.2024` on a Courier-shaped namespace); JMAP and Graph
  hand the nesting over as an explicit parent id. So `mail::mailbox_from_list` splits the
  path at the **last** delimiter: the part before it is the parent's id, the part after it is
  the name.
  A host drawing a tree would otherwise indent a row reading `Archive/2024` underneath one
  reading `Archive`. Two traps, both pinned by `mail_tests.rs`: a delimiter at offset `0` is
  **not** a split (`/Archive` and `.Archive` are rooted namespaces, not children of a
  nameless folder), and a `NIL` delimiter means a flat namespace, where a slash in a name is
  a character the user typed. Role matching stays on the **whole** path, so a folder someone
  called `INBOX` inside another one is an ordinary folder.

  **An escaped delimiter is split on as well, and that is a decision, not an oversight.** IMAP
  defines no way to put the delimiter inside a name, so a server holding a folder someone called
  `29/01/2021` has to invent one; Proton Mail Bridge's is a preceding backslash, and it sends
  `29\/01\/2021`. Honouring that escape recovers the name the person typed, and is still the
  wrong answer here, because Bridge lists a **row per fragment** too (`…29\`, `…29\/01\`,
  `…29\/01\/2021`, three rows for one label, the first two with no `STATUS` behind them). Split,
  and those rows are the chain's own links, which is what Thunderbird and Apple Mail draw, both
  greying the intermediates out. Honour the escape, and they become siblings beside the folder
  they are fragments of: one label, three entries. A folder pane that agrees with every other
  client beats one that is privately more correct. Bridge is splitting its own escaped string,
  which is the bug this rule declines to have twice.

  Gmail reads its hierarchy out of a name too and lands elsewhere, because nothing hands it
  fragment rows: `provider-google`'s `nest_labels` splits only where the prefix is a label the
  account actually has, so `Work/Clients` with no `Work` beside it stays one label.
- **A level of the tree that holds no mail stays in the list, as `Mailbox::selectable: false`.**
  `\Noselect` rows (Gmail's `[Gmail]`, the parent of a folder made inside one nobody made) are
  where their children hang, so dropping one orphans them; `SELECT` or `STATUS` on one is an
  error, so a host neither opens nor syncs it, and `unseen` never probes it. `\NonExistent`
  implies `\Noselect` (RFC 9051 §7.3.1), and **the same folder can arrive either way**: for a
  parent nobody created, Dovecot answers the plain `LIST` with `\Noselect \HasChildren` and the
  extended one (`RETURN (…)`, which is what this crate sends wherever it is offered) with a bare
  `\NonExistent`. So `mail::mailboxes_from_list` keeps a `\NonExistent` row while a listed
  folder sits beneath it and drops it otherwise, when it names nothing a host could draw.
  Stalwart never produces either: it makes a real parent. `live_mailbox_writes` pins both.
- **An unknown escape in a quoted string is kept, not refused.** `QUOTED-CHAR` allows `\` only
  before `"` or `\` (RFC 9051 §4.3), so anything else is a server getting it wrong. A protocol
  error there is scoped to the whole response rather than the one string, so refusing takes every
  mailbox or message on the line with it, and one folder nobody can name costs an account its
  entire `LIST`. `tokenize` keeps both bytes verbatim, so the name survives to be split like any
  other; what the escape *means* is the folder-list rule's business, not the tokenizer's.
- **Import (`MailImporter`, the `import` feature, `import.rs`).** Reached through
  `Provider::mail_importer`, which `ImapProvider` answers with itself. Each message is stored by
  the one routine a Sent copy and a draft use (`store_message.rs`), into the mailbox it names:
  one per message, so `max_mailboxes` is 1 and more is refused before anything is sent. Its
  keywords ride the `APPEND` by the one rule above (a folder that refuses the `SELECT` takes the
  message without them), and `ImportedMessage::kept` says which. The arrival time goes as the
  `INTERNALDATE` (`"dd-Mon-yyyy hh:mm:ss +0000"`, UTC) in the whole seconds one holds, which is
  the time `kept` reports; a time before year 0 has no `date-year`, so it is left for the server
  to stamp. The stated size is `APPENDLIMIT=<n>` (a bare `APPENDLIMIT` is per mailbox and states
  none). A tagged `NO` or `BAD` in place of the continuation is a refusal of that message alone,
  and `TOOBIG` (RFC 7889) is `item_unavailable`. `APPEND` is not idempotent, so the transport
  says which side of the point of no return a failure fell on (`AppendFailure`): until the
  literal's closing CRLF is written nothing is stored; from that write on, one that fails
  included, only a tagged `NO` or `BAD` is a refusal and any other end is
  `requires_confirmation`. Either ends the batch, the connection is discarded, and every later
  message is answered "not sent". `import_cursor` is the folder's sync cursor from the `SELECT` a
  pass opens it with, so a delta from it through a provider bound to the folder lists what was
  stored after it (`live_imap_import.rs`, Stalwart and both Dovecot revisions, through the
  shared `engine_provider::import::conformance` check the JMAP suite runs too). A server may add
  keywords of its own: Stalwart files every stored message `$hasattachment` or
  `$hasnoattachment`.
- **A `NO` naming the target's state carries the neutral reason** (`ImapError`'s conversion,
  `providers.md` → "Import"): `OVERQUOTA` is `TargetRefusal::StorageFull`, `TRYCREATE` and
  `NONEXISTENT` are `NoSuchContainer`, `NOPERM` is `ReadOnlyContainer`. Each was
  `InvalidState` already; the reason says which, under the engine's own words. A `BAD` never
  is one: it is the request's fault. A refused `CREATE` or `RENAME` carrying
  `[CANNOT]` (Dovecot: too long, adjacent delimiters) is `NameRefused`, except where a rename
  changes the parent or a create's parent is `\Noinferiors`: there `[CANNOT]` may as well say
  the parent cannot hold the folder, and keeps its class. The adapter's own refusals of an
  empty name, a delimiter in it or a top-level `INBOX` are `NameRefused` too. `[LIMIT]`,
  `[CONTACTADMIN]` and a bare `NO` are as likely a folder count, a permission or a quota, so
  they keep their class. Stalwart answers a bare `NO` to a name too long or too deep: there a
  refused name cannot be told from any other refusal. Live: `live_mailbox_name_refusal.rs`.
- **`put_draft` / `delete_draft` (no SMTP).** A draft is `APPEND`ed into the account's
  Drafts folder (resolved by `\Drafts` SPECIAL-USE, else creating `Drafts`) flagged
  `\Draft \Seen`, so keeping a draft works against any IMAP server even where SMTP
  submission cannot. The keywords of the metadata `put_draft` is given ride the same `APPEND`, by
  the one rule (`permanent.rs`), reported in `DraftReceipt::kept` either way. Unlike Sent placement an `APPEND` failure surfaces: saving the
  draft is the whole op. One whose answer was lost needs confirming, since a second `APPEND` could
  store a second draft. `ImapProvider::save_draft` remains as the first-save
  convenience the example and the live suite use, and is the same code path.
- **A re-save is `APPEND` then `UID STORE +FLAGS (\Deleted)` + `UID EXPUNGE`, in that
  order, and the removal may fail without failing the save.** An IMAP message is
  immutable, so "replace" is two commands with nothing around them; appending first
  means a partial failure leaves the user two drafts rather than none, which is the
  right way round for a message nobody has sent. Returning an error once the new copy
  is stored would be worse still: it would deny a save that was made. The key
  therefore **moves** on every save, and the caller keeps whatever `put_draft` returned.
- **A key minted without UIDPLUS names the draft by its `Message-ID`.** `APPENDUID`
  (RFC 4315) gives the real key where the server offers it; otherwise the key is
  `draft:<Message-ID>`, and removing it has to `SEARCH HEADER Message-ID` in the Drafts
  folder before it can address anything. Without that path a draft on a server lacking
  UIDPLUS would accumulate one copy per save, which is the failure worth the extra code.
  **A re-save searches before its `APPEND`**: a host may keep one `Message-ID` across saves, so
  afterwards the search would answer the copy just stored. Without `UID EXPUNGE` the superseded
  copy is only marked `\Deleted`, which is safe for this one message: it has been replaced.
- **A removal whose `UIDVALIDITY` moved is a `Conflict`, not a success.** The UID now
  names a different message, and deleting it would delete someone else's mail; the
  caller re-syncs instead. A UID the folder simply no longer holds is a `UID STORE`
  no-op, so deleting a draft that is gone is done.

## Rules and the reply over ManageSieve

An IMAP account's mail rules and out-of-office reply live on a ManageSieve service (RFC 5804) beside
the mailbox, as one Sieve script. `src/managesieve/` is that client, a module of this crate because
it serves the same account: the account's TLS connector, credential source, SASL mechanisms and
connection budget (`docs/design/filters-and-out-of-office.md`, decision 7, and "As built in slice
3" there).

- **Configured, not discovered.** `ImapConfig::with_managesieve(addr, server_name)`; no SRV lookup.
  `STARTTLS` is the protocol's one transport and is required.
- **Labels are keyword flags.** The dialect's vocabulary (`engine_sieve::dialect::vocabulary`,
  shared with JMAP Sieve) applies labels on the Keyword axis where `imap4flags` is listed: a
  rule's `addflag` of a keyword that is a label (`LabelId::is_label_keyword`) reads as
  `Action::AddLabels` of `LabelId::Keyword`, any other flag as `AddKeywords`. A label of another
  axis (a category, a Gmail label) is not held, and an import does not translate it.
- **Probed in the background once connected, optional to the account.** `ImapAccount::connect`
  returns as soon as the first IMAP connection is up; the ManageSieve service then reads the
  greeting and the capabilities over TLS (no credential) in a task of its own
  (`reach::Prober`), under the probe's own deadline (`reach::PROBE_DEADLINE`, 10 s), and sends
  `LOGOUT` without waiting for its answer. Nothing waits for the task, so an endpoint that drops
  packets delays no connect and no dial; the service holds it and aborts it when dropped
  (`reach::ProbeTask`, the newest probe's by generation), and the pool's dial reaches the service
  through a `Weak`, so the service, and its probe, end with the account's providers. The probe's
  socket takes no slot of the budget: one socket, one probe at a time, 10 s at most.
  While the account's first probe runs, every provider of the account (not a shared store's)
  answers `mail_rules()` and `vacation()`, and each call waits for it before it dials
  (`ManageSieve::with_session`); a later probe is waited for by nothing, the last finding standing
  until it lands. Success: `ConnectStep::Negotiated("ManageSieve", …)`, `mail_rules()`, and
  `vacation()` where `vacation` is listed (a reply call where it is not is refused before
  dialling). A failure or a timeout: `ConnectStep::Unavailable { service: ManageSieve, class }`,
  neither is offered, and a call is refused without dialling, `Retryable` where the probe got no
  answer (`SieveError::NotReached`), `item_unavailable` where it was told no (`NotOffered`). Both
  steps arrive after `connect` returns, and not at all if the account is dropped first. A
  `Retryable` failure is probed again when a later dial starts, as is any after `invalidate()`; a
  permanent one (no `STARTTLS`, not ManageSieve) waits for `invalidate()`. After any failure no
  probe starts for `PROBE_BACKOFF` (5 min), so a blackholed endpoint is dialled at most once per
  backoff; a probe ended unfinished is wanted again (an unlanded first one offers nothing), and a
  want that comes while one runs is kept for the next. The whole state sits behind one `watch`
  channel, read and changed under its lock (`probe_state::ProbeState`). Mail works either way. An
  offer does not mean signing in works: a `Credential::ActingAs`, or a token against a
  `PLAIN`-only server, fails at the first call.
- **A session per call, in the budget.** `ImapPool::reserve_other` takes a permit (closing the
  longest-parked IMAP socket when the shelf and the slots in use would pass the ceiling); the
  session dials, signs in (`AUTHENTICATE "PLAIN"` with `sasl::plain_response`, or
  `OAUTHBEARER`/`XOAUTH2`) and works, within `SESSION_DEADLINE` (2 min); past it, after a write
  went out, the call answers needs-confirmation. `LOGOUT` then goes out outside the deadline,
  unawaited, so a slow answer to it never puts a finished write in doubt. The credential is asked
  as `CredentialProtocol::ManageSieve` for `sieve://<server name>:<port>`. A `Credential::ActingAs`
  is refused before sending (`ImapError::Credential`, `Permanent`), as SMTP refuses it: `PLAIN`
  with an authorization identity over ManageSieve has not been proven on a harness server yet.
- **The wire.** No tags: one command at a time, its response ends at `OK`, `NO` or `BYE`. Strings
  are quoted where they can be, else sent as `{n+}` literals (a script always is). A refusal keeps
  its response code (`NONEXISTENT`, `ACTIVE`, `QUOTA/…`, `TRYLATER`) and never the prose, which
  quotes the script. A `NO` to `AUTHENTICATE` is a refused credential (one replacement asked),
  except `TRYLATER` (retryable) and `TRANSITION-NEEDED`/`AUTH-TOO-WEAK`/`ENCRYPT-NEEDED`
  (authentication, no replacement).
- **Rules and reply.** `managesieve::state` picks the script (as JMAP does) and hashes the list and
  the script into the version; `rules` and `vacation` implement the traits over
  `engine_sieve::dialect`, the reply as Roundcube's reply rule (`dialect::reply`), an HTML reply
  as `vacation :mime` with a `multipart/alternative` of a text and an HTML part. Its
  vocabulary says a body is required (`requires_body`, `VacationPart::Body`): a reply with neither
  text nor HTML is refused where it is **on**, by `refuse_unheld_vacation` before the script is
  read, as `ReplyRefusal::NoText` would refuse it at render. A reply that is **off** is never sent
  and needs none (#452): where the script holds no reply rule, `write_reply` returns the script
  as it is and `set_vacation` stores nothing (turning off a reply the account never had is a
  no-op success, so a host that reads the default reply, turns it off and writes it back works);
  where it holds one, the rule is switched off with the words it has. A bare top-level `vacation`
  outside the `if … { vacation … }` reply-rule shape is no reply rule to the dialect: the account
  reads as off, turning it off writes nothing, and that `vacation` goes on running. The guard is
  `Absent`; a stale base is refused in the write's own session. The receipt says whether the
  rules written run (`RulesReceipt::activation`): a write never switches the script on or off.
  **No rule files by id here**: `fileinto :mailboxid` names an RFC 8474 `MAILBOXID`, and this
  adapter knows a folder by its name, so the vocabulary leaves `FileIntoId` out
  (`RuleVocabulary::without`), and a rule another client wrote with `:mailboxid` is read carried
  whole (`engine_sieve::dialect::folder_ids_carried`) and copied back as it was, never handed to a
  host as one of its folder ids. A folder's id here is its full name, which `fileinto` takes, so
  the vocabulary says the ids are paths (`RuleVocabulary::with_folder_ids_as_paths`) and
  `RuleMailbox::for_folder` names a folder by its id as a path where no role names it. Live tests
  file by a top-level folder's path (`live_provider_tests.rs`), but none calls `for_folder` or
  `folder_in`; a nested or non-ASCII name follows RFC 5228 §4.1, and the round trip through the
  adapter's writer and reader is proven offline only (`managesieve/rules_folder_tests.rs`).
- **Import** (`managesieve/import.rs`, the `import` feature): `RulesImporter` through
  `engine_provider::import::append_rules` and `import_reply` over the same service
  (`providers.md`, "Importing rules and the reply"), answered by `Provider::rules_importer`
  wherever `mail_rules` is. No rule files by id here (above), so a rule filing by id loses that
  action: `MissingMailbox` where the host's `FolderMap` does not hold the folder, `NotExpressible`
  where it does; a host names an IMAP target's folders by path. A rules import never stops a
  running reply here either: the write refuses where the server's reply script runs and it lists
  no `include`, as an edit does, and the reply's own write refuses to switch stored rules on.
- **Proven live** on both harness servers (`managesieve/live_tests.rs`,
  `live_provider_tests.rs`, `live_reply_html_tests.rs` for an HTML reply, which on Stalwart is
  delivered and answered with both parts, and `live_import_tests.rs` for the import, which CI's
  Dovecot job runs with `--features import`); offline over the captured responses in
  `tests/fixtures/managesieve/`. Stalwart's `HAVESPACE` says yes to any size (STALWART-10), so
  nothing asks it before storing.

## Mail mutations

- **`edit_mail`** applies a provider-neutral `MailEdit` to the bound mailbox over the
  open session (`mutate.rs`; the `Provider` impl is a thin lock-and-call). The crate
  advertises `Capabilities::mail_writes` **unconditionally** — `UID STORE`/`MOVE`/
  `EXPUNGE` need no extra config, unlike submission which is gated on a configured SMTP.
- **`SetKeywords`** → `UID STORE +FLAGS.SILENT (...)` for the `add` set and
  `-FLAGS.SILENT (...)` for the `remove` set (one command per non-empty side; both
  empty is a no-op). The keyword↔flag mapping is `keyword_to_flag`, the inverse of
  the read path's `flags_to_keywords`: `$seen`/`$flagged`/`$answered`/`$draft` →
  `\Seen`/`\Flagged`/`\Answered`/`\Draft`, every other keyword (other system
  keywords, custom keywords) → a bare IMAP keyword atom. `.SILENT` suppresses the
  per-message `FETCH` echo, so no response parsing is needed.
- **`MoveTo`** → `UID MOVE <uid> "<dest>"` (RFC 6851), an atomic server-side move.
- **`SetMailboxes`** and **`SetCategories`** are refused (`InvalidState`) before anything is
  sent: an IMAP message is in one folder, and its labels are keywords (`SetKeywords`).
- **`Delete`** (permanent, not a Trash move) → `UID STORE +FLAGS.SILENT (\Deleted)`
  then `UID EXPUNGE <uid>` (UIDPLUS, RFC 4315: only the named UID is expunged, so a
  concurrent `\Deleted` elsewhere is not collaterally removed). **A server that advertises
  neither `UIDPLUS` nor `IMAP4rev2` is asked nothing**: the edit, and a draft's removal, is
  `InvalidState` before the `UID STORE` (`Negotiated::may_expunge_by_uid`). Marked and not
  expunged, the message would stay in sight until any client's `EXPUNGE` destroyed it. A move to
  Trash still works there.
- **UIDVALIDITY guard.** Every edit first `SELECT`s the target key's mailbox and
  checks the returned `UIDVALIDITY` against the key's. A mismatch means the UID space
  was renumbered and every prior key is stale, so the edit is a **`Conflict`** (the
  caller re-syncs, then retries) rather than a blind write against the wrong message.
  An unparseable target key is `InvalidState` (rejected before any command).
- **A UID the mailbox no longer holds is a `Conflict`.** A server ignores a UID it does not have
  and answers `UID STORE`, `UID MOVE` and `UID EXPUNGE` of it with `OK` (RFC 9051 §6.4.9; Stalwart
  and both Dovecots do), so an edit or a report of a message that was moved would be recorded as
  made. `target::select_message` asks `UID SEARCH UID <uid>` after the `SELECT` and before the first
  change; the round trip is the cost, and a message that leaves between the two is still missed. A
  draft's removal does not ask: a draft that is gone is what it wants.
  So a change of keywords made after a move that waited would be lost, and the outbox makes it
  first (`store-and-sync.md`, "Ops on one resource"). A permanent delete asked for behind a move
  that waits is made after it, and is a `Conflict`: the message stays where it was moved. So is a
  move out of the folder a waiting move or report puts the message in: it stays in that folder (#518).
- **Once a changing command is being sent, only its tagged `NO` or `BAD` says it was not done.**
  `UID STORE`, `UID MOVE`, `UID EXPUNGE`, `CREATE`, `RENAME` and `DELETE` go through
  `Connection::write_command`: a connection that fails, a `BYE`, a silence and a line that is no
  completion are all `ImapError::Unanswered`, which needs confirming and is never sent again. A
  second `UID STORE` would set a flag another client cleared since, and a second `\Deleted` would
  destroy a message somebody undeleted. Every write follows a command that reads (`SELECT`,
  `LIST`), so a pooled connection that died at rest fails there, where it is still `Retryable`.
- **An edit of several commands is not started again once one was carried out.** Both sides of a
  `SetKeywords`, `\Deleted` then `EXPUNGE`, a report's keywords then its move, a folder tree's
  delete, a trash that empties folders and a label's delete: a failure after the first, a refusal
  and a failed read between two commands included, needs confirming (`engine_provider::Steps`,
  `providers.md`). Started again, a tree's delete would read the tree as it is by then and delete a
  folder another client made in place of a deleted one, and a trash would move back what was taken
  out of it. **A `NO` to a `MOVE` or a `STORE` of several messages is a step that may have been
  made**: the server can have changed some of them first (RFC 6851 §3.3, RFC 9051 §6.4.6). Proof:
  `mail_write_outcome_tests.rs` and `several_steps_tests.rs`, through the outbox's drain, and
  `live_imap_lost_answer.rs`.

## Labels (`MailLabels`)

`ImapProvider::mail_labels` (`keyword_labels`) is the keyword account, as for JMAP
(`LabelSupport::keywords()`, no list, create answers the minted keyword, rename and recolour send
nothing). **Delete walks the store's selectable folders** (the `LIST` of `sync_mailboxes`, so a
shared store stays inside its own): `SELECT`, then `UID SEARCH KEYWORD <kw>` and `UID STORE <set>
-FLAGS.SILENT (<kw>)` in batches of 500 UIDs (lowered to `MESSAGELIMIT`), repeated until the search
finds none, so a search a server cuts off is asked again; a round that changed nothing is an error.
A folder is left as it is when its `SELECT` answers `NO`, a store answers `NO [READ-ONLY]`,
`[NOPERM]` or `[AUTHORIZATIONFAILED]`, or its name cannot be sent. Every other refusal, `NO [LIMIT]`
included (it can mean too many keywords), fails the delete, and once a message lost the keyword the
failure needs confirming; deleting the label again finds only what still carries it. A keyword the protocol uses itself (`\Seen`, `$junk`, ...) is no label:
`LabelChange::check` refuses it. Live: `tests/live_imap_keyword_labels.rs` (a probe in Drafts and one in Trash
lose the keyword, a control keeps its own, all stay).

## Folder writes

`edit_mailbox` applies a neutral `MailboxEdit` over the provider's one session
(`mailbox_write.rs`; the `MailboxWrites` impl is a lock-and-call).
`Capabilities::mailbox_writes` is unconditional: `CREATE`, `RENAME` and `DELETE` are base
protocol on both dialects.

- **The key is the path, so it moves.** A folder's path is built from the parent's path, the
  hierarchy delimiter `LIST` reported for it, and the leaf name. `RENAME` changes that path and
  the server renames every folder beneath it too (RFC 9051 §6.3.6), so every receipt names the
  path the folder has **after** the edit. Each edit starts with one `LIST` and judges against
  it.
- **Names.** The adapter refuses exactly what IMAP cannot carry as one level, and nothing more
  (`providers.md`): an empty leaf, CR, LF or NUL (a quoted string cannot hold them), a leaf
  carrying the delimiter, which would make levels nobody asked for, a subfolder on a server
  whose delimiter is `NIL`, which has nowhere to go, and a top-level folder called `INBOX`. The
  delimiter is the one the edit's `LIST` reports, so these are judged after that read and before
  any command that changes the tree; all are `InvalidState`. An edit of the store's Inbox is
  refused before the `LIST`. A tab, a surrounding space, or a `/` on a server whose delimiter is
  `.` are the server's to judge. The top level is the store's: for a provider bound to a shared
  store it is below the store's root (see "Shared mailboxes"). Names go through `quoted_name`,
  so rev1 sends modified UTF-7 (`Reçus` → `Re&AOc-us`).
- **`Create`** → `CREATE "<path>"`, then `SUBSCRIBE`. A path the `LIST` already holds is not
  created again, and `NO [ALREADYEXISTS]` is success: the folder asked for is there.
- **A create with a role** → `CREATE "<path>" (USE (\Archive))` (RFC 6154 §3). A client must
  not send `USE` unless the server advertises `CREATE-SPECIAL-USE` (§3), a capability apart
  from `SPECIAL-USE`; RFC 9051 does not fold it in (Appendix E item 2 takes only SPECIAL-USE's
  attribute list, and rev2's `create` takes no parameters, §9), and it needs no `ENABLE`
  (`Extension::CreateSpecialUse`). One answer, `Negotiated::may_create_with_role`, decides it
  for the capability, a folder write and the sent copy's fallback folder: `CREATE-SPECIAL-USE`
  advertised **and** roles readable back (`SPECIAL-USE` advertised, or rev2, where they are base
  `LIST` data), since without them a landed retry could not be told from someone else's folder
  nor the role confirmed. `Capabilities::mailbox_create_role` is that answer, and the adapter
  refuses on it. Where it is false, or the role has no attribute (the inbox, which IMAP names by
  its name; `ServerRecords`, `ChatHistory`, any `Other`), the create is refused before the
  `LIST`, as `InvalidState` with a `CreateRoleError` source (`providers.md`). The rule is
  checked again on the live session, since the capability was read at the first connect and a
  redial may land on a backend that does not advertise it. After an `OK`, one `LIST "" "<path>"`
  reads the role back, asking `RETURN (SPECIAL-USE)` where `SPECIAL-USE` is advertised (on rev2
  without it the role is base `LIST` data); a folder without it is `CreateRoleError::NotKept`,
  the one refusal with a side effect: the folder is subscribed as any created folder is, never
  deleted, and named in the error. A folder the `LIST` already holds at the path is the retry only if
  it carries the attribute; without it, it is a `Conflict`. `NO [USEATTR]` is told apart by the
  `LIST`, never by the prose: another folder of the store holding the attribute is a
  `Conflict`, none is `InvalidState` (the server will not give that role). `NO [ALREADYEXISTS]`
  lists again to see the attribute. RFC 6154 lets a server take the role from another folder or
  let two share it instead; that is the server's choice and the create succeeds.
- **`Update`** → `RENAME "<from>" "<to>"`. `NO [NONEXISTENT]` or `[ALREADYEXISTS]` is a
  `Conflict`, as is a destination the `LIST` already holds (refused without a request).
- **`Trash`** → `RENAME` under the Trash folder. Where Trash is `\Noinferiors`, or the
  `RENAME` is refused with `[CANNOT]`, the folder is emptied instead: each selectable folder of
  the subtree is `SELECT`ed and `UID MOVE 1:* "<Trash>"`, then the subtree is deleted. The
  receipt is then `removed()`, because no folder remains.
- **`Delete`** → `DELETE` of the folder and everything beneath it, deepest first, after an
  `EXAMINE "INBOX"` so no session holds a mailbox that is about to go. `NO [NONEXISTENT]`
  and a target the `LIST` does not hold are success.
- **Subscriptions do not follow a `RENAME`** (RFC 9051 keeps them apart from the mailbox), and
  a client listing only subscribed folders would lose a folder we moved. So a rename
  unsubscribes each old path of the subtree and subscribes each new one, and a delete
  unsubscribes. A refusal of either is ignored: the folder change itself went through.

The role on create is pinned offline (`mailbox_write_role_tests.rs`: the `USE` bytes, nothing
sent where unadvertised or formless, each refusal's class). `tests/live_mailbox_create_role.rs`
reads each server's `CAPABILITY` on a raw session and holds the adapter's capability to it.
Observed:

| | `CREATE-SPECIAL-USE` | what happens |
|---|---|---|
| Stalwart | advertised | the adapter's `CREATE … (USE (\Archive))` makes a folder that lists with `\Archive`, and a retry meets it. A second folder asking for a role another holds is refused, `NO [USEATTR] A mailbox with role 'archive' already exists.`: one folder per role, as on its JMAP. The adapter reads that as a `Conflict` (the `LIST` shows the holder), and the first folder keeps the role |
| Dovecot rev1 and rev2 (2.4.4) | **not** advertised | the adapter refuses and sends nothing. Sent raw anyway, `CREATE "x" (USE (\Archive))` answers `OK Create completed` and makes the folder **without** the attribute: a plain `LIST` shows `(\HasNoChildren)`, one asking `RETURN (SPECIAL-USE)` shows no flags, and the adapter's folder list gives it no role. `\Archive` is held there (the harness gives its `Archive` that role, and the same session lists `Archive` with `\Archive`, so the listing can show a role); the test asks for the unheld `\Flagged` too |

**Dovecot takes `USE` without advertising it, and drops the role** (`DOVECOT-1` in
`docs/spec-deviations.md`: RFC 4466 §2.2 has a server reject a parameter it does not support with
`BAD`, and RFC 6154 §3 has it make no mailbox it cannot give the role, held or not). This is why
the adapter's refusal matters and is not merely the client rule of RFC 6154 §3: had it sent `USE`
to Dovecot, the create would have come back a success with an ordinary folder, which a host would
take for its Archive; and why a role create is read back (`NotKept`) wherever it is sent. The
capability is the only safe signal, so the adapter keeps to it on every server. The live test
asserts, on every server, that a refused create makes nothing and a taken one makes the folder,
and on Dovecot asserts the observed behaviour for a held role and an unheld one, so DOVECOT-1
goes red the day Dovecot changes.

The sent copy's fallback folder (`place.rs`) is created with its role under the same answer; a
`[ALREADYEXISTS]` to that create means a `Sent` without the role is there already, and no plain
`CREATE` follows it.

Proven live on Stalwart (as the scratch account `carol@`) and both Dovecot dialects by
`tests/live_mailbox_writes.rs`: create (including a non-ASCII name), create again, rename with
a child following, a move to the top level and back, a missing target as `Conflict`, a trash
that keeps the subfolder and its mail, and a permanent delete that is repeatable. Emptying the
folders into Trash is proven offline only: all three servers file a folder inside Trash.

## Body fetch (Tier-3 source)

- **`fetch_message_source`** returns a message's whole raw RFC 5322 source over the
  open session (`fetch.rs`; the `Provider` impl is a thin lock-and-call, mirroring
  `mutate.rs`). The crate advertises `Capabilities::message_source` **unconditionally**
  — every IMAP session can fetch bodies.
- **`UID FETCH <uid> (BODY.PEEK[])`** fetches the entire message (headers + every
  part) as a single `{n}` literal, which the transport inlines; `parse_fetch_body`
  pulls the literal bytes out of the framing (`BODY[] {n}\r\n<n bytes>`) — and only
  from the line whose `UID` matches the request, so a piggybacked `FETCH` for another
  UID cannot supply the wrong message's bytes. `.PEEK` does **not** set `\Seen` —
  reading a body must not silently mark it read; the host marks-read via a separate
  `edit_mail` when it chooses. Fetching the whole source (not just the text part) is
  lossless and serves the body, inline CID resources, and downloadable attachments from
  the cached raw with no re-fetch (`providers.md`, `store-and-sync.md`).
- **Read-only open + shared guard.** Resolution is shared with the edit path
  (`target.rs`): parse the key, reject a `CR`/`LF` mailbox (`InvalidState`), open, and
  guard `UIDVALIDITY` (mismatch → **`Conflict`**). A body read opens the mailbox with
  **`EXAMINE`** (read-only, `examine_target`), not `SELECT`, so it takes no write-intent
  open, leaves `\Recent` untouched, and works on a read-only folder. A `UID FETCH`
  that returns no data — the UID was expunged since the last sync — is also a
  **`Conflict`** (re-sync, then drop), not a permanent failure.
- **A session remembers the mailbox it has open** (`transport_select.rs`), and a read
  there skips its `EXAMINE`: a UID cannot change during a session (RFC 9051 §2.3.1.1),
  so the `UIDVALIDITY` read at selection holds for as long as the selection does. The
  selection is forgotten *before* a `SELECT`/`EXAMINE` is sent, because a refused one
  deselects (§6.3.1). A write always `SELECT`s again. `ImapPool::acquire_for(mailbox)`
  hands a read a parked connection that already has its mailbox open.
- **A server that goes silent mid-session is a lost connection.** `Connection::read_line`
  waits `reply` (1 min) for each line, so the greeting and every command's response are
  bounded without a call site having to ask; each read of a body literal waits `stall`
  (1 min) of *silence*, never the whole body; and every write, an `APPEND` literal included,
  goes out 8 KiB a piece under `stall` (`deadline::write`). Each fails `Retryable`, unless a
  changing command was going out or awaiting its answer, which needs confirming, and the
  pool discards the connection (`PooledConnection::settle`); a single fetch that lost its
  connection is tried once more on one proved alive (`fetch::fetch_from_pool`). The one
  read without a bound of its own is a connection in `IDLE`, which the watch bounds by its
  keep-alive (below).
- **Batches: one `UID FETCH <set> (BODY.PEEK[])` per mailbox** (`fetch_batch.rs`,
  `Provider::fetch_message_sources`). A warm of thousands of bodies one request at a time
  spends its time on round trips, not bytes; a set costs one round trip plus its bytes,
  and each body is handed on as it parses off the wire (`next_fetch_body`), so a batch
  holds one message in memory at a time. Rows arrive in the server's order and may carry
  their `UID` after the literal (`parse_any_fetch_body`). A stale `UIDVALIDITY` or an
  expunged UID is a `Conflict` for that message alone; a batch that lost its connection
  asks once more, for what it had not received, on a connection proved alive.
  `ConnectionInfo::sources_per_request` (25) and `concurrent_fetches` (the pool's
  `worker_capacity`: the ceiling less the watches, read per call) tell a host how to cut
  and overlap them. Proof: `tests/live_imap_body_batch.rs` against Stalwart and both
  Dovecot dialects, byte-equal with the single fetch, and a control arm asking for UIDs
  the server does not hold.

## Push (IMAP IDLE, RFC 2177)

- **A watcher, not a sync.** `ImapWatcher` (the `watch` module, built on the `idle`
  transport primitives) turns IMAP `IDLE` into the provider-neutral
  `engine_provider::Watch` stream (`providers.md`): `next()` yields a `WatchEvent` —
  `Changed` (the mailbox changed) or `KeepAlive` (a re-`IDLE` heartbeat). A
  notification carries **no data** — `IDLE` only reports *that* `* n EXISTS` /
  `* n EXPUNGE` / `* n FETCH` / `* VANISHED` happened, never *what*. So the watcher
  never applies mail; a `Changed` means only "run the mailbox's normal sync," and the
  authoritative reconciliation is the existing CONDSTORE/QRESYNC delta (one round trip).
  This is what makes push bulletproof: a coalesced burst, a spurious wake, a missed
  notification, or a dropped connection cannot corrupt the store — the next sync makes
  it correct, because syncing a scope is idempotent. The host advertises `idle` from
  the post-auth `CAPABILITY` so it can offer an "as it comes in" strategy or fall back
  to polling.
- **A dedicated connection, gated on `IDLE`.** A watcher (`ImapAccount::watch`) takes its
  **own** connection out of the account's pool for its lifetime, separate from the ones
  the `ImapProvider` that syncs the mailbox borrows — a connection in `IDLE` can only send
  `DONE`, so it cannot also `FETCH`. It holds a `WatchLease` on the account's budget,
  released on **drop** (a watch task is aborted, not stopped). Construction `EXAMINE`s the
  mailbox **read-only** (watching never writes or resets `\Recent`; it also reads any
  backlog a reused connection carried) and fails fast with `InvalidState` if the server
  does not advertise `IDLE` — or if the watch would take the account's last worker (see
  **Connections**). One watcher watches one mailbox, mirroring the bound-mailbox sync
  model; the host decides which mailboxes warrant one (usually just INBOX).
- **The notification gap, closed three ways.** `IDLE` delivers unsolicited responses
  *only while a connection is actively idling*, so a change arriving in any other window
  is never re-sent. The watcher closes this by (1) **staying in `IDLE` continuously**
  across `Changed` events — `next()` reports a change without leaving `IDLE`, so a
  message arriving while the host syncs the previous one on its *separate* connection is
  still captured; (2) the host's prescribed loop syncing **once on start and once after
  every reconnect**; and (3) the mandatory **~28-minute keep-alive re-`IDLE`** (under
  RFC 2177's 29-minute rule), which doubles as a liveness probe and a backstop sync
  trigger — and whose pre-re-`IDLE` `DONE` drain converts a boundary change into
  `Changed` rather than swallowing it. The wait in `IDLE` is the one read in the crate the
  `reply` bound does not cover, because silence is what `IDLE` is; the `DONE` drain does
  get it, so a server that never completes `DONE` is a lost connection
  (`watch_tests::an_idle_is_bounded_by_its_keepalive_and_the_done_by_the_reply_bound`).
  The keep-alive interval is the one host-supplied
  knob (a protocol timer, clamped to a sane range; default 28 min, shorter on mobile to
  detect a dead link sooner), not a product policy — **scheduling and reconnect/backoff
  live in the host**, not the engine. A change the server reports before it accepts an
  `IDLE` (ahead of the `+` continuation) is not repeated once idling, so it is reported as
  `Changed` too.
- **A server's own `IDLE` delay is accepted, not polled around.** Yahoo reports changes over
  `IDLE` only on a two-minute cycle, so its new mail shows up to two minutes late
  (`spec-deviations.md`, YAHOO-15). A `NOOP` between short turns would show it sooner, at the
  cost of a command every few seconds per watched folder per user, the load `IDLE` exists to
  spare a server; it was tried and withdrawn.
- **Coverage.** The `idle` primitives (continuation handling, untagged-line
  classification, `DONE` drain) are unit-tested over scripted transcripts; the watcher's
  keep-alive timing and stay-idling-across-events behavior are tested over a real
  in-memory `tokio::io::duplex` with `start_paused` (the 28-minute timer fires
  instantly, deterministically). A gated live test (`tests/live_imap_idle.rs`,
  `STALWART_IMAP_ADDR`) watches the dedicated `Idle` seed mailbox and flag-toggles it on
  a second connection, asserting the watcher surfaces `Changed`. The `imap_explore`
  example's `IMAP_IDLE` opt-in watches a real account read-only. The push path was also
  validated against **Soverin** (Dovecot): the read-only watch negotiates `IDLE`, enters
  it, and re-issues on the keep-alive (a `KeepAlive` heartbeat), and a draft `APPEND`ed by
  a second connection pushes a `Changed` — confirming the path across a second server
  implementation, like the QRESYNC delta was.

## Shared mailboxes: namespaces, stores and rights

An IMAP store is offered through the neutral `SharedAccounts` seam (`providers.md`) and reported with `StoreDomains` mail, the only domain this provider serves.

`LIST "" "*"` answers for every principal at once: the credential's own folders and every
folder shared with it, flat and interleaved. Before this was read against `NAMESPACE` two
things went wrong — a folder list held two principals' folders, and the `\Sent` a sent copy
was filed into was whichever the server listed first (Stalwart happens to list the
credential's own first, which is why it looked right). `crate::store` is the fix, and
everything below runs against Stalwart and both Dovecots (`live_imap_shared_contract.rs`).

- **A provider covers one store** (`MailStore`): the credential's own — the whole tree minus
  every foreign namespace — or one shared store, bound with
  `ImapAccount::with_shared_account`. The folder list, the Sent/Drafts placement (on a pooled
  connection *and* the retry's checked one), a fallback folder's creation and a folder write's
  top level are all scoped to it. A server without `NAMESPACE` yields the old behaviour
  exactly: everything is the credential's own.
- **A shared store spends its login's budget.** `with_shared_account` is a view of the
  credential's `ImapAccount`, not a second account: its providers and watches borrow from the
  same pool. The store is opened by the same login, and a server's connection limit is per
  login (Dovecot's `mail_max_userip_connections`), so a pool per store would spend that limit
  once per store the user can open — the failure the pool exists to prevent.
- **The namespaces are asked for lazily and kept** (`crate::folders`), once per account and
  shared by every provider and store view of it. Most providers never need to know whose mail
  is whose, so a `NAMESPACE` at connect would be a round trip per login for nothing. Prefixes
  arrive in the wire dialect and are decoded like names, so they compare against decoded
  mailbox ids.
- **RFC 2342's two foreign positions are treated alike.** Both Stalwart and Dovecot put their
  stores in *Other Users'*; the engine's only question is mine-or-not. A prefix match must end
  at the delimiter: `Shared Foldersomething` is somebody's own folder.
- **Where a store keeps its inbox is not assumable.** Stalwart makes the store's root a
  `\Noselect` container with `INBOX` below it; Dovecot makes the **root itself** the inbox —
  selectable, holding the mail, with `…/INBOX` an alias it never lists. So the store's `LIST`
  pattern is `<root>*` (the root and everything below), and a selectable root is adopted as the
  Inbox. Dropping it — which the first cut of this code did — lost Dovecot's Inbox, and made a
  share of one INBOX list nothing at all. A shared store is re-rooted either way: its top
  folders have no parent, and its `INBOX` is the Inbox (the reserved name is matched relative
  to the store, not the full path).
- **A shared store may have no roles.** Dovecot's shared namespace carries no SPECIAL-USE
  attributes unless configured, so placing a draft there takes the fallback — the
  conventional name, **qualified by the store** (`shared/support@test.local/Drafts`), which is
  the folder Dovecot really has. Unqualified, the fallback would resolve among the credential's
  own folders and file the store's mail there; on Stalwart, where a qualified `CREATE` in
  someone else's store is refused (`NO [CANNOT]`), the refusal is the proof.
- **Discovery** lists one level below each foreign prefix (`LIST "" "<prefix>/%"`): that level
  is the owner, and the handle is the store's root path. `Enumerable` is advertised when the
  session has `NAMESPACE` **and** `ACL` — a server without ACLs cannot share, and Gmail and
  Outlook.com advertise `NAMESPACE` alone, so claiming a list there would offer a picker that
  never fills. A credential nothing is shared with gets an empty list, not a refusal.
- **Rights ride the folder `LIST` where the server has `LIST-MYRIGHTS`** (RFC 8440): the
  `MYRIGHTS` return option joins `SPECIAL-USE` and `STATUS (UNSEEN)` on the one `LIST`
  (`listing.rs`), and a `* MYRIGHTS` line follows each row it covers. Both Dovecots advertise it
  and are live-proven to take this path; RFC 8440 lets a server leave a row out when it cannot
  look the rights up, and such a row keeps `owner()`.
- **Otherwise rights are one `MYRIGHTS` per selectable folder, pipelined** in batches of 64,
  wherever the server has `ACL` alone (Stalwart), so a folder list pays one extra round trip
  rather than one per folder. Answers are paired with folders **by the mailbox name on the
  untagged line**, never by position: RFC 9051 §5.5 lets a server work on the next command
  before finishing this one, and Stalwart does — the first live run paired by tag and failed on
  `a21 OK` arriving while an earlier tag was pending. On either path a folder without an answer
  (a `NO`, a row left out) keeps `owner()` ("unknown", never "no rights"); a server without
  `ACL` is not asked at all. The letter mapping is in `crate::acl` — reading needs `l`+`r`,
  removing needs `t`+`e`, and RFC 2086's `c`/`d` are **ignored**: RFC 4314 §2.1.1 has a server
  add them when *any one* member right is set, so reading `lrtd` as "may expunge" would be wrong.
- **A provider scoped to a shared store refuses to sync a folder outside it** (`InvalidState`),
  since that would put the credential's own mail into the shared mailbox's account. And a store
  the server lists nothing of is `Permanent` — access withdrawn — not an empty mailbox.
- **A folder write stays in its store** (`crate::mailbox_write`). The folders an edit names come
  from the store's own list, so only two things need the store: a folder made or moved to the
  **top level** is qualified by it (`Shared Folders/support@test.local/Receipts`), since the bare
  name would make it one of the credential's own; and the Inbox no edit may touch is the store's
  — `…/INBOX`, or on Dovecot the root itself — which a comparison with the literal `INBOX` would
  have let a host rename or delete. Both harness servers refuse a root folder in a shared store
  even to a grantee with every right — Stalwart `NO [CANNOT]`, Dovecot `NO [NOPERM]` — which is
  what proves the path named the share (`live_imap_shared_contract.rs`): unqualified, the
  `CREATE` succeeds among the credential's own folders.

## Gmail as one store (`GmailMail`)

Gmail files a message under labels and shows each label to IMAP as a folder holding a copy, so
the per-mailbox shape above downloads a message once per label and stores each copy as its own
object. `ImapAccount::gmail` (offered only on a session advertising `X-GM-EXT-1`) returns a
`GmailMail` instead: a reader of All Mail (`\All`), Spam (`\Junk`) and Trash (`\Trash`), the
three folders that between them hold every message once. It reads and never writes; what a
label means is `provider-google`'s (`google.md`, "Mail read over IMAP"), which is the only user.
`GmailMail::credential_subject` says who it signs in as (the subject of its config's source,
recorded by `ImapAccount::connect`), so the Gmail adapter can refuse a reader that does not sign
in as the same credential subject as its API half. `test_server::gmail` (the `test-server`
feature, which only dev-dependencies turn on) serves an in-process Gmail over TLS, so another
crate's suite can connect a real `ImapAccount` offline.

- **Gmail's items.** `X-GM-MSGID`, `X-GM-THRID` and `X-GM-LABELS` (`parse_gmail`) are the same
  for a message in every folder; a message moving between the three keeps its Gmail id under a
  new UID, so a caller keys by the id, never the UID. Labels arrive in modified UTF-7 on a rev1
  session and are decoded; system labels keep their backslash names.
- **CONDSTORE without QRESYNC.** Gmail offers `CONDSTORE` and no `QRESYNC`, so
  `Connection::uid_fetch_changed` sends `CHANGEDSINCE` with no `VANISHED`, and opening a folder
  is `SELECT (CONDSTORE)`. Nothing reports a removal; a caller compares counts.
- **Every read names the `UIDVALIDITY` it planned against** and fails `NeedsResync` when the
  folder was renumbered, rather than reading one message's UID as another's.
- **Bounded commands.** A UID list is sent at most 1,000 UIDs a command, and a body read
  locates at most 50 Gmail ids a command (`UID SEARCH OR X-GM-MSGID …`), so no command line
  passes RFC 7162 §4's 8192 octets however scattered the UIDs. Bodies stream off the wire one
  at a time under the stall bound, as `fetch_batch` does.
- **Live proof** is `provider-google`'s `tests/live_imap_parity.rs`, which syncs one account
  over this reader and over the Gmail API and compares every message.

## Searching on the server (`MailSearch`)

`ImapAccount::mail_search` returns a `MailSearch`, the primitives a sorted, paged mail query over
IMAP is built from (`docs/design/query-and-engine-direct.md`, phase 4: the `MailQueries` adapter
for IMAP will wrap them; nothing here touches the `Provider` trait). A host with no store of its
own (a gateway) uses it to search a person's mailbox on the server. It dials nothing, borrows
from the account's pool as `GmailMail` does, and is `None` for a shared mail store, whose folders
it does not re-root.

- **It is offered only on a session that has all of:** `SORT` and `ESORT` (RFC 5256, RFC 5267);
  `ESEARCH` (RFC 4731, folded into IMAP4rev2); and a non-synchronizing literal, `LITERAL+` or
  `LITERAL-` (RFC 7888, the second folded into rev2). None needs `ENABLE`
  (`Negotiated::mail_search`). With `LITERAL+` a term of any length can be a literal; with
  `LITERAL-` only up to 4096 bytes, and a longer one is refused.
- **The command** is `UID SORT RETURN (ALL) (REVERSE ARRIVAL) UTF-8 <criteria>` in the folder
  opened with `EXAMINE` (a search writes nothing; the Gmail reader's `SELECT (CONDSTORE)` is for
  the mod-sequence its pass wants). The answer is `* ESEARCH (TAG "…") UID ALL <sequence-set>`, or
  the same with no `ALL` for no match; a plain `* SORT 3 1 2` is read too, in the order sent
  (`parse_sort`).
- **The order is the list's order.** RFC 5267 §3.2 has every range "ordered in increasing
  numerical order after expansion", so `5:8` is 5, 6, 7, 8 and a run in descending order is
  written as a list (`4,3,2,1`), as its §3.3 example has it. The parser expands a range
  ascending and keeps the elements in the order sent; `esearch_all_uids` (a window's UID *set*)
  does not need the order and is left alone. Both servers answered `5:8,4,3,2,1` for arrivals
  1 to 4 January in UIDs 1 to 4 and 4 down to 1 June in UIDs 5 to 8 (`tests/fixtures/esort_all.txt`);
  neither wrote a range backwards.
- **One folder or many.** `search` is `search_each` of one folder. `search_each` writes an
  `EXAMINE` and a `UID SORT` for each folder in one go and reads the completions in order
  (RFC 9051 §5.5; `Connection::pipeline`), so forty folders cost a few round trips, not eighty.
  Folders go over up to three connections, the first awaited and the others only if the pool has a
  permit free at that moment (held for the call, so a sync can wait for it), and at most twenty folders to a write. One folder's refusal (gone, not selectable) is
  its own entry. A read abandoned half way closes its connection, as any dropped command does. Each
  connection is noted as having open what its last `EXAMINE` left: that folder if it answered `OK`
  and read, else nothing (a refused `EXAMINE` deselects, RFC 9051 §6.3.2).
- **Reads of the hits.** `arrivals` (`INTERNALDATE`) and `messages` (the account's
  `MessageDetail`, through the same fetch and attachment settling as a sync, with the ids and
  memberships `stream_email` gives) refuse with `NeedsResync` when the folder's `UIDVALIDITY`
  moved. A UID gone meanwhile is left out; `messages` keeps the order of the UIDs asked.
- **Criteria** (`search_criteria`): every one listed holds; the values of one field are
  alternatives (nested `OR`).

  | `MailQuery` | Criterion |
  |---|---|
  | `text.unscoped` term | `TEXT <string>` |
  | `text.scoped` `Subject` | `SUBJECT <string>` |
  | `from`, `to`, `cc` | `FROM`, `TO`, `CC` `<string>`; several values `OR`ed |
  | `keyword` | `SEEN`, `FLAGGED`, `ANSWERED`, `DRAFT` for `$seen`, `$flagged`, `$answered`, `$draft` (`Keyword::as_system`); else `KEYWORD <atom>`; several `OR`ed |
  | `after`, `before` | `SINCE`, `BEFORE` `d-Mon-yyyy` |
  | none of these | `ALL` |

  An empty or white space only term matches everything (an empty string is a substring of every
  field), so it adds no criterion; servers disagree about sending one.

  `SINCE` and `BEFORE` compare `INTERNALDATE` days in the server's zone (RFC 9051 §6.4.4), where
  JMAP's `after` and `before` are UTC midnights, so mail near midnight can fall on either side of
  a day on the two. IMAP matches a string as a substring, where a server keeps to the RFC, and a
  phrase too; Stalwart matches whole words (`spec-deviations.md`, STALWART-19).
- **Refused, never dropped** (`InvalidState`, naming the missing ability, never a provider): a
  location term, `has_attachment` ("an attachment filter": IMAP has no criterion for it), a
  non-empty `mailbox` or `label` (a search runs in the folders it is given; resolving those to
  folders is the caller's), a keyword that is not an IMAP atom, a NUL, and with `LITERAL-` a term
  over 4096 bytes that needs a literal.
- **Strings.** A term of printable ASCII is a quoted string (`quote`). Any other is a
  non-synchronizing literal, `{n+}` and the bytes, and the whole command is one write, so no
  continuation request is read. The server reads exactly `n` bytes as data, so a term holding CRLF
  cannot start a command, and no line break reaches a command outside a literal (a test reads the
  written bytes as a server would).
- **Live proof** is `tests/live_imap_mail_search.rs` and `live_imap_mail_search_each.rs`, on
  the Stalwart harness and both Dovecot services: newest-first order over mail whose UIDs are not
  in arrival order, a part of a word, `Überweisung` as a literal, `from:` alternatives,
  `$flagged`, a date bound, `arrivals` and `messages` against the ids `sync_email` gives, and
  forty folders in one call against forty one-folder calls.

## Known limitations (documented, not bugs)

- **Yahoo's OAuth is still unproven end to end.** Both *mechanisms* are proven live
  against Gmail (below), and Yahoo advertises the same two. What has not run is Yahoo's
  OAuth: its mail scope needs a developer-access review, so `tools/yahoo-oauth` cannot yet
  mint a token. Yahoo with an **app password** is live-tested (`live_imap_password.rs`).
  What a Yahoo account meets that the harnesses do not, all observed: it lists its inbox as
  `Inbox`; it advertises **no `CONDSTORE`/`QRESYNC`** (a proprietary `XYMHIGHESTMODSEQ`
  instead, which is why its `SELECT` still reports `HIGHESTMODSEQ`), answers
  `ENABLE QRESYNC` with an empty `ENABLED` and `ENABLE CONDSTORE` with `ENABLED CONDSTORE`,
  so it takes the reconciling delta above. Its documentation lists `CONDSTORE` and
  `QRESYNC`, but once `ENABLE CONDSTORE` is confirmed a `CHANGEDSINCE` fetch is
  `NO [CANNOT]`, so no form of incremental flag sync is open to it. It states
  `MESSAGELIMIT=1000` and confirms `ENABLE UIDONLY`; its search and `PARTIAL` behaviour is
  under **Message limits and UID mode** above. Its `IDLE` reports no expunges (documented),
  which only the reconciling delta catches. `ENABLE UIDONLY QRESYNC`, the form Yahoo's
  "IMAP Pagination and Mail Sync" document uses, enables `UIDONLY` alone, and its staging
  server (`staging.imap.mail.yahoo.com`) answers the same. ⚠️ That document states that QRESYNC
  on any folder but its virtual "All Mail" does not report deletions for `CHANGEDSINCE`,
  so if Yahoo ever grants QRESYNC, its delta here would miss expunges and moves.
- **CONDSTORE/QRESYNC fallback when unsupported.** The incremental delta (above) is
  **implemented** for servers that advertise QRESYNC (RFC 7162) — the common case
  (Stalwart, Dovecot, Cyrus, Gmail). A server without QRESYNC takes the reconciling delta
  above, which reads every held message's flags each pass. A **CONDSTORE-only** server
  takes it too: we gate the incremental delta on QRESYNC because the `VANISHED` expunge half
  needs it. Using `CHANGEDSINCE` for the flag half on such a server, beside the present set,
  is a possible later refinement, though not for Yahoo, whose `CHANGEDSINCE` is refused.
  Its present set is not paged: one `UID FETCH … (UID FLAGS)` group per `fetch_batch`
  UIDs, all in one pass.
- **QRESYNC delta is a single page.** The QRESYNC delta issues one
  `UID FETCH 1:* (CHANGEDSINCE … VANISHED)` and does **not** honor the `limit`/paging the
  snapshot path uses: a bulk server-side change — "mark all read" — returns every changed
  message in one response and one transaction. Per-page streaming of the delta is a later
  refinement. It still fetches `1:*` regardless of the sync-depth window, which is correct:
  `VANISHED` needs `1:*` to report already-expunged UIDs, and the window must restrict only
  the *upserts*. It does — in `EmailChunk::into_update`, for every adapter's **delta** at once
  (`MailboxWindows::admits`, `store-and-sync.md`), so an out-of-window UID above the cursor
  cannot re-enter the store. The snapshot path is not re-checked there: its bound is the
  `UID SEARCH SINCE` above, in the server's own date semantics. An *unsolicited* flag-only `FETCH` (no `ENVELOPE`) that the server
  interleaves mid-response is dropped, so it can never overwrite a stored message's
  metadata; the change it signals rides a later `CHANGEDSINCE`. The backfill and the snapshot pages
  drop such a row too: their cursor is from the pass's start, so the next delta reports it.
- **A `UIDVALIDITY` that moves during a read fails the pass.** A sync read whose answer carries an
  untagged `OK [UIDVALIDITY <n>]` with another value than the folder was opened with
  (`Connection::check_numbering`) ends as `ImapError::Renumbered`, retryable: what was read names
  messages of two numberings, so nothing is concluded from it. The next pass opens the folder,
  finds the cursor of another validity and starts over.
- **First sync after a QRESYNC upgrade re-snapshots.** A store with a **pre-QRESYNC
  cursor** (no `HIGHESTMODSEQ`) does one **snapshot** on its first QRESYNC sync rather
  than a new-arrivals delta — otherwise it would record a modseq baseline while never
  fetching the flag/expunge changes to already-synced mail that predate the session,
  hiding them from every future `CHANGEDSINCE`. The snapshot reconciles them and
  establishes the baseline; subsequent syncs are incremental.
- **No `UID MOVE` fallback.** A server lacking RFC 6851 `MOVE` is unsupported for
  moves — the `COPY` + `\Deleted` + `EXPUNGE` fallback is a later refinement.
- **No permanent delete without `UID EXPUNGE`** (UIDPLUS, RFC 4315, or IMAP4rev2). The plain
  `EXPUNGE` of an older server destroys every `\Deleted` message in the mailbox, whoever marked
  it, so `Delete` is refused there instead (above).
- **`SEARCH` for sync is only the sync-depth window, a widening's band, what is outside either, and
  the listing of a folder whose rows do not number it** (`UID SEARCH SINCE`, `UID SEARCH UID 1:n
  SINCE … BEFORE …`, `BEFORE …` or `OR NOT UID 1:n OR BEFORE … SINCE …` for the outside, and
  `UID SEARCH ALL`; see above). `UID SEARCH SINCE` is parsed for both the classic `* SEARCH` and extended `* ESEARCH … ALL` replies. A search
  that answers a person's query on the server is a separate path, `MailSearch` ("Searching on
  the server" below); the `search-coverage.md` provider-search fallback is not wired to it yet.
- **STARTTLS is implemented** for both IMAP (`ImapConfig::with_starttls`, port 143)
  and SMTP submission (`with_smtp_starttls`, port 587), alongside implicit TLS. Both
  connect in the clear, verify the peer advertises `STARTTLS`, upgrade the socket, and
  only then authenticate — refusing to proceed (never sending a password *or* a bearer
  token in the clear) if it is not advertised. Because a STARTTLS dial is byte-for-byte an
  implicit-TLS one *after* the upgrade, the provider stays generic over a single
  `TlsStream` type — the upgrade happens on the raw socket before it becomes the
  session stream (`Connection::start_tls` / `into_inner_stream` / `resume`).
- **IDLE watches one mailbox per connection.** `NOTIFY` (RFC 5465 — watch many
  mailboxes over a single connection) is a later refinement; per-folder `IDLE` (one
  `ImapWatcher` per watched mailbox) covers the common case (usually just INBOX), as
  most servers and clients do. Binding the watch to a host facade (engine-api / UniFFI),
  with its task lifecycle and reconnect policy, is deferred to the consuming host repo —
  the engine provides the `Watch` primitive, not the scheduling.
- **Charset coverage.** RFC 2047 decoding covers UTF-8, ISO-8859-1, and Windows-1252
  (ISO-8859-1 read as its CP1252 superset); other charsets fall back to a UTF-8-lossy
  read (a full charset table is a later refinement). `References` *is* fetched (a
  field of the `BODY.PEEK[HEADER.FIELDS (…)]` item; see Normalization above).
  Outbound non-ASCII subjects/display names are RFC 2047 `B`-encoded but **not folded**
  into 75-octet words (a later refinement).
- **Server literals are capped at 64 MiB.** A `{n}` larger than the cap is rejected
  (an adversarial server cannot drive an unbounded allocation); generous for any
  metadata response.
- **iTIP/iMIP scheduling**: the inbound parse/reconcile/trust/apply pipeline and
  the RSVP write primitive are **implemented** in `engine_core::scheduling` +
  `provider_caldav::imip` (`calendar-semantics.md`/`caldav.md`). The piece that
  touches *this* crate — **delivering an iTIP `REPLY` as an iMIP email** — is now
  **implemented too** (issue #105): a `Draft` carrying a `DraftCalendar { ical, method }`
  is assembled as a `text/calendar` **alternative body part**, and this adapter advertises
  `Capabilities::scheduling_submission`. A caller needs that path whenever the account's
  calendar server does not schedule for it (`Capabilities::calendar_scheduling` is
  `false`) — the very common IMAP-mail-plus-plain-CalDAV shape, where the
  `ServerAutoSchedule` `PUT` stores the answer and tells the organizer nothing. What is
  still not the engine's job is *building* the `REPLY` object: there is no `Event` → iTIP
  serializer, and the answer keys to a `UID`/`SEQUENCE` only the caller holds. (Long
  encoded-words/folding are likewise still unrefined.) **CalDAV/CardDAV** is the other
  step-5 slice.
  - The part is a sibling of the text body inside `multipart/alternative`, ordered last
    (most faithful, RFC 2046 §5.1.4), with `method=` on its `Content-Type` (RFC 6047 §2.4),
    `charset=utf-8`, base64 rather than `7bit` (§2.5 — iCalendar content lines are long and
    folded, and a transport free to re-wrap them corrupts the object), and **no**
    `Content-Disposition`. It is a representation of the message, not a file; the shared
    assembly lives in `engine-rfc5322`, so the Graph and Google submit paths get it too.

## Which server proves what — rev1 vs rev2

**The client speaks IMAP4rev2 where a server offers it, and IMAP4rev1 everywhere else —
one code path, chosen by negotiation rather than branched on.** `capability.rs` holds the
whole rule:

- **Advertised is not enabled.** A dual-revision server announces `IMAP4rev2` in its
  greeting and keeps behaving as rev1 until the client sends `ENABLE IMAP4rev2` *and it
  answers* `* ENABLED IMAP4rev2` (RFC 5161 §3.1). Only the confirmation counts. Reading the
  capability as the dialect leaves the client parsing modified UTF-7 as though it were
  UTF-8.
- **One `ENABLE` buys the whole set.** rev2 is largely rev1 with a dozen extensions folded
  into the base protocol (RFC 9051 Appendix E items 2–3: NAMESPACE, UNSELECT, UIDPLUS,
  ESEARCH, SEARCHRES, ENABLE, IDLE, SASL-IR, LIST-EXTENDED, LIST-STATUS, MOVE, LITERAL-,
  the FETCH side of BINARY, SPECIAL-USE's mailbox attributes, STATUS=SIZE), so
  `Extension::folded_into_rev2` lets a rev2 session rely on them without the server naming
  any of them. `enable_arguments` therefore sends the dialect plus only the extensions that
  need announcing, in a single command.
- **QRESYNC is not folded in.** rev2 took only its `CLOSED` response code (item 9), so
  CONDSTORE/QRESYNC keeps its own capability and its own `ENABLE`.
- **Neither is UIDONLY** (RFC 9586), which needs its own `ENABLE` on either dialect.
- **Nor is CREATE-SPECIAL-USE** (RFC 6154 §3). rev2 folds in SPECIAL-USE's *attributes* only
  ("the list of new mailbox attributes", item 2), and its `CREATE` takes no parameters (§9), so
  a `USE` parameter needs the capability on either dialect. It needs no `ENABLE`.
- **Folded in ≠ will arrive.** rev2 folds in SPECIAL-USE's *attributes* and makes them base
  `LIST` data (§7.3.1) — it defines **no** `RETURN (SPECIAL-USE)` option of its own, which
  reads like a rev2 session never has to ask. **Dovecot's rev2 disproves that**: it
  advertises RFC 6154 as well and keeps RFC 6154's rule, so an extended `LIST` that does not
  ask comes back with every role stripped — no `\Sent`, and `place.rs` has nowhere to file a
  sent copy. `must_request_special_use` therefore gates on the **advertised** capability,
  never on the dialect: RFC 6154 advertised means that return option is enabled (§6.3.9), and
  Stalwart accepts it on a rev2 session where the attributes were coming anyway. It must not
  gate on `has` either — `has` is true on rev2 for a server that never advertised RFC 6154,
  and an unadvertised return option is a `BAD` that costs the whole folder list rather than
  only its roles.
- **The outcome is reported, not inferred.** `finish_session` emits a `ConnectStep::Negotiated`
  carrying the dialect and the extensions the session may use, so a diagnostic log says which of
  the two dialects an account settled on and what came with it. It reports *usable*, not
  advertised — on rev2 that includes everything folded in, which is the distinction a support
  report turns on.
- **The dialect reaches the data in exactly one place: mailbox names.** rev1 encodes them
  as modified UTF-7, rev2 as UTF-8 (§5.1, item 16). `utf7` handles both directions and the
  transport owns the conversion, so a `Mailbox` id is the decoded name on either dialect and
  a message key built from it does not change the day a server starts offering rev2. Never
  decode unconditionally: `R&AD-` is a mailbox name on rev2 and a shift sequence on rev1.

**Three** live servers hold this up — two of them rev2, which is not redundancy:

| | Stalwart (`docker/stalwart/`) | Dovecot rev1 (`docker/dovecot/`) | Dovecot rev2 (same image) |
| --- | --- | --- | --- |
| Dialect the client negotiates | **IMAP4rev2** (advertised, enabled, confirmed) | **IMAP4rev1** | **IMAP4rev2**, experimental (`imap4rev2_enable`) |
| Mailbox names on the wire | UTF-8 | modified UTF-7 | UTF-8 |
| SPECIAL-USE on an extended `LIST` | volunteered whether asked or not | **only** when the return option asks | **only** when the return option asks — on rev2 |
| Mailbox names in `LIST` rows | always quoted | unquoted atoms where quoting is unnecessary | quoted only where needed |
| `* ENABLED` casing | `IMAP4rev2` | — | `IMAP4REV2` (atoms are case-insensitive) |
| Tagged completion | `LIST completed` | `List completed (0.028 + 0.000 secs).` | same prose form |
| Shared stores (RFC 2342) | *Other Users'*, prefix `Shared Folders` | *Other Users'*, prefix `shared/` (trailing delimiter) | same |
| A shared store's inbox | `…/support@test.local/INBOX` below a `\Noselect` root | **the root itself**, selectable; `…/INBOX` an unlisted alias | same |
| Roles in a shared store | the owner's SPECIAL-USE, as for their own | none — `harness.conf` configures them on the personal namespace only | same |
| How rights are read | pipelined `MYRIGHTS` (`ACL` only), completed **out of order** | `LIST-MYRIGHTS`: on the folder `LIST` | same |
| Full rights as reported | `rliteswkxpa` | `lrwstipekxacd` — RFC 2086's `c`/`d` alongside the members | same |

Three asymmetries decide where a new test belongs.

**A server that volunteers data cannot show you that you forgot to ask for it.** Stalwart
returns SPECIAL-USE either way, so an omitted return option is green there in perpetuity,
while on either Dovecot it costs every folder its role *and* misplaces the sent copy
(`place.rs` resolves that folder from the same attributes).

**A dialect only proves its own half.** The rev1 encode/decode round trip has no live
coverage on a rev2 server, and rev2's UTF-8 names have none on a rev1 one.

**One implementation of a dialect is not the dialect.** This is why Dovecot runs twice.
"rev2 folds SPECIAL-USE in, so a rev2 session need not ask" is a defensible reading of
RFC 9051 that Stalwart happens to satisfy and Dovecot's rev2 does not — and with one rev2
server the client shipped the reading, not the protocol. A second implementation of the
*same* dialect is the only thing that separates the two. Note that a server cannot serve
both dialects at once: the client `ENABLE`s rev2 wherever it is offered, so the pair is two
services (`rev1.conf` / `rev2.conf`) rather than one server and a switch.

So: contract assertions go in `live_imap_contract.rs` and run against *every* configured
server; dialect-specific ones go in `live_imap_rev1.rs` / `live_imap_rev2.rs`, which are
keyed on the dialect and not on the vendor — a server moves between them when it changes
dialect, with no test rewritten. When adding coverage, ask which server would notice if the
behaviour broke; if the answer is none, the test is not proving what it claims.

## Testing

- **Offline (always green, no Docker):** the parsers and normalizers are
  unit-tested, including a panic/hang/overflow-resistance pass over adversarial
  input. A **mock async stream** replays full IMAP and SMTP transcripts to exercise
  the real transport, command sequencing, literal handling, snapshot/delta paging,
  UIDVALIDITY reset, per-recipient rejection, and post-`DATA` ambiguity. The **SASL
  OAuth** exchanges are covered the same way on both protocols: the two initial-response
  vectors are the **published ones** (RFC 7628 §4.1's and Google's, decoded and
  re-encoded byte for byte, so the code is pinned to the specifications rather than to
  itself), plus the mechanism choice from an advertised set, the `SASL-IR` and prompted
  forms, and — the branch that matters most — a rejected token's challenge being
  acknowledged (`AQ==` / an empty line) so the failure arrives as an error instead of a
  stall. An
  **engine-sync integration** drives `ImapProvider` over the mock through
  `sync_mail` into a real `SqliteStore` (container-before-member, per-chunk
  commit/progress, FTS search). The `needs_confirmation` → `NeedsConfirmation` bridge is
  locked in `engine-sync`. The **QRESYNC** path is covered offline by replaying the
  **exact bytes captured from live Stalwart** (`CAPABILITY`/`ENABLE`,
  `SELECT (CONDSTORE)`, and `UID FETCH … (CHANGEDSINCE … VANISHED)` with its
  `VANISHED (EARLIER)` + full-metadata FETCH) — through the parsers, the cursor
  roundtrip (incl. the pre-QRESYNC `;m`-less form), `qresync::delta_page`, and an
  engine-sync integration that snapshot-syncs then delta-syncs into a real
  `SqliteStore`, asserting the flag change *and* the expunge tombstone land with no
  re-snapshot. `integration_resumed.rs` runs a lost cursor, an interrupted backfill and its resumption
  into the same store, and holds the pass after them to removing the mail expunged before they
  began, and nothing else.
- **Live (gated on `STALWART_IMAP_ADDR`, skips otherwise):** `tests/live_imap.rs` —
  connects over implicit TLS (trusting the self-signed cert via a test-only
  no-verify verifier, never a host store), and asserts the INBOX seed, the
  duplicate-`Message-ID` pair as two distinct objects, the **COPY-in-Archive
  distinctness** (the IMAP identity contrast), streamed paging with progress, an
  **SMTP submission** that delivers and files the Sent copy (found by its generated
  `Message-ID`), and a **`save_draft`** that files a draft and reads it back flagged
  `\Draft`. Reuses `crates/stalwart-harness`.
- **Live, dialect-independent (`tests/live_imap_contract.rs`):** the folder-list contract,
  looped over every configured server and skipping those whose `*_IMAP_ADDR` is unset.
  Asserts special folders by **role** (the harnesses name them differently), that every
  listed mailbox carries a count, that no mailbox is invented from a completion line, that
  a mailbox id equals its name, and — the identity model's own claim — that one non-ASCII
  folder reaches the model under the same identity on both dialects despite completely
  different bytes on the wire.
- **Live, a folder's feed (`tests/live_account_feed.rs`):** how a pass ends on every configured
  server and for each kind of session, the harness servers' QRESYNC and mod-sequences hidden by a
  proxy (`tests/common/imap_proxy.rs`). A copy kept from the feed's items alone is compared with
  what another client reads back, after a flag, a move, an expunge and an arrival; after the
  connection was dropped between the parts of a first sync; and after the folder was deleted and
  made again during a pass. A store that lost its cursor drops exactly the message expunged before
  its resumed backfill. Each test works in a folder of its own.
- **Live, a lost answer (`tests/live_imap_lost_answer.rs`, the `import` feature):** each changing
  command carried out by every configured server, its completion lost in a proxy (dropped, cut
  short, a `BYE` instead), another client undoing the change, and the outbox drained again. Each
  verb of several commands loses the completion of a later one in a case of its own. The
  cases are shared with JMAP (`provider-jmap/tests/lost_answer/edits.rs`), one test per server and
  fault.
- **Live, changes that waited (`tests/live_imap_waiting_writes.rs`, the `import` feature):** two
  changes of one message queued offline and drained, on every configured server: where it ends, and
  what it carries. The cases are shared with JMAP (`provider-jmap/tests/waiting_writes`). A second
  test makes every change to a message that has left and expects a `Conflict`.
- **Live, per dialect (`tests/live_imap_rev1.rs`, `tests/live_imap_rev2.rs`):** only what
  one dialect can show, looped over the servers speaking it. rev1: a modified-UTF-7 name
  decoded into the identity, and a `SELECT` by that decoded identity reaching the mailbox
  (which is the encode half). rev2, across **both** rev2 servers: a UTF-8 name needing no
  decoding, a `SELECT` sending it unencoded, and the roles surviving the dialect — which
  Stalwart cannot fail and Dovecot's rev2 fails the moment the client stops asking.
- **Live, shared mailboxes (`tests/live_imap_shared_contract.rs`, every server;
  `tests/live_shared.rs`, Stalwart):** the contract half — discovery, the credential's own list
  holding none of a shared store, a full share reading like an account, a read-only share
  saying so on its one folder, a non-ASCII folder inside a store, a draft landing in the
  store's own Drafts, and a top-level folder made in a store never becoming the credential's
  own — runs against Stalwart and both Dovecots, whose sharing differs in nearly
  every detail (the table above). The Stalwart half needs what only that harness has: SMTP, to
  prove a message sent as the group is filed in the group's Sent; a store that refuses a
  qualified `CREATE`; and bob's credential, which nothing is shared with.

  A third gated file,
  `tests/live_imap_tls.rs`, covers the **TLS transports beyond that baseline** —
  every important IMAP/SMTP port is thus exercised live: an **IMAP STARTTLS** dial
  (`STALWART_IMAP_STARTTLS_ADDR` / 143) that reports a negotiated `tls_version` (proof
  the cleartext socket upgraded before login) and loads the INBOX seed; an **SMTP
  submission over STARTTLS** + `AUTH PLAIN` (`STALWART_SMTP_STARTTLS_ADDR` / 587); and an
  **SMTP submission over implicit TLS** + `AUTH PLAIN` (`STALWART_SMTP_TLS_ADDR` / 465,
  the `with_smtp_tls` path) — the first two pin the `STARTTLS` command shape the offline
  mocks cannot validate, the third gives the implicit-TLS submission path its first live
  proof. A second gated file,
  `tests/live_imap_qresync.rs`, exercises the **QRESYNC incremental delta** against
  Stalwart (which advertises `CONDSTORE QRESYNC` post-auth): it snapshot-syncs the
  dedicated `QResync` seed mailbox, then flags the seeded baseline and **expunges** a
  message it planted over JMAP that run, via `edit_mail`, and asserts the next sync — a
  delta, not a snapshot — reflects both the flag change and the tombstone in the store.
  The dedicated mailbox isolates the mutation from the count-asserted
  INBOX/Archive/Projects; the plant and a flag cleared before and after let it run again
  on the same seed. The `stalwart` CI job runs
  both files; they are excluded from the offline coverage metric, like the harness
  probes and `provider-jmap/tests/`.
- **Live OAuth, gated on a real provider (`tests/live_imap_oauth.rs`):** the one thing a
  mock cannot show — that a real server accepts these bytes. Gated on
  `IMAP_OAUTH_HOST`/`USER`/`TOKEN`, over a **verifying** connector (bundled Mozilla
  roots), not the harness's trust-nothing one. Three assertions: the token authenticates
  *and* the session is usable (a `LIST` proves the server really moved into the
  authenticated state rather than answering `OK` in place); a **corrupted token fails as
  `FailureClass::Authentication` within a timeout**, which is what proves the challenge
  acknowledgement works against a real implementation — without it that test hangs rather
  than fails; and, with `IMAP_OAUTH_SMTP_HOST` set, a submission authenticated the same
  way. **Run and green against Gmail** (`tools/google-oauth`'s default scope is already
  `https://mail.google.com/`, the Gmail IMAP/SMTP scope), which exercises `OAUTHBEARER`
  — the preferred mechanism. `XOAUTH2` was proven on the same server by sending this
  crate's exact blob for it by hand (`AUTHENTICATE XOAUTH2 <base64>` over `openssl
  s_client`), which Gmail also answered `OK`; so both mechanisms are confirmed against a
  real server even though only one runs through the adapter. Yahoo is the same three
  environment variables via `tools/yahoo-oauth`, once Yahoo approves developer access to
  the mail scope.
- **Live auth probe (`tests/live_imap_probe.rs`, harness-gated):** the offline suite pins
  the classification against captured capability lines; only a live server shows that a
  **STARTTLS** probe reads the post-upgrade capability rather than the cleartext one, on
  both protocols. It also probes ten times in a row against one server, because Stalwart
  caps concurrent connections per account: a probe that leaked a session would surface
  there as a refused dial rather than as a leak nobody notices until a user has retyped
  their address a few times.
- **Real-provider exploration:** `examples/imap_explore.rs` connects to a *real*
  IMAP server over a verifying TLS connector (Mozilla roots) and lists folders +
  recent mail (read-only; opt-in `IMAP_QRESYNC` verifies the CONDSTORE/QRESYNC delta,
  `IMAP_DRAFT` saves a draft, and `IMAP_SEND` submits over SMTP + implicit TLS). Setting
  `IMAP_TOKEN` instead of `IMAP_PASS` runs the whole exploration on an OAuth credential,
  so pointing it at a new provider is an env var rather than an edit. Validated against a real Dovecot server — read, UTF-8 subjects, and draft
  creation; authenticated SMTP send is implemented and offline-tested, exercisable via
  `IMAP_SEND`. The **CONDSTORE/QRESYNC delta** was validated read-only against
  **Soverin** (Dovecot): it advertises `CONDSTORE QRESYNC` post-auth, `SELECT (CONDSTORE)`
  returns `HIGHESTMODSEQ`, and the `IMAP_QRESYNC` check confirms the second sync is an
  incremental `Delta` (changed/removed ≈ 0, no re-snapshot) rather than re-listing the
  mailbox — the same path the live Stalwart test exercises with a full mutate→delta
  cycle. This is the "external provider smoke test" `north-star.md` step 7 anticipates,
  ahead of schedule.

## Reporting a message (junk / not junk / phishing)

`UID STORE` then `UID MOVE`, in `crate::report`. As on JMAP the report is the registered
keyword — `$Junk`, `$NotJunk`, `$Phishing` — but IMAP keeps the flag and the folder in
different verbs, so it is two commands rather than one.

**`PERMANENTFLAGS` is read before the write, and it is the only probe IMAP offers here.**
A server that cannot keep the verdict keyword answers `UID STORE +FLAGS ($Junk)` with a plain
`OK` and stores nothing — the report would read as delivered and be absent on the next `FETCH`.
`SelectData::permanent` carries what the mailbox said, and the report asks it by the one rule
every keyword write follows (`permanent.rs`: named in `PERMANENTFLAGS`, or `\*`). A mailbox that
keeps neither makes the report an `InvalidState` rather than a silent no-op.

**That refusal branch has no server to exercise it.** Stalwart and both Dovecot dialects
advertise `\*`, so the live suite can only pin the *premise* (`live_imap_report.rs` →
`every_configured_server_permits_new_keywords`); the offline suite is what proves the check
exists and refuses. Stated plainly because a test that cannot fail is the thing this file
keeps warning about.

A report into the message's own mailbox skips the `UID MOVE`: moving into the selected
mailbox is a copy-and-expunge onto itself on some servers, and a no-op is cheaper than
finding out which. The move mints a new UID, so the receipt names the **source** key — the
same contract as `MailEdit::MoveTo`.
