# Modeling Guidance

The domain model is the load-bearing part of this project. Do not implement or change model types until the relevant primary specs and provider docs have been checked.

For contacts, `ContactCard` is the normalized JSContact-shaped source record and
`Person` is a derived presentation record; they are not interchangeable.
`AddressBookId`, `ContactId`, and store-local `PersonId` prevent source,
collection, and derived identities from mixing. A card's own vCard/JSContact
`UID` is a `Uid`, the type an event's `UID` has: the identity an object keeps
across systems, distinct from every provider key, and `None` where the source
carries no real one (Google People, Graph) rather than a provider id posing as
one. Address-book membership is
non-empty and separate from card identity. Raw vCard, raw JSContact, and raw
provider JSON remain beside normalized fields so a provider write never rebuilds
an authoritative document from a lossy projection — but "authoritative" means
*for what the model does not carry*: a write re-derives every modelled property
from the normalized value, or a host's edit would be silently discarded. See
`contacts.md`.

The model reports absence rather than inventing a value to fill it.
`Person::display_name` is `Option<String>` because a card with neither a name
nor an address has no name to show, and any placeholder the engine picked would
be untranslatable text minted in a provider-neutral core and rendered verbatim
by every host. Presentation defaults belong to the host.

## Required Sources

Use primary sources first:
- JMAP Core, Mail, and Submission RFCs.
- JSCalendar RFC for the normalized calendar data model.
- JMAP Calendars draft when implementing that transport; do not treat it as equally mature with JMAP Mail.
- IMAP, SMTP, iCalendar, iTIP/iMIP, CalDAV/CardDAV RFCs.
- Provider-specific docs for each adapter when implementation starts (for example, the Gmail API and Microsoft Graph references for those adapters).

Capture any provider-specific assumption in tests or fixtures. If a provider behavior is observed but not documented, label it as observed behavior and keep it out of generic invariants unless at least two providers prove it portable.

## Core Invariants

- Provider object identity and collection membership are separate.
- Stored mail objects are provider objects. Do not coalesce IMAP copies into one row by `Message-ID`.
- IMAP messages are distinct per `(mailbox, UIDVALIDITY, UID)`.
- JMAP/Gmail-style objects may have multiple mailbox/label memberships.
- UI/search deduplication is presentation policy, not storage identity.
- Events may have multiple calendar memberships where a provider supports it; one-calendar membership remains the common case.
- A message splits into an **immutable half and a mutable half**, and they are stored apart. Its
  content never changes once the server holds it — editing a draft mints a *new* provider object
  on IMAP, JMAP and Gmail — so `MailContent` is the normalized payload, and a sync that reports the
  same key again carries the same bytes. Exchange is the exception: a draft's re-save rewrites its
  subject, body and importance under the same id, and Outlook lets a recipient change a received
  message's importance. Graph reports either as a changed message, and the store rewrites the
  payload whole, as it does for any changed object; it is never a state change (`graph.md`).
  Everything that moves without those bytes moving is `MailState`: keywords, a derived thread, and
  the revision tokens and `last_modified` that bump when state changes. That half lives in the
  `message` row and the `membership` junction, and a `Message` read back out of storage is
  completed from there (`store-and-sync.md`). A second copy in the payload could only ever be a
  copy that disagrees. A new state axis is a field on `MailState`, not a new mechanism: Graph's
  `categories` is one (`MailState::categories`, stored as `category` membership rows), `None` when
  the provider has no categories, and the complete set when Graph reports them. A category a host
  named after a keyword (`KeywordName`) reads as that keyword and never as a category.
- A **partial** report is silent, never negative. `MailState::mailboxes` is `Option` because
  `None` means "this protocol cannot move a message under a stable key", not "no mailboxes"; a
  `RevisionTokens` field left `None` on a partial means "not reported", not "gone", and
  `RevisionTokens::or` is the one place that rule is written down. Every provider produces the
  silence, so a type that could not express it would force each adapter to invent a value —
  which is how a stored `ETag` gets blanked and the next conditional write goes out unguarded.
