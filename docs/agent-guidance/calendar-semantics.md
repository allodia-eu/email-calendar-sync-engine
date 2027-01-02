# Calendar Semantics

This document fixes three calendar concerns the high-level docs leave open: time
and timezone handling, inbound scheduling (iTIP/iMIP), and the
JSCalendar↔iCalendar normalization boundary. It complements the recurrence
materialization in `store-and-sync.md` and the calendar invariants in
`north-star.md`. Read it before working on calendar normalization, recurrence
expansion, or scheduling.

## Time and timezones

- **IANA tzdata is the single source of truth, bundled and version-pinned** —
  not the host OS database. A user's devices must expand recurrence identically,
  so determinism beats matching the local OS. The bundled tzdata version is
  recorded. Expansion lives in the `engine-recurrence` crate and resolves zones
  through `jiff` + `jiff-tzdb`, pinned with `default-features = false` +
  `tzdb-bundle-always`. That pin alone does not keep the system out: an app that
  embeds the engine and depends on `jiff` itself turns jiff's defaults back on
  (Cargo unifies a crate's features across one build), and jiff's global database
  then reads `/usr/share/zoneinfo` or `TZDIR` before its bundle. So the engine never
  uses the global database (`TimeZone::get`, `jiff::tz::db()`, `Timestamp::in_tz`):
  every zone comes from `TimeZoneDatabase::bundled()` in `engine-recurrence`'s
  `zone.rs`, and the crate's tests build jiff with `tzdb-zoneinfo` on and point
  `TZDIR` at a fake to prove it. Any other crate that needs a zone (an adapter
  reading a provider's wall time) goes through `engine-recurrence`
  (`wall_time_bounds`, `resolve_instant`, `to_local`) rather than calling jiff. The
  recorded version is `jiff_tzdb::VERSION`, read
  from the engine's own `jiff-tzdb` dependency, so that dependency must be the copy
  `jiff` bundles: a `jiff` major bump that moves to a new `jiff-tzdb` major leaves
  two copies in `Cargo.lock`, and the rows would record one release while expanding
  under the other. `engine-recurrence`'s `zone.rs` compares every bundled zone of
  the two and fails on such a split.
- Each materialized occurrence records the tzdata version it was expanded under,
  and so does its scope's `ExpansionWindow`. A version bump re-expands the scopes
  expanded under an older release through the store maintenance path
  (`store-and-sync.md`): `expand_horizon` does not skip a scope whose window names
  another release, even over an unchanged horizon and zone, and a host expands its
  rolling horizon on launch, which is when a new release arrives. Occurrences whose
  zones did not change stay byte-stable.
- **Embedded `VTIMEZONE` reconciliation.** iCalendar may carry custom timezone
  definitions that disagree with IANA:
  - If the `TZID` resolves to a known IANA zone, expand with IANA (consistent and
    updatable) and preserve the embedded `VTIMEZONE` in `RawIcal`.
  - If the `TZID` is unknown or custom, expand using the embedded `VTIMEZONE`
    rules.
  - Record which source was used. A `VTIMEZONE`-disagrees-with-IANA fixture is
    required.
- **Floating time** (no zone) is wall-clock on the master event, resolved to an
  instant in the observer's (host) zone. Because `event_occurrence` rows are UTC
  instants, the expander resolves a floating series through the host zone supplied
  at materialization; a host-zone change re-expands the floating events through the
  maintenance path (the same mechanism as a tzdata bump). A floating event's
  membership in a time range can therefore shift with the host zone — that is
  inherent to floating time, not a defect.
- **All-day / date-only** values are zoneless calendar dates: no DST, never
  attach a zone.
- **Read-side display resolution.** A host rendering a single stored event's
  start (not the materialized occurrence rows) resolves it through
  `engine_recurrence::resolve_instant` (re-exported from `engine-api`), the
  read-side counterpart to expansion: a zoned start — UTC (`Etc/UTC`) or a named
  IANA zone — resolves to its absolute UTC instant through the *same* bundled
  tzdata, so the host can localize to the device zone regardless of the authoring
  zone; a floating or all-day value returns `None` (no fixed instant) and the host
  shows wall-clock/date text; a custom/embedded zone returns `UnsupportedZone`.
  Hosts must localize off the resolved instant — never the bare wall-clock — or a
  non-UTC event displays in the wrong zone.
- **The UTC→local direction, for hosts that lay out geometry.** Expansion and
  `resolve_instant` both go local→UTC. A host that *renders a grid* needs the inverse:
  which local day column an occurrence falls in, and which row. `engine_recurrence::to_local`
  (re-exported from `engine-api`) gives the wall clock an instant shows as in a zone, and
  `day_bounds_utc` gives the UTC window a local calendar day occupies — the window to
  range-read occurrences for.

  Both exist so a host never bundles a **second** tz database to do this itself. Two
  tzdbs mean two answers; `event_occurrence` already records the release it was expanded
  under (`tzdata_version`) precisely because that divergence matters.

  Position events by the returned **wall clock**, not by elapsed minutes from local
  midnight, and take a day's length from `day_bounds_utc` rather than adding 24h. A day
  is not always 24 hours: on the spring-forward day it is 23 and on the fall-back day it
  is 25. Adding an absolute 24h to local midnight clips an hour of events off one and
  pulls the next day's first hour into the other.
- **Range reads go through the occurrence rows, never the events.** `StoreRead::scope_occurrences`
  (facade: `Engine::occurrences_in`) is the read a calendar grid pages over. `Engine::events`
  returns the projected *envelope* — a recurring series is **one** object, at its series
  start — so a host that lays out `events()` renders a weekly meeting in exactly one week
  and no other. The window is half-open at both ends, so an event ending exactly when a
  week opens belongs to the previous page only and paging forward never double-renders it;
  an event that merely *spans* the window is still returned, because it has to render on
  every day it covers.
- **Total-order key for sorting + the display zone.** Sorting an agenda that mixes
  zoned, floating, and all-day values needs an instant for *every* value, so
  `resolve_instant_in(value, host_zone)` resolves a floating value through the
  caller's display zone and an all-day value to that zone's local midnight (a
  zoned value still resolves through its own zone). The display zone is a **host
  app preference**, not engine-domain state: the host detects the OS zone natively,
  the product-core persists the user's chosen zone, and the engine only resolves
  and validates against it. `is_supported_zone` lets a host reject a picked or
  device-reported zone the bundled tzdb cannot resolve before adopting it.
  `available_zones` lists only **primary** ids (ECMAScript's rule, which jiff follows: at
  least one per ISO 3166 country), so a picker offers `Asia/Kolkata` and not also
  `Asia/Calcutta`, and `UTC` and not also `Etc/UTC`. An alias still resolves, and an OS
  reports one often, so a host adopts `primary_zone(zone)` rather than the reported name;
  otherwise its picker finds no entry for the active zone.
- Normalization target: JSCalendar (`LocalDateTime` + IANA `timeZone`, or UTC)
  and iCalendar (`DTSTART` with `TZID`/`VTIMEZONE`, UTC `Z`, or floating) both map
  to one engine time model — an instant resolved through its zone, or wall-clock
  for floating.
- **Adapters may deliver non-IANA zones.** Microsoft Graph uses Windows zone
  names (and `tzone://Microsoft/Custom` for legacy custom zones). The adapter
  maps these to IANA at its boundary (CLDR `windowsZones`); the engine time model
  is IANA-only. **Google Calendar is IANA-native by contrast** (`provider-google`):
  event times carry an IANA `timeZone` directly, so no zone table is needed — the
  adapter pairs the wall clock (the RFC 3339 `dateTime` stripped of its offset) with
  that zone.
- **Out of scope:** `RSCALE` / non-Gregorian recurrence (RFC 7529) is preserved
  raw, not expanded. **Preserved means every reader carries it** — the expander's refusal is
  what keeps such a series from being drawn on Gregorian dates, and it only fires on an
  `rscale` that survived normalization. Stored as the **lowercase** CLDR identifier
  whatever the wire said: the same event reads `RSCALE=HEBREW` over CalDAV and
  `"rscale": "hebrew"` over JMAP, and one calendar system must not become two values.

## Inbound scheduling (iTIP/iMIP)

The Write Contract covers *outbound* scheduling. Inbound is the missing half:
recognizing and reconciling scheduling messages that arrive through sync. The
**inbound parse/reconcile/trust/apply pipeline and the RSVP write primitive are
implemented**; the precise deferrals are listed at the end of this section.

- **iMIP is iTIP over email:** a message with a `text/calendar` part carrying a
  `METHOD`. The mail sync path must detect these and hand them to the calendar
  layer — this is the mail↔calendar bridge. **Implemented:** the detection step is
  `engine_core::scheduling::find_calendar_part` (a pure walk of the MIME tree for a
  `text/calendar` part), and the parse is `provider_caldav::imip::parse` →
  `engine_core::scheduling::SchedulingMessage` (the iCalendar parser, reused, plus
  the `VCALENDAR` `METHOD` and the `VEVENT` `DTSTAMP`). *Fetching* the part's bytes
  and parsing them is `Engine::message_scheduling` (see "Reading an invitation out
  of mail" below) — cache-first on the raw source, so a message whose body was
  already read costs no extra provider fetch. What remains deferred is driving
  `reconcile`/apply from a sync pass, not reaching the bytes.
- **The parser is transport-neutral, deliberately.** iCalendar is not a CalDAV
  format: iMIP carries it over *mail*, on every account type (RFC 6047), so the
  parser lives in `engine-ical` beside the model it produces, and CalDAV is one of
  its callers. A Gmail- or Graph-only build must still be able to read an
  invitation.
- **Capability split.** Prefer server-side scheduling where the provider has it:
  CalDAV Scheduling Inbox (RFC 6638) or JMAP Calendars scheduling. Pure
  IMAP/SMTP has none, so the client parses iMIP from the mail stream and sends
  iMIP replies. Adapters expose which model applies; callers do not switch on
  provider kind.
- **Identity.** The invite email stays a normal mail provider object with its raw
  preserved; the derived event is a separate projection. Do not conflate their
  identities. Reconcile scheduling by `(UID, SEQUENCE, RECURRENCE-ID)`, never by
  email identity — the same `UID` can arrive repeatedly and across folders. A
  higher `SEQUENCE` supersedes; `RECURRENCE-ID` targets a single instance.
  **Implemented:** `SchedulingMessage::instance_key()` keys on `(UID,
  RECURRENCE-ID)` and `::revision()` on `(SEQUENCE, DTSTAMP)`; `reconcile`'s
  supersession gate drops a message that does not strictly supersede the highest
  revision already applied for its key (the synthetic `EventId`/`CalendarId` a
  parsed message carries are placeholders — storage identity is assigned later).
  That makes `Event::uid` load-bearing for every adapter: it must be the `UID` **the
  organizer assigned**, never a provider-internal handle that happens to be unique, or the
  same meeting has one identity in the mail that announced it and another in the calendar
  that filed it and no answer can find its event. CalDAV, JMAP and Google each read a field
  their protocol defines as the iCalendar `UID`; Graph reports the organizer's under `uid`
  and an Exchange re-encoding of it under `iCalUId` (`graph.md`).
- **`METHOD` handling.** **Implemented** as `engine_core::scheduling::reconcile`
  returning a `ScheduleAction` (after the trust gate and supersession check):
  - `REQUEST` → `ScheduleEvent` (create or update; attendees default to
    needs-action).
  - `REPLY` → `RecordReply { attendee, status }`, applied to the organizer's stored
    copy by `apply_reply`.
  - `CANCEL` → `Cancel`, applied by `cancel` (a series cancel tombstones the event;
    an instance cancel excludes that occurrence).
  - `COUNTER` / `DECLINECOUNTER` / `REFRESH` / `ADD` / `PUBLISH` → `Surface(method)`
    — classified and surfaced to the host; full handling stays staged.
- **Responding is a neutral verb of its own**, not an edit of the attendee array —
  `Engine::rsvp_calendar_event(provider, account, idempotency, &base, &EventRsvp)`, outbox-mediated
  and reconciling like every other calendar write. It is a separate verb because it does something no
  edit does: it makes the **server tell the organizer**. Patching `participants` would change the
  same bytes and skip the scheduling entirely, on every transport.

  `EventRsvp` carries the answer (`RsvpResponse` — a closed `Accepted`/`Tentative`/`Declined`, so
  "RSVP needs-action" is unrepresentable), the **matched** attendee address (an alias invitation
  answers as the alias — never the account's primary identity), an optional `comment`, and
  `notify_organizer`. Four adapters render it:

  | Provider | How |
  |---|---|
  | CalDAV | `imip::set_my_partstat` rewrites *my* `PARTSTAT` in the stored raw (every other property survives verbatim), then a conditional `PUT`. An RFC 6638 auto-schedule server emits the `REPLY` itself. |
  | Graph | `POST /events/{id}/accept\|tentativelyAccept\|decline` with `comment` + `sendResponse` |
  | Google | `events.patch` on the attendee's `responseStatus`, with `sendUpdates=all\|none` |
  | JMAP | `CalendarEvent/set` `update` of `participants/<my id>/participationStatus`, with `sendSchedulingMessages` carrying `notify_organizer` |

  **`Capabilities::calendar_rsvp` is not optional reading.** It is `Option<RsvpControls>`: whether the
  transport can answer at all, whether a `comment` has anywhere to go, whether the user may decline to
  notify, and — separately from `calendar_write_guard` — how strong the guard on *this* request is.
  That last field exists because Graph's action endpoint accepts no `If-Match` while its `PATCH` does;
  reporting one number for the adapter would hide it. An adapter **refuses** a control it cannot
  honour (`RsvpControls::accept`, one implementation shared by all four) rather than dropping it: a
  note that silently goes nowhere, or an "Email organizer" tick that emails them anyway, is worse than
  a control the user was never shown.

  **Whether anyone is told is a second capability, and on CalDAV it is discovered**
  (issue #105). `calendar_rsvp` says the transport can *express* an answer;
  `Capabilities::calendar_scheduling` says the **server** performs the scheduling the write
  implies. RFC 4791 is calendar access and RFC 6638 is a separate layer, so a plain CalDAV
  server stores the rewritten `PARTSTAT` correctly and emits no `REPLY` — the silent success
  `RsvpControls` exists to prevent, arriving from the transport instead of from a caller.
  `provider-caldav` asks at connect (`OPTIONS` → the `calendar-auto-schedule` token in the
  `DAV:` header); Graph, Google and JMAP are constants (`providers.md`).

  **Carrying a client-side `REPLY` is now implemented.** When `calendar_scheduling` is
  `false` the caller must send the iTIP object itself, and a `Draft` carrying a
  `DraftCalendar { ical, method }` assembles it as a conformant `text/calendar` alternative
  body part (RFC 6047 §2.4 — `imap-smtp.md`). `Capabilities::scheduling_submission` says
  which transports can: IMAP/SMTP, Graph and Google yes; **JMAP no, and it refuses the
  draft** rather than sending an unprocessable one (`jmap.md`). Read the two capabilities
  together — between them they answer whether a `ClientImip` account can answer *at all*.
  What the engine still does not do is **build** the `REPLY` object: there is no
  `Event` → iTIP serializer, and the answer keys to a `UID`/`SEQUENCE` the caller holds.

  **And "the server schedules" is still not "the organizer was told".** A capability is
  discovered once, at connect, and cannot say *…and it works*. Only the server knows that,
  after the fact, per answer — so an RSVP receipt carries
  `EventWriteReceipt::reply_delivery`, a neutral `ReplyDelivery` of `Delivered` / `Failed` /
  `NotReported` / `Unrecognized`. Two rules bind every caller:

  - **`NotReported` is not success.** Most transports never report, and one real CalDAV
    deployment reports a permanent failure on *every* reply while advertising
    auto-scheduling. Treating silence as delivery renders that failure to the user as "You
    accepted"; treating it as failure cries wolf on everyone else. Branch on
    `ReplyDelivery::failed()`, which is the only actionable state.
  - **Only CalDAV fills it in**, because only CalDAV has somewhere to put the answer (RFC
    6638 §3.2.9 `SCHEDULE-STATUS`, read back off the stored object). Graph returns `202
    Accepted` with no body and Google's `sendUpdates` is fire-and-forget — both confirm the
    *write*, never the notification — and JMAP cannot send iMIP at all. That is a genuine
    protocol difference, not an adapter gap: see `providers.md`. Those three own delivery
    end to end and surface their own failures to the user's mailbox, so there is nothing a
    host could usefully do with a verdict they cannot give.

  **The answer has to read back, too**, and that is a normalization rule, not a write
  concern: a projection holds **one participant per address**, with roles as a *set*
  (JSCalendar's model — `engine-ical`'s `party` module states it for iCalendar's separate
  `ORGANIZER`/`ATTENDEE` properties, and `provider-google`'s `participants` for Google's
  `organizer` object beside its `attendees[]` entry). An `ATTENDEE` with no `ROLE` carries
  `attendee` (RFC 5545 §3.2.16: the default is `REQ-PARTICIPANT`), never an empty set: the
  search index files a participant under the attendee axis by role. Emitting a synthesized organizer
  *beside* the attendee entry for the same person publishes two contradictory statuses for
  one address, and since only the attendee entry is what an RSVP writes, a host that looks
  its own address up can read an `accepted` it never gave. Google shipped exactly that bug
  and it presented as a broken *write* — the status looked frozen while every patch had in
  fact landed.

  **Which status survives the merge is a per-provider fact, and the two are opposite.**
  Google tracks the organizer's own `responseStatus` (it starts even a self-organized event's
  entry at `needsAction` and moves it on `events.patch`), so the attendee entry is
  authoritative there. Graph never records a response *from* an organizer and writes
  `"none"` in that slot, so adopting it would report the person who called the meeting as
  not having answered — the owner's implied acceptance stands instead, while `"none"` on a
  real guest still means `needs-action`. Both are proven by live tests against invitations
  the account did not organize; neither is a reading of a spec. Whether the organizer even
  appears in the attendee list also depends on **whose copy** it is: Graph omits them from
  the organizer's own copy and includes them in an invitee's.

  The guard on an RSVP is `EventRsvp::guard` — the revision the *caller* read, recorded in
  the outbox when the user answered — never the base event's current revision at drain
  time, and `None` means "answer unconditionally". CalDAV and Google both read the intent's
  guard; Graph cannot send one at all (its action endpoint takes no `If-Match`, so it
  advertises a weaker `RsvpControls::guard`).
- **Security.** Scheduling messages are hostile input. Validate `ORGANIZER` and
  attendee identities against the message's authenticated sender (From / DKIM /
  authenticated submission) before applying anything; never auto-apply changes
  from an unauthenticated or mismatched sender. **Implemented** as the trust gate
  that runs **first** in `reconcile`: `SchedulingMessage::trust` →
  `evaluate_imip_trust` rejects an unauthenticated or identity-mismatched message
  (`ScheduleAction::Rejected`) before its contents are considered.

**Deferred (documented, not bugs):** (1) **driving `reconcile`/apply from a real
sync** — the part *fetch* is done (`Engine::message_scheduling`, below), but no
sync pass feeds it into `reconcile` and applies the result; (2) **`ClientImip`
local-origin persistence** — storing a brand-new inbound `REQUEST` as a local
event has no provider-less single-event store path yet (the store's writes are
sync- or outbox-mediated), so the apply helpers run but persisting a
not-yet-on-a-server event waits on that path; (3) the **CalDAV Scheduling Inbox**
`REPORT` (RFC 6638) — the live suite reads the inbox over raw DAV rather than
through the provider, which is exactly the gap; and (4) an **`Event` → iTIP
serializer**, so a caller composing a client-side `REPLY` still writes the
iCalendar itself. **Carriage** of that reply is no longer deferred (#105): see
`Capabilities::scheduling_submission` above.

The `ServerAutoSchedule` RSVP path (now behind the neutral verb) is fully wired,
offline-tested end to end, **and live-proven**: `provider-caldav`'s scheduling
suite runs a real two-party exchange against Stalwart's auto-scheduler and
asserts that the organizer's own copy comes back accepted, with no client-side
iTIP delivery of any kind. `caldav.md` → "What auto-scheduling actually does"
records the server behaviours that run pinned down, several of which contradict
the obvious assumption (the attendee's copy appears at a server-minted href; an
organizer's `DELETE` tombstones rather than removes; the server also *mails* both
parties).

**Reading an invitation out of mail: what really arrives.** The read is
`Engine::message_scheduling` — it finds the `text/calendar` part in the MIME tree,
decodes it (base64, quoted-printable and declared charsets all occur), parses it
with the one hardened parser, and returns it alongside two lists that are trusted
differently: the addresses the message was **delivered to** (`delivered_to`: the MTA
`Delivered-To`/`X-Original-To`/`Envelope-To` headers, each naming this mailbox), which
is what makes an invitation to an alias work with no configuration, and the addresses
it was **addressed to** (`addressed_to`: `To:`/`Cc:`). An organiser addresses an
invitation to every attendee, so an `addressed_to` match says only that the user is
*one of* them; a host that answered as the first attendee found there would answer as
a colleague. A payload that will not parse yields `None`, never an error; the
mail is still readable. Two things a real server-authored invitation taught us
(fixture: `engine-api/tests/fixtures/stalwart-invitation.eml`):

- **A genuine `METHOD:REQUEST` can arrive as a dispositioned attachment.** Stalwart
  sends the calendar part as a top-level sibling in a `multipart/mixed` carrying
  `Content-Disposition: attachment; filename="event.ics"` — not as an
  undispositioned `multipart/alternative` body part. So `from_inline_body` answers
  "was this a body part" and nothing more: the RSVP gate is a scheduling `METHOD`
  **plus** an `ATTENDEE` matching one of the account's own addresses, and a host
  that gated on `from_inline_body` instead would discard every such invitation. The
  corollary is that `event.ics` keeps its attachment chip — the suppression rule
  hides the *undispositioned* iMIP body part (the Gmail/Outlook shape), and must not
  hide a file the sender marked as one.
- **Assume nothing about how tidily the payload is encoded.** That same part is
  quoted-printable, its Windows `TZID` is DQUOTE-quoted *and* QP-escaped, and its
  `ATTENDEE` line is folded mid-`mailto:` (`mailt` + CRLF + ` o:carol@…`). Unfold or
  decode wrongly and the attendee address becomes `mailt`, which matches nobody —
  the invitation silently stops being *mine* and no RSVP is offered.

## Importing a meeting schedules nothing

Storing a meeting on a server that auto-schedules (RFC 6638) is what makes the server send its
invitations, so an *import*, which stores what a source already held, must say that nobody is to
be told. On iCalendar that is `SCHEDULE-AGENT=CLIENT` on every `ORGANIZER` and `ATTENDEE` of every
component, overrides included (RFC 6638 §7.1); a `VALARM`'s `ATTENDEE` names who a reminder mails
and is not a scheduling party. `engine_ical::import_object` is the one place that rewrites an
object that way, keeping every other byte. The parameter stays in the stored object, so the server
does not schedule the meeting later either, while the client that edits it keeps the parameter.
Proven live with a control (`caldav.md` → "Import").

## JSCalendar ↔ iCalendar boundary

- The normalized projection is JSCalendar-shaped. iCalendar from CalDAV is
  converted into it; JMAP supplies JSCalendar directly.
- The conversion is **lossy**: `VALARM`↔alerts nuance (action, repeat),
  properties with no JSCalendar peer (some `X-` properties and parameters),
  `ATTACH`, certain `ROLE`/`PARTSTAT` edge cases, and some
  `RECURRENCE-ID`/`THISANDFUTURE` semantics.
- Providers also express recurrence structurally rather than as `RRULE` text —
  Microsoft Graph uses a `patternedRecurrence` with series-master / occurrence /
  exception items and a separate cancelled-occurrence list. Normalization maps
  Graph's structured form, Google/iCalendar `RRULE` strings, and JSCalendar
  `recurrenceRules` into one override/exclusion model; round-trips use raw. Graph
  names an occurrence by its date in the series' own zone, which is why the adapter
  reads a master in that zone (`graph.md` → "Calendar"). **Google** returns masters
  with an `RRULE` (parsed by the shared `engine_core::calendar::parse_rrule`) and an
  overridden occurrence as a separate entry carrying `recurringEventId`
  (`google.md` → "Google Calendar").
- **The rule renders back out through one shared function too.**
  `engine_core::calendar::format_rrule` is the inverse of `parse_rrule` and the only
  place an `RRULE` value string is built, for every transport that carries one
  (iCalendar/CalDAV, Google's `recurrence` array). It emits a canonical spelling —
  parts in a stable order, RFC 5545 defaults (`INTERVAL=1`, `WKST=MO`) omitted — so
  the same rule always produces the same bytes.
  `parse_rrule(format_rrule(rule, …)?)` is the identity; the reverse is **not**, and
  is not meant to be, because the parser normalizes. Preserving the original bytes
  stays the raw payload's job.

  Two things it will not approximate, because either would store a *different*
  series and report success:
  - A **non-Gregorian** rule (`RSCALE`, RFC 7529) is an error. Dropping the `RSCALE`
    would silently make it Gregorian, against this document's own "preserved raw,
    never expanded" rule.
  - **`UNTIL` is read the same way round.** `parse_rrule` keeps a UTC `UNTIL` as its UTC wall
    clock, having no tzdata. Every reader of an `RRULE` string goes through
    `engine_ical::parse_series_rrule`, which reads that clock as the wall clock it is in the
    series' zone (the iCalendar reader, Google's `recurrence` lines, the series-shift patcher),
    so a series west of UTC does not end a day late nor one east of it a day early. A new
    reader calls it, not `parse_rrule`.
  - **`UNTIL` is not rendered from the rule alone.** `RecurrenceBound::Until` holds a
    wall clock in the event's zone, while RFC 5545 §3.3.10 requires UTC whenever
    `DTSTART` is zoned or UTC — and resolving a wall clock through a zone needs
    tzdata, which `engine-core` deliberately does not have. So the caller states the
    form through `UntilForm` (`Date` / `Floating` / `Utc(instant)`) and resolves the
    instant itself. A series ending on the wrong day for readers in another zone is
    the bug that shape makes unrepresentable.
- **Creating a recurring event: one rule, four renderings.** `EventDraft::recurrence` is the
  neutral intent; each adapter renders it in its own vocabulary, and none of them shares a
  line of code with another beyond `format_rrule`:

  | Provider | Rendering | `UNTIL` |
  |---|---|---|
  | CalDAV | an `RRULE:` line via `format_rrule` | **UTC** — needs the resolved instant |
  | Google | the same string, in the `recurrence` array | **UTC** — needs the resolved instant |
  | Graph | a structured `patternedRecurrence` (`cal_recur_render`) | a plain `endDate` **date** |
  | JMAP | a JSCalendar rule object (`calendar_rule`) | a **local** wall clock |

  The `UNTIL` column is why `DraftRecurrence` carries a resolved instant beside the rule:
  two of the four transports need one, and no adapter carries tzdata. An adapter that needs
  it and does not have it **refuses the write** rather than emitting a local clock an RFC 5545
  reader would misread — a series that ends a day early for everyone outside the authoring
  zone is worse than a save that failed.

  **Graph's pattern set is narrower than `RRULE`, and the renderer refuses rather than
  approximates.** Every Monday of a month with no ordinal, two different days-of-month, a
  `BYSETPOS`, a sub-daily frequency, a negative `dayOfMonth`: each is an error naming what
  could not be expressed, because the nearest Graph pattern is a *different series* stored
  as if it were the same.
- **Changing or removing the rule is `EventPatch::recurrence`, and it is series-only.** Three
  states, like every other optional property: not mentioning recurrence leaves the series
  alone, `Set` replaces the rule (or gives a one-off its first), `Clear` turns a series back
  into a single event. A recurrence edit paired with a
  `PatchTarget::Instance` is an **error** on every adapter — an occurrence has no rule of
  its own, it is one instance *of* a rule, so there is nothing the pairing could mean.

  | Provider | Set | Clear |
  |---|---|---|
  | CalDAV | rewrite/insert the master's `RRULE` line | drop `RRULE`/`RDATE`/`EXDATE`/`EXRULE` **and every `RECURRENCE-ID` component** |
  | Google | the `recurrence` array | an empty array (`null` also works — measured) |
  | Graph | the structured pattern | `null` |
  | JMAP | the `recurrenceRule` object | `null` (RFC 8620 §5.3 removes a property) |

  **CalDAV's clear has to take the override components with it**, and that is the one part of
  this that is not obvious. An override whose master no longer recurs is not inert: the reader
  folds it into the event's override map either way, and the expander materializes an override
  on a non-rule instant as an *added* occurrence. Left behind, "does not repeat" would keep
  drawing every occurrence the user had ever edited.

  A **replacement**, by contrast, deliberately leaves `EXDATE`, `RDATE` and the overrides
  alone. Those record what the user did to individual occurrences, and on CalDAV, JMAP and
  Google they survive a rule change. **Graph is the exception and discards them** — Outlook's
  own behaviour, measured — which is a property of that transport rather than of the edit, so
  it belongs in a host's confirmation copy rather than in a refusal here. That, and the two
  other ways a series edit can cost the user their per-occurrence work, is what
  `Capabilities::override_survival` states (below).
- **What a series edit does to the user's per-occurrence changes is four different policies,
  so it is a capability rather than a rule.** Every transport folds a per-occurrence change
  into the same `Recurrence::overrides` map, and on *every* one a property the override never
  set still follows the master — that is the JSCalendar patch model, and it is not in
  question. What differs is what happens to the override itself:

  | | CalDAV | JMAP | Graph | Google |
  |---|---|---|---|---|
  | The master's **start/end** moved | survives | survives | **destroyed** | **destroyed** |
  | The **rule** changed | survives | survives | **destroyed** | survives |
  | A property the override **set for itself** (its title) | kept | kept | kept | **clobbered** |
  | The master **deleted** | resource goes | object goes | occurrence `404`s | instances go `cancelled` |

  **On CalDAV and JMAP, "survives" a move means the override is moved with the series.** An
  override and an exclusion name their occurrence by its *original* slot (`RECURRENCE-ID`,
  `EXDATE`, the `recurrenceOverrides` key), so moving the series' start gives its occurrences
  other names. One left at the old name names nothing: the occurrence it was made for comes
  back, the override is drawn beside it as an added occurrence, and an exclusion excludes
  nothing. Both adapters therefore re-key every override and exclusion of a series whose start
  moves, by `engine_core::calendar::SeriesShift`: the slots move by what the move did to the
  *rule's* slots, which is only the time of day for a rule that names its days (`BYDAY`,
  `BYMONTHDAY`, `BYYEARDAY`, `BYWEEKNO`) and only the day for one that names its hours. An
  override the user moved keeps the time they gave it; one still at its slot (a JSCalendar
  patch without a `start`, an iCalendar override whose `DTSTART` is its `RECURRENCE-ID`) moves
  with it. Observed on Stalwart before the re-keying: one occurrence drawn twice after the whole
  series was dragged, while the live survival tests passed, because they read the override at
  its old key.

  `engine_provider::OverrideSurvival` is that table as an adapter constant, and each adapter's
  live suite re-runs the experiment against its own server rather than trusting the row —
  `OverrideSurvival::kept()` is the CalDAV/JMAP answer and the one a new transport should have
  to depart from deliberately. A host reads it **before** offering the edit and pairs it with
  whether the series actually has overrides: a clean series is never warned about, which is
  what keeps the warning worth reading. Two of the three flags say "your work goes back to the
  pattern"; `clobbers_own_fields` needs its own sentence, because nothing is unscheduled —
  something is silently retitled.
- **Rule:** `RawIcal` and `RawJsCalendar` are preserved beside the projection
  (model invariant). Provider writes round-trip from raw plus targeted patches,
  never by re-serializing the lossy projection. The projection exists for
  display, search, and engine logic and is explicitly **not**
  round-trip-authoritative. The CalDAV write slice enforces this — a `PUT` carries
  the round-tripped `RawIcal`, locked by a test that an updated event's `X-`
  property and `VALARM` survive on the wire (`caldav.md`).

## Writing an event as iCalendar

A host that stores an event somewhere else (a migration into CalDAV), exports it (`.ics`) or
hands it out (a download) needs the event as one RFC 5545 calendar object.
`engine_ical::ical_document` is the one answer to which document that is: the bytes the event
was read from when it came from iCalendar (CalDAV, an invitation), since the projection is
lossy and the raw is the round-trip authority (above), without its `METHOD` (a stored object
has none, RFC 4791 §4.1; the same line `import_object` drops); otherwise `serialize_event`,
which writes the projection. The bytes are the document **as read**, not the projection after
a host's edits: a host that edits the projection writes it with `serialize_event`. An event read from **JMAP** has JSCalendar, not iCalendar, so it gets
the serialized projection too, and an override its server handed over as a deep patch the
projection cannot apply is named rather than written.

`serialize_event` writes what iCalendar can carry, each rule through the code that already
states it (`format`, `scheduling_write`, `conference_write`, `format_rrule`):

- The master `VEVENT`: `UID`, `DTSTAMP` (when the event last changed, so the same event writes
  the same bytes), `DTSTART`/`DTEND` in the event's own form, `SUMMARY`, `DESCRIPTION`, one
  `LOCATION` (several are joined, as Outlook joins them; a sole location's coordinates are its
  `GEO`), `STATUS`, `TRANSP`, `CLASS`, `PRIORITY`, `SEQUENCE`, `CATEGORIES`, `COLOR`, `CREATED`,
  `LAST-MODIFIED`, `ORGANIZER` and `ATTENDEE` with `CN`, `CUTYPE`, `ROLE`, `PARTSTAT` and `RSVP`,
  a `CONFERENCE` per way in, `RRULE` (a zoned `UNTIL` in UTC, resolved through the bundled tzdb),
  `EXDATE` per exclusion, `RDATE` per override the rules do not make (asked of the expander), and
  a `VALARM` per reminder. No `SCHEDULE-AGENT`: an importer adds it (above).
- One `RECURRENCE-ID` `VEVENT` per overridden occurrence, restating everything the occurrence
  shares with the series. RFC 5545 §3.8.4.4 makes the component *be* the occurrence, so a
  reader other than this engine takes a property left off it as absent there.
- A `VTIMEZONE` for every zone it names, from the same tzdb the expander resolves through
  (`engine_recurrence::zone_transitions`): the offsets from the one in effect at the first use
  are listed one by one until the zone settles into rules that repeat each year, and from there
  each rule is written once with a yearly `RRULE`, so a series without an end is right however
  far it runs. A zone the tzdb does not hold (Graph's legacy `tzone://Microsoft/Custom`) cannot
  be defined, and the write is refused. An event an adapter read in UTC for want of its zone
  (`Event::source_zone`, Graph's series in a custom zone) is written in UTC and names `timeZone`
  in `left_out`; across a daylight-saving change of the zone it left, a later occurrence is an
  hour off in local time, and one near midnight can land on the previous or the next local day.

What the projection holds and iCalendar does not is named in `EventIcal::left_out` as a path:
`keywords`, `kind`, `timeZone`, `useDefaultAlerts`, `excludedRecurrenceRules` (deprecated `EXRULE`), several
`locations` as several, a participant without an address, an alert that e-mails (iCalendar
names its recipients) or has an unknown trigger, and an override path `Event::overridden` could
not apply.

`left_out` names **fields, never content**: an unread patch path loses every id and set member
(`participants/<id>/name` is `participants/name`, `categories/Red` is `categories`), and what
the series leaves out and an occurrence inherits (`useDefaultAlerts`, several `locations`, an
unwritable `alerts` or `participants`) is named once, under the series, not for each
occurrence. An override's reminders and parties are written whole (no `VALARM` is none).
Participant and reminder **order** is kept: a JSON object iterates by key, so the ids of an
override patch are zero-padded to the width of the largest (`p01`…`p12`), and
`fidelity::differences` compares both lists in order. Proven both ways: every field `engine_ical::fidelity::differences` compares reads back
equal from the document (`engine-ical`'s `export_tests.rs`, and a work tenant's Graph events in
`provider-graph`'s `cal_export_tests.rs`), and from three CalDAV servers after an import
(`provider-graph/tests/live_calendar_export.rs`).

## Calendar provenance

`Calendar::provenance` (`CalendarProvenance`, open: `own`, `shared`, `subscribed`,
`generated`) says whose calendar this is to the account. It is not `Calendar::access` (what
the account may do there) and not `owner` (an address): a host decides from it what to offer
(remove, unsubscribe, copy in a migration, treat as read-only) and a calendar stored before it
existed reads `own` until the next sync. Each adapter decides it from what its server says:

| Adapter | Own | Shared | Subscribed (read-only feed) | Generated (service) |
|---|---|---|---|---|
| Graph | `canEdit`, not `isSharedWithMe` | `isSharedWithMe` with an `owner` | no `owner` and not `canEdit` (measured: an `.ics` feed has `owner: null`, `isRemovable: true`) | not `canEdit` and not `isSharedWithMe` (Birthdays; no measured account had one) |
| CalDAV | writable, in the account's own home | `CS:shared` resourcetype, a `DAV:owner` that is not the account's principal, or no write privilege (SabreDAV says no more of a read-only share) | `CS:subscribed` resourcetype | never: no standard marker, and no server's fixed href is special-cased |
| JMAP | the credential's own account | the client is bound to an account with `isPersonal: false` | never: the JMAP Calendars draft has no feed | never |
| Google | `primary`, or `accessRole: owner` | a lesser `accessRole` | id `…@import.calendar.google.com` | id `<name>#<kind>@group.v.calendar.google.com` (`en.dutch#holiday@…`, `addressbook#contacts@…`) |

Known approximations: a Google calendar another user granted `owner` reads as `own`, and a
CalDAV calendar the account may not write reads as `shared` even where a server keeps it as a
feed without `CS:subscribed`.

## Editing an event: the targeted patch

The targeted patch the rule above demands is **implemented on both calendar transports**,
and they implement it in opposite ways — which is exactly why the engine models the *intent*
and not the surgery. A host states an `EventPatch` (what changed) and a `PatchTarget` (on
which occurrence), both in `engine-provider`, and the adapter does the rest:

- **CalDAV** has no partial write: `PUT` replaces the whole resource, so the **client** must
  do the surgery. `provider_caldav`'s structural patcher takes the stored `RawIcal`, changes
  only the properties the user changed, and leaves every other byte alone — the original
  folding, the line terminators, the properties it has never heard of. All of RFC 5545 line
  folding, `DTEND`-vs-`DURATION` exclusion and `SEQUENCE` bookkeeping lives there.
- **JMAP** `CalendarEvent/set` `update` *is* a patch (a JSON-pointer PatchObject), so the
  **server** does the surgery. There is no JSCalendar serializer in `provider-jmap`, and none
  should be added. Verified live, not assumed: an `update` of `title` alone leaves the zone,
  the duration and the recurrence untouched (`jmap.md`).

Read `caldav.md` → "CalDAV writes" and `jmap.md` → "Calendar writes" for the two renderings;
this section fixes the *semantics* they share.

- **A meeting draft owns its invitation.** `EventDraft::meeting` carries one explicit
  organiser and at least one required or optional invitee. Addresses are validated and
  canonicalised. Duplicate invitees and an organiser repeated in the roster are refused.
  CalDAV renders `ORGANIZER` and `ATTENDEE`; JMAP resolves the organiser through
  `ParticipantIdentity/get`; Graph and Google render their attendee arrays.
- **A roster edit is a whole-series operation.** `EventPatch::invitees` carries address
  removals and invitee upserts. It cannot target one recurrence instance or edit the
  organiser. Each adapter starts from the stored raw event, so accepted or declined states,
  opaque participant ids and unknown fields survive a role or name change. Adding an
  invitee starts them in the provider's unanswered state.
- **Storage and delivery remain separate facts.** Graph and Google schedule every create,
  roster update and delete. JMAP requests `sendSchedulingMessages` on every such write.
  CalDAV relies on RFC 6638 only when `calendar_scheduling` is advertised. A plain CalDAV
  server stores the meeting but does not notify its invitees; organiser-side client-iMIP
  delivery is not yet an engine workflow.

- **Never rebuild a document to update it.** A create-path serializer emits only the handful
  of properties it knows about. An update that went through one would delete the recurrence
  rule, the attendees, the location, the alarms and the timezone from the user's calendar,
  and report success while doing it. This is the single most destructive thing the calendar
  layer can do, which is why create and update are **different verbs with different inputs**
  — and why the CalDAV patch path refuses outright if it has no stored raw to patch, rather
  than falling back to rebuilding.
- **Which occurrence an edit lands on is the user's decision, not a default.** A drag on
  Tuesday's standup is either a move of *that occurrence* or of *every Monday from now
  to eternity*. `PatchTarget` therefore has no default:
  - `Series` edits the series itself — every occurrence moves. (iCalendar: the master
    `VEVENT`. JSCalendar: the top-level object. A move of its start also re-keys the overrides
    and exclusions, on both: see `OverrideSurvival` above.)
  - `Instance(recurrence_id)` edits one occurrence, named by its **original** start — its
    identity within the series, not where it is being moved to. (iCalendar: the
    `RECURRENCE-ID` override `VEVENT`. JSCalendar: the `recurrenceOverrides` entry keyed by
    that start, RFC 8984 §4.3.3.) The recurrence id must be in the series' own time form: a
    zoned series is not overridden by "the same moment" expressed in UTC — that keys an
    override the series has no instance at, a silent no-op.

  A host that does not ask the user which one it meant will eventually rewrite someone's
  weekly standup for all time.
- **Naming one occurrence takes more than a wall clock.** `PatchTarget::Instance` and a
  per-occurrence delete both carry an `Occurrence`: the **original start**, in the series' own
  time form, plus the same moment as an **instant** where the caller could resolve one. Three
  of the four transports need only the wall clock — iCalendar's `RECURRENCE-ID`, JSCalendar's
  `recurrenceOverrides` key, and the local date at the end of a Graph occurrence id — but
  Google addresses an occurrence by that start **in UTC**, and resolving a wall clock through a
  zone needs tzdata no adapter carries. So the caller states it, exactly as a recurrence ending
  at a wall clock states its own resolved bound.
- **On Graph and Google, editing one occurrence is unguarded.** Both patch a *derived* id, and
  that occurrence is a resource with a revision of its own which the series' `ETag` is not —
  sending it would fail the precondition on an occurrence nobody had touched. CalDAV and JMAP,
  which express the same edit as a change to the series, keep the series' guard. Same intent,
  different concurrency: read
  [`Capabilities::calendar_write_guard`](engine_provider::Capabilities::calendar_write_guard)
  for what a guard is worth, and know that on those two it is worth nothing for an occurrence.
- **Materializing an override the series does not have yet is *not* uniform, and the neutral
  type must not pretend it is.** CalDAV has to do it by hand: copy the master's `VEVENT`
  (attendees, alarms, `X-` props and all), drop its series-level `RRULE`/`RDATE`/`EXDATE`
  (RFC 5545 §3.8.5 — an override describes one instance), splice in a `RECURRENCE-ID`, and
  land the patch on the copy. That copy inherits the master's `DTSTART`/`DTEND`, which are
  the **first** occurrence's times, so a CalDAV split additionally **requires the
  occurrence's own start *and* end** on the patch — deriving them would mean expanding the
  recurrence rule, which `provider-caldav` does not do (that is `engine-recurrence`). Pass
  them unchanged when the edit is not a move. Left to guess, the override claims the series'
  opening slot: it once produced an override running from 26 Jan 14:00 to 5 Jan 10:00, a
  negative duration the reader then silently discarded as malformed — so the user's move
  simply vanished.

  A **JMAP** server materializes the override itself from a `recurrenceOverrides` entry
  keyed by the original start and needs neither. So this is a CalDAV *requirement*, documented on
  `PatchTarget::Instance` as one — not a promise the neutral contract makes.
- **A move must not silently convert the value's form.** The new `DTSTART`/`DTEND` must
  be zoned in the same zone / floating / all-day as the value it replaces, or the patch
  is an `Err`. Resolving a zoned event to an instant and writing back UTC moves it for
  every reader in another zone; writing an all-day event as timed turns a day into an
  instant. Shift the **wall clock** of the event's current start (the projection
  preserves the zone and the all-day flag — that is what it is for), never a resolved
  instant. An all-day `DTEND` is **exclusive**: a one-day event on the 1st ends on the
  2nd.
- **Staged: `THISANDFUTURE`.** Splitting a series at a point (this occurrence and all
  later ones) needs the master's `RRULE` rewritten with an `UNTIL` and a second master
  minted — a different operation from overriding one instance, and not implemented. A
  host offering the usual three-way "this / this and following / all events" prompt has
  the first and third today.

## Removing one occurrence

**"Delete this" is two requests on a recurring event**, and only the user knows which, so
`DeleteTarget` has no `Default` — the same rule, and the same reason, as `PatchTarget`.

**On only two of the four transports is it a delete at all.** An occurrence is not a stored
object; the series is. So CalDAV and JMAP *edit the series* to say the occurrence is gone,
while Graph and Google address the occurrence by an id they **derive** and `DELETE` that.

| | How it is expressed | The id, where there is one |
|---|---|---|
| **CalDAV** | `PUT` the series with an `EXDATE` (RFC 5545 §3.8.5.1), guarded by its `ETag` | — |
| **JMAP** | `update` marking the occurrence `excluded` in `recurrenceOverrides` (RFC 8984 §4.3.3) | — |
| **Graph** | `DELETE` the occurrence | `OID.<seriesMasterId>.<local date>` |
| **Google** | `DELETE` the occurrence | `<eventId>_<original start, UTC basic>` |

Three things follow, and each has bitten:

- **The exclusion must take the user's override with it.** On CalDAV the `RECURRENCE-ID`
  component has to be deleted alongside the `EXDATE`, and on JMAP the `excluded` entry
  *replaces* whatever override was there (an excluded override may carry nothing else). An
  override on an instant the rule no longer produces is not inert — the expander materializes
  it as an **added** occurrence — so a leftover keeps drawing the occurrence the user just
  deleted, at the time they had moved it to. Watched to fail: with the CalDAV half reverted,
  the live suite reads the deleted occurrence back as a patch at 14:00.
- **A derived id that names no occurrence answers `404`, which an idempotent delete reads as
  "already gone".** So a mis-derived id reports a delete that never happened. Measured on
  both: `DELETE OID.<master>.<a date the rule skips>` → `404 ErrorItemNotFound`; Google
  likewise. That is why the live tests assert on what the server says changed, never on the
  call returning `Ok` — and why Google's id is built from a **resolved instant** the caller
  supplies (`Occurrence::at`), not from the wall clock: the two differ by the zone's offset,
  so a wall clock written as UTC names a different occurrence, or none.
- **The guard cannot travel to a derived id.** `EventDeletion::guard` is the *series'*
  revision, and on Graph and Google the occurrence is a separate resource with a revision of
  its own — sending it would fail the precondition on an occurrence nobody had touched. Those
  two removals are therefore unconditional. CalDAV and JMAP, editing the series, keep the
  guard the series has.

**Reading a changed occurrence back is a per-transport problem, and every transport now
solves it into the same map.** CalDAV states one as a `RECURRENCE-ID` component and JMAP as
a `recurrenceOverrides` entry, both inside the series' own object; Google states it as a
**separate entry** carrying `recurringEventId` and `originalStartTime`, which
`provider-google` folds onto the series once the pass is in (`google.md`). Graph splits it in
two — an edited occurrence is an `exception` entry naming itself in `occurrenceId`, a removed
one is a string in the master's `cancelledOccurrences` and appears nowhere else — so
`provider-graph` re-reads each series master to get the second half (`graph.md`). All four
therefore reach the expander as the same `Recurrence::overrides` map, keyed by the
occurrence's **original** start.

**The patch itself is assembled by one builder, not by each adapter.**
`engine_core::calendar::OverrideBuilder` names the fields an occurrence may change about
itself — where it is, how long it runs, what it is called, its own notes and room, whether
the organizer called it off, who takes part and how each answered, whether it blocks time,
its privacy, priority, categories and reminders — and spells each as its JSCalendar key.
`Event::overridden` reads the same keys back onto a copy of the master, so a host (or the
iCalendar writer) gets the occurrence as the override makes it, and names any path it cannot
apply instead of guessing (a deep JSON-pointer patch a JMAP server handed over). CalDAV and
Graph read every one of those fields; Google reads the first six. Three adapters
had been assembling those keys by hand and had drifted: an occurrence's **notes and
location** were dropped on CalDAV, Google and Graph, and an **all-day** occurrence moved to
another date lost its move on CalDAV alone. A field added here reaches every transport at
once, which is the only way "an override reads the same whichever door it came in" stays
true. JMAP is deliberately not a caller: its server hands over a JSCalendar patch already,
and passing it through carries strictly more than the builder knows how to name.

Two consequences worth knowing. A transport with one scalar location still projects a
JSCalendar `locations` **map** — RFC 8984 has no scalar — so it reads like the JMAP
pass-through beside it. An **override restates its instance** (RFC 5545 §3.8.4.4, a complete
`VEVENT`) for who takes part, the reminders, free/busy, privacy, priority and categories: a
`VEVENT` without `VALARM` is an occurrence with its reminders off, and reads as `alerts: {}`
where the series has some, and likewise for `ATTENDEE`, `CLASS`, `PRIORITY` and `CATEGORIES`.
The patch holds such a key only where it differs from the master, so an occurrence that
changes nothing stays near-empty and the writer's "reminder off" is the reader's. For the text
and the place (`SUMMARY`, `DESCRIPTION`, `LOCATION`) an **absent** property still means
"unchanged": Stalwart's own JSCalendar projection of those same bytes reads them as a patch,
and so does the expander, so the engine follows that rather than keeping two readings of one
document. (An occurrence whose own notes were removed therefore reads with the series' notes;
`OverrideBuilder` has no way to say "none".)

⚠️ **Graph's occurrence names are in the series' own zone, and the master is read in it.**
`OID.<master>.<date>` does not follow `Prefer: outlook.timezone` while the event's `start`
does, so a series read in one zone and named in another keys its overrides on the wrong day —
by a whole day, for anything near midnight. A removed occurrence `404`s, so
`provider-graph` asks for the master in its own `originalStartTimeZone` and the two agree by
construction. Every other timed Graph event is moved to its authoring zone too, from the
bundled tzdb (`graph.md`, "A timed event is stored in the zone it was authored in").

## Conferences

`Event::conferences` holds the meetings an event can be joined at, one
`Conference` per meeting with every way in it offers (a join link, dial-in numbers, a SIP
address, each with its codes), the service it runs on and how it came to be on the event.
The formats split two ways, and the model takes the second shape because it is what a person
sees:

| Format | Shape | Read by |
|---|---|---|
| iCalendar `CONFERENCE` (RFC 7986 §5.11) | flat list of URIs | `engine-ical`'s `party` → `group_flat` |
| JSCalendar `virtualLocations` (RFC 8984 §4.2.6) | flat map of URIs | `provider-jmap`'s `calendar_conference` → `group_flat` |
| Google `conferenceData` | one meeting, `entryPoints[]` | `provider-google`'s `cal_conference` |
| Graph `isOnlineMeeting` + `onlineMeeting` | one meeting, `joinUrl` + numbers | `provider-graph`'s `cal_conference` |

- **Grouping a flat list** (`engine_core::calendar::group_flat`): each web URI starts a
  meeting; a `tel:` or `sip:` URI joins it when the list holds exactly one web URI and stands
  alone otherwise, since nothing in either format says which meeting a number dials into.
- **Origin.** `Native` is a meeting the calendar server made and keeps: Google's
  `hangoutsMeet` (with `pending`/`failure` read from `createRequest.status`) and any Graph
  online meeting. Both are removable, each its own way (below, "Writing a meeting").
  `Attached` is a meeting stored in a field built for it that the server did not make:
  `CONFERENCE`, `virtualLocations`, a Google `addOn`. `Detected` is one found elsewhere
  (below).
- **Service** comes from the server where it names one (`hangoutsMeet`,
  `onlineMeetingProvider`) and otherwise from `ConferenceService::recognise`, which matches
  each service's *meeting* URL shapes only, never its bare domain. `None` means neither said.
- **`ConferenceUri`** admits `https`, `http`, `tel`, `sip` and `sips`, and a web URI only
  with a host and no credentials. A host opens this value when a person asks to join, so an
  entry with any other value is left out of the projection; the raw payload keeps it.
  The iCalendar reader unescapes a `CONFERENCE` value before parsing it: Stalwart 0.16 serves
  a dial-in's pause as `\,`, and a URI never holds a backslash.
- **Keys** name a conference for a later edit: the `virtualLocations` map key, the field
  name where the provider allows one conference (`conferenceData`, `onlineMeeting`), else
  the first URI.
- **Detection** (`engine_core::calendar::add_detected`, run by every adapter after its
  conference fields): the vendor properties Google's and Microsoft's invitations carry
  (`X-GOOGLE-CONFERENCE`, `X-MICROSOFT-SKYPETEAMSMEETINGURL`; iCalendar only, since JMAP
  does not carry them), then a location that is only a web link, or a meeting link in one,
  then a meeting link in the description. In a description only a link `recognise`
  names counts, and a link written inside another is part of it: Google Calendar wraps
  every link in an invitation's description as `https://www.google.com/url?q=https://…`, and
  the copy inside carries Google's parameters. A Teams link is a meeting only under `/meet/`
  or `/l/meetup-join/`; the meeting's chat (`/l/chat/`) and options page sit beside it. Graph detects in the whole `body`: the sync
  reads it as text, each link kept as `label<url>`, and one that arrives as HTML holds its
  links in `href`s. A link joins a meeting already held
  (`Conference::joined_at`) when `ConferenceUri::same_meeting` says so (host and path,
  escapes compared without case, and one query holding every parameter of the other), or
  when it runs on the service of a `Native` meeting or one a vendor property names, which is
  the event's one meeting there:
  a work tenant's Teams `joinUrl` (and `X-MICROSOFT-SKYPETEAMSMEETINGURL`) is the long
  `meetup-join` link and its body the short `meet/<id>?p=` one. A detected meeting takes
  the fullest link any place writes for it (`ConferenceUri::fuller_than`), so a location's
  bare Zoom link gives way to the description's one with its `pwd`; a stored or server-made
  meeting keeps its own. Stalwart, SabreDAV
  and Nextcloud all keep `X-GOOGLE-CONFERENCE` over CalDAV (the seed's
  `meeting-attendees.ics`).
- **Notes.** `Event::notes(shown)` is the description without each meeting block an
  invitation writes that repeats a conference the caller shows: a block goes when a link in it
  joins such a conference (`Conference::joined_at`), or when it holds no link at all. Any
  other block stays, because it is then the only place its meeting appears, so the caller
  passes the same rule it uses to show a conference. Teams writes two shapes: between rules (a line of
  underscores, a first line naming "Microsoft Teams", a closing line of underscores at least
  as long as the opening one, since shorter rules separate the block's own sections), and,
  as a work tenant does today, appended with no rule above it (a heading naming "Microsoft
  Teams" whose next line holds the meeting link, running to the end of the text). Google's
  has `-::~:~::~:~…::-` above and below. A block without its closing line runs to the end,
  because a preview cuts it off (Graph's `bodyPreview`, the description of a body read as
  HTML). `description` itself stays the server's text, since edits are computed
  against it.
- **Graph's stand-in location.** Exchange gives an online meeting a location named after the
  provider in the organiser's language ("Microsoft Teams-vergadering") with no address or
  coordinates. A typed location has the same shape, so the brand in the name is the test
  (a booked `conferenceRoom` is always kept), and the projection, an occurrence's
  included, leaves it out. An iCalendar copy of the invitation carries it as plain
  `LOCATION` text, which is kept, since nothing there tells it from a typed one.
- **Dial-in numbers.** `EntryPoint::phone_number` is the number a person reads for a `tel:`
  way in: the server's label when it is written as a number (Google's and Graph's are), else
  the URI's number without its parameters and without what is dialled after the call connects
  (`tel:+14255550100,,123456789#`). A JSCalendar `name` such as "Dial in" names the way in,
  not the number. `ConferenceUri::dialled_after_pause` is that remainder (`123456789#`), the
  PIN of a way in whose only copy of it is its URI.
- **Occurrences** read the master's conferences; no override carries its own.
- **Which calendars make one** is the server's to say, per calendar, never the account
  kind, and is read with the calendar list into `Calendar::native_conferences`: Graph's
  `allowedOnlineMeetingProviders` (`teamsForBusiness` is Teams) and Google's
  `conferenceProperties.allowedConferenceSolutionTypes` (`hangoutsMeet` is Meet). A
  subscribed or shared Exchange calendar lists nothing, and a Workspace admin can switch Meet
  off. Retired services a server still names (Skype, Skype for Business, classic Hangouts)
  are left out. The list does not depend on `access`: Google lists Meet on a calendar the
  caller can only read, so a host reads the two together. CalDAV and JMAP servers make no
  meetings. Observed live: a
  work or school calendar lists `teamsForBusiness` and makes the meeting on create; a
  personal Microsoft account's calendar lists only `unknown`, and a create asking for
  `teamsForBusiness` succeeds with `isOnlineMeeting: false` and no meeting, without an
  error. `live_calendar_conference` in `provider-graph` and `provider-google` reads a
  server-made meeting back through the adapter, and a meeting written only into the
  location and description.
- **Writing a meeting** (`EventDraft::conference`, `EventPatch::conference`, advertised as
  `Capabilities::conference_writes`). `NewConference::Native` asks the calendar's server for
  one of its own; `NewConference::Attach` stores one made elsewhere. `ConferenceEdit::Set`
  puts one on, replacing a named one, and `Remove` takes one off. A meeting belongs to the
  series, so an occurrence edit carrying one is refused (`EventEdit::refuse_conference_on_occurrence`).
  What an edit leaves in the notes and location is decided once, by `meeting_text`, for every
  adapter that writes a meeting into them; an adapter decides only which of its own fields name
  the meeting. Measured per adapter:
  - **Graph.** Teams is `isOnlineMeeting: true` with `teamsForBusiness`; Exchange appends its
    block and stand-in location, and keeps changing the event while it sets up the meeting,
    so a patch on a revision read just after the create can be refused as stale (`412`).
    Taking Teams off is writing the body without Teams' block and clearing the stand-in:
    Graph accepts `isOnlineMeeting: false` and ignores it. A meeting made elsewhere has no
    field, so it is written as our block in the body and, when the event has none, as the
    location; it reads back as a detected meeting, and a self-hosted server's link names no
    service.
  - **Google.** Everything is `conferenceData` under `conferenceDataVersion=1`, which Google
    otherwise ignores. Meet is a `createRequest` for `hangoutsMeet` whose `requestId` comes
    from the event's UID and the edit's stamp, so a retried write asks for the same meeting.
    A meeting made elsewhere is an `addOn` conference with its entry points; Google Calendar
    shows it with a Join button and writes its link into its own block and `LOCATION` in the
    invitations it sends, so no block of ours is written. Removing either is
    `conferenceData: null`.
  - **CalDAV and JMAP.** No server makes a meeting of its own, so `NewConference::Native` is
    refused before anything is sent (`refuse_native_conference`). A meeting made elsewhere is
    one `CONFERENCE` line (RFC 7986, `FEATURE` from the way in's kind when none is stated, a
    `LABEL` escaped per RFC 6868) or one `virtualLocations` entry per way in, our block in the
    notes and, when the event has none, the join link as the location: Outlook, Google
    Calendar and Thunderbird read neither field. Taking one off removes every
    `CONFERENCE`, vendor property or `virtualLocations` entry whose address joins it, its
    block, and the location when that is still its link; adding one replaces any entry for
    the same address rather than repeating it. CalDAV resolves the meeting's key against the
    projection of the stored document, so a key means what it did on the read. Stalwart,
    SabreDAV and Nextcloud keep `CONFERENCE` and its `LABEL`, and Stalwart keeps
    `virtualLocations` and their names.
  - **Our block** (`Conference::text_block`) is a rule of 40 `-=` characters, the meeting's
    name (its label, else the caller's word for a video meeting), `Join: <link>`, its ID,
    passcode and dial-in numbers, and the rule again. A number's code (its `access_code`,
    else its `pin`) follows the numbers once when every number shares it, as a Teams phone
    conference ID is shared, and stands beside its number otherwise. The words come from the
    caller in a `ConferenceText`, since the engine has no locale; a write queued before
    `dial_in_code` existed reads it as empty and leaves the codes out. It is recognised like Teams' and
    Google's blocks, so `notes` leaves it out, and removing the meeting takes it out of the
    notes with every other block that joins it (`without_text_block`).
  `live_calendar_conference_write` in `provider-graph`, `provider-google` and `provider-jmap`,
  and `common::conference_write` against each DAV server in `provider-caldav`, put each kind
  on and take it off through the adapter.
- **Meeting services** (`MeetingService`) make a meeting for an event whose calendar's server
  makes none, or makes one on another service than the person wants; the caller then attaches
  it (`NewConference::attach`). A service is told only a `MeetingRequest`: a title, the start,
  the end (a series' last end, `series_end`, since a service that expires a meeting does so
  after its end, and for a series without one, as long as the caller wants it to last) and a
  `MeetingKey`.
  The key is minted by the caller from at least 128 bits of a secure random source, because
  the engine makes no randomness of its own; it is 26 to 64 lowercase letters and digits,
  since Jitsi lowercases a room name, and its `Debug` hides it, because the key alone is a way
  in. A service that keeps a key answers a repeated one with the same meeting.
  `delete_meeting` takes the conference as the event holds it, `create_meeting`'s answer or
  the same meeting read back, and finds the meeting by its join link, so nothing of the
  service's own is kept beside the event; a meeting already gone is a success.
  - **Jitsi** (`JitsiMeetings`) has no API: the meeting is `https://<server>/<key>`, made
    without a request, and there is nothing to delete. The server is an `https` address
    without a query or fragment, a path kept.
  - **Teams** (`TeamsMeetings`, in `provider-graph`) uses `onlineMeetings/createOrGet` with
    the key as `externalId`. The meeting is the signed-in user's whatever mailbox the client
    is rooted at, because Graph makes one only for `/me`. Its answer becomes the join link with
    its passcode, the meeting ID and each dial-in number, which carries `audioConferencing`'s
    phone conference ID as its `access_code`. A delete looks the meeting up by
    `JoinWebUrl` and deletes each match; Graph answers 404 for one that is gone, and after a
    delete the same key makes a new meeting. `live_teams_meetings` checks both against a
    work account.
  - **Google Meet** (`MeetMeetings`, in `provider-google`) makes a space with the Meet REST
    API's `spaces.create`, on `meet.googleapis.com`, with an empty body: Meet names the space
    itself, so the title and times are not sent. Its answer becomes the join link
    (`meetingUri`), the meeting code as the meeting ID, and each `phoneAccess` number with its
    PIN. Meet keeps no key of the caller's, so a repeated request makes a second space, and the
    API has no delete: `delete_meeting` sends nothing, and a space no event names is one
    nobody has the link to. The token needs `meetings.space.created`, and a grant without it
    is refused with a permanent `403`. A personal account makes a space too; its answer has
    no `phoneAccess`, and its `accessType` is `TRUSTED`, so a guest the host's organisation
    does not know asks to join and the host lets them in. `live_meet_meetings` makes one
    against a real account.
  - **Nextcloud Talk** (`TalkMeetings`, in `provider-caldav`) makes a public conversation
    (`roomType` 3) named after the title, which a guest joins at
    `<server>/index.php/call/<token>`. Talk keeps no key of the caller's, so a repeated
    request makes a second conversation. Where the administrator forces a password on public
    conversations (`force-passwords` in the capabilities) the key is the password, carried as
    the join entry's `password`; elsewhere there is none, because a guest would then need more
    than the link. A delete takes the token from the link only when the link is under this
    server's `call` path, so a link to another server never names a conversation here; Talk
    answers 404 for one that is gone. `offered` asks the capabilities alone, so a caller can
    tell a server without Talk, or an account Talk lets start no conversation, from one it can
    use before any meeting is wanted. The conversation is a regular one: an event carrying its
    link does not make it an event conversation, so Talk's event retention never removes it.
    `live_talk` runs against the Nextcloud harness, whose hook installs a pinned Talk.
  - **Zoom** (`ZoomMeetings`, in `provider-zoom`) makes a meeting for the user the token
    signed in as (`POST /v2/users/me/meetings`), named after the title, at the global API,
    which serves every account whatever region serves it. A request that ends at
    most a day after it starts is a scheduled meeting (`type` 2) at its start for its length in
    whole minutes; one that ends later, a series or an event of several days, is a meeting with
    no fixed time (`type` 3), because Zoom lets a scheduled meeting's ID lapse some weeks after
    its time. Zoom keeps no key of the caller's, so a repeated request makes a second meeting.
    Its answer becomes the join link with its passcode, the meeting ID, and each
    `global_dial_in_numbers` entry once, carrying the meeting ID as its `access_code` and the
    phone passcode (`pstn_password`); the host's `start_url` is never read. A delete takes the
    ID from a link to `zoom.us` or one of its hosts (`/j/<id>`) and nowhere else; Zoom answers
    404 for one that is gone. `signed_in_as` reads the user's address, for a host to name the
    account meetings are made through. A refusal names its status and Zoom's `code`, never the
    message, which can echo the title. The token needs `meeting:write:meeting`,
    `meeting:delete:meeting` and `user:read:user`; `live_zoom_meetings` makes and deletes both
    kinds against a real account.

## Free/busy

`Provider::free_busy() -> Option<&dyn FreeBusy>` asks a server when other people are busy
(`FreeBusy::busy_times(account, &FreeBusyQuery) -> FreeBusyReport`); `Provider::rooms()` lists the
rooms an account can book (`Rooms::list_rooms`, a `RoomList` that says whether it is `Complete` or
`VisibleOnly`, or `NotListed` where the server lists no rooms and one can still be invited by its address). Both follow the accessor rule in `providers.md`. Nothing is stored: an answer is
true at the moment of asking.

- **A server never says "free".** Free is only the absence of a busy period inside a range the
  server answered for. So a `FreeBusyReport` holds **exactly one entry per address asked, in asking
  order, never fewer**, and each is `PersonBusy::Answered { window, periods }` (`window` is what the
  server actually covered, which can be less than the range asked) or
  `PersonBusy::Unknown { reason, server_status }` (`NotFound`, `NotPermitted`, `RangeTooLarge`,
  `NotAnswered`; the server's own status is kept for the log). **An address the server did not
  answer for is unknown, never free.** The only way to build a report is
  `FreeBusyReport::builder(&query)`, whose `finish` turns every address an adapter did not fill into
  `Unknown(NotAnswered)`, so forgetting one cannot make a person look free. Each adapter tests that
  an omitted address comes out unknown.
- **The query is validated at the type.** A `UtcRange` has `start < end`; a `FreeBusyQuery` refuses
  an empty list and more than `FreeBusyQuery::MAX_ADDRESSES` (100, a sanity bound) distinct
  addresses, de-duplicating in asking order. The error never echoes an address. The adapter hides
  the server's own limits (splitting a range, batching addresses) and reports the window it covered.
- **Periods are lossless.** `normalise_periods(periods, &window)` is the one shaping rule every
  adapter applies (the report builder does it): clip to the window, sort, merge periods of the
  **same** `BusyKind` that overlap or touch, and keep periods of different kinds that overlap. The
  host decides which to draw on top. `BusyKind` is `Busy`, `Tentative`, `OutOfOffice`,
  `WorkingElsewhere` or `Unavailable` (an open enum).
- **Working hours are not part of the answer.** Only Graph returns them separately; Nextcloud folds
  them into `BUSY-UNAVAILABLE`, and JMAP and Google return none. A server that grades a period as
  unavailable is `Unavailable`; the neutral model does not promise working hours.
- **An account that cannot ask.** Where the adapter knows at connect (CalDAV without scheduling, a
  JMAP server without the availability capability, mail only) `free_busy()` is `None`. Where it
  learns only by asking (a personal Microsoft account), `busy_times` fails with
  `ProviderError::invalid_state`, a stable class that is never retryable.
- **VFREEBUSY** (`engine-ical`): `build_free_busy_request` writes the RFC 6638 section 5 request
  (`METHOD:REQUEST`, `ORGANIZER`, one bare `ATTENDEE` per address, UTC `DTSTART`/`DTEND`; it refuses
  an empty `UID`, and control characters never reach a line). `parse_free_busy_reply` returns one
  `FreeBusyReply { attendee, window, periods }` per `VFREEBUSY`, so a schedule response is attributed
  per person. The window is mandatory (RFC 5546 section 3.3.2: UTC, forward) and an unreadable busy
  period (garbage, floating or `TZID`, inverted, bad duration) fails the reply, which the adapter
  turns into `Unknown`: it never reads as free. `FBTYPE` `FREE` is no period and is not read
  further, an unknown type reads as `BUSY`, a zero-length period is dropped. Imports still refuse
  `VFREEBUSY`.
- **`server_status` is a code, never text.** `PersonBusy::Unknown::server_status` holds only the
  server's status code token (`3.7`, `notFound`, `5006`) for the host's log. A status line's free text
  can carry an address or a name, so the adapter drops it. Addresses match as `CalendarAddress` does
  (case-insensitively) and the report keeps the spelling that was asked.
- **Rooms are invited as resources.** `Invitee::with_kind(ParticipantKind::Resource)` (or
  `Location`); the iCalendar writer states it as `CUTYPE` on a create and on an invitee patch
  (`ROOM` for a `Location`, `RESOURCE` for a `Resource`), and reads `CUTYPE=ROOM` back as `Location`.
- **A room comes back as `Location` from CalDAV and JMAP and as `Resource` from Graph and Google**, which cannot tell a room from equipment, so a host grouping rooms treats both kinds alike.

| Adapter | Request | Answer | Status |
|---|---|---|---|
| CalDAV | `POST` a `VFREEBUSY` `METHOD:REQUEST` to the principal's scheduling Outbox (RFC 6638 section 5) | `schedule-response`, one `VFREEBUSY` per attendee; `3.7` is `NotFound`, `3.8` is `NotPermitted`, `5.x` is `NotAnswered`; Nextcloud is asked whole UTC days, `NEXTCLOUD-1` | `provider-caldav`: `free_busy()` only where the server advertises `calendar-auto-schedule` and names an outbox (SabreDAV without its plugin: `None`); rooms through `principal-property-search` on `calendar-user-type`, where offered; live on Stalwart and Nextcloud |
| JMAP | `Principal/query` by `calendarAddress`, else (Stalwart refuses it) the `Principal/get` listing matched on `calendarAddress`; then one `Principal/getAvailability` per person and piece, with explicit ids, a range over `maxAvailabilityDuration` asked in pieces | `BusyPeriod[]` with `busyStatus`; `notFound`, `forbidden`, `tooLarge`; rooms are the `location` principals, `VisibleOnly` | done (`provider-jmap`) |
| Graph | `POST {root}/calendar/getSchedule` in UTC, 20 addresses and under 62 days a call | `scheduleItems` with `status`; `error.responseCode` `5006` is `RangeTooLarge`, `5009` and the `ErrorMailRecipientNotFound` family `NotFound`; not for a personal account (`invalid_state`); rooms from beta `findRooms` (`VisibleOnly`); a room or resource is attendee `type: resource` | done (`graph.md`) |
| Google | `POST /calendar/v3/freeBusy`, at most 50 calendars per call, no split range | `calendars.<id>.busy[]` or `errors[]` (`notFound` is `NotFound`; `400 timeRangeTooLong` is `RangeTooLarge`); rooms are the `@resource.calendar.google.com` entries of the calendar list (`VisibleOnly`); a room or resource is attendee `resource: true` | done (`google.md`) |
| IMAP | not applicable | | none |

## A calendar's visibility

`Calendar::is_visible` is an `Option<bool>`: whether the user has the calendar shown, or `None`
where the transport does not say. `is_subscribed` is a separate fact (JMAP keeps both). A host
must not read `None` as hidden or as shown. A calendar stored before `NORMALIZER_VERSION` 19 holds a
`bool`, which loads as `Some`; the version bump's re-snapshot rewrites every stored calendar.

| Provider | What it reports | `is_visible` |
|---|---|---|
| JMAP | `Calendar.isVisible` | `Some` as sent; `None` if the server omits it |
| Google | `calendarList` `selected` (default false, sent only when true) and `hidden` (sent only as true) | `Some(selected && !hidden)`. Hidden calendars are not listed unless `showHidden=true`, which the adapter does not ask: they do not reach a host at all |
| Graph | nothing: a `calendar` resource has no visibility property (`canEdit`, `isDefaultCalendar`, `isRemovable`, ... only) | `None` |
| CalDAV | nothing standard; vendor extensions only (Nextcloud's `oc:calendar-enabled`, not read) | `None` |

## Supported recurrence subset

The model stores recurrence structurally (all of RFC 5545 `RRULE`), but the
`engine-recurrence` expander implements a subset and **rejects** the rest with a
typed error so a caller can preserve the master event without silently dropping
instances (the crate docs are the authoritative list). Consumers must treat an
expansion error as "store the event, materialize no occurrences for it (yet)",
not as a hard failure.

**But they must not treat it as nothing, either — report it.** An event that expands to
zero occurrences is stored and readable through `Engine::events`, yet it is invisible to
every *range* read, so a host laying out a grid renders it **nowhere**. It does not look
wrong; it is simply absent, with nothing anywhere saying why. So both paths that expand
carry the refusals out by key and reason — `CalendarSyncReport::unexpandable` and
`HorizonExpansion::unexpandable` — and a host is expected to surface them ("this event
can't be shown") rather than drop them. Discarding the error at the call site (an
`if let Ok(..)`) is the bug this exists to prevent.

An event the **adapter** could not read is a different list, `EventSyncReport::unreadable`: it is
missing from the store or there as it was before, where an unexpandable one is stored as it is now
(`providers.md`, "One event that cannot be read").

Implemented: `FREQ` ∈ {`DAILY`, `WEEKLY`, `MONTHLY`, `YEARLY`}; `INTERVAL`;
`COUNT`/`UNTIL`/unbounded (the unbounded case capped by the horizon); `BYDAY`
including an nth-of-period (e.g. last Friday) for `MONTHLY`, and for `YEARLY` when
scoped by `BYMONTH`; `BYMONTHDAY` including negatives; `BYMONTH`; `WKST`; and
per-instance overrides (exclusion, cancellation, a moved `start`/`duration`, and
an RDATE-like addition on a non-rule instant). Every event — recurring or not —
materializes occurrences, so time-range search matches single events too.

Staged (return an error, not expanded): `BYYEARDAY`, `BYWEEKNO`, `BYSETPOS`,
year-relative nth `BYDAY`; sub-daily frequencies; `RSCALE` (preserved, never
expanded, per above); custom/embedded-`VTIMEZONE` zones (the iCalendar parser
landed with `provider-caldav` — `caldav.md` — and an IANA `TZID` is resolved
where present, but feeding a genuinely custom embedded `VTIMEZONE` into the
expander is still staged); and cross-object master/override-instance
reconciliation (the expander is a pure single-`Event` function — a recurring
master expands its inline overrides, a standalone override-instance object
expands to its own occurrence; deduplicating a master against sibling override
objects is the sync layer's job).

**The staged list only protects parts an adapter actually parses, so a normalizer must
carry every part its wire format can express — including ones the expander refuses.** The
rejection above is a safety valve, and it can only fire on what reaches it. A part dropped
during normalization does not arrive as a rule missing a detail; it arrives as a *different
rule*, one the expander is willing to expand, and the series is generated onto dates nobody
asked for and reported as fine. `provider-jmap` read six of them — `bySetPosition`,
`byWeekNo`, `byYearDay`, `byHour`, `byMinute`, `bySecond` — as absent for as long as it had
been rendering them on write, so "the fourth Wednesday of the month" synced as *every*
Wednesday: no error, no `unexpandable` entry, twelve occurrences replaced by fifty-seven.

Two habits follow, both cheap:

- **Parse what you render.** A normalizer and its renderer are one round trip, and a test
  that asserts exactly that (`render_rule` → `parse_rule` is the identity on a fully
  populated rule) is what catches a half that drifted. Neither half looked wrong on its own;
  only the pair did.
- **Carrying a part you cannot expand is the point, not waste.** `rscale` is the sharpest
  case — the model preserves it, the expander refuses it, and the renderer will not write
  one. An adapter that drops it on read turns a Hebrew-calendar series into a Gregorian one
  that expands perfectly well, onto the wrong dates entirely.

## Required tests

- A `VTIMEZONE` that disagrees with IANA for the same `TZID` expands using the
  documented source, and the chosen source is recorded.
- A tzdata version bump re-expands affected occurrences and leaves unaffected
  ones byte-stable.
- A floating event resolves to different instants under two host zones; an
  all-day event is zone-invariant.
- **A rule survives its adapter's round trip with every part it arrived with.** Render a
  fully populated rule, read it back, and assert the identity — the guard the six dropped
  JMAP parts got past, since each half was self-consistently wrong. Beside it, a live check
  that a real server stores and returns a `BYSETPOS` rule, which is the claim the parser's
  correctness rests on and which no fake executor can make
  (`provider-jmap/tests/live_calendar_rule_parts.rs`, plus the captured
  `calendarevent_get_rule_parts.json`).
- iMIP `REQUEST` → `REPLY` → `CANCEL` reconcile by `UID`/`SEQUENCE`/
  `RECURRENCE-ID`; a stale lower-`SEQUENCE` `REQUEST` does not override a newer
  one.
- A scheduling message whose `ORGANIZER` mismatches the authenticated sender is
  not auto-applied.
- **An RSVP reaches the organizer on a real auto-schedule server.** Two accounts,
  one invitation, and the assertion is on the *organizer's own copy* after the
  attendee patches their `PARTSTAT` and `PUT`s it back. No fake can stand in: the
  claim is about what a server does to a second account's resource. Verified to
  fail for the right reason — stub the patcher to store the document unchanged and
  the `PUT` still succeeds while the reply never arrives. The **neutral verb**
  (`Provider::rsvp_event`) has its own scenario beside it, because a green
  primitive says nothing about the adapter's address resolution, document patching
  and guard assembly.
- **An RSVP reaches the organizer over JMAP too — but only because the request asks.**
  On JMAP, scheduling is **opt-in per `/set`**: `sendSchedulingMessages` (default
  **`false`**) is what makes the server derive the iTIP message from the change.
  Omit it and the answer is stored and goes nowhere — the user answers, their own
  calendar agrees, nobody hears, and nothing reports a failure. Pinned from both
  sides in `provider-jmap/tests/live_calendar_scheduling.rs`
  (`jmap_rsvp_reaches_the_organizer`, `jmap_a_quiet_answer_reaches_nobody`), plus
  the write verbs' half (`jmap_cancelling_a_meeting_reaches_the_attendee`).
- ⚠️ **This doc asserted the opposite for months, and the mistake is instructive.**
  It said Stalwart did not schedule from a JMAP answer. It does. `provider-jmap`
  never sent `sendSchedulingMessages`, so the server was correctly told to notify
  nobody, and a live test recorded our own omission as *server* behaviour — because
  the only request shape it ever sent was the one the adapter builds. The CalDAV
  control arm made it worse: it "worked", which looked like proof the difference was
  server-side, when CalDAV auto-schedules per RFC 6638 and has no equivalent opt-in,
  so the two arms were never comparable. **The rule:** a live test that asserts an
  absence must first prove the absence is not caused by something we failed to send.
  History in #102, which inverts #93.
- **A real server-authored invitation parses end to end**, with its Windows `TZID`
  quoted and QP-escaped, its calendar part three levels down a `multipart/mixed`
  tree and dispositioned as an attachment, and its `ATTENDEE` folded mid-`mailto:`.
  Hand-written iMIP fixtures are all guesses about the shape; keep at least one
  captured one.
- A CalDAV event carrying properties absent from JSCalendar round-trips via
  raw-plus-patch without dropping them.
- **Patching one property of a real resource changes only that property's bytes.** The
  fixture is a recurring, multi-attendee, alarmed, zoned event with folded lines, `X-`
  properties, an embedded `VTIMEZONE` and non-ASCII text; the assertion is structural
  (strike the patched properties from both documents; the remainder must be
  byte-equal), because "the new value is in the document" also passes for a patcher that
  deleted the `RRULE` on its way.
- Moving one occurrence of a series leaves the master `VEVENT` byte-for-byte intact, and
  the patched resource re-reads as the same series carrying one overridden instance.
- A `DTSTART` supplied in the wrong form (UTC for a zoned event, timed for an all-day
  one) is refused, not converted.
