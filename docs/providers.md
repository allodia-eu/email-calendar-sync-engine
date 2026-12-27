# Provider guide

This guide lists the protocols the engine speaks, the standards and extensions each provider implements, and how to connect and sync them. For the internal provider contract (trait design, scopes, streaming, errors), see [`docs/agent-guidance/providers.md`](docs/agent-guidance/providers.md).

## How providers are exposed

Mail/calendar adapters implement `engine_provider::Provider`; contact adapters
implement `ContactsProvider` as a separate source-bound contract. The host
constructs adapters, passes them to `engine-api`, and the engine never switches
on protocol. `ConnectionInfo::capabilities` advertises the available domains,
writes, guards, groups, and photos.

All providers share one TLS trust policy via `engine_tls::TlsClientConfig`. See [`docs/agent-guidance/tls.md`](docs/agent-guidance/tls.md) for the trust model and platform guidance.

Every HTTP provider (JMAP, CalDAV, CardDAV, Graph, Google) requires an `engine_http::UserAgent` in its constructor: the host's application and version, sent as `name/version` in every request's `User-Agent`. It names the application a person installed, so a provider can tell whose traffic it is; the engine adds no product token of its own. IMAP and SMTP send no `User-Agent`.

## Observing the connect phase

`ConnectionInfo` describes a connection that already exists. To watch one being
established — the well-known redirects a provider follows itself, the TLS handshake,
authentication, the endpoint discovery settles on — attach a `ConnectObserver` to the
adapter's config. Any `Fn(&ConnectStep<'_>)` will do:

```rust
use std::sync::Arc;
use engine_provider::ConnectStep;

let observer = Arc::new(|step: &ConnectStep<'_>| match step {
    ConnectStep::Redirected { from, to, .. } => tracing::info!("resolved {from} -> {to}"),
    ConnectStep::TlsEstablished(version) => tracing::info!("TLS {version:?}"),
    ConnectStep::Authenticated => tracing::info!("authenticated"),
    ConnectStep::Discovered { endpoint, .. } => tracing::info!("endpoint {endpoint}"),
    _ => {}
});