- Keywords (user-settable state such as read/flagged) and membership (collection placement) are distinct axes. A provider's flag/label namespace partitions across both, plus role: JMAP keywords and IMAP flags are keywords; mailboxes/folders and most labels are membership; some Gmail system labels are keywords (`UNREAD`, `STARRED`, `IMPORTANT`), not membership, and so is a Gmail label a host named after a keyword (`KeywordName`).
- An account's **list of labels** (`Label`: id, whole name, colour) is a separate thing from the labels a message carries (`LabelId` on the keyword, mailbox or category axis). `LabelSupport` says which of the two an account has: Gmail and Microsoft list names and colours on the server, IMAP and JMAP keep only keywords on messages, so a host keeps names and colours itself. The store caches the list per account (`store-and-sync.md`); a label a message carries and the list lacks is still a label, named by its own text.
- Collections carry a normalized role (inbox, sent, drafts, trash, junk, archive, all) mapped from provider roles — JMAP `role`, IMAP SPECIAL-USE, Gmail system labels, Graph well-known names — distinct from id and display name.
  - Two roles name folders the service keeps for itself, which hold no mail the user filed. `MailboxRole::ServerRecords` (`server-records`) is its bookkeeping: Exchange's Sync Issues, and Conflicts, Local Failures and Server Failures under it. `MailboxRole::ChatHistory` (`chat-history`) is chat transcripts it stored as messages: Exchange's Conversation History, which mainly holds Skype for Business conversations (Microsoft 365 keeps its copies of Teams chats in a hidden folder under it that the folder list does not reach). Gmail's chats (`CHAT`) are the same thing, but the providers do not behave alike: the Gmail adapter treats `CHAT` as a label that files nothing, so a chat appears only in the synthetic archive home (`Archive`) and nothing marks it; a host that leaves `ChatHistory` out still copies Gmail's chats. They are two because a host may keep stored chats and not bookkeeping, and the names are localized. No registry names either, so neither has an IMAP attribute or a JMAP role; the names are the engine's own. Only Graph reports them today (`graph.md`): Exchange over IMAP lists the same folders with no attribute, so they get no role there. A rule cannot file into either (`plan_rules` drops the action).
  - `MailboxRole` is not `#[non_exhaustive]`, on purpose: hosts match it exhaustively, so a new role breaks their build until each decides where it goes.
  - **A role has one stable name and, per transport, a name to send, which are different questions.** `MailboxRole::as_str` is the engine's stable name: the lowercase IANA name of a registered role, `server-records` and `chat-history` for the engine's own, a server's own spelling for `Other`. It is the `Display` and serde form and what a store keeps (byte-identical to what was stored before the split), and `From<String>` reads it back, the engine's own names included. What goes to a server is `jmap_role()` (renamed from `as_jmap_role`, which returned the stable name: a caller written for that must fail to build rather than quietly get `None`; `Some` only for a registered role: `inbox` and the IANA attribute names) or `as_imap_special_use`; neither names `ServerRecords`, `ChatHistory` or `Other`, which holds whatever some server reported and would be a guess on another. In the other direction `from_jmap_role` reads only registered roles; a server reporting `server-records` made that name up, and it reads as `Other`. A store therefore writes `as_str`, never `jmap_role`. The round trip is by name, so an `Other` named like one of the engine's roles comes back as that role: a server's `server-records` (`Other`) is `ServerRecords` after a store's round trip, as an IMAP `\Inbox` attribute (`Other("inbox")`) is `Inbox`; both name what the engine means by them.
- A mail collection carries the **server's** unread count (`Mailbox::unread_count`), not a derived one: the store holds only the synced window, so counting stored rows answers a different question than a folder badge asks. It is a first-class field rather than an extended property because all four mail transports report it — JMAP `unreadEmails`, IMAP `STATUS (UNSEEN)`, Gmail `messagesUnread`, Graph `unreadItemCount`. It counts **messages**; only JMAP offers the conversation form, so that one cannot be modelled portably. `None` means unreported and must never be read as zero.
  - `Mailbox::total_count` is the same question for every message the collection holds, read or not (JMAP `totalEmails`, IMAP `STATUS (MESSAGES)`, Gmail `messagesTotal`, Graph `totalItemCount`), and exists because the unread count alone cannot show that older read mail remains on the server: a host whose local unread equals the server's still cannot tell. It rides the same request as the unread count in every adapter but Gmail, and is `#[serde(default)]` like it. Gmail's `labels.list` returns neither count, so the adapter asks `labels.get` once per label (`provider-google` `label_counts`, see `google.md`); a label whose `get` fails is `None` for both, and the synthetic archive home is always `None`.
  - `Mailbox::size` is the octets the collection's messages take, as the server measures them. A host showing how much mail a folder holds (a migration's progress, a mirror's status) cannot sum message sizes without listing every message, and on Graph cannot sum them at all: messages carry only an estimate (`graph.md`). Only Graph reports it, as `PR_MESSAGE_SIZE_EXTENDED` (`Long 0x0E08`) expanded on the folder list itself, which counts the MAPI store rather than MIME. JMAP's `Mailbox` and Gmail's labels have no size; IMAP has `STATUS (SIZE)` (RFC 8438) behind the `STATUS=SIZE` capability, which the adapter does not ask for yet. `None` is unmeasured, never zero, and the field is `#[serde(default)]`.
