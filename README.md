# email-calendar-sync-engine

[![CI](https://github.com/allodia-eu/email-calendar-sync-engine/actions/workflows/ci.yml/badge.svg)](https://github.com/allodia-eu/email-calendar-sync-engine/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/allodia-eu/email-calendar-sync-engine/graph/badge.svg?token=43R3X4R59A)](https://codecov.io/gh/allodia-eu/email-calendar-sync-engine)
![Rust 1.99+](https://img.shields.io/badge/rust-1.99%2B-orange.svg)

A standalone **Rust engine for personal information management (PIM)**: local-first mail,
calendar, and contact sync, search, indexing, and durable writes. Designed to be embedded by
native apps, command-line tools, local daemons, and server-side adapters.

The engine is **provider-agnostic**: it speaks modern and legacy protocols behind normalized
models, and keeps a local source of truth so the host stays useful offline.

> **Status:** The core domain model, sync orchestration, SQLite store, search/index, MIME body extraction, iCalendar/RFC 5322 handling, iTIP/iMIP scheduling, the unified people index, the shared TLS stack, and all five provider adapters are implemented and tested against real servers. The project is still in early product development, so public APIs may evolve as more hosts and language bindings are integrated.

## What the engine gives a host

- **Normalized mail, calendar, and JSContact-shaped contact models** across JMAP, IMAP/SMTP,
  CalDAV/CardDAV, Google, and Microsoft Graph.
- **Local-first sync** into a SQLite store with full-text search, so reads and search work offline.
- **Durable writes** for mail, events, and source-targeted contacts through a crash-safe outbox.
- **Scheduling that is a first-class verb** — inbound iTIP/iMIP parsing with a trust decision, and
  an RSVP that answers on every calendar transport, telling the host up front which of the
  surrounding controls (a note to the organizer, suppressing the notification) it can honour.
- **A unified people index** across every contact source, plus recipient history for compose
  autocomplete.
- **Streaming sync** that commits chunks as they arrive, so a UI can render recent mail and progress before a full mailbox finishes.
- **Provider-native raw payloads preserved** (MIME, iCalendar, JSCalendar, JSContact, vCard,
  and provider JSON) for lossless re-parsing and writes.
- **Multi-account** by design, with a shared TLS trust policy per host.

At-rest protection is a *construction* detail, not a fork in the contract: the default is plain
SQLite over the host OS's file encryption, and SQLCipher is an opt-in build. The store trait is
encryption-agnostic either way.

## Implemented providers

| Provider | Crate | Mail | Calendar | Contacts | Push |
| --- | --- | --- | --- | --- | --- |
| **JMAP** | `provider-jmap` | read/write/submit | read/write + RSVP | RFC 9610 read/write | EventSource |
| **IMAP + SMTP** | `provider-imap` | read/write/submit (incl. iMIP), IMAP4rev2 or rev1 | — | — | IDLE |
| **CalDAV + CardDAV** | `provider-caldav` | — | read/write + RSVP | vCard read/write | — |
| **Microsoft Graph** | `provider-graph` | read/write/submit (incl. iMIP) | read/write + RSVP | personal read/write + directories | — |
| **Google** | `provider-google` | read/write/submit (incl. iMIP) | read/write + RSVP | People read/write + directories | — |

Every capability above is advertised at runtime on `ConnectionInfo::capabilities`, so a host asks
what this account can do rather than switching on which provider it is. That includes the parts
that genuinely differ: whether a write carries an **enforced** guard (CalDAV, Graph and Google for
calendars; CalDAV/CardDAV and Google for contacts) or none (JMAP, where no per-object precondition
exists), whether the *server* schedules the iTIP itself, and whether this transport can send an
iMIP message on the host's behalf.

See [`docs/providers.md`](docs/providers.md) for the full provider matrix, RFC/standard details, and per-provider connection examples.

## Quickstart

Add `engine-api` and the provider crates you need to your `Cargo.toml`:

```toml
[dependencies]
engine-api = { path = "crates/engine-api" }
provider-jmap = { path = "crates/provider-jmap" }
provider-imap = { path = "crates/provider-imap" }
engine-tls = { path = "crates/engine-tls" }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

### Open the engine

```rust
use engine_api::{AccountId, BuildId, Engine};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Your release: a new one reads afresh what an older one could not read.
    let build = BuildId::new(env!("CARGO_PKG_VERSION"));
    let engine = Engine::open("engine.sqlite", Some(build))?;
    let account = AccountId::try_from("alice@example.com")?;
    // ... connect a provider and sync
    Ok(())
}
```

### Connect to a JMAP server

```rust
use engine_tls::TlsClientConfig;
use engine_http::UserAgent;
use provider_jmap::{Credentials, JmapConfig, JmapProvider};

// The bundled Mozilla roots (the engine default). For bundled ∪ OS store, custom roots, or
// the platform verifier, build one from a policy: engine_tls::client_config(&TlsPolicy::…)?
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
```

### Connect to an IMAP server

```rust
use engine_core::ids::MailboxId;
use engine_tls::TlsClientConfig;
use provider_imap::{ImapAccount, ImapConfig};

let tls = TlsClientConfig::bundled();
let config = ImapConfig::new(
    "imap.example.com:993",
    "imap.example.com", // SNI / certificate name
    "alice@example.com",
    "app-password",
);

// One per account: it holds the account's connection budget.
let imap = ImapAccount::connect(&config, tls.connector()).await?;
// One per folder, all sharing that budget. Binding a folder dials nothing.
let provider = imap.provider(MailboxId::try_from("INBOX")?);
```

### Sync mail

```rust
let report = engine.sync_mail(&provider, &account).await?;
println!(
    "mailboxes: {}, messages: {}",
    report.mailboxes.upserted, report.email.upserted
);
```

### Read and search

```rust
let mailboxes = engine.mailboxes(&account).await?;
let messages = engine.messages(&account).await?;
let search = engine
    .search_mail(&account, "subject:report from:alice", 10)
    .await?;
```

### Send mail (JMAP example)

```rust
use engine_api::{Draft, EmailAddress, MessageIdHeader};

let draft = Draft::new(
    MessageIdHeader::new("unique-id@example.com")?,
    EmailAddress::new("alice@example.com"),
    vec![EmailAddress::new("bob@example.com")],
    "Hello",
    "This is the message body.",
);
let outcome = engine.submit_mail(&provider, &account, &draft).await?;
```

### Sync a calendar and answer an invitation

`sync_calendar` materializes occurrences within a horizon — the window the host actually renders —
rather than expanding a recurrence forever. An RSVP is its own verb, guarded by the revision the
event was read at, and reconciles the store before it returns.

```rust
use engine_api::{EventRsvp, Horizon, IgnoreCommits, RsvpResponse, TimeZoneId};

let horizon = Horizon::new(window_start, window_end)?; // UtcDateTime bounds, half-open
let host_zone = TimeZoneId::iana("Europe/Amsterdam")?;
let report = engine
    .sync_calendar(&provider, &account, horizon, &host_zone, &IgnoreCommits)
    .await?;

let event = &engine.events(&account).await?[0];
let rsvp = EventRsvp::to(event, "alice@example.com", RsvpResponse::Accepted);
let write = engine
    .rsvp_calendar_event(&provider, &account, "rsvp-1", event, &rsvp)
    .await?;
```

## How the pieces fit

Your application talks to **one type** — `Engine`, from `engine-api` — and hands it the provider
adapter(s) it constructed. Everything below the facade is provider-agnostic: the adapters translate
each protocol into the same normalized model, and everything the engine learns lands in a local
SQLite store, so reads and search keep working offline.

```mermaid
flowchart TD
    HOST["🧩 Your application<br/>native app · CLI tool<br/>daemon · server adapter"]

    HOST ==>|"one async Rust API"| API
    HOST -.->|"constructs a provider<br/>and hands it in"| TRAIT

    subgraph ENGINE["The engine — provider-agnostic"]
        API["<b>engine-api</b> — <b>Engine</b><br/>the one stable facade<br/>open · sync · read<br/>search · write"]
        SYNC["<b>engine-sync</b><br/>streaming sync loop +<br/>crash-safe write outbox"]
        SEARCH["<b>engine-search</b><br/>query DSL → ranked,<br/>coverage-aware results"]
        MODEL["<b>engine-core</b><br/>normalized domains:<br/>Message · Thread · Mailbox<br/>Event · Calendar<br/>ContactCard · Person"]
        FORMATS["format layers<br/><b>engine-mime</b> · <b>engine-html</b> · <b>engine-ical</b> · <b>engine-vcard</b><br/><b>engine-rfc5322</b> · <b>engine-recurrence</b> · <b>engine-sieve</b><br/>parse in · assemble out<br/>expand recurrences"]
        STORE["<b>engine-store</b> trait<br/>→ <b>store-sqlite</b><br/>local-first SQLite<br/>FTS index · raw blobs<br/>offline reads &amp; search"]

        API --> SYNC
        API --> SEARCH
        API -->|reads| STORE
        SYNC -->|normalize + derive| MODEL
        SYNC -->|commit chunks atomically| STORE
        SEARCH --> STORE
        MODEL --- FORMATS
    end

    subgraph ADAPTERS["Provider adapters — pick only the crates you need"]
        TRAIT["<b>engine-provider</b><br/>contracts:<br/>Provider · ContactsProvider · Watch"]
        JMAP["<b>provider-jmap</b><br/>mail + calendar + contacts<br/>EventSource push"]
        IMAP["<b>provider-imap</b><br/>mail + SMTP submit<br/>IDLE push"]
        CALDAV["<b>provider-caldav</b><br/>calendar + contacts<br/>RFC 6638 scheduling"]
        GRAPH["<b>provider-graph</b><br/>Microsoft 365 mail<br/>+ calendar + contacts"]
        GOOGLE["<b>provider-google</b><br/>Gmail + Calendar + People"]

        TRAIT -.- JMAP
        TRAIT -.- IMAP
        TRAIT -.- CALDAV
        TRAIT -.- GRAPH
        TRAIT -.- GOOGLE
    end

    TLS["<b>engine-tls</b><br/>one TLS trust policy<br/>for every connection"]

    SYNC ==>|"drives"| TRAIT
    STORE ~~~ TRAIT
    ADAPTERS --- TLS
    JMAP --> SRV["🌐 Mail &amp; calendar servers<br/>JMAP · IMAP/SMTP · CalDAV/CardDAV<br/>Microsoft Graph · Google"]
    IMAP --> SRV
    CALDAV --> SRV
    GRAPH --> SRV
    GOOGLE --> SRV

    classDef host fill:#eef2ff,stroke:#6366f1,color:#1e1b4b
    classDef facade fill:#dbeafe,stroke:#2563eb,color:#172554
    classDef internal fill:#ecfdf5,stroke:#10b981,color:#064e3b
    classDef storec fill:#fef3c7,stroke:#d97706,color:#451a03
    classDef adapter fill:#f3e8ff,stroke:#9333ea,color:#3b0764
    classDef external fill:#f8fafc,stroke:#94a3b8,color:#334155,stroke-dasharray: 4 3

    class HOST host
    class API facade
    class SYNC,SEARCH,MODEL,FORMATS internal
    class STORE,TLS storec
    class TRAIT,JMAP,IMAP,CALDAV,GRAPH,GOOGLE adapter
    class SRV external
    style ENGINE fill:none,stroke:#94a3b8,stroke-dasharray: 6 4
    style ADAPTERS fill:none,stroke:#94a3b8,stroke-dasharray: 6 4
```

### A sync pass streams — the UI never waits for the whole mailbox

`sync_mail_streamed` commits each chunk in its own transaction and checkpoints the cursor as it
goes, so recent mail renders while the backlog is still arriving — and a crash resumes from the
last committed chunk instead of starting over.

```mermaid
sequenceDiagram
    autonumber
    participant App as Your app
    participant Engine as Engine (engine-api)
    participant Provider as Provider adapter
    participant Store as SQLite store

    App->>Engine: sync_mail_streamed(provider, account)
    Engine->>Store: claim sync scope (cursor + fencing token)
    Engine->>Provider: stream changes since cursor
    loop each chunk, as it arrives
        Provider-->>Engine: chunk of messages
        Engine->>Engine: normalize + derive search rows
        Engine->>Store: commit chunk + checkpoint cursor (one transaction)
        Engine-->>App: progress event (SyncObserver)
    end
    Engine->>Store: release scope
    Note over App,Store: a crash mid-sync resumes from the last committed chunk
```

### Writes are durable — recorded locally before any network I/O

Every UI-visible write (send, flag, move, delete, calendar create/update/delete/RSVP, contact
create/patch/delete) becomes a pending op in the store's outbox **first**, then a fenced worker
performs the provider side effect and records the outcome. A send records, just before the first
byte that could deliver it, that it is handing the message over; a send cut off before that is
simply sent again, and one cut off after it, like an SMTP connection lost after `DATA`, parks as
`NeedsConfirmation` and is never blind-retried, so the engine neither loses nor double-sends
mail. A host calls `Engine::recover_interrupted_ops` at start-up so it need not wait out the
last process's leases. The states below are `PendingOpState`, which a host can read back for any
op via `Engine::pending_op_state`.

```mermaid
stateDiagram-v2
    direction LR
    [*] --> Pending: recorded durably first
    Pending --> InFlight: fenced worker claims it
    InFlight --> Succeeded: provider confirms
    InFlight --> Failed: provider rejects
    InFlight --> Pending: retryable failure, or the process ended before the hand-over
    InFlight --> NeedsConfirmation: answer lost after the hand-over, or the process ended after it
    NeedsConfirmation --> Succeeded: its copy syncs back in Sent, or the host confirms it
    NeedsConfirmation --> Pending: the host says it was not delivered
    Failed --> Pending: the host sends a failed send again
    Failed --> Cancelled: the host withdraws a failed send
    Pending --> Cancelled: the host withdraws it
    Succeeded --> [*]
    Cancelled --> [*]
    note right of NeedsConfirmation
        parked, never blind-retried —
        resolved by its copy in Sent,
        or the host's decision
    end note
```

For the same story drawn step by step (each stage of a send, and what happens if the process or
the connection stops right there), see [`docs/outbox-and-sending.md`](docs/outbox-and-sending.md).

## Workspace layout

```text
.
├── Cargo.toml                    # virtual workspace + shared lints/deps
├── crates/
│   ├── engine-api/               # Host-facing facade
│   ├── engine-core/              # Domain model, ids, pure logic
│   ├── engine-sync/              # Sync orchestration and outbox
│   ├── engine-provider/          # Provider trait and shared contracts
│   ├── engine-store/             # Store trait
│   ├── store-sqlite/             # SQLite implementation
│   ├── engine-search/            # Query DSL and executor
│   ├── engine-recurrence/        # Recurrence expansion
│   ├── engine-mime/              # Inbound MIME body extraction
│   ├── engine-html/              # Mail HTML sanitiser and reading document
│   ├── engine-rfc5322/           # Outbound RFC 5322 / MIME assembly
│   ├── engine-ical/              # iCalendar parse, build, and patch
│   ├── engine-vcard/             # vCard parse, write (4.0 and 3.0), and patch
│   ├── engine-sieve/             # Sieve scripts split at their top-level commands
│   ├── engine-tls/               # Shared TLS trust policy
│   ├── engine-oauth/             # OAuth sign-in and token refresh for hosts
│   ├── provider-jmap/            # JMAP adapter
│   ├── provider-imap/            # IMAP + SMTP adapter
│   ├── provider-caldav/          # CalDAV + CardDAV adapter
│   ├── provider-graph/           # Microsoft Graph adapter
│   ├── provider-google/          # Gmail + Google Calendar + People adapter
│   ├── provider-zoom/            # Zoom meetings for an event
│   ├── engine-cli/               # Headless debugging / fixture harness
│   └── stalwart-harness/         # Docker-based protocol test harness
├── docker/                       # Stalwart, SabreDAV and Nextcloud test servers
├── tools/                        # OAuth helpers for the Graph and Google live tests
├── fuzz/                         # cargo-fuzz targets for the hostile-input parsers
├── scripts/ci/                   # The gate CI runs, runnable locally
└── docs/
    ├── providers.md              # User-facing provider guide
    └── agent-guidance/           # Architecture and modeling specs
```

## Building and testing

See [`BUILDING.md`](BUILDING.md) for prerequisites. In short:

```sh
cargo build --workspace --all-features
cargo test --workspace --all-features
```

That suite is fully offline. Every protocol this repo speaks also has a **real** server behind
env-gated live tests — a Dockerized Stalwart (JMAP, IMAP/SMTP, CalDAV/CardDAV) and a SabreDAV
fixture as a second CalDAV implementation via [`docker/`](docker/), plus token-gated suites for
Microsoft Graph and Google. Run the harness with `scripts/ci/stalwart-live.sh`; the offline
provider fakes answer canned bytes regardless of the request, so they cannot catch a wrong
request shape and a provider change is not finished until a real server has accepted it.

The full CI gate (format on nightly, clippy, build, test, docs) is documented in [`AGENTS.md`](AGENTS.md).

## Design and agent documentation

- [`docs/agent-guidance/north-star.md`](docs/agent-guidance/north-star.md) — product goal and architecture
- [`docs/providers.md`](docs/providers.md) — provider capabilities, RFCs, and connection examples
- [`docs/agent-guidance/engine-api.md`](docs/agent-guidance/engine-api.md) — host facade design
- [`docs/agent-guidance/providers.md`](docs/agent-guidance/providers.md) — provider contract
- [`docs/agent-guidance/store-and-sync.md`](docs/agent-guidance/store-and-sync.md) — store and sync model
- [`docs/agent-guidance/calendar-semantics.md`](docs/agent-guidance/calendar-semantics.md) — timezones, recurrence, and iTIP/iMIP scheduling
- [`docs/agent-guidance/contacts.md`](docs/agent-guidance/contacts.md) — contact sources and the people index
- [`docs/agent-guidance/tls.md`](docs/agent-guidance/tls.md) — TLS trust policy
- [`docs/agent-guidance/jmap.md`](docs/agent-guidance/jmap.md), [`imap-smtp.md`](docs/agent-guidance/imap-smtp.md), [`caldav.md`](docs/agent-guidance/caldav.md), [`graph.md`](docs/agent-guidance/graph.md), [`google.md`](docs/agent-guidance/google.md) — per-provider deep dives

## License

[Mozilla Public License 2.0](https://spdx.org/licenses/MPL-2.0.html) — see [`LICENSE`](LICENSE).
`SPDX-License-Identifier: MPL-2.0`

MPL-2.0 is **file-level** copyleft. Changes to the files in this repository must be published under
the same license, so improvements to the engine come back to it — but the engine may be embedded in
a larger work under any license, open or proprietary, and files you add yourself stay yours. That is
what an engine "designed to be embedded by native apps, command-line tools, local daemons, and
server-side adapters" has to allow in order to be worth embedding.

It is also compatible with the GNU GPL and AGPL — MPL-2.0 §1.12 makes them "Secondary Licenses" — so
a copyleft host can use the engine without a license conflict.

**This notice applies to every file in this repository:**

> This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of
> the MPL was not distributed with this file, You can obtain one at <https://mozilla.org/MPL/2.0/>.

Individual source files deliberately carry no license header. MPL-2.0 Exhibit A allows the notice to
live here instead — *"if it is not possible or desirable to put the notice in a particular file, then
You may include the notice in a location (such as a LICENSE file in a relevant directory) where a
recipient would be likely to look for such a notice."* A file copied out of this repository stays
subject to the license regardless.