let provider = JmapProvider::connect(config.with_connect_observer(observer)).await?;
```

The observer lives on the config, so rebuilding a provider from it after a dropped
session observes the redial too. What each adapter reports differs, for the same
reasons `ConnectionInfo`'s version fields do:

| Provider | Steps |
| --- | --- |
| **JMAP** | `Redirected` per well-known hop, `Authenticated`, `Discovered` (the `apiUrl`) |
| **IMAP** | `TlsEstablished`, `Authenticated` |
| **CalDAV** | `Redirected` per hop, `Discovered` (the calendar home) |
| **Microsoft Graph** | none — `GraphClient::connect` performs no I/O |

Only IMAP can report a TLS version (it drives rustls directly); only JMAP and CalDAV
follow redirects themselves. URLs reaching an observer have any `user:pw@` credentials
stripped, so a step is always safe to log.

The engine reports *steps*, not a connection *state*. A `Disconnected`/`Connecting`/
`Connected` machine belongs to the host: it is the layer that knows a call just failed
with `FailureClass::Retryable` and that a reconnect is in flight. The engine supplies
the inputs — the `connect()` future, its result, the `FailureClass`, the
`ConnectionInfo`, and these steps.

## Provider overview

| Provider | Crate | Data domains | Push | Standards |
| --- | --- | --- | --- | --- |
| **JMAP** | `provider-jmap` | mail/calendar/contact read/write, mail submit, invitations, RSVP | EventSource (RFC 8620 §7.3) | RFC 8620, RFC 8621, RFC 8984, RFC 9610, JMAP Calendars draft 28, JSCalendar 2.0 draft 19 |
| **IMAP + SMTP** | `provider-imap` | mail read/write (SMTP submit optional, incl. iMIP) | IMAP `IDLE` (RFC 2177) | RFC 9051 / RFC 3501 (negotiated), RFC 5161, RFC 7162, RFC 4549, RFC 9586, RFC 9394, RFC 9738, RFC 2177, RFC 6154, RFC 5258/5819, RFC 6851, RFC 4315, RFC 5321/5322, RFC 2047 |
| **CalDAV/CardDAV** | `provider-caldav` | calendar/contact read/write, invitations, RSVP, iMIP inbound | — | RFC 4791, RFC 5545, RFC 5546, RFC 6047, RFC 6350, RFC 6352, RFC 6578, RFC 6638, RFC 6868 |
| **Microsoft Graph** | `provider-graph` | mail read/write/submit (incl. iMIP), calendar read/write + invitations + RSVP, personal/directory contacts | — | Microsoft Graph v1.0 |
| **Google** | `provider-google` | Gmail read/write/submit (incl. iMIP), Calendar read/write + invitations + RSVP, People read; owned writes | — | Gmail, Calendar, People APIs |

## Capability matrix

| Capability | JMAP | IMAP | DAV | Graph | Google |
| --- | --- | --- | --- | --- | --- |
| mail read/write | yes | yes | — | yes | yes |
| submission | yes | optional SMTP | — | yes | yes |
| iMIP submission | — | with SMTP | — | yes | yes |
| keywords on the Sent copy | yes | with SMTP, where the folder allows new keywords | — | named ones, as categories | named ones, as labels |
| labels on a message (`LabelId`) | keywords | keywords, where the folder allows new keywords | — | categories | user labels (mailboxes) |
| labels list (`MailLabels`) | none kept; delete strips the keyword from every message | none kept; delete strips the keyword in every folder | — | the master category list: create, recolour, rename by re-tagging, delete; 25 preset colours | user labels: create and recolour with Gmail's colour pairs, rename with sublabels, delete (sublabels stay) |
| push | EventSource | IDLE | — | — | — |
| calendar read/write | yes | — | yes | yes | yes |
| calendar write guard | absent | — | enforced ETag or schedule tag | enforced ETag | enforced ETag |
| meeting invitations | yes, discovered account limit | — | yes, delivery needs RFC 6638 | yes, 500 attendees | yes, response propagation changes above 200 guests |
| RSVP | yes | — | yes | yes | yes |
| video meeting writes | made elsewhere | — | made elsewhere | Teams, or made elsewhere | Meet, or made elsewhere |
| server-side scheduling | yes (asked for) | — | discovered (RFC 6638) | yes | yes |
| contact read | yes | — | yes | personal + directory | owned + suggested + directory |
| contact write guard | absent | — | enforced ETag | absent | enforced ETag |
| groups/photos | yes/yes | — | yes/yes | read/yes | read/yes |

Two rows deserve a note, because they are the ones a host is tempted to hard-code:

Calendar write includes organiser-authored meeting creation and whole-series roster edits on
all four calendar adapters. It does not itself promise delivery. Graph and Google deliver
through their APIs, JMAP requests scheduling on every write, and CalDAV delivers only when
RFC 6638 auto-scheduling is advertised. A plain CalDAV server needs a separate client-iMIP
workflow, which is not yet implemented for organiser requests and cancellations.

The organiser identity has a different authority on each transport:

| Provider | Organiser identity |
| --- | --- |
| JMAP | Resolved and validated through `ParticipantIdentity/get` before the write. |
| CalDAV | Must be one of the principal's RFC 6638 `calendar-user-address-set` values. The adapter does not yet expose that set, so a host must use the authenticated account address and cannot safely offer organiser-alias selection. |
| Graph | Exchange derives it from the target calendar. Use the synced calendar's `owner`; Graph does not accept an organiser override on event creation. |
| Google | Google derives it from the target calendar. Use the synced calendar's `owner`; Calendar API event creation does not select an organiser alias. |

- **iMIP submission** (`scheduling_submission`) is not "does this account have mail". It is whether
  the transport lets the adapter own the `method=` `Content-Type` parameter that makes an iTIP
  object a scheduling message (RFC 6047 §2.4). The three that assemble RFC 5322 bytes themselves
  can; JMAP, which hands the server a body structure, cannot — see
  [`jmap.md`](agent-guidance/jmap.md).
- **One vocabulary for what a stored message carries.** `engine_core::mail::MessageMetadata`
  (keywords and arrival time today) is what every write that stores a message asks for: a draft's
  `put_draft` metadata, the Sent copy's `Draft::sent_copy_metadata`, an import's. Every receipt
  answers in the same type with what the target kept (`DraftReceipt::kept`,
  `SubmissionReceipt::sent_copy_kept`), so a field added to it reaches every write path at once.
  `Message::metadata` is the one mapping from a message read at a source to what a write asks
  for. A target stamps a draft's and a Sent copy's arrival time itself, so an asked `received_at`
  is never kept there. It serializes as a map, and reads a bare keyword list too: the form an
  outbox persisted draft and Sent-copy keywords in before it existed.
- **Keywords on the Sent copy** (`sent_copy_keywords`) is a request, answered per send. A draft
  names keywords for the sender's filed copy (`Draft::sent_copy_metadata`), and the receipt says
  which the copy carries (`SubmissionReceipt::sent_copy_kept`, surfaced as
  `SubmitOutcome::sent_copy_kept`). IMAP puts them on the `APPEND`, those the Sent
  folder's `PERMANENTFLAGS` keeps (named there, or any under `\*`): a server answers `OK` to a flag
  it cannot keep and drops it, so the copy is filed without those. JMAP sets them with an `Email/set` after the send. Graph keeps
  no free-form keyword, only named categories the person sees, so it keeps a keyword only when the
  host registered a `KeywordName` for it (`GraphProvider::with_keyword_names`): the name to create
  it under and every name it may already exist under, which sync also reads back as the keyword
  ([`graph.md`](agent-guidance/graph.md)). Graph files the copy on its own a moment after the send,
  so it keeps them **after** it (`sent_copy_keywords_deferred`): the receipt reports none, the
  outbox queues a `MailEdit::SetKeywords` behind the send, which the drainer applies once the send
  is known to have gone, retrying until the copy is there, and what the copy carries is read from sync. Gmail also needs a
  `KeywordName`, and keeps the keyword within the send as a label hidden from its label list,
  which sync reads as the keyword rather than as a folder
  (`GmailProvider::with_keyword_names`, [`google.md`](agent-guidance/google.md)). A keyword never
  fails a send.
- **Keywords on a stored draft** (`draft_keywords`) is the same request, answered per save.
  `put_draft` takes the whole of the metadata the draft should carry and `DraftReceipt::kept` (surfaced as
  `PutDraftOutcome::kept`) says which it carries. IMAP puts them on the draft's `APPEND`, those
  Drafts keeps, JMAP in the `Email/set` create; Graph and Gmail keep only those with
  a `KeywordName`, as a category set after the save and as a label put on the message under the
  draft after each save. A synced draft reads them back on every transport. A keyword never fails
  a save.
- **Server-side scheduling** (`calendar_scheduling`) means the *server* emits the iTIP, so the
  caller must not also send one. CalDAV **discovers** it (RFC 6638 §2 gives a probeable answer, and
  SabreDAV without its scheduling plugin is a real `false`). JMAP advertises it because the adapter
  *asks* for it on every verb (`sendSchedulingMessages`), with nothing to probe — JMAP Calendars
  exposes no capability for it.

## JMAP

Implements **JMAP Core**, **Mail**, **Calendars**, and **Contacts** with
read/write support, using JSCalendar and JSContact projections.

### Supported standards and extensions

- **RFC 8620** — JMAP Core (session resource, method calls, state changes, blob upload/download, EventSource push).
- **RFC 8621** — JMAP Mail (`Mailbox`, `Email`, `EmailSubmission`, `Thread`).
- **RFC 8984** — JSCalendar, the normalized calendar data model.
- **draft-ietf-jmap-calendars-33** and **draft-ietf-calext-jscalendarbis-22**: current JMAP
  Calendars and JSCalendar 2.0 write shapes (written against -28 and -19; nothing the
  adapter sends or reads changed between them). Reads remain compatible with RFC 8984 shapes.
- **RFC 9610** — JMAP Contacts (`AddressBook`, `ContactCard`).
- **RFC 8620 §7.3** — EventSource push notifications via `JmapWatcher`.

### Capabilities

Mail read/write/source/submission, calendars and calendar writes, contacts and
contact writes/groups/photos, plus `idle` when `eventSourceUrl` is advertised.

### Connection example

```rust
use engine_tls::TlsClientConfig;
use engine_http::UserAgent;
use provider_jmap::{Credentials, JmapConfig, JmapProvider};

