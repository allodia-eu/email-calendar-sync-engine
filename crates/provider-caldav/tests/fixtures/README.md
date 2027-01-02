# CalDAV/CardDAV response fixtures

Captured responses from the two harness servers, replayed through the fake
`DavExecutor` so the offline suite is driven by what a real server actually sent
rather than by what we expected it to send. Scrub anything identifying before
committing: these come from throwaway harness accounts only
(`alice@test.local`), never from a real mailbox.

| Fixture | Server | What it pins |
| --- | --- | --- |
| `principal.xml` | Stalwart | The lenient discovery shape — `calendar-home-set` returned directly at the well-known path. |
| `calendar-home.xml` | Stalwart | The calendar-home listing, and the writable `DAV:current-user-privilege-set`. |
| `calendar-home-sabredav.xml` | SabreDAV | The same listing with **two** answers to "what may I do here": Alice's own calendar and Bob's read-only share. |
| `sync-initial.xml` / `sync-noop.xml` | Stalwart | The RFC 6578 `sync-collection` snapshot, and the held-token empty delta. |
| `sync-collection-refused-nextcloud.xml` | Nextcloud | The body of the `415` the recently contacted address book answers a `sync-collection` with: `DAV:supported-report`, so the book is read through its CTag (`ctag_sync_tests.rs`). Byte-for-byte; it names no account. |
| `truncated/stalwart-sync-page{1,2}.xml` | Stalwart | A `sync-collection` cut at the server's limit and its continuation: page 1 ends with the request-URI's `507 Insufficient Storage` (`number-of-matches-within-limits`) and a token, page 2 has none. Captured from a 9,136-event calendar on 2026-12-02, cut to a few members; the hrefs, UIDs and events are made up in the observed shape (`sync_pages.rs`). |
| `options-dav-stalwart.txt` | Stalwart | The `DAV:` response header of an `OPTIONS` on the calendar home — **with** `calendar-auto-schedule` (RFC 6638 §2). |
| `options-dav-sabredav.txt` | SabreDAV | The same header **without** it. |
| `concurrency-limit-stalwart.json` | Stalwart | The body of the `400` a `PUT` over the account's concurrency cap is refused with — RFC 8620's `limit` problem details, `maxConcurrentRequests`, on a DAV endpoint (`throttle.rs`). Byte-for-byte; it names no account. |
| `shared-delegation-{stalwart,sabredav,nextcloud}.xml` | each | Alice's principal asked for the proxy sets and `principal-collection-set` (`DELEGATION_PROPFIND`): Stalwart answers the proxy sets `404`; SabreDAV names dave (read) and support (write); Nextcloud names bob (read) and four principal collections. |
| `shared-principals-{stalwart,sabredav}.xml`, `shared-principals-nextcloud-405.xml` | each | The principal collection at Depth 1: Stalwart lists alice, bob, dave and support, each with both homes; SabreDAV lists everyone with the closed principals' properties `403`; Nextcloud refuses `405`. |
| `shared-home-*.xml` | each | A candidate's calendar home: dave's and support's open, SabreDAV's bob listed but closed (`207`, every property `403`), Nextcloud's bob open through the delegation. Each calendar carries `DAV:owner`. |
| `shared-books-stalwart-{dave,support}.xml` | Stalwart | A candidate's address-book home (`ADDRESS_BOOK_LIST_PROPFIND`): dave's shared book read-only, the group's default book with every privilege. Bob's answers `403`. |
| `shared-book-principal-stalwart-dave.xml` | Stalwart | Dave's principal asked for its address-book home and the credential's `current-user-principal`: what binding a shared address book reads. |
| `shared-principal-stalwart-dave.xml`, `shared-principal-nextcloud-bob.xml` | Stalwart, Nextcloud | One principal asked directly: what bound discovery reads (home, address set, and the credential's `current-user-principal`). |
| `import/{stalwart,sabredav,nextcloud}-*.xml` | each | The answers to the exact requests the calendar importer and `create_calendar` send (`calendar_import.rs`, `calendar_create.rs`): `MKCALENDAR` and its read-back (`*-created-listing`), the import `PROPFIND` (`*-import-props`: `max-resource-size`, `sync-token`, CTag), the `UID` `calendar-query` with nothing held and with the object held (SabreDAV listing the duplicate it accepted beside it), a second `PUT` to a taken name (`*-put-again`), a second object with a held `UID` (`*-put-second-uid`: Stalwart's `403` and Nextcloud's `409`, each with `no-uid-conflict` naming the holder) and an object with no component (`*-put-invalid`: Stalwart's `412`, STALWART-2). Captured from scratch calendars on 2026-11-23; the identifiers are harness accounts and `example.com`. |
| `import/{stalwart,nextcloud}-card-*.xml` | Stalwart, Nextcloud | The same for the card importer and `create_address_book`: the extended `MKCOL` and its read-back, the import `PROPFIND` (`supported-address-data` with each server's versions), the `addressbook-query` with `match-type="equals"` (empty, held, and asked for a prefix, which neither matches), a taken name, a second card with a held `UID` (`403`/`409` naming the holder) and a body that is not a vCard (Stalwart's `412` `supported-address-data`, Nextcloud's `415`). |
| `import/{sabredav,nextcloud}-replace-{stale,gone}.xml` | SabreDAV, Nextcloud | The `412` to a `PUT` with `If-Match`, for an event and a card alike: a tag the object no longer has, and an object that was deleted. Stalwart answers both `412` with no body. Captured 2026-12-29 from scratch collections. |
| `spelling/{stalwart,sabredav,nextcloud}-{cal,card}-*.xml` | each | Six names (`plus+eq=`, `at@colon:paren()`, `café`, `sp ace`, `pct%`, `q!$&'*,;`) as each server lists them: `sync-initial` (the `sync-collection` snapshot of a scratch calendar or address book), `propfind-etags` (the Depth 1 listing of its members) and `sync-removed` (the delta after one member was deleted in lower-case hex: the `404` entry carries the server's listing spelling, not the `DELETE`'s). Stalwart lists the sub-delimiters literal and the account's `@` as `%40`; SabreDAV and Nextcloud list lower-case hex. Captured 2026-12-02 from scratch collections of ours, which were deleted afterwards (Nextcloud keeps a deleted calendar in its trash); the accounts are harness ones. Stalwart stores `,` and `;` of the last name's `UID` escaped. |
| `spelling/{fastmail,icloud,google}-cal-*`, `spelling/fastmail-card-*` | Fastmail, iCloud, Google | The same six names (Google's calendar without `sp ace`, GOOGLE-3) in a scratch calendar or address book (Google's primary calendar, cut to ours), with each server's listing style (PENDING-4). iCloud and Google answer the sync without bodies, so `*-multiget-listed` is the `calendar-multiget` that names each member as listed, and each answer is keyed canonically (`spelling_fixture_tests.rs`). Captured 2026-12-03 from test accounts; the account is `alice@example.com` and iCloud's account number `1234567890`, and the objects were deleted afterwards. |
| `spelling/icloud-card-*` | iCloud | ICLOUD-1: the address book's sync delta and listing, cut to our cards. `at@colon:paren()` and `q!$&'*,;` were sent unescaped and stay reachable; the listing holds the `&` raw (not well-formed XML) and three cards created under escapes (`café-4774`, `plus eq=-2d40`, `sp ace-c95b`), listed decoded, which no request reaches. |
| `spelling/yahoo-card-*` | Yahoo | YAHOO-16: the listing of cards created under the canonical names, which Yahoo lists raw (`sp ace`, `café`, `pct%`) and with `( )` dropped (`at@colon:paren`); a multiget naming a raw space and a raw `é` as listed (`multiget-listed`, both answered), naming a stray `%` (`multiget-stray-percent.txt`: `500`, no body), and naming four cards canonically (`multiget-canonical`, each answered under its raw name). Captured 2026-12-03; the account is `alice@example.com`, and the cards were deleted afterwards. |
| `yahoo/cal-window-propfind.xml`, `yahoo/cal-query-wide.xml`, `yahoo/cal-multiget-wide.xml` | Yahoo | YAHOO-20: a Depth 1 `PROPFIND` of a calendar holding eight events from 2020 to 2030, which lists the four from September 2026 to June 2027; and a calendar holding events from 1950 to 2150 and a series begun in 1990, listed whole by the `calendar-query` over all time the CTag path sends, with the multiget answering that listing as it named them, the two Yahoo lists doubly encoded included (`ctag_sync_tests.rs`). Yahoo adds an `ORGANIZER` naming the account (YAHOO-10), scrubbed to `alice@example.com`; the account id is `a0b1…`. Captured 2026-12-03 from a scratch calendar, deleted afterwards. |
| `yahoo/cal-put-refused.txt` | Yahoo | YAHOO-17: the `PUT` of an event whose `UID` holds `:` refused with `400` and no body. |
| `principal-outbox-{stalwart,nextcloud,sabredav}.xml` | each | The principal asked for its scheduling outbox and address set (`PRINCIPAL_PROPFIND`): Stalwart and Nextcloud name an outbox, SabreDAV answers it `404`. Captured December 2026 from the harness accounts. |
| `free-busy-{stalwart,nextcloud,nextcloud-unknown}.xml` | Stalwart, Nextcloud | The `schedule-response` to a `VFREEBUSY` posted to the outbox. Stalwart answers in an order of its own; Nextcloud grades `BUSY-TENTATIVE` and, for an address it does not know, `3.7`. |
| `free-busy-nextcloud-disabled.xml`, `free-busy-sabredav-501.xml` | Nextcloud, SabreDAV | The whole `POST` refused: `403` with `disableFreeBusy` set, and `501` where no scheduling plugin handles it. |
| `principal-search-property-set-nextcloud.xml`, `room-search-nextcloud.xml` | Nextcloud | The principal collection offers searching on `displayname` and `email-address` only, and a search on `calendar-user-type` answers an empty `207`. |
| `principal-search-property-set-rooms.xml`, `room-search-rfc.xml` | written to RFC 3744 §9.4, §9.5 and RFC 6638 §2.4.2 | A collection that offers `calendar-user-type`, and a search for rooms with one room not invitable (no `mailto:` address). Neither harness server has a room directory. |
| `talk-capabilities.json` | Nextcloud | `GET /ocs/v2.php/cloud/capabilities` with Talk installed and nothing configured: `spreed.config.conversations` says a conversation may be made and needs no password (`talk.rs`). |
| `talk-room-created.json` | Nextcloud | The answer to making a public conversation (`roomType` 3), whose `token` names it in its link (`talk.rs`). |

## The two `OPTIONS` fixtures are the discriminating pair

`Capabilities::calendar_scheduling` is discovered, so it needs a server that
advertises RFC 6638 and one that does not. The `.txt` files hold one header value
each, verbatim, because that header *is* the whole response — an `OPTIONS` returns
no body.

The SabreDAV negative is a property of **this harness's configuration**, not of
SabreDAV: `docker/sabredav/server.php` loads `Sabre\CalDAV\Plugin` and deliberately
not `Sabre\CalDAV\Schedule\Plugin`, so it serves calendar *access* only. That is the
point — it is the plain-CalDAV deployment the capability exists to detect, and the
one where an inbound invitation arrives as mail and never reaches the calendar.
Loading the scheduling plugin there would delete the only negative case we have.
