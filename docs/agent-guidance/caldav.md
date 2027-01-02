# CalDAV Client Guidance

This document is authoritative for the **CalDAV (RFC 4791) calendar read/sync
**and write** provider** — the calendar half of build-order step 5
(`north-star.md`). It covers the `provider-caldav` crate and the CalDAV/WebDAV
specifics it implements against the Stalwart fixture. Read it before touching
`provider-caldav`, alongside `providers.md` (the Provider Contract),
`store-and-sync.md` (the apply/lease model, the outbox, and `SyncScope`), `jmap.md`
(the calendar-read precedent it mirrors), `calendar-semantics.md` (the time model,
recurrence subset, iTIP/iMIP), and `stalwart-harness.md` (the fixture).

The **IMAP/SMTP mail half** of step 5 is the other slice (`imap-smtp.md`).
**CalDAV writes** (the neutral create/patch/delete verbs, rendered as a conditional
`PUT`/`DELETE`) are **implemented** (see "CalDAV writes")
and outbox-driven by `engine_sync::create_calendar_event`/`patch_calendar_event`/
`delete_calendar_event`. **iTIP/iMIP**
inbound parsing + the RSVP write primitive are **implemented** (see "iMIP
scheduling"); the remaining scheduling deferrals (the Scheduling-Inbox `REPORT`,
client-iMIP SMTP delivery, `ClientImip` local-origin persistence) remain. The
same crate also contains a deliberately separate `CardDavProvider`; calendar and
contact normalization share only the DAV transport/TLS layer.

## CardDAV contacts

`CardDavProvider` starts at the base URL's path, or at `/.well-known/carddav` when the
base URL names only a server, resolves the current
principal and `addressbook-home-set`, asks the home with `OPTIONS` whether it
advertises the `addressbook` class (RFC 6352 §6.1), snapshots address-book
collections and rights, then binds one adapter to one address book. A home that
does not advertise the class connects with no contact capabilities, lists no
address books, and every pass over it reads as `ContactSourceSync::Unavailable`:
a server with nothing to offer is a capability the host reads, not an error, and
a `405` answer to the `OPTIONS` is read the same way. The connect observer
(`CardDavConfig::with_connect_observer`) sees each redirect, the home, and the
classes the home advertised. Cards sync with RFC 6578
`sync-collection`; expired tokens restart with a snapshot. A server without that
report is read through its CTag, as calendars are ("A server without
`sync-collection`" below). Direct canonical refetch uses `addressbook-multiget`.

vCard 3/4 input is unfolded and normalized into the JSContact-shaped
`ContactCard` while retaining the complete raw vCard, including malformed legacy
or extension lines the parser does not understand. Targeted writes edit the raw
document and preserve untouched lines. Creates use `If-None-Match: *`; update
and delete require the source ETag under `If-Match`, so the destination
advertises `WriteGuard::Enforced`. Embedded photos (a `data:` URI, or vCard 3
`ENCODING=b`) and URI photos are read; photo mutation is not. A URI photo on an origin
the credential reaches is fetched with it; one elsewhere is fetched without, and a
`401` or `403` there is a card without a picture rather than a failure. iCloud keeps
its cards' photos on `gateway.icloud.com` behind the account's password, so they show
as no picture: the password does not go to a URL a card names.

Every written value is escaped — `KIND` included, because `ContactKind::Other`
carries host text, and an unescaped line break there injects properties into the
`PUT` body. A name edit writes `FN` **and** `N`: both are stripped before the
replacement is inserted, so emitting only `FN` deletes the structured name from
the server's card. `N`'s nested separators (`;` between slots, `,` within one)
are split escape-aware so the writer and the parser agree.

## The crate

- **`provider-caldav`** — a CalDAV client over HTTP that implements
  `engine_provider::Provider` for calendar **read/sync and write**. It reuses the
  `Executor`-seam pattern from `provider-jmap`: every request goes through a
  `DavExecutor` trait, so the whole discovery/sync/write orchestration is
  offline-tested by replaying captured Stalwart response documents. The live
  transport is `reqwest` + rustls (pure-Rust TLS, mobile cross-compile), like
  `provider-jmap`, built from the shared per-account `TlsClientConfig` in
  `CalDavConfig::tls` (`tls.md`). The headline difference from JMAP is that the calendar payload
  arrives as **iCalendar (RFC 5545)**, which this crate parses, where JMAP supplied
  JSCalendar directly — so the bulk of the crate is an iCalendar parser producing
  the **same** normalized [`Event`]/[`Calendar`] projection the JMAP adapter does.
- Layers: `ical` (the RFC 5545 parser: `unfold` → `component` tree → `value`/
  `recur`/`party`/`event` normalizers → one folded `Event` per resource), `dav`
  (the WebDAV `multistatus` XML parser, via `quick-xml`), `transport` (the
  `DavExecutor` seam — read reports plus the `send_write` write verb — + its
  `reqwest` implementation), `request` (the PROPFIND/REPORT bodies),
  `discovery`/`calendar` (principal → home → collection listing), `sync` (the
  `sync-collection` REPORT snapshot/delta logic), `write` (the conditional
  `PUT`/`DELETE` of event resources), `provider` (the `Provider` impl),
  `calendar_create` (`MKCALENDAR`) and `calendar_import` (the `import` feature; "Import" below),
  `contact_create` and `contact_import` beside them, and `dav_import`, what an import's
  `PUT`, `UID` lookup and collection properties answer, read once for both.

## How CalDAV differs from JMAP (the shape)

- **Calendar payload is iCalendar, not JSCalendar.** A CalDAV calendar object
  resource is one `text/calendar` document; the crate parses it into the engine's
  JSCalendar-shaped `Event`. The original text is preserved verbatim as `RawIcal`
  beside the lossy projection (model invariant). Enum spellings that differ
  between iCalendar and JSCalendar are mapped explicitly (`STATUS`/`TRANSP`/
  `CLASS`/`ROLE`/`PARTSTAT`), not by lowercasing.
- **A resource folds master + overrides into one event.** All `VEVENT`s in a
  resource share one `UID` (RFC 4791 §4.1): a series **master** plus its
  `RECURRENCE-ID` overrides. The parser folds them into a *single* `Event` — the
  master carrying its overrides inline in `recurrence.overrides` (an `EXDATE`
  becomes an `Excluded` override; a `RECURRENCE-ID` `VEVENT` becomes a `Patch`
  carrying its moved `start`/`duration`/`title`) — exactly the shape one JMAP
  `CalendarEvent` produces, so the recurrence expander and the rest of the engine
  see one representation regardless of transport. A resource with only an override
  (no master) yields that override as a standalone instance event
  (`calendar-semantics.md`).
- **One provider, every calendar; one scope per collection.** Like IMAP's per-mailbox
  email, CalDAV state is per collection (a sync-token, RFC 6578), so each calendar's
  events sync under a scope of their own: `event_scope(account, calendar)` is
  `SyncScope::DavCollection{account, collection}` (the calendar's href), and
  `sync_events(account, calendar, cursor)` is a `sync-collection` REPORT over it. A
  `CalDavProvider` binds no calendar: one connection, one discovery and one HTTP client
  serve every calendar under the home, and `engine_sync::sync_calendar` drives them
  (`store-and-sync.md`). The account's **calendar list** syncs under the per-account
  container scope `SyncScope::DavCollectionList{account}`: a `PROPFIND` of the calendar
  home re-snapshots it each pass (no list cursor), applied before the per-collection events
  it parents (`store-and-sync.md` referential apply order), as IMAP's `ImapMailboxList`
  parents `ImapMailbox`.
- **Only a collection that can hold events is a calendar.** The listing asks for each
  collection's `supported-calendar-component-set` (RFC 4791 §5.2.3) and leaves out one that names
  components but not `VEVENT`: iCloud lists its reminders as a calendar collection of `VTODO`
  alone, which takes no event and would otherwise be offered as a place to put one. A collection
  that names none holds any component, events included.
- **The listing carries each calendar's collection tag.** The same `PROPFIND` reads every
  collection's `DAV:sync-token` (RFC 6578 §4) and CalendarServer `getctag`, and the
  calendar's tag is the sync-token, or the CTag where the server has none. The tags travel
  beside the calendars (`CalendarListing::tags`), never on a `Calendar`: they are sync
  bookkeeping, recorded with each calendar's event cursor, and nothing a host reads. A
  calendar whose tag equals the one recorded with its scope's cursor is not asked again, so
  a quiet refresh costs one `PROPFIND` however many calendars the home holds. The token is
  what a `sync-collection` report would answer, by definition, so equal tags mean equal
  contents. **Stalwart's sync-token is account-wide**: every collection in a home reports the
  same one and it moves when any of them changes, so on Stalwart the gate holds but skips
  only when nothing at all has changed.
- **Identity is the canonical href, said once.** An event's `EventId` is its resource href
  in one spelling (`engine_core::dav_href`, `docs/design/canonical-dav-hrefs.md`): per path
  segment `A-Za-z0-9-._~` and `@ : ( )` as themselves and every other byte as upper-case `%XX`,
  the origin dropped when it is the home's. Every id the adapter returns (a listing, a delta's
  `404`, a CTag listing, a multiget, a create, an import's receipt, a shared account's handle)
  is built from a `DavHref` through a wrapper in `dav_ids.rs`, and every request is sent
  from one, so the id a write returns is the id a listing reports, on every server, and a host
  may compare ids as strings. The iCalendar `UID` is the separate cross-system `Uid`. The
  `getetag` is preserved in `event.revisions` (the `ETag` for a future `If-Match` write). The
  `DavCollectionId` (the scope's collection key) and the `CalendarId` (event membership) both
  wrap the collection href. An id a host kept in an older spelling still names its object:
  every method canonicalises the id it is given. A listed href that does not parse is not
  stored, and stays in a snapshot's `present` as the server wrote it, so the row stored under
  it is not deleted.
- **Scheduling support is discovered, not assumed** (issue #105). RFC 4791 is calendar
  *access*; RFC 6638 layers scheduling on top, and §2 makes a conforming server advertise
  the `calendar-auto-schedule` token in the `DAV:` header of an `OPTIONS` response. So
  `connect` asks — one more request in the sequence that already round-trips — and reports
  the answer as `Capabilities::calendar_scheduling`. Without asking, a plain CalDAV server
  looks identical to an auto-scheduling one right up until an RSVP is stored and the
  organizer is never told: `calendar_rsvp` answers *"can this transport express an
  answer?"*, which is a different question.
  - The target is the **calendar home**, not the connection base URL. The header belongs
    to a DAV resource and a server's site root need not be one — Stalwart's answers `302`
    to its web UI with no `DAV:` header at all. The request is a **bare** `OPTIONS`: no
    `Depth`, no `Content-Type`, no body, since the read path's XML framing is meaningless
    on a request with nothing to say (`DavExecutor::send_options`).
  - A response carrying no such token — **whatever its status** — is `false`, not an
    error. A server may answer `OPTIONS` with a `405` and still read and write perfectly;
    failing the connect over one discovery question would refuse a working account. A
    transport failure still propagates, like every other discovery step.
  - Both answers are live-pinned, and the pair is the evidence: **Stalwart and Nextcloud
    advertise it, the SabreDAV fixture does not** ("Which server proves what"). Nextcloud
    is SabreDAV with the scheduling plugin loaded, so the same server software answers both
    ways. The SabreDAV negative is
    a property of that harness's configuration — `docker/sabredav/server.php` loads
    `Sabre\CalDAV\Plugin` and deliberately *not* `Sabre\CalDAV\Schedule\Plugin` — and it
    must stay that way: it is the only server here that can show the capability answering
    `false`, and a capability that came out `true` everywhere would be a constant wearing a
    discovery's clothes.
- **Calendar capabilities only (read + write), no mail.** A `CalDavProvider`
  advertises `Capabilities::calendars` **and** `calendar_writes(WriteGuard::Enforced)` —
  it reads/syncs and writes over the same HTTP transport, and it is the transport that can
  actually promise a lost-update guard (`providers.md`) — and does no mail. The
  write capability is **separate** from the read one (mirroring `submission` being
  separate from `mail`), so a read-only calendar — a shared CalDAV collection the
  account cannot write, or a future calendar-read-only adapter — advertises
  `calendars` without `calendar_writes`; callers route a write by capability, never
  by provider kind. To support a calendar-only provider cleanly, the `Provider`
  trait's mail methods (`sync_mailboxes`/`stream_email` and the
  `mailbox_scope`/`email_scope` accessors) are **default-able** (unsupported /
  JMAP-default), symmetric with how the calendar methods already defaulted for a
  mail-only provider; the JMAP and IMAP adapters still override them.

## CalDAV specifics implemented

- **Discovery is the two-step RFC 6764 §6 flow.** `PROPFIND` the base URL's own path,
  or the well-known path (`/.well-known/caldav`) when the base URL names only a server
  (`href::discovery_start`), for the `current-user-principal`, then `PROPFIND` *that
  principal* for its `calendar-home-set` (the home-set is a property of the
  principal, not the root). A lenient server (Stalwart) returns the home-set
  directly at the well-known, short-circuiting the second step; a strict server
  (SabreDAV/Soverin) returns only the principal there, so the second `PROPFIND` is
  required — skipping it fails with "no calendar-home-set". Each `PROPFIND` follows
  the server's redirect itself (the transport does **not** auto-follow, mirroring
  the JMAP session flow), emitting one `ConnectStep::Redirected` per hop to the
  config's `ConnectObserver` (`providers.md`), and `ConnectStep::Discovered` with the
  resolved calendar home once discovery settles. The principal → home-set second step
  is **not** a redirect and emits nothing: it is a second `PROPFIND` of a *different*
  resource, not the same resource moving.
- **The same `PROPFIND` asks for the principal's `calendar-user-address-set`** (RFC 6638
  §2.4.1), the addresses the server schedules as for this user, read through
  `CalendarWrites::calendar_user_addresses`. Only the principal carries it: Stalwart names
  the home at its well-known target and answers the set `404` there, so a `404` at any
  other resource is not an answer. Discovery keeps the set when it read the principal
  itself (the strict two-step flow), and otherwise the provider asks the principal when a
  host does, which adds no request to a connect. A principal that does not report the set is
  `NotEnabled`: the property is required on one that schedules. Only `mailto:` entries are
  kept; SabreDAV lists the principal's own path beside the address, which is not one.