let tls = TlsClientConfig::bundled();
// The host's application, named in every request's `User-Agent`.
let agent = UserAgent::new("example-mail", "1.4.0")?;
let config = JmapConfig::new(
    "https://jmap.example.com",
    Credentials::basic("alice@example.com", "app-password"),
    agent,
)
.with_tls(tls);

let provider = JmapProvider::connect(config).await?;
let info = provider.connection_info();
assert!(info.capabilities.mail());
```

For OAuth providers, use `Credentials::bearer("access-token")`. Servers that genuinely serve their API from a different origin than the session discovery endpoint can use `SessionUrlPolicy::TrustAdvertised` (the default is `RebaseToConnection`, which is correct for reverse-proxied and self-hosted servers). The default already handles a session that spans **two** origins on purpose — Fastmail's `downloadUrl` lives on `www.fastmailusercontent.com` while its `apiUrl` is on `api.fastmail.com` — by rebasing only the URLs on the session's own advertised origin and leaving a foreign one verbatim.

### Notes

- The JMAP account id is read from the session's `primaryAccounts`, not assumed.
- Which of mail, submission, calendars and contacts an account offers is read from the primary
  account of each capability and that account's `accountCapabilities`, not from the server's own
  list: a server can support calendars for an account that has none. `Session::capabilities()`
  (through `JmapClient::session()`) answers it after connecting.
- Contact writes need an address book: call `with_contact_address_book` with an id
  from `sync_address_books`. Until then the provider offers no contact destination —
  there is no well-known default book to guess.
- Raw MIME is **fetched on demand** via the session's `downloadUrl` blob template; it is not eagerly synced.
- Mail edits (`Email/set`) use account-global stable ids, so a move does not change the object's key.

## IMAP + SMTP

Implements a hand-rolled IMAP client over a generic async stream, with optional **SMTP** submission (RFC 5321). The crate is intentionally dependency-free for the protocol itself so the transport and parsing can be fully offline-tested.

It speaks **IMAP4rev2** (RFC 9051) where a server offers it and **IMAP4rev1** (RFC 3501) everywhere else, chosen by negotiation rather than by configuration: the post-auth `CAPABILITY` decides what a single `ENABLE` asks for, and only what the server confirms in `* ENABLED` takes effect. Because rev2 folds a dozen previously separate extensions into the base protocol, enabling the dialect makes all of them available at once without the server advertising any of them individually. The dialect reaches the data model in exactly one place — mailbox names are modified UTF-7 on rev1 and UTF-8 on rev2 — and the transport owns that conversion, so a mailbox has the same identity on either dialect.

### Supported standards and extensions

- **RFC 9051** — IMAP4rev2, negotiated where the server offers it.
- **RFC 3501** — IMAP4rev1, the baseline everywhere else, including its modified-UTF-7 mailbox names.
- **RFC 5161** — `ENABLE`, which is how the dialect, `QRESYNC` and `UIDONLY` are turned on and confirmed.
- **RFC 5258** / **RFC 5819** — `LIST-EXTENDED` and `LIST-STATUS`: the folder list and its unread counts in one round trip.
- **RFC 7162** — `CONDSTORE`/`QRESYNC` for incremental flag/expunge deltas.
- **RFC 4549** — the resynchronisation a server without `QRESYNC` gets instead: each delta reads every held message's flags and the set still present, so flag changes and removals reconcile.
- **RFC 9586** — `UIDONLY`, enabled where advertised: messages are addressed by UID alone, and fetch responses arrive as `UIDFETCH`.
- **RFC 9394** — `PARTIAL` on `FETCH`, which pages a mailbox by message count rather than by UID.
- **RFC 9738** — `MESSAGELIMIT`: no command names more messages than the server allows, and a search the limit cut short is completed from each message's date.
- **RFC 2177** — IMAP `IDLE` push notifications via `ImapWatcher`.
- **RFC 6154** — `SPECIAL-USE` mailbox roles (`\Inbox`, `\Sent`, `\Drafts`, etc.).
- **RFC 6851** — `MOVE` for atomic server-side moves.
- **RFC 4315** — `UIDPLUS` for per-UID expunge (`UID EXPUNGE`) and `APPENDUID` replies.
- **RFC 2047** — encoded-word decoding in headers and display names.
- **RFC 5321** / **RFC 5322** — SMTP submission and RFC 5322 message assembly.

### Capabilities

`mail`, `mail_writes`, `message_source`, and `idle` (when the server advertises `IDLE`). Submission is advertised only when SMTP is configured.

### Connection example

```rust
use engine_core::ids::MailboxId;
use engine_tls::TlsClientConfig;
use provider_imap::{ImapAccount, ImapConfig};