- A mail collection carries the **caller's access rights** (`Mailbox::access: MailboxAccess`), as a calendar does. They are a first-class field because both mail protocols that share mailboxes standardise them (JMAP `MailboxRights`, RFC 8621 §2; IMAP ACL, RFC 4314) and because there is **no usable answer above the collection**: live against Stalwart v1.0.2, a JMAP account shared with one writable and one read-only folder reports `accounts.<id>.isReadOnly: false`, so "may I write here?" asked of the account gets the wrong answer for the second folder. (v0.16 was worse: it reported `false` even for a share whose only mailbox grants `lr`. v1 reports `true` for that one, so the flag now says "nothing here is writable" correctly and still cannot say *which* folders are.)
  - The rights are kept separate rather than collapsed to read/write, because servers hand out arbitrary subsets: a shared mailbox commonly lets each reader keep their own `$seen` without changing other keywords, and IMAP separates adding (`i`) from removing (`t`+`e`) from creating a child (`k`) from deleting the mailbox (`x`).
  - **JMAP's `maySubmit` (and IMAP's `p`) is deliberately not carried.** It means mail may be *posted into* the mailbox by address (RFC 8621 §2: "Messages may be submitted directly to this Mailbox"), no client action depends on it, and its name invites reading it as permission to send *as* the mailbox's owner — which no mailbox right expresses. `may_share` is carried, from IMAP's `a` and JMAP's `mayShare` (which RFC 8621 does not define but sharing servers report), symmetric with `CalendarAccess`.
  - Sourced per adapter: JMAP reads `myRights` (a missing object is `owner()`, a missing right inside one is withheld); IMAP maps the `MYRIGHTS` letters, read off the folder `LIST` where the server has `LIST-MYRIGHTS` (RFC 8440) and otherwise from one pipelined `MYRIGHTS` per selectable folder (`provider-imap`'s `acl` module tabulates the mapping — reading needs `l`+`r`, removing needs `t`+`e`, and RFC 2086's `c`/`d` are ignored because an RFC 4314 server adds them for *any* member right); Graph grants Full Access all-or-nothing per mailbox and Gmail labels carry no rights, so both report `owner()` — correct there, not optimistic.
  - Unknown reads as `owner()`, never as "no rights" — a server with no ACLs has nothing to restrict with, and hiding mail the caller can see is the worse error. The field is `#[serde(default)]` for the same reason, and a mailbox stored before the field existed is read again (`SyncScope::reader_version`), so none keeps the default in place of the server's answer.