- **A hop's `Location` is resolved against the
  href that issued it** (`href::redirect_href`): discovery walks in href space, so a bare
  path is left for the executor to resolve onto the connection, but once a hop has moved
  to an absolute URL the next one belongs to *that* origin, and leaving it a path walks
  the chain silently back onto the connection base — a different server that answers
  plausibly. Every href a discovery step *reads* (a principal, a home) is resolved the same
  way, against the request that returned it (RFC 4918 §8.3, `href::resolve_reference`), so
  the principal keeps the host that named it after the walk has moved on. Each origin the walk
  is led to (a redirect target, the principal, the home: `discovery::follow`, in the CalDAV
  and CardDAV walks alike) is **trusted**, not handed the credential: per RFC 9110 §11.5 a
  protection space does not extend past its own server, so a trusted origin receives the
  credential only once it answers `401` with a challenge in the credential's scheme, and an
  untrusted one (a vCard photo URL) never does (`credential_scope.rs`). The start URL is
  trusted the same way and gets no exception: nothing is sent the credential before it asks.
  "Asks" covers the three shapes real servers use, each proven live against
  `docker/sabredav` (`tests/live_challenges.rs`): a `401` offering the credential's scheme, a
  `401` with no challenge at all (Yahoo, Google, AOL; `/bare/`), and a `207` naming the
  requester `<DAV:unauthenticated/>` (RFC 5397 §3; `/open/`), which re-sends the request once
  with the credential. A `401` offering only other schemes is
  `CalDavError::UnsupportedAuthentication`, not a refused sign-in, and a home's DAV classes are
  read only after its origin has the credential (`discovery::authenticate_before_reading`).
  A host resumes at the principal it stored (`with_discovery_path` with the URL
  `principal_url()` reported), never at a home. A plaintext origin after TLS is refused
  outright (a redirect to the same host and port is first taken over TLS,
  by `engine_provider::redirect_target`), and **that refusal lives in `DavExecutor::trust_origin`, not in
  `redirect_href`**: a walk starts at a bare well-known path, which names no scheme, so on the
  first hop only the connection knows it is being asked to give up TLS. A refusal fails the
  walk rather than continuing over it. Once the home is found the connection settles on its
  origin (`DavExecutor::settle_on`): iCloud answers the principal on `caldav.icloud.com` and
  names the home on `pNN-caldav.icloud.com`, and every collection href the home returns is
  relative to the latter. `crates/provider-caldav/README.md` draws the whole walk.
  The credential is never held: every request that carries it goes through the account's
  `engine_http::AuthenticatedClient`, which asks the account's `CredentialSource` for it then
  (`CalDavConfig::from_credential_source`, the same on `CardDavConfig`; `new` wraps a fixed
  credential), and on a `401` to a request that carried it, whose challenge offers its scheme or
  none, asks once for a replacement and sends the request once more
  (`docs/design/credential-source.md`). The configured start and every origin discovery is led
  to must be admitted (`AuthenticatedClient::admits`): plaintext only from a loopback account to
  loopback, and only where the source's `permits` agrees, or the connect fails before anything
  is sent there, as a `Permanent` credential failure (so `ProviderError::is_credential_failure`
  says so, as on JMAP): `Insecure` where the configured server is plaintext off loopback,
  `LedToInsecure` where discovery was led to plaintext from one the rule accepts, `NotPermitted`
  where the source refuses. Which hosts qualify is the host's
  decision; for an OAuth token it is the token issuer's resources, which this adapter knows
  nothing of. The older `CredentialHosts` policy (`with_credential_hosts`) is deprecated and
  still consulted beside `permits`; both must agree.
  `Talk` (`TalkMeetings::from_credential_source`) sends through the same client.
  CalDAV emits no `Authenticated` step —
  credentials ride on every `PROPFIND` to an answered origin, so there is no discrete
  authentication exchange to observe — and no `TlsEstablished`, because an HTTP adapter learns its TLS
  version from a *response*, too late for a connect-phase step; it lands in
  `ConnectionInfo::tls_version` instead (`tls.md`). Then `PROPFIND Depth:1` the home and keep the responses
  whose `resourcetype` marks them a `calendar`. Hrefs may be absolute paths or full
  URLs; the executor resolves them against the connection origin (the JMAP
  `RebaseToConnection` posture), and a bound-collection value that is itself an
  absolute path or full URL (a discovered calendar href) is read as a canonical id (a bare name is
  refused for a calendar, and a name inside the home for an address book).