let tls = TlsClientConfig::bundled();
let mut config = ImapConfig::new(
    "imap.example.com:993",
    "imap.example.com", // SNI / certificate name
    "alice@example.com",
    "app-password",
);

// Optional: the depth of `sync_email` and `stream_email` when they are asked for no window. A sync
// through the engine takes its depth from `StreamTuning::within` alone.
config = config.with_since(time::macros::date!(2026-01-01));

// Optional: enable SMTP submission over implicit TLS + AUTH PLAIN.
config = config.with_smtp_tls("smtp.example.com:465", "smtp.example.com");

// One per account: it holds the account's connection budget.
let imap = ImapAccount::connect(&config, tls.connector()).await?;
// One per folder, all sharing that budget. Binding a folder dials nothing.
let provider = imap.provider(MailboxId::try_from("INBOX")?);
```

A plaintext, no-auth SMTP MX (for local fixtures) can be configured with `config.with_smtp("mx.example.com:25")`.

### Notes

- An `ImapProvider` is **bound to one mailbox** for email sync. The folder list syncs at the account level; per-folder email sync is the host's job.
- Build **one `ImapAccount` per account** and bind every folder through it: the account holds at most five connections, shared by every folder's provider and watcher, and re-dials a dead one on the next call.
- A mail object's identity is `(mailbox, UIDVALIDITY, UID)`. A copy in another folder is a distinct object.
- On servers that advertise `QRESYNC`, a delta sync reconciles flag changes and expunges in one round trip. Servers without it fall back to new-arrivals-only deltas, with periodic re-snapshots via `Engine::clear_mail_cursors`.
- `IDLE` uses a dedicated connection per watched mailbox (`ImapAccount::watch`), taken from the account's budget until the watcher is dropped; the watcher emits `Changed`/`KeepAlive` events, and the host runs a normal sync on each change.

## CalDAV and CardDAV

Implements **CalDAV** calendar read/sync/write and a separate
`CardDavProvider` for address-book/card sync and guarded vCard writes. They
share HTTP/TLS/WebDAV transport only; normalization remains domain-specific.

### Supported standards and extensions

- **RFC 4791** — CalDAV (calendar access, `PUT`/`DELETE` of event resources).
- **RFC 5545** — iCalendar data format and recurrence model.
- **RFC 6578** — `sync-collection` REPORT for snapshot/delta sync.
- **RFC 6764** — service discovery (`/.well-known/caldav`).
- **RFC 6638** — CalDAV scheduling (server auto-schedule).
- **RFC 6047** — iMIP (iTIP over email), inbound parse + RSVP write primitive.
- **RFC 6350 / RFC 6352** — vCard and CardDAV address-book access.
- **Nextcloud Talk** (OCS `apps/spreed/api/v4/room`), for `TalkMeetings`, which makes a Talk conversation for an event on any calendar. Not DAV, but the same server and the same `Credentials`.

### Capabilities

CalDAV advertises `calendars`, guarded `calendar_writes`, and `calendar_rsvp`, plus
`calendar_scheduling` **when the server advertises it** — the `calendar-auto-schedule`
token in the `DAV:` header of an `OPTIONS` response (RFC 6638 §2), which is a real
`false` on a SabreDAV without its scheduling plugin, so it is discovered rather than
assumed.

CardDAV advertises `contacts` and contact groups/photos **when the server advertises
address books** (the `addressbook` token in the `DAV:` header of an `OPTIONS` on the
address-book home, RFC 6352 §6.1), and guarded writes when the bound address book
grants write privileges. A home whose `DAV:` header names other classes and not this one
connects with no contact capabilities and each pass reads as
`ContactSourceSync::Unavailable`. A home that names no class at all (Google answers the
`OPTIONS` with `400`, GOOGLE-6) is listed, and the address books it holds decide. Mail methods
are not supported.

### Connection example

```rust
use engine_tls::TlsClientConfig;
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials, UserAgent};

