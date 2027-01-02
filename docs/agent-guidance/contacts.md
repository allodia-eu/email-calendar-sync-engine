# Contacts, Unified People, and Recipient Suggestions

This document is authoritative for contact modeling, provider mappings, people
derivation, contact writes, photos, and recipient suggestions. Read it before
touching `engine_core::contact`, contact scopes or provider code, the people
index, recipient observations, or contact-facing `engine-api` methods.

## Standards and product boundary

The normalized contact spine follows:

- JSContact Card, RFC 9553: <https://www.rfc-editor.org/rfc/rfc9553>
- JMAP Contacts, RFC 9610: <https://www.rfc-editor.org/rfc/rfc9610>
- vCard 4.0, RFC 6350: <https://www.rfc-editor.org/rfc/rfc6350>
- CardDAV, RFC 6352: <https://www.rfc-editor.org/rfc/rfc6352>
- WebDAV Collection Synchronization, RFC 6578:
  <https://www.rfc-editor.org/rfc/rfc6578>

Contacts are the engine's third provider-neutral domain. An `AddressBook` and a
`ContactCard` are account-scoped provider records, not global people. A separate
derived `Person` view joins source records conservatively. Provider records
always remain individually addressable and lossless.

Groups and address books are readable. An address book can be created
(`AddressBookCollections::create_address_book`, CardDAV extended `MKCOL`), and cards
imported as they are (`ContactImporter`, below under CardDAV). Renaming or deleting an
address book, and mutating groups or their membership, is deferred. Contact photos are readable and
cached; photo upload and deletion are deferred.

## Identity and membership

- `AddressBookId` and `ContactId` wrap immutable provider keys. They are unique
  only within `(account, object kind)`.
- `PersonId` is a store-local persistent identity for a derived person. It is
  never sent to a provider.
- A contact card has one or more address-book memberships. Membership is
  separate from the card's provider identity and uses the same non-empty
  `Memberships<T>` invariant as mail and calendar.
- A card's `uid` is its cross-system identity, apart from `ContactId` ("A card's `UID`").
- Person, organization, and group cards share `ContactCard`; `ContactKind`
  carries the distinction. Google contact groups and JMAP/vCard group cards
  normalize to group cards with member references.

## A card's `UID`