- A mail collection says whether it can be opened at all (`Mailbox::selectable`). `false` is a level of the hierarchy that holds no messages: IMAP `\Noselect` / `\NonExistent`, a JMAP mailbox without `myRights.mayReadItems`. Graph folders and Gmail labels always hold messages. It stays in the folder list, because its children hang from it; a host draws it but neither opens nor syncs it. A stored row without the field loads as selectable.
- User-set tags differ from provider-assigned classifications: user categories/keywords (which may span mail and calendar and reference a per-account registry of name and color) versus classifications the user does not set directly (focused/other, inbox tabs).
- **A label is one verb over three axes, not one storage axis.** What a person calls a label, tag or category lives where its provider keeps it: a keyword on IMAP and JMAP, a mailbox the message is filed in beside its folder on Gmail (a user label, `MailboxKind::Label`), a category on Graph. `LabelId` names one (`keyword:x`, `mailbox:x`, `category:x`, a stable text form a host may store); `LabelMailboxes::labels_of` reads a message's labels off its three axes, and `MailEdit::set_labels` splits a change of labels into one edit per axis (`SetKeywords`, `SetMailboxes`, `SetCategories`). A keyword is a label unless it is the protocol's own (`$` prefixed, bar `$label1` to `$label5`) or a junk verdict. A Gmail user label is both a label and a folder: the same mailbox, two ways of showing it. Every queued change of a label is shown at once, like a flag (`store-and-sync.md`).
- `Message-ID` is a threading/reconciliation hint, not hard identity.
- A message carries its importance (`Envelope::importance`): content, not state, so it is in the
  payload, and in the `message` row because a list row draws it. One rule reads it on every
  transport, `Importance::from_headers`, and it is Exchange's, observed shape by shape
  (`provider-graph/tests/fixtures/mail/importance_header_shapes.json`), so a message reads the same
  on a Graph account as anywhere else: `Importance` (RFC 2156 §5.3), else Outlook's
  `X-MSMail-Priority`, else `X-Priority`, else normal; the last occurrence of a header; and the
  first header present decides, one it cannot read stating normal. Where Exchange departs from
  RFC 5322 in reading a value, the rule follows the RFC (`docs/spec-deviations.md`, MICROSOFT-1).
  A transport that reads headers by name asks for exactly `Importance::HEADERS`, which a test on
  each pins; Graph reports Exchange's own reading as `importance`. RFC 2156's `Priority` is an
  MTA's delivery priority and is not read. A `Draft` carries it to every transport, which writes
  `Importance` and `X-Priority` for anything but normal.
- An account's out-of-office reply is one neutral `VacationResponse` (`engine_core::vacation`),
  the union of what JMAP, Sieve, Graph and Gmail can say: on or off, a window (`[start, end)`,
  either end open), a reply (subject, text, HTML), an audience, and an optional second reply for
  senders outside the organization. What a transport cannot hold is stated per account
  (`VacationVocabulary`: which windows, a subject, one body or text and HTML, whether a body is required (Sieve), which audiences, an
  outside reply) and refused by one rule (`lost_parts`), never dropped, because a dropped
  audience widens who gets the reply. A read never maps an audience to a wider one. The version it was read at rides on it, and its provider
  form is kept as `RawVacation`. It is a setting: no store table, no outbox
  (`docs/design/filters-and-out-of-office.md`). Its subject and bodies are content, so its `Debug`
  shows only their lengths.
- An account's mail rules are one neutral, ordered list (`engine_core::rules`): each rule typed
  (`Match` of conditions and exceptions, `Action`s, stop) or carried as the provider wrote it
  (`RuleBody::Opaque`, a Sieve command the dialect does not write), with its name and whether it
  runs. A Sieve script is one rendering of the list (`engine-sieve`'s dialect, Roundcube's), and a
  write copies every rule the caller did not change byte for byte from the script read
  (`RawRules`, `RuleOrigin`); a provider that lists rules as objects of their own (Graph) keeps
  them in that listing, the origin naming an index (`RuleOrigin::Listed`), and its marks travel
  on the rule (`in_error`, `read_only`). What a target can hold is a `RuleVocabulary` per account (its features, and the
  `RuleLimit`s on combining them), and
  `plan_rules` is the one rule for what it keeps: a lost condition or exception drops the whole
  rule, because it would widen what the rule matches; a lost action reduces it; an imported rule
  that sends mail out of the account is stored disabled (`held_forwarding` lists those for a
  preflight, decided by `plan_rules` alone), and one filing into a folder the host's `FolderMap`
  does not map to the target's (`RuleVocabulary::with_folders`) loses that action. Like the reply, the rules are a setting
  (no store table, no outbox), and their values are content: every type's `Debug` shows kinds,
  counts and lengths (`docs/design/filters-and-out-of-office.md`).
- A keyword and an IMAP flag (or a Sieve `imap4flags` flag, spelled the same) map one way only:
  `Keyword::from_flag` and `Keyword::to_flag`, which `provider-imap` and the Sieve dialect both
  call.