let tls = TlsClientConfig::bundled();
let agent = UserAgent::new("example-mail", "1.4.0")?;
let config = CalDavConfig::new(
    "https://dav.example.com",
    Credentials::Basic {
        username: "alice@example.com".to_owned(),
        password: "app-password".to_owned(),
    },
    agent.clone(),
)
.with_tls(tls);

let provider = CalDavProvider::connect(config).await?;

let contacts = provider_caldav::CardDavProvider::connect(
    provider_caldav::CardDavConfig::new(
        "https://dav.example.com",
        provider_caldav::Credentials::Basic {
            username: "alice@example.com".to_owned(),
            password: "app-password".to_owned(),
        },
        agent,
    )
    .with_tls(TlsClientConfig::bundled()),
)
.await?;
```

One `CalDavProvider` serves every calendar under the home its discovery found. `sync_calendars` lists them, each with its collection tag; `Engine::sync_calendar` syncs the list and then every calendar's events; a write names its calendar on the draft.

`new` takes a fixed credential. A host whose credential changes (an OAuth token, a broker's grant)
builds the config with `CalDavConfig::from_credential_source(base_url, source, agent)` (the same on
`CardDavConfig`, and `TalkMeetings::from_credential_source`): the source is asked on every request
that carries the credential, and a `401` it can answer is replaced once and the request sent again
(`docs/design/credential-source.md`). Its `permits` replaces the deprecated `CredentialHosts`.

### Notes

- A `CalDavProvider` binds no calendar. Each calendar's events sync under a scope of their own, and a calendar whose listing tag has not moved since its last sync is skipped without a request.
- A `CardDavProvider` is likewise bound to one address book. It preserves raw
  vCard and uses ETag-conditional `PUT`/`DELETE`. `rebind` switches books without
  repeating discovery and carries write capability with it, so a rebind onto a
  writable book stays writable.
- Event identity is the resource href; the iCalendar `UID` is the separate cross-system identifier.
- Writes use conditional `PUT`/`DELETE`. Creates use `If-None-Match: *`; scheduling resources prefer RFC 6638 `If-Schedule-Tag-Match`; other updates and deletes use `If-Match: "<etag>"`.
- The body round-trips the preserved `RawIcal`; the engine does not re-serialize from the lossy projection. For simple creates, the crate provides `provider_caldav::build_event_ical`.
- Meeting creates render `ORGANIZER` and `ATTENDEE` content lines without a stored `METHOD`.
  Whole-series roster edits preserve response and unknown attendee parameters.
- iMIP inbound parse (`Engine::message_scheduling`, with the trust decision) and the RSVP write are implemented. Outbound iMIP delivery rides a submission transport that advertises `scheduling_submission` — SMTP, Graph, or Gmail — via `Draft::calendar`; a CalDAV server that advertises `calendar-auto-schedule` sends the `REPLY` itself, and the adapter says so rather than letting a caller send a second one.

## Microsoft Graph

Implements **Microsoft Graph v1.0** mail/calendar operations plus personal
contacts, organizational contacts, and directory users. Contact sources are
independently bound so missing optional directory permission does not disable
personal contacts.

### Supported standards and extensions

- **Microsoft Graph v1.0** mail API (`/me/mailFolders`, `/me/mailFolders/{id}/messages/delta`, `/me/sendMail` in MIME format).
- Calendar API (`/me/calendars`, `calendarView/delta` with `Prefer: outlook.timezone` so DST resolves server-side), `If-Match` conditional writes, and the RSVP action endpoints.
- Contact folders/contacts delta, organizational contacts, and directory users.
- `Prefer: IdType="ImmutableId"` so object ids are stable across folder moves.
- Online meetings (`/me/onlineMeetings/createOrGet`), for `TeamsMeetings`, which makes a Teams meeting for an event on any calendar. It needs `OnlineMeetings.ReadWrite`, which only a work or school account can grant.

### Capabilities

Per adapter: `GraphProvider` (mail) advertises `mail`, `mail_writes`, `submission`,
and `scheduling_submission`; `GraphCalendarProvider` advertises `calendars`, guarded
`calendar_writes` (`If-Match`), `calendar_rsvp`, and `calendar_scheduling`. Personal
Graph contacts are writable with `WriteGuard::Absent`; organizational contacts and
directory users are read-only.

Graph meeting writes use attendee arrays, `responseRequested`, and a stable `transactionId`.
Roster edits retain provider response fields and enforce Graph's 500-attendee limit.

### Connection example

```rust
use engine_core::ids::MailboxId;
use engine_tls::TlsClientConfig;
use engine_http::{RetryConfig, UserAgent};
use provider_graph::{GraphClient, GraphProvider};