- `ContactCard::uid` is a `Uid` (as an event's `UID` is): the vCard `UID` (RFC 6350 §6.7.6) or
  JSContact `uid` (RFC 9553 §2.1.9). CardDAV and JMAP give one; Google People and Graph have
  none, so theirs is `None` (a stored card that holds a provider id there is read again,
  `SyncScope::reader_version`). A value no `Uid` takes (empty, over 1024 octets) reads as `None`, from a source or
  any JSON; CardDAV's sync and import read it with one function (`vcard::card_uid`).
- A create on CardDAV (RFC 6352 §5.1: "vCard components in an address book collection MUST
  have a UID property value") or JMAP (RFC 9553 §2.1.9: `uid` is mandatory) always sends one.
  A draft without one gets `engine_provider::content_uid_of`, a `urn:uuid:` UUIDv8 of the
  SHA-256 of the whole draft (book and every card field but `id` and `uid`, keys sorted), so
  cards differing anywhere never share one. It is a **fallback that keeps a retried create of
  the same draft stable, not an identity**, and only within one engine version: a new or
  renamed field, or a draft rebuilt after a sync changed its revisions, raw JSON or timestamps,
  mints another, so an outbox create persisted before an upgrade does not meet its earlier
  write. A host with an identity (a migration host: its pair and the source `ContactId`) sets
  `uid` itself. Stalwart stores a JMAP Card sent without a `uid` as it is (STALWART-11). A
  retry after a lost answer is refused on JMAP as `invalidProperties` naming only `uid`
  (RFC 9610 §3). A malformed `uid` draws the same answer, so the adapter looks the `uid` up
  (`ContactCard/query`, filtered by `uid`, in the create's account) and answers `Conflict`, as
  CardDAV does, only where a copy is found (`JmapError::UidHeld`); with none it stays
  `Permanent`, and so does a refusal naming more than `uid`. A JMAP event create meets the same
  refusal on Stalwart and is answered the same way, the lookup (`CalendarEvent/query`)
  filtered by `uid` and `inCalendar`, which is Stalwart's name for the filter
  (`inCalendars` is `unsupportedFilter`). A lookup that itself fails (a throttle, a refused
  credential, a lost connection) is that failure, with its own class, not a `Permanent`
  refusal. Live: `provider-jmap/tests/live_duplicate_uid.rs`; Stalwart accepts a 100 000 byte
  `uid`, so the none-found branch is pinned offline. **An import does not mint**: a card
  without a `UID` is stored as sent, against RFC 6352 §5.1 (Stalwart keeps it so; Nextcloud gives it one of its own).

## Normalized card and raw preservation

`ContactCard` follows JSContact property-map semantics. Property ids, contexts,
preference values, labels, and unknown per-property data survive normalization.
The first-class projection covers:

- kind, structured name components (each with its phonetic form, `NameComponent::phonetic`), full name, nicknames, and phonetic/sort data;
- email addresses, phones, postal addresses, preferred languages, and time zone;
- organizations, departments, titles, roles, and personal information;
- anniversaries/dates, notes, URLs, media, online services, and crypto keys;
- relations, group members, keywords, calendars, scheduling addresses, and
  directory URIs;
- created/updated timestamps, revision tokens, localizations, and extensions.

The model is a useful portable projection, not a round-trip serializer.
`RawVcard`, `RawJsContact`, and `RawProviderJson` preserve the original provider
document beside it. Writes apply targeted intent to the raw document (or use a
provider's patch verb), then refetch the server's canonical card. Unknown
extensions and fields outside the normalized projection must not disappear.
All raw types use redacted `Debug`.

Malformed legacy vCards are best-effort normalized when the record remains
addressable. The raw bytes/text and parse diagnostics are retained. A malformed
optional property does not discard an otherwise useful card.

## Source classes and availability

Every contact source has a `ContactSourceClass`:

1. writable personal contacts;
2. read-only personal or suggested contacts;
3. organizational/directory contacts;
4. mail-history observations.

Optional sources degrade independently. Missing Graph organization/directory or
Google Other Contacts/directory permission produces a source-level
`Unavailable` result while owned contacts continue. Unavailable is persisted
separately from an empty successful snapshot, so a UI never represents missing
permission as "the directory has no people".

Address-book discovery runs before card sync. Account-global adapters expose a
combined convenience, but stores and reports retain separate source scopes.

## Provider matrix

### Microsoft Graph

- Recursively discover personal `contactFolders`; sync root contacts and each
  folder using their delta endpoints.
- Sync organizational contacts and directory users as independent, read-only
  sources. They are not inserted into a personal folder.
- Request immutable Outlook ids where supported. Preserve `changeKey` and the
  complete raw Graph JSON.
- Personal contacts support create, patch, and delete. Their current Graph
  update contract documents no conditional revision guard, so capability
  metadata reports `WriteGuard::Absent`. Do not infer a guard from `changeKey`.
- Graph's writable-field set is deliberately narrower than its read projection:
  birthday and homepage values are normalized on read, but the neutral
  multi-value anniversary/link maps are not advertised for writes because Graph
  exposes only one scalar of each. Never silently choose one value.
- Personal contacts are read with every property of v1.0's `contact` (`CONTACT_SELECT`); the
  organisational source keeps a select of its own, since an `orgContact` has none of the Outlook
  fields. What each becomes, and the vCard it is written as, is the table under "vCard". The
  spouse, children, assistant and manager are relations by name (`ContactRelation::uid` holds
  the name, as Google People's does); an IM address with a scheme is a URI, a bare one a user
  name; `profession` is a title of kind `role`; the business home page is a link in the `work`
  context.
- No vCard `UID`: `uid` is `None`, proven live (`live_fetch_contact_matches_the_synced_card`
  creates a contact, reads it back with no `uid`, and deletes it; run with the owner's approval).
- Fetch personal-contact and directory-user photos on demand. A missing photo is
  a normal absence, not a failed contact sync — see "Absence is an outcome, not a
  failure" below, including which photo route each resource kind actually offers.

A shared mailbox's contacts are a shared store, resolved by address and bound with
`MailboxPrincipal::shared` (`graph.md`, "The shared mailbox's contacts"); a delegate's token
then also needs `Contacts.Read.Shared` or `Contacts.ReadWrite.Shared`.

Relevant permissions include `Contacts.Read`/`Contacts.ReadWrite`,
`OrgContact.Read.All`, directory user permissions appropriate to the host, and
`ProfilePhoto.Read.All` for cross-user photos. The capture helper currently asks
for `Contacts.ReadWrite`, `OrgContact.Read.All`, `User.ReadBasic.All`, and
`ProfilePhoto.Read.All`.

### Google People

- Owned connections, Other Contacts, directory people, and contact groups are
  independent sources.
- Page tokens and sync tokens are opaque. The request parameters used with a
  token must match the initial request.
- Owned connections and Other Contacts sync tokens expire after seven days.
  `EXPIRED_SYNC_TOKEN` restarts that source with a full snapshot. Deleted-person
  markers become tombstones.
- Directory people retain their own sync tokens. `contactGroups.list` has only
  pagination, so group passes are generation-stamped full snapshots and never
  send the local snapshot sentinel as a Google `syncToken`.
- Only owned contacts are writable. Updates carry the source `Person.etag`; a
  stale ETag is a conflict. Capability metadata
  reports `WriteGuard::Enforced`.
- Owned-contact writes translate normalized name, nickname, email, phone,
  address, organization/title, birth date, note, URL, relation, and keyword
  intent into People API JSON. Patches begin with the preserved provider JSON,
  so unknown fields survive; duplicate provider update-mask names are collapsed.
- Because People API list synchronization can lag after a write, reconcile the
  written object with a direct `people.get`; do not advance the normal sync
  cursor.

Other Contacts and directory entries remain read-only. Contact group membership
writes remain deferred.

The Google capture helper asks for
`https://www.googleapis.com/auth/contacts`,
`https://www.googleapis.com/auth/contacts.other.readonly`, and
`https://www.googleapis.com/auth/directory.readonly` in addition to its
mail/calendar/identity scopes.

### JMAP Contacts

- Advertise and use `urn:ietf:params:jmap:contacts`.
- A shared account's address books are reached by binding the account
  (`JmapConfig::with_shared_account`); the listing asks `AddressBook/get` before reporting
  contacts (`jmap.md`, "Shared stores"). A book's `myRights` decides whether it takes writes.
- Sync `AddressBook/get|changes` before `ContactCard/query|get|changes`, paging the cards
  within `maxObjectsInGet` (`jmap.md`).
- Preserve the server-assigned card `id`, its `uid`, non-empty multi-address-book
  membership, rights, JSContact property ids, groups, and extensions.
- Use `ContactCard/set` for CRUD. JMAP state protects the set operation at a
  collection state boundary, but the neutral capability reports
  `WriteGuard::Absent`: it is not a per-card ETag guard.
- After discovery, bind a source adapter to the chosen book with
  `JmapProvider::with_contact_address_book` before exposing its destination to
  host writes. Until it is bound the adapter advertises **no** destination:
  JMAP has no well-known default book, and a fabricated id (the constructor
  once used the literal `default`) passes the host's own create-validation and
  is then rejected by the server — failure at the wrong layer, and a "save
  to…" picker offering a book that does not exist.
- A create is built from the **normalized card**, not from the stored raw
  JSContact. Raw contributes only the properties the engine does not model
  (vendor `x-` extensions, newer JSContact properties); everything modelled is
  re-derived from the card, including fields the host emptied. Returning raw
  verbatim would have shipped the pre-edit values of any card a host cloned
  and modified.
- Media/blob references use authenticated JMAP blob retrieval.

### CardDAV

- `CardDavProvider` shares DAV HTTP/TLS primitives with CalDAV but has separate
  discovery, normalization, and write code.
- Another principal's address books (a group's, a colleague's) are a shared store
  (`providers.md`, `caldav.md` "Shared stores"): listed from the user's principal, bound with
  `CardDavConfig::with_shared_account`. A bound provider writes where the store's book grants
  it and offers no destination in a read-only one.
- Discover address-book homes, ask the home whether it advertises the
  `addressbook` class, and only then list collections: a home without it offers
  no contacts. Prefer RFC 6578 `sync-collection`; a server without it is read through
  its CTag, a member listing and a multiget (`caldav.md`, "A server without
  `sync-collection`"). On Nextcloud one book of an account can need this while the
  others do not: the recently contacted book (`z-app-generated--contactsinteraction--recent`)
  lists no `sync-collection` in its `supported-report-set` and refuses it with a `415`, and has a
  `getctag`; the system address book (`z-server-generated--system`) does the report. A host learns
  that both are read-only from `AddressBook::is_writable` and from `contact_destination`, which is
  `None` there. Observed on 35.0.2 (`live_nextcloud_contacts.rs`).
- A changed card the sync returned without `address-data` (iCloud returns every card
  that way) is fetched with `addressbook-multiget`, requesting `getetag` and
  `address-data` (`multiget::fill_bodies`).
- Read, create and patch with `engine-vcard` ("vCard" below): a create writes the card whole in
  4.0, a patch rewrites the patched fields in the card's own version, so every field is
  writable.
- Create with `If-None-Match: *`; update and delete with `If-Match` using the
  resource ETag. Capability metadata reports `WriteGuard::Enforced`.
- A single card's refetch asks for 4.0, as the sync does. A request with no version asks for 3.0
  (RFC 6352 §10.4), and SabreDAV (so Nextcloud) converts a stored 4.0 card to it, so a patch
  built on that refetch wrote the card back as 3.0. The CTag fallback still asks with no
  version: a server without `sync-collection` is asked for nothing it was not asked before.
- Writability comes from `Props::grants_member_writes`, shared with the CalDAV
  calendar path: `DAV:all`, `DAV:write`, or `DAV:write-content` (never
  `DAV:write-properties`), and an unreported privilege set means writable.
  `CardDavProvider::rebind` re-derives it for the new collection from the books
  discovery already listed, so a rebind neither repeats discovery nor silently
  drops write capability.
- Embedded and authenticated URI photos are fetched on demand. Both photo cache
  keys hash the resource URI — an inline `PHOTO;ENCODING=b` *is* a `data:` URI
  holding the whole image, and neither key may carry it.

- **Import** (`contact_import.rs`, the `import` feature; the survey and the steps are in
  `docs/design/calendar-and-contact-import.md`) stores a card byte for byte, in a vCard version
  the book's `supported-address-data` names (else refused unsent, never converted). The `UID` is
  looked up with `addressbook-query` (`match-type="equals"`), and a `403`/`409`
  `no-uid-conflict` names the holder, so a card the book holds is already there; a card without
  a `UID` is named by its bytes' hash. All three harness servers keep all 26 properties of a
  rich 4.0 card, so there is no per-field `kept` yet. Names follow `DavHref::mint`, as every
  create's do. `replace_contacts` stores a changed card over its copy under `If-Match`
  (`caldav.md` → "Import"; a card schedules nothing, so the copy is not read first). Live in
  `tests/contacts/import.rs` on Stalwart, SabreDAV and Nextcloud.
- **A create always sends a `UID`** ("A card's `UID`"), a minted one naming the resource by the
  same hash (`carddav_ops::new_card`). Live (`tests/contacts/uid_less_create.rs`): Stalwart,
  SabreDAV and Nextcloud keep it, list the card under that name, and refuse the same draft
  again.

The Stalwart fixture writes the shared person/group cards over CardDAV; the
gated `provider-caldav/tests/live_contacts.rs` reads them through both JMAP and
CardDAV and compares normalized identity, kind, names, emails, and members. The
same file drives the **write** round trip against Stalwart (create → read back →
patch → read back), which is what the offline fakes cannot vouch for: they answer
canned bytes whatever vCard they are handed.

## vCard

`engine-vcard` is the engine's one vCard layer, apart from any transport, so a host exports and
imports `.vcf` text without CardDAV: `parse` reads 4.0, 3.0 and 2.1; `write(card, version)` writes
4.0 (RFC 6350, mapped as RFC 9555 maps JSContact) or 3.0 (RFC 2426); `patch` applies a
`ContactPatch` to stored text in its own version. What `write` emits, `parse` reads back:
`engine_vcard::conformance::carried` (feature `conformance`) is the projection the round-trip
suites compare.

- **`write` requires the card's `uid`** (RFC 6352 §5.1) and never mints one: a Graph or Google card
  has none, and only the host knows the identity to give it. CardDAV's create gives a draft
  without one the minted `UID` ("A card's `UID`") before it writes.
- **Properties the model has no field for** are kept as RFC 9555 `vCardProps` (jCard arrays,
  RFC 7095) under `ContactCard::extended["jscontact/vCardProps"]`, the key a JMAP card's own
  `vCardProps` arrive under: `parse` keeps every unknown property there and `write` writes them
  back. Names, parameter names and groups outside RFC 6350's name syntax are skipped, and a raw
  value with a line break is not written, so nothing there writes syntax.
- **3.0 spells 4.0's properties as Apple does** where Apple has a name (`KIND`, `MEMBER`,
  `ANNIVERSARY`, `RELATED`, `SOCIALPROFILE` as `X-ADDRESSBOOKSERVER-KIND`,
  `X-ADDRESSBOOKSERVER-MEMBER`, `X-ANNIVERSARY`, `X-ABRELATEDNAMES`, `X-SOCIALPROFILE`), and
  otherwise with `X-` before the 4.0 name; `parse` reads either spelling. A 3.0 card keeps only a
  first preference (`TYPE=pref`), calls a phone feature `text` `msg`, names an inline medium's
  format by its subtype (`TYPE=JPEG`, read back under the type the property holds: `image/` for a
  photo or logo, `audio/` for a sound, `application/` for a key), and has no parameter for an
  address's country code, coordinates and zone.
- **Every value is escaped** (`\r\n`, a lone `\r` and a lone `\n` all become `\n`), parameter
  values are caret-encoded (RFC 6868) and quoted where they hold `,`, `;` or `:`, URIs are written
  without line breaks, and every line is folded at 75 octets on a character boundary. Each
  structured part (`N`, `ADR`, `ORG`) is escaped before the `;` joins it. A URI value (a `tel:`
  number included) is not text-escaped. A `PROP-ID` a card repeats is read under the next free
  id, so no property overwrites another.
- **`patch`** removes a field by every name either version gives it, with the lines grouped with
  it (Apple's `item1.X-ABLabel`), and a name edit writes `FN` as `write` does (the organisation, else the first email address, when the name has none) and in 3.0 an empty `N`.
- **`FN` is required in both versions**: a card without a name is named by its organisation, else
  its first email address. 3.0 also requires `N`, written empty when the card has no components.
- **Dates** are the model's (`YYYY-MM-DD`, `--MM-DD`, `YYYY-MM`), written in 4.0's basic form
  (`18151210`, `--1210`) and in 3.0's extended form, a date without a year in Apple's
  `X-APPLE-OMIT-YEAR` form.
- **Photos a source holds by reference** (Graph: an empty URI, the photo a request of its own)
  are not written. `inline_photos(provider, account, card)` fetches each and puts it in the card
  as a `data:` URI (its media type from the source, else from its first bytes), so the vCard
  carries the image: inline in 4.0, `ENCODING=b` in 3.0. A photo the source holds none for is
  removed.
- **Live** (`provider-caldav/tests/live_vcard.rs`): Graph's fixtures, read through the adapter
  and written in each version, are imported into a scratch book and read back with every value
  they were sent with on Stalwart, SabreDAV and Nextcloud. All three take both versions; none
  is 3.0-only. `provider-graph/tests/live_contacts_vcard.rs` (read only) does the same in memory
  for every contact of a real account, photos included.

| Graph `contact` | Model | vCard 4.0 | vCard 3.0 |
|---|---|---|---|
| (none: the host gives one) | `uid` | `UID` | `UID` |
| `displayName` | `name.full` | `FN` | `FN` |
| `title`, `givenName`, `middleName`, `surname`, `generation` | `name.components` | `N` (RFC 9554 adds a secondary surname) | `N` |
| `nickName` | `nicknames` | `NICKNAME` | `NICKNAME` |
| `emailAddresses[].address` | `emails` | `EMAIL` | `EMAIL` |
| `businessPhones`, `homePhones`, `mobilePhone` | `phones`: `work`, `private`, `mobile` | `TEL;TYPE=work`, `home`, `home,cell` | the same |
| `businessAddress`, `homeAddress`, `otherAddress` | `addresses`: `work`, `private`, `other` | `ADR;TYPE=…;CC=` | `ADR;TYPE=…`, `LABEL` |
| `companyName`, `department` | `organizations` | `ORG` | `ORG` |
| `jobTitle`, `profession` | `titles`: `title`, `role` | `TITLE`, `ROLE` | the same |
| `birthday` | `anniversaries`: `birth` | `BDAY` | `BDAY` |
| `personalNotes` | `notes` | `NOTE` | `NOTE` |
| `businessHomePage` | `urls`: `work` | `URL;TYPE=work` | the same |
| `categories` | `keywords` | `CATEGORIES` | `CATEGORIES` |
| `imAddresses` | `online_services` | `IMPP`, or `SOCIALPROFILE;VALUE=text` | `IMPP`, `X-SOCIALPROFILE` |
| `spouseName`, `children`, `assistantName`, `manager` | `relations` | `RELATED;TYPE=…;VALUE=text` | `X-ABRELATEDNAMES;TYPE=…` |
| `createdDateTime`, `lastModifiedDateTime` | `created`, `updated` | `CREATED`, `REV` | `X-CREATED`, `REV` |
| `yomiGivenName`, `yomiSurname` | `phonetic` of the given and surname components | `X-PHONETIC-FIRST-NAME`, `X-PHONETIC-LAST-NAME` (Apple's) | the same |
| `yomiCompanyName` | `vCardProps` (an organisation has no phonetic form) | `X-PHONETIC-ORG` (Apple's) | the same |
| `initials`, `fileAs`, `officeLocation` | `vCardProps` | `X-MS-INITIALS`, `X-MS-FILE-AS`, `X-MS-OFFICE-LOCATION` | the same |
| `photo` (a request of its own) | `media`: `photo`, through `inline_photos` | `PHOTO:data:…` | `PHOTO;ENCODING=b;TYPE=JPEG` |

The rest of the model, filled by other sources, is written too: `KIND` and `MEMBER` for groups,
`LANG`, `KEY`, `CALURI`, `FBURL`, `CALADRURI`, `SOURCE` and `ORG-DIRECTORY`, `TZ`, `EXPERTISE`,
`HOBBY` and `INTEREST`, `ANNIVERSARY`, `DEATHDATE`, `BIRTHPLACE` and `DEATHPLACE`, `LOGO` and
`SOUND`. What no vCard property carries is not written: a property's `label` (Graph fills it with
an email address's display name), an anniversary or personal-information kind outside the ones
above, a name component of an extension kind, a resource's title and fingerprint, the phonetic
system, the phonetic of any component but the given and surname ones, and a phonetic script (the
model has none; `SCRIPT` is not read). RFC 9554 §3's own form, a second `N;ALTID=…;PHONETIC=…`, is
read but never written: SabreDAV 4.7 and so Nextcloud refuse a card with two `N` (HTTP 415), which
the live suites show.
Lossy by the format: Apple's properties hold one phonetic string per kind of name part, so the forms
of several given-name (or surname) components are written joined by a space and read back onto the
first component of that kind, and a component with an empty value keeps its phonetic only when no
other component of its kind exists. `conformance::carried` compares the joined string per kind,
which is all the vCard holds, and the component values themselves.
RFC 9553 §1.5.4 requires a `phoneticSystem` or a `phoneticScript` beside any `phonetic` and gives no
default. `ContactName::phonetic_system` is that system, or `PHONETIC_SYSTEM_SCRIPT` (`script`) for a
form that is another script's respelling and names no system: Graph's yomi names, Google's
`phonetic*Name` fields, Apple's `X-PHONETIC-*` and a JMAP card with only a `phoneticScript` read as
it. The JMAP writer sends `phoneticSystem` for a real system and otherwise `phoneticScript`, the
ISO 15924 code of the form's first letter (`Hrkt` for kana, `Zzzz` when unknown). A component with
an empty value (a phonetic form with no name beside it) is not sent to JMAP: it names no part of
the name; Graph and vCard keep it.
A component's `phonetic` is JSContact's own (RFC 9553 §2.2.1.2): JMAP carries it natively, and
Google People's `phonetic*Name` fields (given, middle, family, prefix, suffix) fill it. Graph's
`parentFolderId` is the book, and its primary, secondary and tertiary email addresses repeat
`emailAddresses`.

## Writable-field capabilities and write lifecycle

Each destination reports account, address book, source class, writability,
guard strength, and an explicit `ContactFieldSet`. A create or patch is rejected
before enqueue if it requests an unsupported field. Fields are never silently
dropped and never stored as local overlays.

`ContactDraft` and `ContactPatch` are intent. Writes:

1. name one account and one writable address book/source card;
2. validate fields and enqueue a durable outbox operation;
3. perform exactly one provider side effect under the outbox lease;
4. refetch the provider's canonical card;
5. apply that card without advancing the source's normal sync cursor;
6. finish the pending operation.

A stale enforced guard is `Conflict`: refetch, let the user rebase intent, and
never blind-retry. Delete is idempotent when the record is already absent.

## Unified people derivation

People are a replaceable derived index. Source contact rows are not rewritten or
coalesced.

### Conservative joins

Two source cards join only when they share an exact canonical email.

No provider currently exposes a stable cross-source person handle, so shared
canonical email is the **only** join signal. An earlier `PersonSource::explicit_links`
field modelled a second one, but nothing ever populated it — the branch was dead — so
it was removed rather than left as a speculative seam. If a provider does grow such a
handle, reintroduce the field *and* the code that fills it in the same change.

Canonicalization trims surrounding whitespace, preserves the local part exactly
(including case), converts an internationalized domain to ASCII, and
case-folds only the domain. It never applies Gmail dot removal, plus stripping,
phone matching, fuzzy names, or provider-specific alias rules. Invalid addresses
do not become join keys. Cards without an email remain separate unless
explicitly linked.

Connected components are transitive: if A shares one exact email with B and B
shares another with C, the three source cards form one person. Every selected
value retains source provenance.

Preferred display names are deterministic:

1. writable personal contact;
2. read-only personal/suggested contact;
3. directory contact;
4. mail-history display name;
5. canonical email.

The same priority, then account/source/contact ids, breaks ties for other
preferred values.

Where a person has none of those — no name on any source card and no valid
email — `Person::display_name` is `None`. **The engine does not invent a
label.** It used to substitute the English string "Unnamed contact", which is
untranslatable text minted inside a provider-neutral, I/O-free core and shown
verbatim by every host. Choosing what to call a nameless contact is a
presentation decision, so the `Option` hands it to the host, which knows the
user's language. Hosts sort such people under the empty string; the page cursor
encodes the same key, so paging stays consistent.

`RecipientSuggestion::display_name` stays a plain `String`: a suggestion is
always shown against an address, and falling back to that address is real data
rather than invented text.

### Generations and stable ids

Applying contact changes increments a contact-source generation. Rebuilding
reads one consistent generation and atomically replaces people only if the
generation is still current. A failed compare-and-swap retries from fresh
sources.

`PersonId` survives ordinary rebuilds:

- an unchanged component keeps its id;
- a merge keeps the oldest id and records aliases from retired ids;
- a split deterministically keeps the prior id on the lexicographically first
  component and mints ids for the rest;
- a new component receives the next store-local id.

Aliases are resolved by `person(PersonId)` so stale UI references remain useful.

## Photo cache

`ContactStore::contact_photo` and `put_contact_photo` keep only metadata in the
database; bytes live in the same content-addressed blob area as raw mail source.
Entries are keyed by account/source-card **plus a digest of the media resource's
URI**, and validated by the media fingerprint when present, otherwise by the card
ETag/changeKey, otherwise by a digest of the media URI. Both keys hash rather than
store the URI, for the same reason: a vCard inline photo arrives as a `data:` URI
holding the entire image, and a verbatim key would write a second copy of it into a
column that is string-compared on every read. The resource component is load-bearing: a
card can carry several media resources (a `PHOTO` and a `LOGO` both land in
`ContactCard::media`) and the ETag fallback is identical for every resource on one
card, so a card-only key let a `LOGO` fetch satisfy a later `PHOTO` read.
A changed fingerprint is a cache miss and triggers a provider fetch.
Binary DAV reads must not pass through UTF-8 decoding.

A photo URI comes from remote *content* and may name any host, so the fetch is
**not** unconditionally authenticated — see "Credentials and remote-content URLs"
in `providers.md`.

### Absence is an outcome, not a failure

`ContactsProvider::fetch_contact_photo` returns `Option<ContactPhoto>`. For nearly
every correspondent outside the user's address books there is no picture anywhere, so
an adapter that reported that as an error would make "nobody has a photo" and "the
fetch broke" the same answer, and leave a caller no way to remember the first. Each
adapter maps its own absence signal to `Ok(None)`; a transport failure, a refused
permission or a malformed response stays an error.

The store therefore answers a three-state `ContactPhotoCache` — `Hit`, `NoPhoto`,
`Miss` — and `put_contact_photo_absent` records the negative. A negative row carries
no bytes (empty `content_hash`, `missing = 1`; migration **v11**) and is stamped with
the store clock, so `contact_photo` expires it against a caller-supplied
`negative_ttl` (`engine-api` uses a week). It is also bound to the same fingerprint as
a positive entry, so an edited card re-asks at once rather than waiting the negative
out. Without the negative, every pass over a mailing list re-probes the same
strangers; without the expiry, a colleague who uploads a picture never gets one.

`Engine::contact_photo` fetches once and returns a `ContactPhotoFile` — a **path**
into the blob area, not bytes. A host draws one of these per visible row, so copying
each image through the API only to write it out again is work nobody needs; the file
is named by the SHA-256 of its contents, so its name changes when the photo does.
`Engine::cached_contact_photo` is the same read with no provider behind it, for the
pass that builds a screen and must not grow a network fetch.

The provider a host passes is the one `Engine::contact_source` names: an account connects one
adapter per contact source, each knows only its own ids, and Graph refuses another source's id as
`ErrorInvalidIdMalformed`.

### Photo delivery per provider (surveyed, and each verified live)

| Adapter | Where the image comes from | How "no photo" arrives |
|---|---|---|
| Graph | The card advertises a photo resource with an **empty** URI; the URL is derived from the card id. `user` items (directory) offer `photos/{size}/$value` and are asked for `240x240`; a `contact` has only the singular `photo/$value` | 404 — `ErrorItemNotFound` on a contact, `ImageNotFound` on a user |
| Google People | `photos[].url`, with a `=s240` **path suffix** appended | 404/410 on the CDN URL; a person with no picture has only a `default: true` entry, which the normalizer drops |
| JMAP | `media[].blobId` through the session `downloadUrl`, **or** an inline `data:` URI when the card has no blob | 404/410 on the blob download |
| CardDAV | A `PHOTO` property: an inline `data:` URI, or a remote href | 404/410 on the remote href; a card with no `PHOTO`, or only one with no value, advertises no media at all |

Two shapes of absence follow from that table, and a host needs both: a card that
**advertises no photo resource** (answerable without a request) and a card that
advertises one the source turns out not to hold (answerable only by asking). Graph is
always the second kind — whether an image exists is never visible on the card, which
is why its normalizer emits the resource unconditionally rather than leaving the
question unanswerable.

**Three provider traps here, each found by calling the real server and invisible to
the offline fakes** (which answer canned bytes whatever URL they are sent):

- **Graph's sized `photos/{size}` collection is a `user` route, not a `contact` one.**
  Asking a contact for a size is `400 RequestBroker--ParseUri`, "Resource not found
  for the segment 'photos'" — a *different status* from every absence, so it fails the
  fetch outright rather than reading as "no photo". Only the directory source is asked
  for a size.
- **Graph answers an unlisted size with 404 too** (`ErrorInvalidImageId`, against
  `ImageNotFound` for a real absence). Status alone cannot separate them, so the size
  constant must stay on Microsoft's documented list; the fallback to the unsized
  resource means a mistake there costs an extra request rather than a wrong answer.
  Both bodies are captured under `provider-graph/tests/fixtures/error/`.
- **Google's photo CDN takes the size as a path suffix (`…=s240`), and accepts
  `?sz=240` while silently ignoring it** — 200, a valid image, the original pixels.
  Measured on a real photo: bare URL 512x512 / 65 KB, `=s240` 240x240 / 17 KB,
  `?sz=240` identical to bare. Nothing offline can tell a working size request from an
  ignored one, so the live test asserts the returned image's **dimensions**.

**A vCard `PHOTO` with no value is no photo.** The example contact Nextcloud puts in a new
account's book (35.0.2) has one inline picture and two lines reading `PHOTO;VALUE=URI:`.
`engine-vcard` reads no resource from a line with no value, so the picture is the card's only one.
A card stored with such a resource keeps it until the card is synced again, so the CardDAV adapter
answers an empty URI with no photo and sends nothing: resolved as a reference it names the
server's own address, which Nextcloud redirects (`302`) to its sign-in page or dashboard. In the
neutral model an empty URI is Graph's alone.

A JSContact `media` entry may carry its image inline as a `data:` URI instead of
naming a blob — a card that reached the server as a vCard with `PHOTO;ENCODING=b` has
no blob to reference. Both the JMAP and CardDAV adapters can receive that shape (the
Google and Graph payloads never do), so both decode it.

## Recipient observations

Recipient history is derived from mail encountered by the configured normal,
windowed mail sync. It is not lifetime history.

Before applying changed messages, resolve current mailboxes with the normalized
`Sent` role. A changed message that belongs to a Sent mailbox contributes its
`To`, `Cc`, and `Bcc` recipients, deduplicated by canonical email per source
message. The apply transaction commits message rows, sync state, and recipient
observations atomically.

Observations are keyed by `(account, source message, canonical email)`, so replay
does not increase counts. A replay changes nothing but a sent instant the stored observation
lacks, which it fills in: the instant is the source message's and never changes, so a stored
observation without one was recorded from a read that could not see it (an older reading of an
IMAP message), and the re-snapshot that reads the message again is what dates it. Moving or deleting a message does not delete an
observation. Self-addressed recipients are retained. Existing stored messages
are backfilled once through an interaction-index version marker; no mail resync
is forced.

Forgetting history marks matching existing observations suppressed rather than
deleting source identities. A replay therefore cannot resurrect them. A newly
encountered source message for the address is eligible. Per-account and global
clear operations use the same suppression rule. Synced contacts are unaffected.

## Queries and suggestions

People pages use stable keyset cursors bound to query, filters, ordering, and
people-index generation. A changed generation invalidates the cursor. Search
covers normalized name, email, phone, organization, and title. Filters include
account, address book, source class, card kind, group, and writability. Ordering
is deterministic by display name then `PersonId`.

Recipient suggestions emit one result per canonical email with optional
`PersonId`, preferred name, provenance, saved-contact status, sent count, and
last-sent time. Matching and ranking are:

1. exact email;
2. name/email token prefix;
3. email substring;
4. source priority;
5. interaction recency;
6. interaction frequency;
7. canonical email.

An empty query returns recent/frequent observed recipients before contacts
without interactions. Results include per-account coverage: the configured
observed mail window and whether a Sent collection was identifiable. The API
must never call that coverage complete lifetime history.

## Required tests and evidence

Lock invariants in pure tests before implementation: raw preservation,
JSContact/vCard parity, exact-email transitive joins, false-merge prevention,
no-email cards, provenance, stable ids/aliases/splits, and deterministic
preferences.

Store contracts cover contact tombstones, generation CAS, migration from every
prior schema, account purge, observation idempotency/suppression, and atomic
object/cursor/index application. Suggestion tests cover matching, ranking,
cross-account uniqueness, all recipient fields, retained deleted-message
history, self-addresses, empty queries, cursor validation, and coverage.

Every provider needs snapshot/delta/tombstone/cursor-recovery, permission
degradation, write conflict, unsupported-field, group, photo, malformed-payload,
and raw-preservation tests. Offline fakes must assert exact outbound requests.
Any changed provider request bytes also require a scrubbed transcript or the
appropriate token-gated/live server test.