- **Access rights are asked for, never assumed.** The calendar-list `PROPFIND` requests
  **`DAV:current-user-privilege-set`** (RFC 3744 §5.4) alongside the display metadata —
  one round trip, not a second per collection — and `calendar.rs` maps it onto
  `CalendarAccess`. It has to be *asked*: the privilege set is what the **authenticated
  principal** may do **here**, so a subscribed holiday feed and a colleague's read-only
  share are ordinary calendar collections distinguished only by the privileges they
  grant *this* user. `DAV:all`, `DAV:write` or `DAV:write-content` → `may_write`;
  otherwise `CalendarAccess::reader()`. The predicate itself is
  `Props::grants_member_writes` in `dav.rs`, **shared with the CardDAV
  address-book path**: the spellings are the same RFC 3744 privileges, and two
  copies had already drifted — the address-book copy omitted `DAV:all`, so a book
  reporting `{all, read}` was permanently read-only and every write to a book the
  user owns failed. **`DAV:write-properties` is not enough** —
  SabreDAV grants exactly that on a read-only share (you may rename your copy of it), so
  counting it as a write would reinstate the lie. Only `may_write` is derived: the
  privilege set says nothing standard about whether the *collection* may be deleted
  (that is `DAV:unbind` on the parent home, not on the calendar) or shared, so the other
  flags stay at the `owner()`/`reader()` presets rather than being invented from one
  server's spelling.
  - **A server that reports no privilege set at all is taken as writable** — today's
    optimistic behaviour, now a recorded decision rather than a silent default. RFC 4791
    §2 requires a CalDAV server to support WebDAV ACL, so silence is non-conformance, not
    a considered "no"; and the failure modes are asymmetric — guessing "writable" costs a
    `403` on a write the user chose to attempt, while guessing "read-only" hides the edit
    affordance entirely on a server that works fine. The `403` is the backstop.
    A privilege set that is *present but empty* is a different thing ("you may do nothing
    here") and yields a reader; the parser keeps `None` and `Some(∅)` distinct for
    exactly this reason.
- **Event sync is one `sync-collection` REPORT (RFC 6578).** It is the whole
  primitive: an **empty** prior token returns every resource — a **snapshot**
  whose accumulated `present` set tombstones anything absent — while a **held**
  token returns only the changed (`2xx`, carrying inline `calendar-data`) and
  removed (a response-level `404`) resources — a **delta**. Either way the response
  carries the next `sync-token`, which becomes the opaque cursor. Requesting
  `<C:calendar-data/>` in the REPORT returns each resource's iCalendar inline on most
  servers, but RFC 6578 §3.2 lets a server return fewer properties than were asked
  for, and iCloud returns every member with its `getetag` alone. A changed member
  without `calendar-data` is fetched again with a `calendar-multiget`, a hundred hrefs
  at a time and four of those in flight (`multiget::fill_bodies`), asking for exactly what
  the sync asked for. Sent one after another, a first sync of 6,114 iCloud events took 55 s
  in sixty-two round trips; four in flight took 14 s, and eight saved little more. The
  member keeps the id the sync gave it and takes only the properties, since that id is the key
  the store holds; each member is asked for once, in the spelling the sync listed it under (the one request
  not sent canonical: a server that matches the multiget's `<href>`s by exact string would `404`
  an object it has just listed, and the snapshot would tombstone it), and an answer lands on it
  whatever spelling the server answers in (Stalwart answers once per spelling asked). The collection's own entry is not a member, and a
  member that is listed but cannot be read (no body even after the multiget, or iCalendar
  that does not parse) still counts as present, so a snapshot never deletes it locally, and a
  calendar's sync names it (`providers.md`, "One event that cannot be read"). A task, a journal
  entry or published availability kept in the calendar counts as present and is not named: it is no
  event (`engine_ical::holds_no_event`). Nor is a response without an href, which names nothing.
  CardDAV does the same with `addressbook-multiget`. A member the multiget answers with a
  `404` was removed after the sync listed it, and is a removal. A failed multiget fails the
  pass: advancing the cursor without the bodies would never fetch them.
  **A removal the same report also lists as present is dropped** (`sync::without_listed`,
  CardDAV's `contact_update` too): Stalwart reports an href deleted and re-created between two
  syncs as a `404` entry and then a `200` one (STALWART-12 in `docs/spec-deviations.md`), and a store
  applies removals after upserts, so passing both on tombstones the live resource for good.
  Pinned live by `tests/live_caldav_readd.rs`.
- **A listing the server cuts short is continued, or refused; it is never a snapshot.** RFC 6578
  §3.6 lets a server stop at a limit: the last `<response>` is the request-URI with
  `507 Insufficient Storage` and the answer still carries a `sync-token`. `sync_pages::sync_report`
  asks again with that token until a page has no such `507`, for calendars and address books
  alike; the pages are one multistatus and the last token is the cursor. A snapshot built from the
  first page alone would tombstone everything past it, and a migration's count check would call
  it missing. Where nothing can be continued (a `PROPFIND` in the CTag path, a multiget, a truncated
  answer with no token, a token the server already gave, more than 1,000 pages, or
  a later page without a token) the pass fails with `CalDavError::Incomplete`. It is `Permanent`:
  a retry meets the same limit, a resync reads the same short list, and a host that keeps going
  would delete the rest, so it is neither `Retryable` nor `NeedsResync`. A `507` for a member
  other than the request-URI is not this. Surveyed with 2,300 to 2,600 events in a calendar of its own (SabreDAV 2,600, Nextcloud 2,300):

  | | **Stalwart** (v1.2.1) | **SabreDAV** | **Nextcloud** |
  | --- | --- | --- | --- |
  | `sync-collection`, empty token | stops at 2,000 (the collection's own entry counts, so 1,999 members) with `507` and a `sync-token`; continuing with it works, the last page has no `507` | all in one answer | all 2,300 in one answer, with a token |
  | `sync-collection`, held token | the same | all in one answer | not probed raw; a 200-event delta through the adapter came whole |
  | Depth 1 `PROPFIND` | 1,999 members and a `507`, no token | all | all 2,300 |
  | `calendar-query` | 2,000 members and a `507`, no token | all | all 2,300 |

  Pinned offline by `src/truncated_tests.rs` (Stalwart's pages, scrubbed, in
  `tests/fixtures/truncated/`) and live by `tests/live_truncated_listing.rs`, which seeds more than
  the limit into a calendar of its own on each server and deletes it.
- **The default calendar** is the one the server files new scheduling messages in
  (`schedule-default-calendar-URL`, RFC 6638 §9.2, defined on the scheduling inbox). Every
  calendar listing reads it: from the principal, where Sabre and Nextcloud also answer it, else
  from the inbox the principal names with a `Depth: 0` `PROPFIND`, and marks the listed calendar
  whose canonical href equals it `is_default` (`default_calendar.rs`). The principal is asked
  afresh each time, since the user can change the default; this is also the read a lenient server's
  short-circuit past the principal needs. A server that names none, a refused read, or a store
  bound to another principal leaves every calendar unmarked.
- **A server without `sync-collection`** is read through its CTag (`ctag_sync`), for
  calendars and address books alike. It counts as one when the report is refused with the
  `DAV:supported-report` precondition in a `403` or `409` (RFC 3253 §3.6, the answer the RFC
  requires) or in the `415` Nextcloud's recently contacted book gives (PENDING-5), with a `405` or `501`, or with a `400` to the first request of a collection (one
  carrying a token is not read that way: a server that never did the report never issued
  one), or when the answer carries no sync-token. Yahoo does the last for a calendar, an
  empty `207`, and answers an address book's report with a `400`; it refuses
  `addressbook-query` with a `400` too (`docs/spec-deviations.md`). So the fallback uses only what every server
  answers: a `PROPFIND` of the collection's `getctag`, which while unchanged ends the pass
  with an empty delta, and otherwise a Depth 1 `PROPFIND` listing each member's `getetag`,
  then a multiget for the bodies. The result is a snapshot, and the cursor is `ctag:` and the CTag. A collection
  with neither the report nor a CTag fails the pass.
- **Every request carries the host's `User-Agent`** (`engine_http::client`), since reqwest sends
  none and RFC 9110 §10.1.5 says a client should. Yahoo's address-book server answers an
  `addressbook-multiget` without one with a `500`.
- **A refused href with an octet encoded twice is asked once more, encoded once.** Yahoo
  lists the events it names after their `UID` with the `%` of `%40` encoded again
  (`%2540`) and answers a request to that href with a `400`; the resource answers at `%40`.
  So a `400` to a URL holding `%25` and two hex digits is sent once more with that layer
  removed (`href::single_encoded`, `DavClient::exchange`); a `400` applied nothing, so a
  write is safe to repeat. Only a read or a guarded write is respelled: on a server that
  meant the `%25`, the once-encoded URL is another resource, which a guard refuses and an
  unguarded write would change. The stored key stays the id the listing gave, canonical: the
  retry acts on the request's wire target only.
- **A `404` or `410` to a keyed write is verified, and a read that is not found is asked
  again** (`keyed.rs`). A `DELETE`, or a `PUT` that
  carried a guard, that answers `404`/`410` to the canonical href asks for that one member (a
  Depth 0 `PROPFIND` for its ETag) in up to four spellings: as sent, lower-case hex,
  sub-delimiters literal, fully encoded. The collection is never listed (Stalwart cuts a Depth 1
  listing at 2,000 with no continuation, so a retried `DELETE` would become a permanent error on a
  big calendar). Every rung `404`/`410` means gone: the first `404` stands; a `400` past the first
  rung and a `207` that only names the member not found count as `404`. A rung that answers
  `207` means the server did not take the spelling, and a guarded write is sent once more to that
  spelling only when the ETag it gave is the one the caller's `If-Match` carries, and with that
  ETag: the caller's guard is never weakened. A different ETag is a `412` (Conflict) with nothing
  re-sent; a schedule-tag guard goes to that spelling as it is. An unguarded write is an error
  (`412`), since it cannot tell the object it meant from one created since. Any other answer to
  the lookup is an error. Nothing is logged: the engine has no logging facility, and a re-send or
  a refused member is observable through the result alone. A second `404` is an error. A read of
  one member (`GET`, a Depth 0 `PROPFIND`) that answers `404` or `400` is asked in the strict
  spelling (`unreserved` literal only), then the literal one (every `pchar` literal): a read
  changes nothing, so the ladder hides nothing. No server probed needs either; they exist so a
  server that refuses the canonical spelling is visible and safe rather than silently wrong.
- **Every cursor starts with `dav1:`** (`epoch.rs`), taken off first on the way in, before the
  CTag test. A cursor without it was written under an older id rule: it is not continued, and
  the pass is a full, unwindowed snapshot (a contact pass says `cursor_recovered`). One the
  server cannot give whole (a truncation with no token to continue from) fails the pass with
  nothing applied. An import's cursor carries the prefix too, since a host hands it to the next
  sync.
- **A guarded `DELETE` reads the resource's ETag first** (`delete_guard`), or its
  `schedule-tag` for a delete guarded by one, on every server:
  Yahoo performs a delete whatever its `If-Match` says, while refusing the same guard on a
  `PUT`. A different ETag is answered with a `412` without the delete being sent, so it
  reads as the `Conflict` it is; an ETag that cannot be read lets the delete go with its own
  guard. It costs one `PROPFIND` per delete, and a change between the two requests still
  goes through on a server that ignores the guard.
- **A `DAV` header may span several field lines.** Fastmail sends four, with
  `addressbook` and `calendar-auto-schedule` on lines after the first; they are read as one
  comma-separated list (RFC 9110 §5.3).
- **Self-healing invalid token.** A server that rejects a stale token (RFC 6578
  §3.2 `valid-sync-token`, a `403`/`409` precondition) is recovered by re-running
  the REPORT with an empty token — a snapshot — **inside the adapter**, the same
  way the JMAP adapter recovers from `cannotCalculateChanges`. The orchestrator
  never sees it.
- **WebDAV XML is prefix-agnostic.** Servers choose their own namespace prefixes
  and return absent properties in a separate `404` `propstat`; the parser matches
  on **local element names** and keeps only `2xx` `propstat` properties. CDATA
  (the `calendar-data` payload) and entity-escaped text are handled by `quick-xml`.
  A `multistatus` carries no DTD, so only the five predefined entities resolve and an
  undeclared one is an **error**, never a silently dropped character — swallowing it
  would hand the caller a truncated href or a mangled iCalendar. Line endings are
  deliberately **not** XML-normalized (`quick-xml` offers `xml10_content()` for that):
  a `calendar-data`/`address-data` payload is an iCalendar/vCard object whose CRLF is
  significant and which we hand back to a server verbatim, so its bytes are kept as
  the server sent them. A document truncated mid-stream (elements still open at EOF)
  is a hard error, so a short snapshot can never wrongly tombstone resources.
- **Time model.** `DTSTART` + `TZID`/`Z`/neither → zoned/UTC/floating, and a
  `VALUE=DATE` (or bare 8-digit) value → all-day, all mapped to the engine's
  four-case `CalendarDateTime`. The length is `DTEND − DTSTART` (a new
  `CalendarDateTime::duration_until` in `engine-core`, splitting the span into
  nominal days + the absolute remainder per RFC 5545 §3.6.1) or an explicit
  `DURATION`; a `DATE` start with neither defaults to one day, a `DATE-TIME` start
  to zero. A `TZID` is taken as an IANA zone (the seed + near-universal case; the
  embedded `VTIMEZONE` is preserved in `RawIcal`).
- **Hardened parsing.** Content-line unfolding, quote-aware param splitting (a
  `:`/`;` inside a quoted param value is not a delimiter), TEXT unescaping, and a
  tolerant `BEGIN`/`END` component tree (loose properties, stray `END`s, and
  unclosed components degrade gracefully). Every parse path returns an error
  rather than panicking on hostile input; a single malformed resource is **skipped**,
  never failing the whole sync pass.

## Shared stores: other principals' calendar and address-book homes

A colleague's delegated calendar or address book, or a group's, lives in **another principal's
home**, which the user's `calendar-home-set` and `addressbook-home-set` never name. It is
offered through the neutral `SharedAccounts` seam (`providers.md`): by the CalDAV provider as a
store with `StoreDomains` calendars, by the CardDAV provider as one with contacts. Both run one
listing (`crate::shared`), told which home to look in (`shared::Holding`), so a principal
sharing both is listed by each under the same handle.

- **Two routes, both from the user's principal** (`DELEGATION_PROPFIND`): the CalendarServer
  proxy sets `calendar-proxy-read-for` / `-write-for`, which name the principals that made the
  user their proxy, and RFC 3744 §5.8's `principal-collection-set`, listed at Depth 1
  (`PRINCIPAL_DESCRIPTION_PROPFIND`, which also reads each principal's name, home and
  address). A proxy-only principal is described with a Depth-0 `PROPFIND` of its own.
- **A listed principal is not a readable one.** Stalwart's principal collection lists every
  principal the user holds *any* share from (bob, for his INBOX); SabreDAV's lists every
  principal and withholds their properties. So each candidate's home is listed with the
  calendar-list `PROPFIND`, and the store is offered only when that lists a calendar the
  credential is granted properties on. Stalwart refuses a closed home `403`; SabreDAV answers
  it `207` with every property `403` inside, which is why the status alone cannot decide.
  `401`, `403`, `404` and `405` read as "not for this credential"; anything else fails the
  listing, because a server fault is not an empty store.
- **Per server** (live, `live_shared_calendars.rs` and `live_sabredav_delegation.rs`):
  Stalwart has no proxy sets (`404`) and lists principals; SabreDAV answers both routes;
  Nextcloud answers the proxy sets and refuses to list its four principal collections `405`
  ("Listing members of this collection is disabled"), so the proxy sets are its only route
  (observed by hand with a second user; the fixture carries one).
- **`Enumerable` whenever discovery knows the user's principal.** Whether either route
  answers is read off the principal, and on Stalwart discovery finds the home at the
  well-known without asking the principal, so deciding at connect would add a request to every
  connect. A server answering neither route lists nothing.
- **The handle is the principal URL, and binding asks it directly**
  (`CalDavConfig::with_shared_account`, `discovery::discover_shared_home`). Its
  `calendar-home-set` is the store's home and its `calendar-user-address-set` the store's
  calendar user, `NotEnabled` when it names none — and `NotEnabled` too when the home lists no
  calendar the user may write, since in a store they may only read they schedule as nobody
  (one calendar listing, asked when a host asks; live on Stalwart and SabreDAV, where dave's
  store is read-only and the group's writable). That is the bound-store rule
  (`engine_provider::calendar_user`), and it is why binding is not the stored-principal resume
  path: that path keeps an address set only when the resource it asked reported one, and
  otherwise asks the `current-user-principal` later — the credential's own, whose addresses
  would then answer for someone else's store (`bound_tests.rs` pins the difference). The same
  answer names the credential's principal, kept so a bound provider still lists what the
  credential reaches. Every principal and home is followed under discovery's credential scope
  (`discovery::follow`).
- **`Calendar::owner` comes from `DAV:owner`** (`crate::owners`), asked in the calendar-list
  `PROPFIND` and read as the owner principal's address, one `PROPFIND` per owner per provider.
  An owner is asked only on an origin the connection already sends the credential to:
  `DAV:owner` is the server's content, and naming another host must not widen where the
  credential goes (`credential_scope.rs`). A lookup that fails leaves the owner unknown for that
  pass rather than failing the calendar sync over a label.
  A calendar the user's principal owns has none. Observed: a calendar in another principal's
  home names that principal on all three servers; Stalwart **also lists the calendars shared
  with the user in the user's own home** (STALWART-14), each naming its true owner;
  Nextcloud's in-home share (`…_shared_by_bob`) names its owner; SabreDAV names an in-home
  share's **sharee** as its owner and offers nothing else without its sharing plugin, so
  `bob-readonly` stays ownerless.
- **Address books take the same routes** (`crate::carddav_shared`). The principal description
  also asks `addressbook-home-set`, and a candidate is kept when that home lists an address book
  the credential is granted properties on (`ADDRESS_BOOK_LIST_PROPFIND`). The proxy sets are a
  calendar extension: a proxy's address-book home is offered only when it answers like any
  other candidate's. Binding (`CardDavConfig::with_shared_account`) asks the store's principal
  for its `addressbook-home-set` and fails the connect when it names none: the ordinary connect
  falls back to the `current-user-principal`, which is the credential's own home, and would
  file the store's cards in the user's own book. Live on Stalwart (`live_shared_contacts.rs`):
  dave's read-only book is read and offers no destination, the group's takes a create and a
  delete. Stalwart also lists both shared address books in alice's **own** home, as it does
  calendars, so a host holding the store and the user's own account sees each book twice
  unless it tells them apart by href (STALWART-14).
- **Provenance of a calendar** (`Calendar::provenance`, `calendar-semantics.md`, "Calendar
  provenance"): `CS:subscribed` in the `resourcetype` is a subscribed feed, `CS:shared` or a
  `DAV:owner` that is not the account's principal is shared, and a collection the account holds
  no write privilege on is taken for shared too (all SabreDAV says of a read-only share); the
  rest is the account's own. `Generated` is never answered: no standard property marks a
  server's holiday or birthday calendar, and no fixed href is special-cased.

## CalDAV writes

- **The write verbs are neutral; the iCalendar is CalDAV's business.** A host states
  *intent* through `engine-provider`'s three verbs — `create_event(&EventDraft)`,
  `patch_event(base: &Event, &EventEdit)`, `delete_event(&EventDeletion)` — and this crate
  renders it. `build_event_ical` (create) and `patch_event_ical` (update) are therefore
  **internal**: a host no longer assembles iCalendar, does not mint an href, and never sees
  an `ETag`. That is what makes the same host code drive JMAP (`jmap.md`), and it is the
  resolution of the "designing a neutral API from one implementer" problem — there are two
  now, and they disagree about everything below the intent.
- **Create/patch is one conditional `PUT`; delete is one `DELETE`** (RFC 4791 §5.3.2).
  CalDAV has **no partial write**, so a patch is *still* a whole-document `PUT` — of the
  stored bytes with the edit applied. The `write` layer builds the request and maps the
  response to a receipt or a classified error; the live `DavClient::send_write` carries a
  typed body and the conditional header, distinct from the read `send` (Depth + XML) — so
  the proven read path is untouched. `CalDavProvider` also implements the whole-document
  escape hatch `put_event`, which exists for the iMIP RSVP primitive alone (below); JMAP has
  no such verb.
- **A document write states a precondition, and "create" is one of them.** `EventWrite.guard`
  is a three-state `WritePrecondition`, and each state has an exact rendering here:
  `IfUnchanged(tokens)` → `If-Match: "<etag>"`, `IfAbsent` → `If-None-Match: *` (RFC 7232
  §3.2), `Unconditional` → no conditional header. `IfAbsent` is what makes **storing an
  inbound invitation** safe: on the very common account shape of IMAP mail plus a CalDAV
  calendar that does no scheduling, an invitation arrives as an iMIP message and nothing
  puts it on the calendar but the host. It must go in through this verb because the
  received raw document preserves its `ORGANIZER`, `ATTENDEE`, `SEQUENCE` and extensions.
  `EventDraft::meeting` is the separate path for an organiser-authored invitation. The guard matters
  because the concurrent writer is usually the *server*: an auto-scheduling one deposits
  its own copy the moment the organizer writes, and an unconditional `PUT` would erase it
  along with whatever the server had recorded about delivery. A `412` is the same
  `Conflict` as any other precondition failure — re-read and decide, never a blind retry.
  Live on Stalwart, SabreDAV and Nextcloud (`tests/common/imip.rs`).
- **Optimistic concurrency uses the strongest scheduling revision available.** It
  advertises `Capabilities::calendar_writes(WriteGuard::Enforced)` — the *other* calendar
  transport cannot (`jmap.md`), which is why the guard is a capability a host reads rather
  than an assumption it makes. A create sends `If-None-Match: *` (never overwrite an
  existing resource at the href). A scheduling resource with an RFC 6638 schedule tag sends
  `If-Schedule-Tag-Match`; other patches, document replacements and guarded deletes send
  `If-Match: "<etag>"`. The value comes from `base.revisions`, **the event as the caller read
  it**, so a guard cannot be
  hand-assembled stale. A failed precondition is `412` → `FailureClass::Conflict`, recovered
  by refetch and re-apply, **never a blind retry** (`error.rs`). `PUT` and `DELETE` are
  **idempotent HTTP methods** (RFC 7231 §4.2.2), and the precondition stops most repeats: a
  repeated create `412`s if the first landed, and a repeated patch once the ETag moved. **That does
  not make a repeat safe**, and nothing makes one: an object deleted or moved between the two
  attempts is created again, and a server that ignores the guard overwrites what was edited in
  between. A write whose request may have reached the
  server and whose reply was lost, or never came within the `reply` bound, may have been
  applied, and is `needs_confirmation` (`CalDavError::Unconfirmed`, `providers.md`), as is a
  server error other than `501` and `507`; an import's `PUT` is no exception. The classification is in `DavClient::send_write`, the one place a
  write meets the network, and in `into_write_etag`. What a refusal answered is `ProviderError::cause()` (`providers.md`, "What a refusal answered"). A write's status is its whole answer:
  the new `ETag` rides in a header, so a body lost after the status leaves the reply as the
  status says.
- **`DELETE` is idempotent: already-gone is success.** A `DELETE` whose resource is
  **already absent** (`404`/`410`) resolves as `Ok` (RFC 7231 §4.3.5), not a `Permanent`
  error: another client was first. The engine does not repeat a delete on the strength of it; one
  whose response was lost needs confirming, as every write does. A `412` (the resource still exists but its ETag
  moved) remains a genuine `If-Match` conflict, surfaced for refetch.
- **A patch rewrites the stored `RawIcal`, never a re-serialized projection**
  (`calendar-semantics.md`, `modeling.md`): so properties the lossy JSCalendar projection
  cannot express (`X-` props, `VALARM`, the embedded `VTIMEZONE`, …) survive the round trip,
  locked offline *and* proven against both servers. There are therefore **two serializers,
  and they are not interchangeable**:
  - **Create** → `build_event_ical`, a **minimal** RFC 5545 builder (`UID`, `DTSTAMP`,
    `DTSTART`/`DTEND` **in the draft's own form** — zoned, floating or all-day, never
    flattened to UTC — `SUMMARY`, optional `DESCRIPTION`, optional `LOCATION`; TEXT escaped
    per §3.3.11). A meeting also emits `ORGANIZER` and one `ATTENDEE` per invitee, with
    `ROLE`, `CUTYPE=INDIVIDUAL`, `PARTSTAT=NEEDS-ACTION` and `RSVP=TRUE`. Parameter text is
    encoded per RFC 6868 and every content line is folded per RFC 5545. Stored calendar data
    has no `METHOD`; that belongs only on an iTIP message under RFC 5546 and RFC 6047. The
    builder is locked by a round-trip test through the parser (which asserts the `LOCATION`
    lands back in the projection's `locations`, the same field the read path fills). A create
    is the one write that sets a location from nothing; an edit reshapes it through the
    patcher's `LOCATION` path below. Using it to
    *update* an existing event would be data loss: every property it does not emit — the
    `RRULE`, the attendees, the alarms — would be deleted from the user's calendar by a
    `PUT` that reports success. Nothing can: `patch_event` is the only update path, and it
    refuses outright if the base carries no stored `raw_ical` to patch.
  - **Patch** → `patch_event_ical`, the **structural patcher** (`ical::patch`). It takes the
    stored `RawIcal` and the neutral `EventPatch`
    (`SUMMARY`/`DESCRIPTION`/`LOCATION`/`DTSTART`/`DTEND`/invitees) and rewrites **only** the content
    lines that changed, plus the `DTSTAMP`/`LAST-MODIFIED`/`SEQUENCE` bookkeeping RFC 5545
    requires of a revision. Every other byte — the original line folding, the document's line
    terminators, properties this crate has never heard of — is preserved verbatim, asserted
    structurally rather than by eyeball (`patch_tests.rs`: strike the patched properties from
    both documents and the remainder must be byte-equal).
    Invitee edits are series-only and preserve untouched `ATTENDEE` parameters, including
    response state and scheduling status. The organiser cannot be edited through the roster.
  - **The organiser must be a calendar user address of the authenticated principal.** RFC 6638
    defines those addresses through `calendar-user-address-set`, which
    `CalendarWrites::calendar_user_addresses` reads. A server schedules only for an organiser in
    that set and says nothing about one outside it, so a caller checks the organiser against the
    set before writing a meeting. The server remains the final enforcement point.
  - This machinery is **CalDAV's alone**, and that is the point: a JMAP `update` is already a
    JSON-pointer patch the *server* merges, so it has no use for line folding,
    `DTEND`-vs-`DURATION` exclusion or `SEQUENCE` bookkeeping. Hoisting the patcher would
    have dragged all of it into a crate whose other implementer needs none of it. Only the
    **intent** is neutral.
  - The shared fold-aware line surgery is `ical::lines::Document`, and the shared TEXT
    escaping / date-time rendering is `ical::format`. Both serializers and the `imip` RSVP
    primitive go through them, so there is one implementation of "rewrite this content line,
    leave every other byte alone", not three.

  Three rules the patcher enforces, each of which is a silent-corruption bug if left to the
  caller:
  - **A move may not change a value's *form*.** A new `DTSTART`/`DTEND` must be zoned in the
    same zone / floating / all-day as the one it replaces, or it is an `Err` — never a
    conversion. Rendering an `Europe/Amsterdam` event as UTC moves it for every other reader;
    rendering an all-day event as timed turns a day into an instant. The predicate itself
    (`CalendarDateTime::has_same_form`) lives in `engine-core`, because JMAP needs the
    identical rule and two copies would drift.
  - **`RECURRENCE-ID` targeting is explicit** (`PatchTarget::Series` vs
    `PatchTarget::Instance`), with no default — see `calendar-semantics.md`. Splitting a
    *new* override out of the master is **CalDAV's chore** (copy the master's bytes, drop its
    series rules, splice a `RECURRENCE-ID`), which is why it needs the occurrence's own start
    and end: the master's are the *first* occurrence's. A JMAP server materializes the
    override itself and needs neither — so the neutral `PatchTarget::Instance` must not
    promise them.
  - **Moving the series moves its overrides and exclusions** (`patch/shift.rs`): every
    `RECURRENCE-ID` and `EXDATE` is rewritten to the slot its occurrence has after the move, and
    an override still at its slot moves its `DTSTART` and `DTEND` with it. Left at the old slot,
    an override is drawn as an extra occurrence beside the one it was made for, and an
    exclusion excludes nothing (`calendar-semantics.md`, `OverrideSurvival`). An `EXDATE` list
    is rewritten one value per line.
  - **An event may not end before it begins.** The check is against the end the event *will
    have*, so moving the start past an unchanged end is caught too; the reader would
    otherwise reject the event as malformed and drop it, making the edit look saved while
    the event vanished.

  `CalDavProvider::event_href` mints the conventional `<collection>/<uid>.ics` resource href
  for a create (`DavHref::mint`: the `UID` as one path segment, written in the canonical
  spelling) from the draft's `UID`; a patch/delete reuses the stored `EventId`. The canonical
  spelling is the one every listing agrees with once read: Stalwart lists the sub-delimiters
  `+ = ! $ & ' * , ;` literal and the account's `@` as `%40`, SabreDAV and Nextcloud list them
  in lower-case hex (`%2b`), and no one listing spelling matches another, so the id a create
  answers is the id sync reports because both are read once, not because the servers agree. A
  name longer than 255 bytes, or a `UID` holding a `/` (SabreDAV and Nextcloud answer `%2F` `404`), is replaced by `sha256-<hex>` of the `UID`: Nextcloud stores a
  255-byte name and answers a 260-byte one `500` (measured), while Stalwart and the SabreDAV fixture
  took 1,004 (`DavHref::mint`). A host that holds a `dyn Provider` asks the same rule
  through `CalendarWrites::new_event_id(calendar, uid)` before a document create
  (`EventWrite::creating`), and never mints the href itself: a copy of the rule drifts. A host
  copy that encoded the `@` read the event back under an id no server lists: `common::imip`
  asserts on all three servers that the event is listed under the minted id, and failed on all
  three with the encoding swapped in. The minted id names only copies written under this rule; a
  copy an auto-scheduling server filed sits at its own href (below), found by `UID`. A create
  lands in the calendar its draft names, by the href the listing gave it; a bare name is
  refused, since it would be a second id for a listed calendar, keyed to a scope of its own.
- **The new `ETag` is read back where the server supplies it.** A successful PUT returns the
  resource's new entity tag in the `ETag` response header (RFC 4791 §5.3.4), surfaced on the
  receipt as `revisions`; when the server omits it the receipt carries an empty
  `RevisionTokens` and the next `sync-collection` delta refreshes `event.revisions`. No
  automatic follow-up `GET` is issued. Both harness servers **do** supply it, and the live
  suite drives the create → patch → delete chain with the delete guarded by the **receipt's**
  `ETag`, never a refetched one — so "write, keep the receipt, write again" is a proven path,
  not an assumption. The *store's* copy is refreshed separately, by the post-write reconcile
  below (issue #65); the receipt chain is what a caller of the **low-level drivers** uses,
  since those do not reconcile.
- **Writes are outbox-mediated** (`store-and-sync.md` Write Contract). The thin drivers
  `engine_sync::create_calendar_event`/`patch_calendar_event`/`delete_calendar_event` (plus
  `put_calendar_document` for the RSVP path) mirror `submit_mail`: a durable `PendingOp` is
  recorded **before** the side effect, claimed under a fenced `OpLease`, and resolved
  `Succeeded`/`Failed` under that lease. The op is serialized on the event's **`UID`** — the
  cross-system identity, which exists before a create has an id and survives a transport that
  assigns its own — so writes to one event never race on either provider. The payload is the
  **intent** (the `EventEdit`), not the document it produced: a conflict recovery re-applies
  it to a *freshly fetched* base, where re-sending the rendered bytes would revert somebody
  else's edit with a write the server happily accepts. The **idempotency key is a
  caller-supplied argument**, not derived from the event: the store dedups enqueue by
  `(account, idempotency_key)` across *every* op state (including terminal), so an
  event-only key would wrongly collapse two distinct edits of one resource into one op.
- **Exposed on the host facade, and the facade reconciles.** `Engine::create_calendar_event`
  / `Engine::patch_calendar_event` / `Engine::delete_calendar_event` (`engine-api.md`) wrap
  these drivers, mirroring `Engine::submit_mail`/`Engine::edit_mail`. A host states the event
  or the edit and drives the write through the facade alone (the neutral write types are
  re-exported from `engine-api`); nothing CalDAV-shaped reaches it. A `412` precondition
  failure surfaces as a `Conflict`.
- **A write refreshes the store through the delta, not through its own bytes** (issue #65).
  The drivers leave the store holding the pre-write document and `ETag` — a `PUT` returns no
  body — so each **facade** write follows it with `engine_sync::reconcile_calendar_events`: a
  `sync-collection` REPORT from the held token, which re-delivers the resource *we* just
  wrote with the server's `calendar-data` inline and its new `ETag`, reports a deleted
  resource as removed (404 → tombstone), and advances the sync-token so the change is not
  re-delivered. One round trip, the read primitive, no new verb.
  - Storing our own bytes optimistically would be wrong twice over: Stalwart **reserializes**
    (see above), so the store's `RawIcal` would not be the server's — and it would **mask a
    server that silently dropped a property**, exactly what
    `patched_update_preserves_the_document` exists to catch. Nor can the `ETag` move without
    the body: the row would then claim a revision whose bytes we do not hold, letting a host
    patch a *stale* body under a *valid* guard and silently revert its own edit.
  - The reconcile re-expands over the window the **store** holds (`store-and-sync.md`), so
    the facade's write methods take no horizon or zone — a write never has to be told what
    the UI is showing, and cannot narrow what the host has expanded.
  - `common::reconcile::read_your_writes` pins the whole chain live — sync → write →
    reconcile → **re-read from the store** → write again — on **both** servers, so the claim
    holds for a reserializing server and a byte-verbatim one alike. Its last leg is the
    point: the second edit's `If-Match` comes from the store, and without the reconcile the
    server refuses it with the `412` this issue is named for.

## Import

`CalDavProvider` is a `CalendarImporter` (behind this crate's `import` feature) and a
`CalendarCollections` (`docs/design/calendar-and-contact-import.md` has the design and the live
survey; `providers.md` → "Import" the contract). An event from a source that holds no
iCalendar (Microsoft 365, Google's API, JMAP) is imported as `engine_ical::ical_document` writes
it (`calendar-semantics.md`, "Writing an event as iCalendar").

- **Creating a calendar** is one `MKCALENDAR` (`calendar_create.rs`) with `displayname`,
  `calendar-description` and the Apple `calendar-color` (all three servers keep all three), under a
  fresh 128-bit path segment, then the collection read back with the listing's `PROPFIND`: that
  `Calendar` is the answer. A lost answer is "may be stored"; a read-back that fails after a `201`
  is too, since the calendar exists.
- **Importing an event** (`calendar_import.rs`) is: `engine_ical::import_object` (one event with
  one `UID`; every `ORGANIZER` and `ATTENDEE` outside an alarm marked `SCHEDULE-AGENT=CLIENT`,
  overrides included; other `SCHEDULE-AGENT` spellings, `SCHEDULE-FORCE-SEND` and `METHOD`
  dropped; every other byte kept; anything it cannot read for certain refuses the object), the
  calendar's `max-resource-size` checked on the rewritten text, the `UID` looked up with a
  `calendar-query` (keeping only exact matches, since `text-match` matches substrings), then one
  `PUT` with `If-None-Match: *` to `event_href`.
- **Offered only where silence is promised**: `calendar_importer()` is `Some` when the home
  advertises `calendar-auto-schedule` (RFC 6638 §7.1 binds such a server to honour the
  parameter), or when it advertises none and the principal lists no `schedule-inbox-URL` or
  `schedule-outbox-URL`, read by the discovery `PROPFIND` (nothing can be sent: the SabreDAV
  fixture). Scheduling collections without the advertisement, or a principal discovery never
  asked, answer `None` (`docs/design/calendar-and-contact-import.md`, "Where silence is promised").
- **Already there** is three answers from the server, and the lookup: a held `UID` found by the
  lookup; a bare `412` on our own name whose object, read back, has our `UID` (an earlier attempt
  of this import; another `UID` there is a `Conflict`); and `no-uid-conflict` in a `403`
  (Stalwart) or a `409` (Nextcloud), each naming the holder. SabreDAV stores a second
  object with a held `UID` (`docs/spec-deviations.md`, SABREDAV-1), which is why the lookup runs on
  every server: nothing tells the two kinds apart. Measured per lookup, 1,000 events in the
  calendar: Stalwart ~10 ms, SabreDAV ~65 ms and growing with the calendar, Nextcloud ~390 ms (its
  per-request cost).
- **Refusals are judged once** (`CalDavError::write_refusal`, `error.rs`), for the import and the
  sync create alike: an object precondition, `400`, `413` or `415` is the object's
  (`item_unavailable`); `507` or `quota-not-exceeded`, `404` or a bare `409`, and a `403` naming
  `need-privileges` or nothing are the calendar's (`ProviderError::refused_by_target` with
  `StorageFull`, `NoSuchContainer`, `ReadOnlyContainer`); Stalwart's `400` concurrency refusal is
  a throttle. Errors carry a class and a status, never the server's text.
- **Replacing an imported event** (`dav_replace.rs`, shared with cards) prepares the object as an
  import does, then sends one `PUT` with `If-Match`. Stalwart, SabreDAV and Nextcloud answer `204`
  with the new `ETag` (Stalwart leaves it out when the bytes are the ones it holds), and `412` for
  a stale tag and for a deleted object alike, so a `PROPFIND` after a `412` tells `Changed` from
  `Gone`. Marking the new object does not make it silent: a server that schedules sends a `CANCEL`
  to a party that goes from its own scheduling to `SCHEDULE-AGENT=CLIENT` (RFC 6638 §3.2.1.2;
  Stalwart does, by inbox and by mail). So where the server advertises scheduling the copy is read
  first, and one an import would have had to mark is `WouldNotify`, unwritten.
- **The import cursor** is the calendar's `sync-token`, or `ctag:<getctag>` where it has none: what
  `sync_events` deltas from.
- **Silence is proven live** on Stalwart with a control (`tests/scheduling/import.rs`): the plain
  create of a meeting reaches the attendee's calendar, scheduling inbox and mailbox; the import of
  the same meeting reaches none of them, and neither does replacing it, beside a control that
  sends the `CANCEL`. The attendee's direction has no control there: Stalwart
  sent the organizer no `REPLY` when the attendee stored an accepted copy plainly. The stored
  object keeps `SCHEDULE-AGENT=CLIENT`, so the server never schedules that meeting later either
  while a client keeps the parameter.
- **Live on all three servers**: `tests/common/import.rs` (create, import, re-import, a `UID`
  another client stored, the delta from the cursor, a replacement), run in the scratch account Bob's home by
  `tests/scheduling/import.rs` (in the `live_caldav` binary), and by `live_sabredav.rs` and
  `live_nextcloud.rs`. All three need the `import` feature (`--all-features`).

## iMIP scheduling

The `imip` module is the iMIP (iTIP over email, RFC 6047) surface; the pure
decision/trust/apply logic lives in `engine_core::scheduling`, and
`calendar-semantics.md` is authoritative for the inbound-scheduling design.

- **Parse.** `imip::parse(text)` reuses the iCalendar parser (`ical`) to turn a
  `text/calendar` body into an `engine_core::scheduling::SchedulingMessage` — the
  `VCALENDAR` `METHOD`, the folded `VEVENT` `Event` projection, and the `DTSTAMP`.
  Absent `METHOD` is an error (it is then a stored object, not a scheduling
  message). A parsed message's `EventId`/`CalendarId` are **synthetic placeholders**
  minted from the `UID` (`imip:<uid>` / `imip:scheduling`); an iMIP body has no
  provider href/collection, and reconciliation keys on `(UID, SEQUENCE,
  RECURRENCE-ID)` regardless, so storage identity is assigned only when the event is
  stored. The shared fold logic (`resource_components`/`fold_overrides`) is factored
  out of `parse_calendar_object`, so the read path and the scheduling path produce
  the *same* `Event`.
- **RSVP write primitive.** `imip::set_my_partstat(stored_raw, me, status)` patches
  *my* `PARTSTAT` into a stored event's raw iCalendar and returns the body to `PUT`
  back. It is a **targeted raw edit**, not a re-serialization: untouched physical
  lines (other attendees, the organizer, `X-` properties, `VALARM`s) re-emit
  byte-for-byte, only the matching `ATTENDEE` line's `PARTSTAT` changes (an absent
  one is appended), and the rewritten line is re-folded to ≤75 octets (RFC 5545
  §3.1). The engine `ParticipationStatus` (lowercase JSCalendar spelling) is mapped
  back to the uppercase iCalendar `PARTSTAT` token. The result is a finished **document**,
  not a property patch, so it feeds `EventWrite::replacing` (guarded by the revision the
  event was read at) through the `engine_sync::put_calendar_document` outbox driver — **no
  new write verb or outbox op**. This is the *only* caller of the whole-document verb, and
  the reason it exists beside the neutral patch spine at all; a transport whose update verb
  is already a patch (JMAP) has no such verb, which is why JMAP RSVP stays deferred until
  the neutral patch can carry a participation status (`jmap.md`). On a CalDAV auto-schedule server (RFC 6638) the changed `PARTSTAT` is what
  the server turns into the iTIP `REPLY` to the organizer. On a server that does **not**
  auto-schedule (`Capabilities::calendar_scheduling` is `false` — the SabreDAV fixture, and
  any plain RFC 4791 server), the same `PUT` stores the answer and tells nobody, and the
  caller has to send the iTIP `REPLY` itself as an iMIP message.

  **Advertising auto-schedule is not a promise that the reply arrives**, and the server is
  the only thing that knows. RFC 6638 §3.2.9 has it write the outcome into the stored object
  as a `SCHEDULE-STATUS` parameter, so on a scheduling server the adapter reads the object
  back once after the `PUT` and returns the verdict on
  `EventWriteReceipt::reply_delivery` (`schedule_status.rs`). Three things make that shape
  the way it is:

  - **The property decides the direction.** The parameter sits on the property naming whoever
    the message was sent *to*: on our copy of an invitation we answered, that is `ORGANIZER`.
    An `ATTENDEE;SCHEDULE-STATUS` is a `REQUEST` **we** sent as organizer, and reading it as
    ours reports a delivered reply on a meeting nobody was told about.
  - **Absence means nothing, so it is its own state.** Stalwart delivers replies perfectly and
    writes no status at all; `caldav.soverin.net` (SabreDAV + `Schedule`) writes `5.2` — "no
    way to deliver … likely permanent" — on *every* reply, having sent none, including to a
    mailbox on its own server. `ReplyDelivery` is therefore `Delivered`/`Failed`/`NotReported`
    (plus `Unrecognized`, which keeps an unknown token for a support log). Collapsing
    `NotReported` into success renders a reported permanent failure as *"You accepted"*.
  - **One request, no retry.** Measured against the real Sabre deployment, the status is
    written *during* the `PUT`: present on the first `GET`, ~140 ms after the write returned,
    at 10 ms resolution. It is gated on `calendar_scheduling`, since a server that schedules
    nothing has nothing to report and the request would be pure latency.

  Drive this against any server with **`cargo run -p dav-cli -- -p <profile> …`** (see
  "Debugging a live server" below). The engine now carries
  that: a `Draft` with a `DraftCalendar` (`engine-rfc5322`, `imap-smtp.md`). It does **not**
  build the `REPLY` object — the caller does, because it owns the `UID`/`SEQUENCE` the
  answer keys to.

### Debugging a live server

**`cargo run -p dav-cli -- …`** talks to a real CalDAV server *through this adapter*. Reach for
it before writing a script: a throwaway with its own HTTP client and its own iCalendar parser
answers questions about the throwaway, and will cheerfully report a server behaviour the
adapter never sees — or miss one it does.

```sh
cargo run -p dav-cli -- profiles                     # what is configured, and from where
cargo run -p dav-cli -- -p stalwart info             # capabilities discovery concluded, and the principal
cargo run -p dav-cli -- -p stalwart --start <principal> info   # resume there, as a host does
cargo run -p dav-cli -- -p soverin list              # events + the reply verdict each carries
cargo run -p dav-cli -- -p soverin get <uid>         # the stored document, verbatim
cargo run -p dav-cli -- -p soverin store invite.eml  # guarded create from a real invitation
cargo run -p dav-cli -- -p soverin rsvp <uid> accept # answer, and print the delivery verdict
cargo run -p dav-cli -- -p stalwart raw PROPFIND /.well-known/caldav   # outside the adapter
```

`store` and `rsvp` **write to a real calendar**, and on an auto-scheduling server `rsvp`
emails the organizer. Point them at a test account.

`raw` is the deliberate exception: it does not go through the adapter, because some questions
cannot be asked through a typed calendar API — a `.well-known` redirect, a scheduling-inbox
`PROPFIND`, a property nothing models yet. It prints the bytes unparsed, which is what you
need when the adapter and the server disagree.

**Servers are named, not retyped.** A profile is a mode-600 file at
`~/.config/allodia/servers/<name>.env` setting `URL` / `USER` / `PASS` and optionally
`CALENDAR`. It lives outside every checkout for two reasons: it holds a password, and the
engine and the product core are worked on in parallel, so a profile written while debugging
one is usable from the other without being copied. `stalwart`, `stalwart-organizer` and
`sabredav` and `nextcloud` need no file — they are this repo's own docker fixtures, and they
follow `STALWART_HTTP_ADDR` / `SABREDAV_HTTP_ADDR` / `NEXTCLOUD_HTTP_ADDR` so the tool always
points at the same server the live suite does. Nothing else is built in: the product core runs its *own* harness on its own
ports as a separate compose project, and hard-coding that here would put product knowledge
into a product-neutral engine.

Set `CALENDAR` for any real account. Its collection is rarely called `default`, and omitting
it fails as a `404` from inside a sync, which reads like a broken adapter rather than a
misconfigured URL.

### What auto-scheduling actually does (observed against Stalwart)

Locked by `provider-caldav/tests/scheduling/mod.rs`, a two-party live exchange between the
harness's scratch accounts. These are server behaviours, not spec readings — several are not
what a client would assume:

- **One organizer `PUT` produces three deliveries.** The server deposits a `METHOD:REQUEST`
  in the attendee's scheduling inbox, **adds the event to the attendee's own calendar**
  already carrying `PARTSTAT=NEEDS-ACTION`, *and* mails the attendee an iMIP invitation. The
  attendee's client wrote nothing and parsed no iMIP.
- **The attendee's copy lives at a server-minted href** (e.g. `1785405220_87408….ics`), never
  at `<uid>.ics`. Anything that addresses a delivered invitation by minting a href from the
  `UID` will miss it; read it back by `UID` through a sync.
- **The RSVP round trip needs no delivery step.** `set_my_partstat` + a guarded `PUT` of the
  attendee's copy is enough: the organizer's *separate* resource comes back
  `PARTSTAT=ACCEPTED;SCHEDULE-STATUS=2.0`. Stalwart applies the reply as a **targeted
  patch** — the organizer's own `PRODID` survives — so it does to the organizer's document
  what our patcher does to ours. Note **which** property carries that `2.0`: it is the
  `ATTENDEE` line of the *organizer's* copy, so it reports the `REQUEST` **the organizer
  sent**, not the reply. The reply's own status would be on `ORGANIZER` in the *attendee's*
  copy — and Stalwart never writes one (next bullet).
- **Stalwart reports nothing about the reply it just delivered.** After the RSVP above, the
  attendee's own copy carries **no `ORGANIZER;SCHEDULE-STATUS`** — not on success, and not
  with a deliberately unreachable organizer either (`nobody@unreachable.invalid`, polled 45 s
  at 100 ms). The reply demonstrably arrives, so this is a *reporting* gap, not a delivery
  one. Locked by `tests/scheduling/reply_delivery.rs`, which asserts the absence **and** the
  organizer's copy showing `ACCEPTED` — an absence on its own is also what a broken adapter
  produces.
- **The organizer's `DELETE` does not remove the attendee's copy.** It arrives as an iTIP
  `CANCEL` and the attendee's resource is rewritten with `STATUS:CANCELLED` (a tombstone in
  the projection). A host listening only for deletions would leave a cancelled meeting
  looking live; a test that cleans up must delete *both* copies.
- **The server bumps `SEQUENCE`** (`0` → `1`) when it processes the organizer's create, and
  **re-quotes a `TZID` containing spaces** (`TZID="W. Europe Standard Time"`, RFC 5545 §3.1).
  Both are why the assertions are on parsed content, never on bytes.
- **Delivery is asynchronous.** The `PUT` is answered before the other party's copy is
  updated, so every cross-account read is a bounded poll on real state, never a sleep.
- **Scheduling cannot run on the seeded account.** The iMIP mail above reaches the attendee
  *and* the organizer (a `REPLY` arrives as "Accepted:…"), and the mail suites assert an exact
  INBOX count on Alice — so the whole exchange runs between two scratch accounts
  (`stalwart-harness.md`). This is why `bob`/`carol` exist.
- **Stalwart bounds rate, and requests in flight too; SabreDAV bounds neither.** Measured on
  both harness implementations (`tests/live_concurrency.rs`): at a fixed 25 requests/second,
  widths of 1, 4, 16 and 64 were refused 0% of the time on *both*. At a fixed width of 8,
  Stalwart begins refusing somewhere between 50/s and 150/s with a proper `429`, and SabreDAV
  refused nothing at all up to 400/s. That suite never holds more than about one request in
  flight, though, so it could not see that Stalwart caps an account at **4 in flight** — its
  JMAP `maxConcurrentRequests` — and refuses past it with a `400` carrying JMAP's
  `urn:ietf:params:jmap:error:limit` body. `DavThrottles` (`src/throttle.rs`) reads that body so
  the send funnel waits the refusal out, and the error names it `RateLimited` if the funnel
  gives up; `tests/live_concurrency_refusal.rs` offers 24 creates at once and requires all of
  them to land (#332). `provider-caldav` still does **not** narrow the account
  `engine_http::RequestGate`: nothing in DAV states the 4, so narrowing would cap every other
  server at Stalwart's number (`http-throttling.md`).
- **That mail is rate-limited, and exceeding the limit looks like nothing at all.** Stalwart's
  default inbound throttle is 25 messages/hour per (sender domain, recipient); past it the
  server abandons the **whole** iTIP delivery — calendar copy included — while still answering
  the organizer's `PUT` with `201`, and logs nothing. The harness raises the throttle at
  bootstrap so the suite is re-runnable (`stalwart-harness.md`).

## Free/busy and rooms

`CalDavProvider::free_busy()` is `Some` only where the server advertises `calendar-auto-schedule`
and the principal names a `schedule-outbox-URL` (a server whose discovery answered the home
without the principal reads it on first use); SabreDAV without its scheduling plugin has neither,
and answers a `POST` `501`. A bound (shared) store never asks.

- **The request.** `build_free_busy_request` posted to the outbox as
  `text/calendar; method=REQUEST` (`DavMethod::Post`, through `send_write`, with no precondition).
  A `POST` that asks and changes nothing is not an unconfirmed write: a lost answer is retryable.
  The organiser is the first `mailto:` address of the principal's `calendar-user-address-set`; a
  principal with none cannot ask, which is `ProviderError::invalid_state`, as is a `403` on the
  whole `POST` (Nextcloud's `disableFreeBusy`, another user's outbox).
- **Whole UTC days.** The range sent is widened to whole UTC days and the answer clipped back to
  the range asked (`NEXTCLOUD-1`).
- **The answer.** `schedule_response.rs` reads each `response` by its `recipient`, never by
  position: `2.x` with `calendar-data` becomes `Answered`, `3.7` `NotFound`, `3.8` `NotPermitted`,
  and anything else, or unreadable `calendar-data`, `NotAnswered` for that person alone. Only the
  status code token is kept. An address the server never mentions is `NotAnswered`.
- **Rooms.** `rooms()` is `Some` under the same condition. `list_rooms` asks each
  `principal-collection-set` collection for its `principal-search-property-set` once, and runs a
  `principal-property-search` for `calendar-user-type` = `ROOM` only where that property is
  offered. Nextcloud offers only `displayname` and `email-address`, so it lists no rooms, as an
  empty `NotListed` list (as is a principal that refuses the collection question with `403` or `404`; `VisibleOnly` where a search runs): a search can only list what the account may read. A room needs a
  `mailto:` address to be invitable and is left out without one. No harness server has a room
  directory, so the listing is tested offline against RFC-shaped fixtures.
- **Writes.** An invitee's kind is written as `CUTYPE` on create and on an invitee patch.

## Known limitations (documented, not bugs)

- **A bearer token is only ever sent as `Bearer`, never as a Basic password**, whatever the
  server's challenge offers. A sabre/dav server using its IMAP auth backend relays the Basic
  password to the mail server, and one such deployment accepted an OAuth access token that way
  only shortly after the same token had logged in over IMAP `OAUTHBEARER`: an artefact of the mail
  server's auth cache, not support for OAuth. A DAV server that challenges with `Basic` alone has
  said it does not take a token, and whether a host may receive one at all is the host's decision
  under the OAuth profile, not the transport's.

- **Stalwart rate-limits its DAV endpoint, and a refusal there now reaches the caller.** It
  answers `429` with a `Retry-After` — 31 seconds, observed — and since the engine stopped
  sleeping through a wait that long, a `connect` or a sync that meets one fails with
  `FailureClass::RateLimited` and the instant attached (`http-throttling.md`). That is the
  intended contract, not a regression: the caller comes back when the server said. The
  harness raises that limit (1,000 requests a minute per account as shipped) out of the live
  suites' way, so only `tests/live_concurrency.rs` meets it: it sets Stalwart's own limit back
  for its run and raises it again after (`stalwart-harness.md`). `tests/live_contacts.rs`
  still honours the instant at connect — the smallest version of what a host does.

- **iTIP/iMIP inbound parse + RSVP are implemented; delivery/persistence wiring is
  staged.** `engine_core::scheduling` (keys, `SEQUENCE` ordering, the trust
  decision, `reconcile` → `ScheduleAction`, the `apply_reply`/`cancel` event
  mutations) and `provider_caldav::imip` (parse + `set_my_partstat`) are done and
  offline-tested end to end through the conditional-`PUT` outbox driver, and the
  RSVP round trip is **live-proven against Stalwart's auto-scheduler** (above).
  Still deferred (`calendar-semantics.md`): the **CalDAV Scheduling Inbox**
  `REPORT` (RFC 6638) — the live suite reads the inbox over raw DAV, precisely
  because the provider does not expose it yet; **driving `reconcile`/apply from a
  real sync** (the part *fetch* landed as `Engine::message_scheduling`); and
  **`ClientImip` local-origin persistence** (storing a brand-new inbound
  `REQUEST` has no provider-less single-event store path yet).
  **Client-iMIP `REPLY` delivery over SMTP is no longer deferred** (issue #105): the
  assembler carries a `text/calendar` alternative body part with its `method=` parameter,
  and `Capabilities::scheduling_submission` says which transports can send one. What is
  still the caller's job is *building* the `REPLY` object — the engine has no
  `Event` → iTIP serializer, and the answer keys to a `UID`/`SEQUENCE` only the caller
  holds.
- **A calendar is created, never renamed or deleted.** `MKCALENDAR` backs
  `CalendarCollections::create_calendar` ("Import" above); renaming a calendar or deleting a
  collection has no verb yet.
- **A JSCalendar→iCalendar serializer and a structural iCal patcher are separate
  concerns.** The write carries the iCalendar body as `RawIcal`; constructing it
  for a create, and applying targeted patches to the stored raw for an update, are
  the caller's job in this slice (the engine supplies the conditional-`PUT`
  transport + outbox, not the serialization). The lossy projection is never
  re-serialized to the wire.
- **An address book is created, never renamed or deleted.** An extended `MKCOL`
  (RFC 5689, `contact_create.rs`) backs `AddressBookCollections::create_address_book`, and
  cards are imported by `contact_import.rs` (`contacts.md` → "CardDAV"); group create, rename,
  delete and membership mutation remain deferred.
- **Custom (non-IANA) `VTIMEZONE` expansion is staged.** A `TZID` is resolved as
  an IANA zone; a genuinely custom embedded `VTIMEZONE` is preserved in `RawIcal`
  but not parsed into the expander, so such an event stores with no occurrences
  (the staged behavior `calendar-semantics.md` describes for embedded zones).
  Recording which source was used, and the disagrees-with-IANA fixture, ride with
  that slice.
- **`RRULE UNTIL` with a `Z` (UTC) bound** is read as its wall-clock value;
  converting it to the event's zone needs tzdata and is staged. The supported seed
  uses `COUNT`, not `UNTIL`.
- **Calendar events are fetched whole, not paged** — consistent with the JMAP
  calendar slice (events have no natural recency sort, and the REPORT returns the
  collection in one pass).

## Testing

- **Offline (always green, no Docker):** the iCalendar parser, the WebDAV
  multistatus parser, the normalizers, and the cursor/snapshot/delta logic are
  unit-tested, including an adversarial panic-resistance pass over hostile
  iCalendar (the `fuzz/` `caldav_parse` cargo-fuzz counterpart). Captured,
  secret-free transcripts (`tests/fixtures/`) — Stalwart's, plus SabreDAV's calendar
  home for the read-only privilege case — drive the `dav`/`discovery`/
  `calendar`/`sync` layers through a **fake `DavExecutor`**, including the
  `current-user-privilege-set` → `CalendarAccess` mapping and its
  reported-nothing / reported-empty / `404`-propstat edge cases. A **full offline sync
  loop** (`provider_tests.rs`) drives the real `CalDavProvider` over the fake
  executor through `engine_sync::sync_calendar` into a real `SqliteStore`,
  asserting the six seed fixtures normalize, the master+override folds with its
  `EXDATE` exclusion, participants merge, and occurrences materialize (the weekly
  series → 7, twelve in total). The **write** path is unit-tested through the same
  fake: create (`If-None-Match`)/update (`If-Match`)/delete request-shaping and
  response→receipt mapping (`write.rs`), the `412`→`Conflict` precondition failure,
  the missing-response-`ETag` case, the `event_href` minting + percent-encoding,
  and — the model invariant — that an update **round-trips the preserved `raw_ical`**
  so an `X-` property and a `VALARM` the projection cannot express survive on the
  wire. The outbox drivers are tested in `engine-sync` (a real `SqliteStore`):
  enqueue→claim→`PUT`/`DELETE`→record `Succeeded`, a `Conflict` recorded `Failed`
  without blind retry, and that two distinct edits of one href with **distinct
  idempotency keys both run** (the key-as-argument rationale). The **iMIP** layer is
  unit-tested in `imip.rs` (parse of `REQUEST`/`REPLY`/`CANCEL`, the no-`METHOD` and
  missing-`DTSTAMP` rejections, and the `set_my_partstat` patch — folded input,
  quoted params, bare-LF, an absent/added `PARTSTAT`, the round-trip preserving
  `X-`/`VALARM`, and the case-/scheme-insensitive match), and an **end-to-end RSVP
  flow** in `provider_tests.rs` drives parse → `reconcile` (trusted) → `set_my_partstat`
  → `EventWrite::replacing` → `engine_sync::put_calendar_document` into a real
  `SqliteStore` over the fake executor (asserting the `If-Match` `PUT` carries my
  accepted `PARTSTAT` and no transit-only `METHOD`), plus the security case that a
  parsed `REQUEST` whose `ORGANIZER` mismatches the authenticated sender is rejected,
  not written.
- **Live, against three real servers.** `tests/live_caldav.rs` (gated on
  `STALWART_HTTP_ADDR`, run by the `stalwart` CI job), `tests/live_sabredav.rs`
  (gated on `SABREDAV_HTTP_ADDR`, run by the `sabredav` job) and `tests/live_nextcloud.rs`
  (gated on `NEXTCLOUD_HTTP_ADDR`, run by the `nextcloud` job) all connect over HTTP, run
  discovery + `sync-collection`, and assert the seed invariants in the store plus an
  idempotent **empty delta** on a second sync (the held sync-token). All three then run the
  **same four write scenarios** from `tests/common/write.rs`. Every test in a binary
  **serializes** on a shared guard — each scenario transiently adds an event, which must
  not race the exact-count assertion or another scenario — and each pre-cleans its own
  residue, so an interrupted run never wedges the next one. Both files are excluded from
  the offline coverage metric, like the JMAP/IMAP live tests.

  Writes are where a live server is not optional: the offline `Replay` executor serves
  canned bytes **without reading the request**, so it can confirm how we handle a
  response and *nothing* about whether the server accepted what we sent. The four
  scenarios are exactly the questions it cannot answer:

  | Scenario | What only a real server can tell you |
  | --- | --- |
  | `round_trip` | The `PUT` returns the new `ETag`, and it is the resource's real one — the whole create → update → delete chain runs off the receipts, never a refetch. |
  | `patched_update_preserves_the_document` | An edit made with the **structural patcher** survives the *server*. Our byte-equality tests prove the patcher keeps the `RRULE`, `VALARM`, `VTIMEZONE` and `X-` properties; they say nothing about whether the server stores them. |
  | `stale_if_match_is_a_conflict` | A superseded `If-Match` really returns `412` (on `PUT` **and** `DELETE`), and the adapter classes it `Conflict` — refetch-and-merge — not blind-retryable. |
  | `instance_override_split_is_accepted` | A `RECURRENCE-ID` override the patcher splits out of a master is accepted as part of the same resource, and comes back folded into one event. |

  **Scheduling (Stalwart only): `tests/scheduling/mod.rs`.** Five more scenarios, declared
  only by `live_caldav.rs` because they need an auto-schedule server and two principals —
  SabreDAV has neither. They drive a real invitation between the two scratch accounts:
  delivery to the attendee's calendar, the quoted Windows `TZID` resolving to `Europe/Berlin`,
  the scheduling-inbox `METHOD:REQUEST` parsing, the **RSVP arriving on the organizer's own
  copy**, and an organizer cancel tombstoning the attendee's copy. What only a real server can
  tell you here is the reply: it is a thing the *server* does to a *second account's* resource
  in response to bytes we sent, so no fake can stand in for it. Cross-account reads are bounded
  **polls on real state** (iTIP delivery is asynchronous), never sleeps.

  | Scenario | What only a real server can tell you |
  | --- | --- |
  | `an_invitation_is_delivered_to_the_attendee` | The server puts the event on the *attendee's* calendar, at a href it mints itself, with `PARTSTAT=NEEDS-ACTION` — no client-side iMIP anywhere. |
  | `an_invitations_windows_time_zone_resolves_to_iana` | Stalwart accepts a Windows `TZID` with no `VTIMEZONE` and hands it back **DQUOTE-quoted**; the parser must strip *and* CLDR-map it. |
  | `the_scheduling_inbox_carries_a_parseable_itip_request` | A transit-form iTIP document written by someone other than our own serializer parses. |
  | `an_rsvp_reaches_the_organizer` | Patching `PARTSTAT` and `PUT`ting it back is the whole RSVP: the organizer's separate copy reads `ACCEPTED`. |
  | `an_organizer_cancel_marks_the_attendees_copy_cancelled` | A cancel *tombstones* the attendee's resource rather than removing it. |

  Two things to know before editing this suite. It runs entirely **off the seeded account** —
  auto-scheduling mails both parties and Alice's INBOX count is asserted elsewhere. And it only
  works because the harness **disarms Stalwart's inbound rate limiter** at bootstrap (25
  messages/hour per sender-domain→recipient by default); past that cap the server silently
  abandons the whole iTIP delivery and every scenario here times out. `stalwart-harness.md`
  has the details.

### Which server proves what

The fixtures are **not interchangeable as evidence**, and the difference decides how
the preservation assertion is written. Observed against each:

| | **Stalwart** | **SabreDAV** | **Nextcloud** |
| --- | --- | --- | --- |
| Stored iCalendar | **Reserializes** — keeps every property, but re-folds content lines and reorders `RRULE` parts | **Verbatim** — the bytes you `PUT` are the bytes you `GET` | **Verbatim** (SabreDAV underneath) |
| `ETag` on `PUT` | Yes (create + update) | Yes (create + update) | Yes (create + update) |
| Stale `If-Match` | `412` | `412` | `412` |
| Master + `RECURRENCE-ID` in one resource | Accepted | Accepted | Accepted |
| Address books | The seeded person and group cards; Bob's home for scratch books | Alice's empty `default` book; a card stored verbatim, converted to 3.0 when asked for with no version | The seeded `harness` book and two read-only ones |
| Read-only collection | Dave's calendar, shared to Alice read-only and listed **in her home** beside her own (STALWART-14, `live_shared_calendars.rs`) | **The privilege fixture**: Bob's calendar, shared to Alice read-only | Two **address books**: the instance's users and an app's recently contacted |
| Another principal's home | Listed in the principal collection; a home she may not read answers `403` | Named in the proxy sets (`delegation.php`); a home she may not read answers `207` with everything `403` | Named in the proxy sets; the principal collections refuse listing `405` (observed by hand: the fixture has one user) |
| Scheduling (RFC 6638) | **Full auto-schedule** — advertises `calendar-auto-schedule`, exposes `CALDAV:schedule-inbox-URL` | **None** — the fixture loads no `Schedule\Plugin`, so its `DAV:` header lists `calendar-access` and not `calendar-auto-schedule` | Advertises `calendar-auto-schedule` |
| `Capabilities::calendar_scheduling` | `true` | `false` — **the only negative case in the repo** | `true`: the positive answer on the same server software |
| Home | `default` and `work` | `default` and `work`, beside Bob's read-only share | `harness` and `work`, beside `personal`, a generated birthday calendar, an inbox and an outbox, so a test names `harness` |

Two consequences to keep in mind before touching these tests:

- **A preservation assertion may never compare our bytes with the server's** — Stalwart's
  reserialization would fail it for a formatting difference that lost nothing. It
  compares the **server's own copy before the patch** with the **server's own copy after
  it**, on unfolded logical lines, with the properties the patch may touch
  (`SUMMARY`/`DTSTAMP`/`LAST-MODIFIED`/`SEQUENCE`) struck out. Whatever the server does
  to formatting it does to both copies; anything it *drops* shows up as a missing line.
  The check is verified to bite: replacing `patch_event_ical` with the projection-
  rebuilding `build_event_ical` fails it.
- **`DAV:current-user-privilege-set` is locked by SabreDAV, not Stalwart.** Its seed
  (`docker/sabredav/entrypoint.sh`) gives Alice a second collection — one Bob owns and
  shares with her **read-only** — so one `PROPFIND` of one calendar home returns two
  collections with two different answers, and `sabredav_reports_a_read_only_share_as_unwritable`
  asserts both. Stalwart proves the writable half on Alice's own calendar
  (`caldav_reports_the_bound_calendar_as_writable`) and, since the harness shares Dave's
  calendar with her, the read-only half on that one, which Stalwart lists in her home
  (`live_shared_calendars.rs`). The offline locks
  are captured transcripts of both servers' real responses
  (`tests/fixtures/calendar-home.xml`, `calendar-home-sabredav.xml`).
- **Fuzzing:** `fuzz/` (a separate cargo-fuzz workspace) gained
  `cargo +nightly fuzz run caldav_parse`, driving `provider_caldav::fuzz_parse`
  (behind the `fuzzing` feature) over the unfold → component → normalize pipeline.
- **Real-provider exploration:** `examples/caldav_explore.rs` connects to a *real*
  CalDAV server (Fastmail/iCloud/Google over verifying HTTPS, or a local server
  over HTTP), discovers the calendar home, lists calendars, and prints the bound
  calendar's events (start, kind, title) — read-only by default. Set `CALDAV_WRITE=1`
  to also run a **write demo** that creates a throwaway event and deletes it again
  (the opt-in parallel to `imap_explore`'s `IMAP_DRAFT`/`IMAP_SEND`). It is the
  calendar parallel to `provider-imap`'s `imap_explore`; point it at the local
  Stalwart harness with `CALDAV_URL=http://127.0.0.1:18080`.