let tls = TlsClientConfig::bundled();
let agent = UserAgent::new("example-mail", "1.4.0")?;
let client = GraphClient::connect("oauth-access-token", &tls, &RetryConfig::default(), &agent)?;
let provider = GraphProvider::new(
    client,
    MailboxId::try_from("inbox-folder-id")?,
);
```

Shared mailboxes can be accessed with `GraphClient::for_mailbox(token, MailboxPrincipal::user("shared@example.com"), &tls, &retry, &agent)`.

`connect` takes a fixed token. A host whose token is refreshed, or a broker minting one with
application permissions, builds the client with `GraphClient::connect_with_source(source, &tls,
&retry, &agent)` (`with_base_and_source` for another base) and roots it at another mailbox with
`with_principal`: the source is asked on every request, and a `401` whose challenge offers
`Bearer` is replaced once and the request sent again (`docs/design/credential-source.md`). The
client is cheap to clone and its clones share one transport, so a host builds one per account
and hands each folder's `GraphProvider` a clone.

### Notes

- A `GraphProvider` is **bound to one folder** for email sync. The folder list syncs at the account level; cross-folder fan-out is the host's job.
- Initial sync is a snapshot; subsequent syncs use the per-folder `deltaLink` cursor.
- **A `deltaLink` expires, or is damaged.** Graph then answers `410`, or `400` "Badly formed token.", and that cursor can never produce a delta again. The pass drops it and **restarts as a full snapshot**, so the folder re-enumerates and reconciles. Without that recovery the folder is wedged permanently: every pass replays the same dead cursor and no new mail is delivered again.
- Changed delta entries that carry only partial properties are re-fetched so the engine always applies whole objects.
- `GraphContactProvider::personal`, `organizational`, and `directory` separate
  source authority and permission degradation. Personal CRUD refetches the
  canonical contact; no conditional update guard is advertised.

## Google

`provider-google` covers Gmail, Google Calendar, and Google People through one
bearer-auth HTTP transport. `GoogleProvider` (Gmail) advertises `mail`,
`mail_writes`, `message_source`, `submission`, and `scheduling_submission`;
`GoogleCalendarProvider` advertises `calendars`, ETag-guarded `calendar_writes`,
`calendar_rsvp`, and `calendar_scheduling`. People sources are independently bound as owned
connections, Other Contacts, Workspace directory people, and contact groups.
Only owned connections are writable, and People ETags enforce updates.
Expired People sync tokens restart only their source as a snapshot; contact
groups are always paginated snapshots because their list API has no sync token.
See `docs/agent-guidance/google.md` and `contacts.md` for scopes and mappings.

`GoogleClient::connect` takes a fixed token; `GoogleClient::connect_with_source` asks the
account's source on every request and replaces a token Google refuses once, as on Graph, and the
client is a cheap clone in the same way. An account that reads its mail over IMAP
(`GmailProvider::with_imap`) gives the IMAP config the same source, answering the token with the
account's address (`Credential::bearer_for`), so both transports present the same token;
`with_imap` refuses a reader that signs in as another credential subject (`InvalidState`).

`MeetMeetings` makes a Meet meeting for an event on any calendar, through the Meet REST API
(`POST meet.googleapis.com/v2/spaces`). It needs `meetings.space.created`.

Google meeting writes use attendee arrays and `sendUpdates=all` for create, roster changes
and delete. Roster edits refuse an incomplete `attendeesOmitted` event. Google accepts more
than 200 guests, but stops propagating response status to guests above that threshold.

## Zoom

`provider-zoom` is no provider: it makes video meetings, nothing else, for an event on any
calendar. `ZoomMeetings::from_credential_source` asks the host's source for a user access token
on every request, as Graph and Google do, and replaces one Zoom refuses once. Requests go to the
global `api.zoom.us`, which Zoom says serves every account whatever region a token answer's
`api_url` names. The host owns the
OAuth sign-in and the token's renewal. The token needs `meeting:write:meeting`,
`meeting:delete:meeting` and `user:read:user` (`calendar-semantics.md`, "Meeting services").

## TLS and trust policy

Every provider derives trust from the same `engine_tls::TlsClientConfig`. The default is the bundled Mozilla root program (`TlsClientConfig::bundled()`). Native clients usually want `bundled_and_system()` (bundled roots ∪ OS store), which mirrors Firefox's model.

```rust
use engine_tls::{TlsClientConfig, TlsPolicy};