- Raw provider payloads are preserved for lossless re-derivation: MIME, iCalendar, JSCalendar, vCard.
- Ids and cursors are opaque, not empty of meaning: an IMAP mailbox key holds the folder's path,
  a shared-store handle, a send-as identity handle or a JMAP account id can be an address or a
  login, a `UID`, `Message-ID` or `Content-ID` often names the sender's host, and a Graph
  `SyncState` or `PageToken` is a URL whose path names the mailbox. So each such type's **own**
  `Debug` prints the value only where `engine_core::redact::SHOWS_VALUES` holds, and otherwise the
  type and the length alone (`ProviderKey(<redacted, 5 bytes>)`). `SHOWS_VALUES` is `true` where
  engine-core is compiled with debug assertions and `false` without them. Cargo builds engine-core
  under the host's profile, so the **host's** `debug-assertions` setting decides: Cargo's `dev`
  and `test` profiles show values, `release` does not, and a host that ships with
  `debug-assertions = true`, or turns them on for engine-core, prints values.
  - Covered: `ProviderKey` and so every object id, `Uid`, `MessageIdHeader`, `SyncState`;
    `engine-provider`'s `PageToken`, `ContentIdHeader`, `SenderIdentityId`; `provider-graph`'s
    `MailboxAddress`; `provider-jmap`'s `JmapAccountId`. Each writes its value through
    `engine_core::redact::Content` inside its own `debug_tuple`, and a new such type does too.
  - **Not covered yet:** types and struct fields that hold content still print it through a
    derived `Debug` (`Mailbox.name`, `SharedAccount`'s name and address, the email of
    `CanonicalEmail`, `EmailAddress` and `Participant`, `Keyword`, `ConferenceUri`), and so does
    an error whose text quotes a value. A `{:?}` of those is not yet safe to log; covering them
    (with `redact::Content` in a `debug_struct`) is the follow-up.
  - `Display` and `as_str()` stay the deliberate way to the value. Code and tests never read an
    id's `Debug` as data: compare the values, or their `as_str()`. A test that states what a
    `Debug` prints asks `SHOWS_VALUES`, not `cfg!(debug_assertions)` of its own crate. The gate
    runs these crates' unit tests once more without debug assertions, so the redacted form is
    tested, not only the shown one. Payloads, bodies and rule values redact in every build
    instead.
- Provider-defined extended properties and extensions (Microsoft Graph extended properties and open extensions, Google Calendar `extendedProperties`) are preserved as normalized, namespaced key-value data — distinct from raw payloads and from first-class fields.
- Provider object keys are stable across moves; where a provider's natural id is not (Graph default ids), the adapter uses its immutable-id form, with a version token (ETag, `changeKey`, MODSEQ) tracking revisions.
- Attachments span kinds — file (bytes), item (an embedded message/event), reference (an external/cloud link with no bytes), and inline (CID); quota and host-open policy apply to byte content only.
- Normalized messages expose distinct sent, received, and last-modified timestamps, and separate the full body from a reply-unique body used for snippets and indexing.
  - `sent_at` is the `Date` header's instant, in UTC, on every transport: JMAP `sentAt`, Graph `sentDateTime`, and the header itself where an adapter reads it (Gmail's `payload.headers`, IMAP's `ENVELOPE`, both through `engine_mime::date`). A `Date` that is absent or does not parse is `None`, never an error.
  - `received_at` is when the server took the message in: JMAP `receivedAt`, Graph `receivedDateTime`, Gmail `internalDate`, IMAP `INTERNALDATE`. For a Sent copy that was filed, imported or moved after it was sent, the two are different instants, and "when was this sent" is `sent_at`. One that cannot be read is `None` on every transport, as is a `last_modified`: a page fails whole and its cursor stays, so an error there would stop the folder or the account at the same message every time. A store then dates the message by when it first stored it, and a message read back from one carries that (`store-and-sync.md`).
- The displayable body is a *derived view*, `MessageBody { plain, html }` (`engine-core`), not stored state: the lossless source is the cached raw RFC 5322 (`RawMime`, Tier-3), and `engine-mime::extract_body` decodes the best `text/plain`/`text/html` parts out of it (content-transfer- and charset-decoded to UTF-8). `plain` is the reading-view text (a text rendering of an HTML-only message when there is no plain part); `html` is the **unsanitized** HTML, present only when a real `text/html` part exists — a host sanitizes before rendering, with `engine-html` (`html.md`). Its `Debug` is redacted, like the raw payloads.
- Calendar normalization must support floating times, all-day events, embedded timezones, recurrence overrides, exclusions, and cross-DST expansion.
- A calendar collection carries access rights, subscription/visibility, owner, default reminders (which events may inherit), and color — not only event membership.
  - A calendar in **another principal's store** (a group's, a colleague's delegated one) is not a new kind of calendar: it syncs under the `AccountId` the host onboarded that store as (`providers.md` → "A shared store is just another account"), and its rights are its own `Calendar::access`, exactly as a folder's are `Mailbox::access`. The store itself is not modelled — `SharedAccount` is a discovery answer, not a model type — so nothing above the calendar claims rights or ownership.
- Whether a calendar is shown is `Calendar::is_visible: Option<bool>`: `Some` where the transport reports it (JMAP, Google), `None` where it says nothing (Graph, CalDAV), never a default that reads as "shown" (`calendar-semantics.md` → "A calendar's visibility").
- An event's conferences are meetings, not links: one `Conference` holds every way into one meeting, the service it runs on and whether the calendar server made it (`calendar-semantics.md` → "Conferences"). The flat formats (iCalendar `CONFERENCE`, JSCalendar `virtualLocations`) are grouped into that shape on read, and a meeting named only in a vendor property, a location or the description is detected there, once however many places name it. `Event::description` stays the server's text; `Event::notes(shown)` is it without the meeting blocks invitations write for the conferences a caller shows. A calendar says which meetings its own server makes (`Calendar::native_conferences`), as the server answers for that calendar.
- Events carry a kind discriminator (default, plus provider kinds such as working-location, focus-time, out-of-office, birthday); the model records the kind and preserves its payload even when the JSCalendar projection cannot express the behavior.
- Recurring event range search uses bounded materialized occurrences.
- Thread ids carry provenance: provider-assigned or locally-derived.
- Writes are represented as durable pending operations before any provider side effect.
- Pending operations may have dependencies and local-id to provider-id resolution.
- Model types for sync/store contracts live in `engine-core` (provider-neutral data shapes) or `engine-store` (the lease, batch, and fencing vocabulary, beside the `Store` trait), never in `engine-sync`.

## Test Requirements

Before model implementation, create fixtures for:
- JMAP Email with multiple `mailboxIds`.
- JMAP Email keywords with system and arbitrary values.
- JMAP CalendarEvent with multiple `calendarIds`.
- JSCalendar recurrence rules, recurrence overrides, excluded overrides, participants, and virtual locations (read as conferences).
- iCalendar RRULE/RDATE/EXDATE/RECURRENCE-ID with embedded VTIMEZONE.
- IMAP UID identity across folder moves and UIDVALIDITY reset.
- Duplicate or missing `Message-ID` values.
- Partial-sync bodies where search coverage is incomplete.
- Create-then-edit offline write dependency chains.
- Occurrence expansion across timezone changes and DST boundaries.
- Embedded `VTIMEZONE` that disagrees with the IANA definition of the same `TZID`.
- iMIP scheduling messages (`METHOD:REQUEST`/`REPLY`/`CANCEL`) reconciled by `UID`/`SEQUENCE`/`RECURRENCE-ID`.
- Collection role mapping across JMAP `role`, IMAP SPECIAL-USE, Gmail system labels, and Graph well-known names.
- Provider extended properties and extensions preserved and re-derived without loss.
- Event kinds (working-location, focus-time, out-of-office, birthday) preserved through normalization.
- Reference and item attachments represented distinctly from byte attachments.

Every model conversion should have at least:
- Parse/normalize test.
- Raw preservation test.
- Round-trip or re-derivation test where the protocol permits it.
- Negative test for malformed or ambiguous data.

## Review Questions

Ask these before merging model changes:
- Does this type encode a real invariant, or just mirror one provider?
- Can this survive JMAP, IMAP/CalDAV, Gmail, and Graph?
- Does it preserve provider object identity without unsafe coalescing?
- Is absence represented precisely enough?
- Are provider keys impossible to mix by accident?
- Can partial-sync and search-coverage states be represented honestly?
- Does the type survive provider extended properties, collection roles, event kinds, and non-byte attachments?
- Do tests prove both the clean JMAP case and a messy legacy case?