// Bundled Mozilla roots only (engine default, hermetic).
let tls = TlsClientConfig::bundled();

// Bundled + OS store, for enterprise/MDM CAs.
let tls = engine_tls::client_config(&TlsPolicy::bundled_and_system())?;
```

For IMAP/SMTP, pass `tls.connector()`. For HTTP providers (JMAP/CalDAV/Graph), pass the config itself; the provider uses `tls.reqwest_builder()` internally.

## Capabilities in detail

The `engine_provider::Capabilities` bitset tells the engine what a connected account can do. Hosts should query these flags rather than switching on provider kind.

| Flag | Meaning |
| --- | --- |
| `mail` | The account can read/sync mail metadata. |
| `mail_writes` | The account can mutate mail: mark-read/flag, move, delete. |
| `message_source` | The account can fetch a message's raw RFC 5322 source on demand. |
| `submission` | The account can submit/send new mail. |
| `scheduling_submission` | Submission can carry an iTIP object as an iMIP scheduling part (RFC 6047), rather than as a plain calendar attachment. |
| `sent_copy_keywords` | The adapter sets the keywords of a draft's `sent_copy_metadata` on the filed Sent copy; the server may still decline, so the receipt says which were kept. |
| `draft_keywords` | The adapter keeps `put_draft`'s keywords on the stored draft; the server may still decline, so the receipt says which were kept. |
| `sent_copy_keywords_deferred` | The adapter keeps them after the send rather than within it: the receipt reports none, and the outbox queues a `MailEdit::SetKeywords` behind the send for the drainer to apply. |
| `idle` | The provider can watch for push notifications and emit `WatchEvent`s. |
| `calendars` | The account can read/sync calendars and events. |
| `calendar_writes` | The account can create/update/delete calendar events; query its guard strength. |
| `calendar_rsvp` | The account can answer an invitation, and which surrounding controls (organizer comment, suppressing the notification) it honours. |
| `calendar_scheduling` | The **server** sends the iTIP itself, so a caller must not also send one. |
| `contacts` | The adapter can discover/sync address books or contact cards. |
| `contact_writes` | The source accepts create/patch/delete; query its guard strength. |
| `contact_groups` | Contact group cards can be read. |
| `contact_photos` | Authenticated contact photos can be fetched on demand. |

A read-only JMAP mail account, for example, advertises `mail` but not `mail_writes`. A no-SMTP IMAP account advertises `mail` but not `submission`. An IMAP server without `IDLE` is fully functional on poll.

A capability a host reaches through a trait rather than a flag is an accessor on `Provider` that answers `Some` or `None` (`mail_importer`, `vacation`, `message_rebuilder`). `message_rebuilder` puts a message's source together from its fields where the server cannot give it back whole (Graph, for a message Exchange cannot convert); it is never reached through `fetch_message_source`, so a host that shows a source is not handed a reconstruction.

## Examples and live tests

Each provider crate ships an `examples/` binary that connects to a real server:

- `provider-imap`: `cargo run -p provider-imap --example imap_explore` (read-only; opt-in `IMAP_QRESYNC`, `IMAP_IDLE`, `IMAP_DRAFT`, `IMAP_SEND`).
- `provider-caldav`: `cargo run -p provider-caldav --example caldav_explore` (read-only; opt-in `CALDAV_WRITE`).

JMAP and CardDAV have gated live tests against the Stalwart Docker harness,
including shared-contact normalization parity. Graph and Google have
token-gated live suites for their official APIs.
