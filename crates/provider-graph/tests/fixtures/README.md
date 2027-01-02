# provider-graph test fixtures

Real Microsoft Graph **v1.0** JSON responses captured from a throwaway personal
account (`outlook.com`) via `tools/graph-oauth`, then **scrubbed** of PII. The
object *shapes* are verbatim from the live API; only account-identifying values
were mapped to deterministic fakes, consistently, so cross-references survive:

- emails → `testuser@example.test`, names → `Test User`, user id → `00000000feedface`
- folder ids → role names (`folder-inbox`, `folder-sentitems`, …; `folder-root`
  for the `msgfolderroot` parent), message ids → `message-N`
- `conversationId`/`@odata.etag`/`changeKey`/`internetMessageId`/`conversationIndex`
  → ordinal fakes; opaque `$deltatoken`/`$skiptoken` payloads → `opaque-token-N`
- body/`bodyPreview`/`webLink` content → fixed placeholders

The scrub is reproducible: `scratchpad/scrub.py` (kept out of the repo) maps the
gitignored raw captures under `tools/graph-oauth/.local/raw/` to these files. The
3 message fixtures are deterministic self-sent messages ("Fixture: …").

## Files

| Fixture | Real Graph call | Protects |
| --- | --- | --- |
| `mail/me_identity.json` | `GET /me?$select=displayName,mail,userPrincipalName` | that `$select` is **not applied** on a personal account: the real payload carries all twelve default `user` properties, so the normalizer must pick its three out of the noise |
| `mail/mailfolders.json` | `GET /me/mailFolders?$top=50` | folder → `Mailbox` normalization (8 folders, the mailbox root's own children) |
| `mail/throttled_mailbox_concurrency.json` | any mail read, with five requests in flight against one mailbox | the **exact** bytes Exchange Online refuses with — see the note below |
| `mail/mailfolders_children.json` | `GET /me/mailFolders/{archive}/childFolders?$top=100` | the tree walk's first hop: `Fixture parent`, nested under Archiveren |
| `mail/mailfolders_grandchildren.json` | `GET /me/mailFolders/{Fixture parent}/childFolders?$top=100` | its **second** hop: `Fixture child`, two levels down — one level is all `$expand` can do (see Finding 25) |
| `mail/mailfolders_children_hidden.json` | `GET /me/mailFolders/{conversation history}/childFolders?$top=100` | a folder whose `childFolderCount` is 1 answering with an **empty** page (see Finding 25) |
| `mail/mailfolders_delta.json` | `GET /me/mailFolders/delta` | folder container delta + `deltaLink` cursor |
| `mail/messages_delta_snapshot.json` | `GET /me/mailFolders/inbox/messages/delta?$select=…` | **initial** sync: full message objects + `deltaLink` |
| `mail/messages_delta_nochange.json` | replay the snapshot `deltaLink` | incremental no-op (`value:[]` + new `deltaLink`) |
| `mail/messages_delta_changed.json` | replay after `PATCH isRead` | **lightweight partial** changed entry — no `@odata.etag` (see Finding 4) → re-fetched |
| `mail/messages_delta_changed_full.json` | replay after `PATCH flag` | **full** changed entry (has `@odata.etag`) → used directly, no re-fetch |
| `mail/messages_delta_removed.json` | replay after `DELETE` | `{ id, @removed:{reason} }` tombstone shape |
| `mail/messages_list_page1.json` / `_page2.json` | `GET …/messages?$top=2` + its `@odata.nextLink` | real `nextLink` pagination chain |
| `mail/message_detail.json` | `GET /me/messages/{id}` | full single-message shape (the changed-id re-fetch) |
| `mail/importance_header_shapes.json` | thirty drafts created from MIME, one per importance header shape, each read back with `$select=importance` and deleted | what Exchange makes of every shape (precedence, a repeated header, an unreadable value, whitespace, comments): the rule `Importance::from_headers` copies, checked shape by shape by `importance_shapes_tests.rs`. Only header lines and the stored value; nothing identifies the account |
| `mail/message_importance.json` | `POST /me/messages` with base64 MIME carrying `Importance: high` and `X-Priority: 1`, then `GET /me/messages/{id}?$select=…` with `MESSAGE_SELECT` | that Exchange turns the MIME header into the `importance` property (lowercased), which is how a draft and a send written as MIME keep their importance. A self-addressed draft, deleted after the capture; the display name was the account owner's and is scrubbed with the rest |
| `mail/message_state.json` | `GET /me/messages/{id}?$select=id,isRead,isDraft,flag,lastModifiedDateTime,changeKey` | the **state-only** read a lightweight partial resolves through — and that it answers with `@odata.etag` (see Finding 15) |
| `mail/draft_patched_with_category.json` | `PATCH /me/messages/{id}` rewriting the subject and body of a self-addressed draft that carries the category `Engine draft probe` | that a draft's rewrite keeps its categories, and that the `PATCH` answer reports them, so a save sets a draft's keywords without reading it again. Deleted after the capture |
| `mail/message_patched.json` | `PATCH /me/messages/{id}` body `{isRead,flag}` | the write echo of a mark-read + flag edit (`isRead:true`, `flag.flagStatus:"flagged"`) |
| `mail/sent_copy_lookup.json` | `GET /me/mailFolders/sentitems/messages?$filter=internetMessageId eq '<…>'&$select=id,categories&$top=1`, a few seconds after a `sendMail` | finding the filed copy of a just-sent message by the `Message-ID` its MIME carried, to give it a category (`categories`) |
| `mail/category_in_use.json` | the same folder, `$filter=categories/any(c:c eq '…') or categories/any(c:c eq '…')` | which of a keyword's names a sent message already carries, so a device reuses it rather than adding a second |
| `mail/message_categories.json` | `GET /me/messages/{id}?$select=id,categories` | the read a category change starts from: the weak `@odata.etag` its `PATCH` quotes as `If-Match`, beside the list it rewrites (`categories_set`) |
| `mail/master_categories.json` | `GET /me/outlook/masterCategories` on the throwaway account after a create and a recolour (the id and the test category's name scrubbed) | the master list's shape: `displayName`, `color` as a preset name, an id that is a GUID (`labels`) |
| `mail/messages_filtered_by_category.json` | `GET /me/messages?$filter=categories/any(c:c eq '…')&$select=id,categories` | the page a rename or delete reads: each item with its weak `@odata.etag` and its whole `categories` list (`labels_items`) |
| `mail/message_moved.json` | `POST /me/messages/{id}/move` body `{destinationId}` | the move echo — **same `id`** (immutable), `parentFolderId` now the destination |
| `wellknown/*.json` | `GET /me/mailFolders/{inbox,drafts,…}` | well-known-name → id role resolution |
| `wellknown/conversationhistory.json` | `GET /me/mailFolders/conversationhistory?$select=id`, on the personal account, November 2026 | that the alias answers with the id of `Gesprekgeschiedenis` in `mail/mailfolders.json` (`folder-extra-1`), so a folder named in Dutch gets `MailboxRole::ChatHistory` |
| `wellknown/{syncissues,conflicts,localfailures,serverfailures}.json` | the same, on a **work/school** tenant | the four Sync Issues aliases resolving; ids are placeholders, and the user in `@odata.context` is a zero object id |
| `error/syncissues_not_found.json` | `GET /me/mailFolders/syncissues?$select=id` on the personal account | the `404 ErrorFolderNotFound` an account without Sync Issues answers (the Exchange trace says the default folder "cannot be created"); `conflicts`, `localfailures` and `serverfailures` answered the same, each naming its own folder. Nothing identifies the account. The offline fake routes all four aliases to it. The trace implies other default folders are created when first accessed; whether a read of an alias does that is unverified (`graph.md`, "Roles resolved by id") |
| `mail/mailfolder_sync_issues.json` | `GET /me/mailFolders/syncissues`, on the work/school tenant | the Sync Issues folder itself, `Synchronisatieproblemen`, with its `childFolderCount` of 3; `fetch_roles_tests.rs` adds it to the personal folder list, since the tenant's own list names private folders |
| `mail/mailfolders_sync_issues_children.json` | `GET /me/mailFolders/{sync issues}/childFolders?$top=100`, on the work/school tenant | Conflicts, Local Failures and Server Failures in Dutch, under Sync Issues; the sizes and item and unread counts are zeroed |
| `mail/message_reported.json` | `POST {beta}/messages/{id}/reportMessage` `{ReportAction,IsMessageMoveRequested}` | the report echo — a **`reportMessageCommandResult`**, not the `message` object the docs describe (see Finding 17) |
| `error/report_bad_action.json` | the same call with `ReportAction: unknownFutureValue` | the `400 RequestBodyRead` for a `reportAction` outside the three that exist |
| `error/bad_request.json` / `unauthorized.json` | a 400 and a 401 | `error` envelope → `FailureClass` mapping |
| `error/unauthorized_challenge.txt` | `GET /me/mailFolders` with a token Graph did not issue, November 2026 | the `WWW-Authenticate` value of Graph's refusal of a token: one `Bearer` challenge, so the refused token is replaced once and the request sent again (`credential_source_tests.rs`). The `client_id` (Graph's own resource id) is a placeholder. The directory's `401` on a personal account (`contacts_directory_unauthorized.json`) carries **no** challenge, which is MICROSOFT-2 |
| `error/irresolvable_conflict.json` | `PATCH /me/messages/{id}` `{categories}` on a Sent copy found by its `internetMessageId` a moment after the send, with no `If-Match` | the `412 ErrorIrresolvableConflict` Exchange answers while it is still writing the copy: the categories edit retries rather than settling. Nothing identifies the account |
| `mail/shared_mailbox_probe.json` | `GET /users/{shared}/mailFolders/inbox?$select=id` | the shared-mailbox probe's success shape — a **work/school** tenant, so the address is scrubbed to `shared@example.test` (percent-encoded in `@odata.context`, as Graph writes it) |
| `mail/own_inbox_probe.json` | `GET /me/mailFolders/inbox?$select=id` | the id the own-mailbox check compares against; Graph names the user in `@odata.context` by **object id**, not address, so that is scrubbed too |
| `error/shared_mailbox_invalid_user.json` | the probe, for an address not in the tenant | `404 ErrorInvalidUser` |
| `error/shared_mailbox_not_enabled.json` | the probe, for a principal whose mailbox is inactive or on-premises | `404 MailboxNotEnabledForRESTAPI` (captured in the #89 probe, not re-captured) |
| `error/shared_mailbox_no_inbox.json` | the probe, for a principal that is not a mailbox (a group) | `404 ErrorItemNotFound`, "Default folder Inbox not found" (captured in the #89 probe, not re-captured) |
| `calendar/shared_calendar_probe.json` | `GET /users/{shared}/calendar?$select=id` | the shared-calendar probe's success shape, scrubbed as `mail/shared_mailbox_probe.json`; the id is a placeholder |
| `calendar/own_calendar_probe.json` | `GET /me/calendar?$select=id` | the id the own-calendar check compares against, the user scrubbed to a zero object id |
| `error/shared_calendar_invalid_user.json` | the calendar probe, for an address not in the tenant | `404 ErrorInvalidUser` |
| `error/shared_calendar_no_calendar.json` | the calendar probe, for a group address | `404 ErrorItemNotFound` "Default folder Calendar not found"; the item id and the MAPI trace (encoded SIDs and server names) are cut |
| `calendar/online_meeting.json` | `POST /me/onlineMeetings/createOrGet` `{externalId,subject,startDateTime,endDateTime}` | what `TeamsMeetings` reads from a new meeting: `joinWebUrl`, `joinMeetingIdSettings` with its passcode, and no `audioConferencing` on an account without that licence. A **work/school** tenant, so the organiser, tenant, thread and meeting ids are scrubbed in every form the URLs carry them; `joinInformation` is a placeholder |
| `calendar/online_meeting_lookup.json` | `GET /me/onlineMeetings?$filter=JoinWebUrl eq '…'` | finding that meeting again by its join link, which is how a delete names it |
| `error/online_meeting_not_found.json` | the same lookup after the meeting's `DELETE` | `404 NotFound` (`3004`), which a delete treats as already gone |
| `error/shared_mailbox_access_denied.json` | `GET /users/{shared}/mailboxSettings` **with** `MailboxSettings.ReadWrite` granted | `403 ErrorAccessDenied` — a *grant* shortfall, not a missing mailbox (Shared-mailbox finding 1) |
| `directory/users_page1.json`, `users_page2.json` | `GET /users?$select=id,mail,displayName&$top=3`, then its `@odata.nextLink` (application token) | the directory listing's paging, and an entry whose `mail` is `null` |
| `directory/purpose_{user,shared,others}.json` | `GET /users/{id}/mailboxSettings/userPurpose` | the kind of each mailbox; a user without an Exchange mailbox answers the existing `error/shared_mailbox_not_enabled.json` shape, re-observed on this route (also for two guests); the out-of-scope test reuses `error/shared_mailbox_access_denied.json` |
| `mail/draft_patched.json` | `PATCH /me/messages/{id}` on a draft | the in-place rewrite: same `id`, same `internetMessageId`, `hasAttachments` echoed back so the caller can tell whether it had to fall back (see Mail-write finding 15) |
| `error/draft_delete_not_found.json` | `POST /me/messages/{id}/permanentDelete` on a draft already purged | the `404` a retried draft delete meets (see Mail-write finding 16) |
| `error/draft_delete_already_deleted.json` | `DELETE /me/messages/{id}` on an already-moved message | the `403 ErrorCannotDeleteObject` that also means "not there" (see Mail-write finding 16) |
| `error/mime_content_conversion_failed.json` | `GET /me/messages/{id}/$value` on a message Exchange could not convert on arrival | the `500` that is permanent for that message (see `graph.md`, "A message Exchange cannot give back as MIME") |
| `error/photo_image_not_found.json` | `GET /me/photos/240x240/$value` with no photo set | the 404 that means "there is no image" |
| `error/photo_invalid_size.json` | `GET /me/photos/999x999/$value` | the 404 that means "that size is not offered" (see Finding 16) |
| `me.json` | `GET /me` | account identity probe |
| `organization/organization.json` | `GET /organization?$select=id`, on an Exchange Online tenant | an organization's account named by its tenant (`affiliation`); the tenant id is replaced with a fake GUID |
| `error/organization_msa_unsupported.json` | the same call on a personal account | the `400 BadRequest` that is the answer "personal" |

## Real-behavior findings (captured, not assumed)

1. **`wellKnownName` is not a v1.0 property** — selecting it 400s
   (`error/bad_request.json`, from the personal account). A work/school tenant answered the
   same request with the same body, request ids aside, in November 2026; that capture is
   not kept. Role mapping must
   resolve the well-known *aliases* (`/me/mailFolders/inbox` …) to ids and match, not read
   a role property. When `mail/mailfolders.json` was captured a personal account's folders
   did not carry it at all; in November 2026 the default projection of the list and of
   `childFolders` carried it on both accounts (`mail/mailfolders_sync_issues_children.json`
   keeps it as it came). It is still undeclared, and `$select` still refuses it, so the
   adapter does not read it.
2. **Folder `displayName`s are localized** (these are Dutch: "Postvak IN" = Inbox).
   Never parse display names for roles.
3. **`messages/delta` `$top` does not paginate on consumer.** The page size is set with
   `Prefer: odata.maxpagesize` instead (finding 26). The captured snapshot is a single
   page, so the `nextLink`-following path is exercised via the *list* endpoint, whose
   `$top` does paginate.
4. **Incremental `delta` — full objects, except lightweight changes.** Per
   Microsoft's delta-query-messages doc a changed entry is a *full* object, and it
   is for substantive edits (a `flag` change → all selected fields + `@odata.etag`:
   `messages_delta_changed_full.json`). The undocumented exception, on consumer
   mailboxes, is a *lightweight* `isRead` change → only the changed property + `id`,
   **no** `@odata.etag` (`messages_delta_changed.json`). So the provider uses an
   entry with `@odata.etag` directly and **re-fetches only the etag-less partials**.
   *Snapshot* (initial) entries are always full. `@removed` items carry only `id` +
   `@removed`.
5. **Immutable ids** (requested via `Prefer: IdType="ImmutableId"`) are stable
   across calls and URL-safe — the right `ProviderKey` for Graph mail.
15. **A `$select`ed single-entity `GET` still carries `@odata.etag`.** The etag is an
    OData *annotation*, not a property, so it cannot appear in a `$select` — which
    leaves whether a narrow read answers with one entirely up to the service. It does
    (`message_state.json`, captured with exactly the adapter's state `$select`), and
    `@odata.etag` is `W/"{changeKey}"` verbatim. This matters because the etag is what
    an `If-Match` quotes: a state change arriving without one used to overwrite the
    stored etag with nothing. The store now keeps a token a partial is silent about, so
    a future regression here degrades to a stale guard rather than to none — and the
    live assertion in `live_an_is_read_change_comes_back_as_state_not_a_whole_message`
    is what would tell us it happened.

25. **`GET /me/mailFolders` is one level of a tree, and every shortcut past it truncates
    silently.** It lists the children of `msgfolderroot` only, so a nested folder — and all
    its mail — is invisible until its parent's `childFolders` is asked for.
    `$expand=childFolders` looks like the cheap way to avoid that and is not: it returns
    **ten** children unless the expand carries its own `$top`, carries no `@odata.nextLink`
    to page past whatever cap it does have, and **silently ignores** a nested
    `$expand=childFolders($expand=childFolders)`, answering one level deep with a `200`.
    `mailFolders/delta` does return the whole hierarchy, but rejects `$top` and `$select`
    outright (`ErrorInvalidUrlQuery`), so its page size is not ours to set. Hence the
    breadth-first `childFolders` walk. Its guard is `childFolderCount`, which counts
    **hidden** folders that `childFolders` does not return — Conversation History reports 1
    and answers with an empty page — so only a stated `0` stops the descent, and an empty
    page is ordinary.

26. **A delta page holds ten messages unless `odata.maxpagesize` asks for more, and the ask
    does not travel in the links.** Measured on a personal account and an Exchange Online
    mailbox with the adapter's own `$select`/`$expand`: no header answers ten a page on
    both; the header is honoured up to **512** on Exchange Online, where an ask for 1,000
    answers 512 without an error. A first page asked for 100 named no page size in its
    `@odata.nextLink`, and that link followed without the header answered ten, so the header
    goes on every request. A deltaLink read with it answered `200`. No response carried a
    `Preference-Applied` for the size. The rates are in `graph.md` (**Page size**); no
    fixture is kept, since the page bodies are the mailbox's own mail and the finding is
    their count.

## Mail-write findings (captured, not assumed)

The write echoes above and the delete are the offline record of live probes against
the throwaway account (`message_patched.json` / `message_moved.json`; the delete has
no body, so no fixture).

12. **Writes are per-property, not per-keyword.** Graph has no keyword set: read/flag are
    the typed `isRead` bool and `flag.flagStatus` (`flagged`/`notFlagged`). So
    `SetKeywords` `PATCH`es `{isRead, flag}` and maps only `$seen`/`$flagged`; any other
    keyword is rejected (`$draft` is read-only). A `PATCH` echoes the updated message (200).
13. **`move` preserves the immutable id.** `POST /messages/{id}/move` returns `201` with
    the moved message carrying the **same** immutable `id` and the new `parentFolderId`, so
    the edit receipt's key is the unchanged target (the JMAP shape, not IMAP's new key).
14. **A permanent delete is `POST …/permanentDelete`, and it needs `Content-Length: 0`.**
    `DELETE /messages/{id}` only soft-deletes (to Deleted Items — that is a Trash *move*).
    The irreversible delete is `POST /me/messages/{id}/permanentDelete`, which answers `204`
    — but a bodyless `POST` **must** send `Content-Length: 0` or Graph returns
    `411 Length Required` (reqwest omits the header for an empty body, so the transport sets
    it). A re-delete of an already-purged message is `403 ErrorCannotDeleteObject`, **not** a
    clean `404` (the item lingers in Purges, still `GET`-able by id during retention). That
    code also covers a message that may not be deleted, so only `404 ErrorItemNotFound` counts
    as already gone, mirroring the calendar re-delete (Finding 9).

15. **A draft is stored from MIME and rewritten as JSON, and the second is what a re-save
    uses.** `POST /me/messages` with `Content-Type: text/plain` and the base64 MIME body
    creates the message in **Drafts** with `isDraft` set — nothing in the request names a
    folder or the flag, so both are the server's doing. A later save then `PATCH`es that
    message: `subject`, `body`, `from` and the recipient collections are writable while it
    is a draft, so the edit is one request and the `id` **and** `internetMessageId` survive
    (all live-verified, `tests/live_drafts.rs`). Contrast Gmail, which rewrites the
    `Message-ID` on create (Google Finding 18); Graph keeps ours throughout.
17. **An attachment is a resource of its own, so changing one does not replace the
    message.** `PATCH` leaves the attachment collection alone — patching a draft that has
    one leaves `hasAttachments` true — but `POST`/`DELETE` under
    `/messages/{id}/attachments` add and remove individually, so a draft that gains or
    loses a file keeps its id (live-verified, both directions). Two traps in the listing:
    `contentBytes` comes back **by default** (so a `$select` of base properties is what
    keeps a save cheap), and `contentId` **cannot** be named in that `$select` at all —
    it is on `fileAttachment`, not the base type, and asking for it fails the whole
    request with `BadRequest`. `size` is the encoded part size, not the content length
    (11 bytes → 191, 1000 → 1192, the overhead growing with the file name), so it cannot
    be compared against a local byte length.
16. **"Gone" has two shapes, and which one you get depends on the endpoint.** Retrying
    `POST …/permanentDelete` on a purged draft answers `404 ErrorItemNotFound`; the soft
    `DELETE /me/messages/{id}` on a message it already moved answers
    `403 ErrorCannotDeleteObject`, the same code Finding 14 records from the purge path during
    retention. A draft delete accepts **both**, since either means the draft is not there,
    while `MailEdit::Delete` propagates the `403`, because that caller asked for irreversible
    removal and the code does not say it happened. Matching is on the error `code`, never the bare
    status, so a permission failure and a mailbox that cannot be opened still surface.

## Calendar fixtures (`calendar/`)

Captured the same way, from events created on the throwaway account. Only **PII was
scrubbed** (emails → `testuser@example.test`, name → `Test User`); the opaque Graph
object ids are kept verbatim (they are per-object handles for a throwaway account, not
PII, and keeping them preserves the real shape). Event times were captured with
`Prefer: outlook.timezone="Europe/Amsterdam"` — the authoring-zone form the live
provider requests (see Finding 6).

`calendars.json` reflects the throwaway account's real state: **two** calendars (the
default `Calendar` and a user-added `Extra calendar test`). Graph event JSON never names
its own calendar, so the provider binds each event to the calendar it was fetched under
(`Event.calendars`); that is how events from multiple calendars under one account stay
separable (see Finding 11).

The one exception to "ids verbatim" is `event_online_meeting.json`: a Teams meeting's
`onlineMeeting.joinUrl` and the meeting-id/passcodes echoed in its `body` are **live,
joinable credentials**, not opaque handles, so those were replaced with same-shape
placeholders (the meeting number, the `?p=` URL passcode, and the display passcode) — a
public repo must not ship a working join link (see Finding 10).

| Fixture | Real Graph call | Protects |
| --- | --- | --- |
| `calendar/calendars.json` | `GET /me/calendars` | calendar-list → `Calendar` normalization: **two** calendars under one account — the default `Calendar` and the non-default `Extra calendar test` (`hexColor: #f7630c`) |
| `calendar/calendars_work.json` | `GET /me/calendars?$top=100` on a work tenant | `allowedOnlineMeetingProviders` per calendar: `teamsForBusiness` on the user's own calendar, nothing on the two subscribed ones. Names, ids and the owner are placeholders |
| `calendar/calendar.json` | one entry from `GET /me/calendars` | a single `Calendar` (the default) in isolation |
| `calendar/event_extra_calendar.json` | a `singleInstance` from the non-default calendar's `calendarView` | an event bound to a **non-default** calendar — membership keeps it separable from the default calendar's events |
| `calendar/event_series_master.json` | `GET /me/events/{id}` (a `seriesMaster`) | `patternedRecurrence` → `Recurrence`, zone, location, organizer |
| `calendar/event_single.json` | a `singleInstance` from `GET /me/events` | non-recurring event + attendee projection (the **organizer's own** copy: `attendees` excludes the organizer, `responseStatus.response: "organizer"`) |
| `calendar/event_invitation.json` | the **invitee's** copy of a meeting a second account organized, after answering (`GET /me/events/{id}`) | the invitation shape only two accounts produce: `isOrganizer: false`, and the organizer named **both** as `organizer` and in `attendees` with `status.response: "none"` → one merged participant (Finding 20) |
| `calendar/event_external_invitation.json` | the invitee's copy of an invitation an organizer **outside Exchange** mailed in (a `singleInstance` from `calendarView`) | the one shape where `uid` and `iCalUId` disagree: `uid` is the organizer's own `UID`, `iCalUId` the `PidLidGlobalObjectId` Exchange wrapped it in. The wrapper is re-encoded around the scrubbed `UID` so the two still agree byte for byte |
| `calendar/event_allday.json` | an all-day `singleInstance` | `isAllDay` → zoneless `Date` + one-day duration |
| `calendar/event_online_meeting.json` | a Teams `singleInstance` from `calendarView` | the online-meeting shape (`isOnlineMeeting`, `onlineMeetingProvider`, `onlineMeeting.joinUrl`) preserved on `Event.extended` — captured ahead of online-meeting-provider support |
| `calendar/event_online_meeting_text_body.json` | `GET /me/events/{id}` on a work tenant with `Prefer: outlook.timezone="Europe/Amsterdam", outlook.body-content-type="text"`, the headers the delta sends | a Teams meeting made with HTML notes longer than `bodyPreview`'s 255 characters, its body as Exchange renders it in text: the whole notes, each link as `label<url>`, and Teams' current block (see Finding 10). Ids, the tenant and organiser GUIDs, the meeting number and both passcodes are same-shape placeholders |
| `calendar/events_delta.json` | `GET /me/calendars/{id}/calendarView/delta?startDateTime=…&endDateTime=…` | the delta page shape: `seriesMaster`/`singleInstance` **kept**, `occurrence` **dropped**, `exception` folded onto its series (it carries `seriesMasterId` + `occurrenceId`), `@odata.deltaLink` cursor |
| `calendar/event_master_cancellations.json` | `GET /me/events/{seriesMaster}?$select=start,end,cancelledOccurrences` with `Prefer: outlook.timezone="W. Europe Standard Time"` | the second request every series master costs: the two occurrences removed from the standup, and the master's start/end in its **own** authoring zone (see Finding 23) |
| `calendar/export/delta.json` | events of a **work tenant**'s calendar, each `GET /me/events/{id}` with the delta's `Prefer: outlook.timezone="Europe/Amsterdam", outlook.body-content-type="text"`, assembled into one delta page | what a migration writes out (`cal_export_tests.rs`): a Teams series an invitee holds and a series its organizer holds, each with three of its `exception`s, and single events that are private, high importance, all-day, cancelled, tentative, reminded and in two locations. Every address is `personN@example.com` consistently, names `Person N`, subjects `Fixture: …`, bodies a placeholder line (a Teams meeting keeps a same-shape block with a placeholder link), rooms `Room N`, ids, `uid`s, ETags and links same-shape placeholders. Times, zones, recurrence, answers, reminders and flags are as captured |
| `calendar/export/reread_teams.json`, `reread_organizer.json` | `GET /me/events/{seriesMaster}?$select=start,end,cancelledOccurrences` with `Prefer: outlook.timezone="W. Europe Standard Time"` | each series' master read in its own zone; the organizer's carries eight removed occurrences |

6. **Event `start`/`end` default to UTC; the authoring zone needs `Prefer:
   outlook.timezone`.** A plain `GET` returns event times in UTC, which would expand a
   recurring master DST-incorrectly. Sending `Prefer: outlook.timezone="<IANA>"` returns
   each event's wall clock in that zone (and echoes the IANA name in `timeZone`), which
   is what the provider stores. `originalStartTimeZone` carries the true authoring zone
   but not a usable wall clock, so the display-zone request is the mechanism. On a
   `calendarView/delta` page only an `occurrence` is certain to follow the header: every other
   entry can come in UTC with a trailing `Z` (`graph.md`, "Calendar"; the hand-written entries
   of `src/cal_fetch_utc_tests.rs`).
7. **`calendarView/delta` returns the series master *and* its expanded occurrences.**
   The initial delta carries the `seriesMaster` (with `patternedRecurrence`), every
   pre-expanded `occurrence` (a UTC instant, `seriesMasterId` set), any `exception`, and
   standalone `singleInstance`s, ending at an `@odata.deltaLink`. The engine expands the
   master locally, so the provider stores `seriesMaster`/`singleInstance`, drops
   `occurrence`, and folds `exception` onto the series it names.
8. **`originalStart` is absent from an `exception` unless `$select`ed by name**, and a
   `$select` on the delta strips everything the normalizer reads. What the delta *does*
   carry is `occurrenceId` (`OID.<master>.<original date>`) and `seriesMasterId`, which is
   enough to key the override with no extra request — see Finding 23 for the zone that
   date is in.
9. **A re-delete of a just-deleted event is `400 ErrorInvalidRequest`**, not a clean
   `404` — the item has moved to Deleted Items. Delete idempotency keys on `404` (a
   truly-gone event); the ambiguous-retry case is the outbox's `NeedsConfirmation`.
10. **A Teams online meeting carries `isOnlineMeeting: true`, `onlineMeetingProvider:
    "teamsForBusiness"`, and an `onlineMeeting.joinUrl`** (the deprecated
    `onlineMeetingUrl` stays `null`); the join link, meeting-id, and passcodes are also
    duplicated as HTML in the `body`. `cal_conference` projects them as one native
    `Conference` (service from `onlineMeetingProvider`, the dial-in numbers and
    `conferenceId` beside the `joinUrl`). The body is read for meeting links like any
    description, and its Teams link is the same meeting even where it differs: live, a
    work tenant's `joinUrl` is the long `meetup-join` link and its body the short
    `meet/<id>?p=` one. Exchange also adds a `location` named after the provider in the
    organiser's language ("Microsoft Teams-vergadering"), with no address or coordinates;
    the projection leaves it out. The fixture's body is Teams' older block between
    underscore rules; a work tenant now writes the block with no rule above it, a heading
    and `Deelnemen: <link>` first, and the meeting-options section last (`conference_block`).
    The sync reads each body as text (`event_online_meeting_text_body.json`): asked for HTML,
    Exchange gives the description only as the 255-character `bodyPreview`, and a notes edit
    written back from it takes the meeting off the event, because Exchange keeps
    `isOnlineMeeting` only while the body still holds the block.
11. **One MS account owns many calendars** (`GET /me/calendars` → a list). Each is a
    distinct `Calendar` with its own immutable id, `isDefaultCalendar` flag, and colour
    (`hexColor` `#rrggbb` wins over the named `color`). A Graph `event` object does not
    carry its calendar id, so calendar membership comes from the fetch context: the
    provider is calendar-bound and stamps `Event.calendars` with the calendar it synced.

## Contact fixtures (`contacts/`)

Captured from the same throwaway personal account, from a field-complete contact seeded
through `POST /me/contacts` plus one contact created by hand in Outlook (so the
`null`-vs-`""` split below is real, not constructed). Scrubbed to the same convention:
contact ids → `contact-N`, folder ids → `contact-folder-*`, `changeKey`/`@odata.etag` →
`change-key-N`, `$deltatoken` → `opaque-token-N`, addresses → `example.test`.

| Fixture | Real Graph call | Protects |
| --- | --- | --- |
| `contacts/contacts_delta_snapshot.json` | `GET /me/contacts/delta?$select=…` | **initial** sync: two full contact objects + `deltaLink`; the field-complete card exercises every `$select`ed property |
| `contacts/contacts_delta_changed.json` | replay the `deltaLink` after `PATCH jobTitle` | a changed entry — **full** object with an advanced `changeKey` (contacts have no lightweight-partial case, unlike mail Finding 4) |
| `contacts/contacts_delta_removed.json` | replay after `DELETE` | `{ id, @removed:{reason}, @odata.type }` tombstone shape |
| `contacts/contact_detail.json` | `GET /me/contacts/{id}` | the un-`$select`ed single-item shape (a **superset** of the delta fields) |
| `contacts/contact_full.json` | none: `contact_detail.json`'s shape with every property filled in by hand (non-ASCII names, multi-line street and note, three addresses, two IM addresses, children), since neither test account holds such a contact and Microsoft 365 is read-only | every Graph field reaching the card and, written as vCard 4.0 and 3.0, coming back from the parser (`contact_details_tests.rs`) |
| `contacts/contact_minimal.json` | none: the same shape cut to a name and one address | a card with almost nothing still writes and reads back |
| `contacts/contact_created.json` | `POST /me/contacts` | the create echo — the `id` that becomes the write receipt |
| `contacts/contact_patched.json` | `PATCH /me/contacts/{id}` | the patch echo with the advanced `changeKey` |
| `contacts/contact_folders.json` | `GET /me/contactFolders?$select=…` | folder → `AddressBook`; `parentFolderId` is the contacts root |
| `contacts/child_folders.json` | `GET /me/contactFolders/{id}/childFolders` | the recursive-discovery leg (child's parent is the folder above) |
| `error/contacts_msa_unsupported.json` | `GET /contacts/delta` (org contacts) | the tenant-source refusal on a personal account (see Finding 15) |
| `error/contacts_directory_unauthorized.json` | `GET /users/delta` (directory) | the directory refusal on a personal account (see Finding 15) |
| `error/contacts_delta_token_bad.json` | `GET /me/contacts/delta?$deltatoken=bogus`; the same on the contacts' own link with its token cut short or one character changed, December 2026 | a delta token Graph cannot read → `400`, **not** the `410` resync signal: `BadRequest` with the message `Badly formed token.`, on which the listing starts over (`unreadable_token_tests.rs`) |
| `error/mail_delta_token_bad.json`, `error/calendar_delta_token_bad.json` | the inbox's and a calendar's own delta link, its token cut to half its length, December 2026 | the same refusal from the other two listings: equal but for the ids and the date |
| `error/calendar_window_missing.json` | `GET /me/calendarView/delta` with no window, December 2026 | a `400` to a delta request that says nothing of a token, `ErrorInvalidParameter`: the pass fails |
| `error/sync_state_invalid.json` | the inbox's delta link requested on the archive's path, December 2026 | the `410` Graph refuses a readable token with, its code `SyncStateInvalid`: `NeedsResync`, so the listing starts over (`delta_link_tests.rs`). A calendar given another calendar's token, and contacts given a calendar's, answer the same status and code. The token is a placeholder |

15. **The tenant contact sources do not answer `403` on a personal account.** They are
    "optional, permission-gated" sources, but a personal MSA refuses them by *shape*, not
    by permission: `/contacts/delta` → **`400 BadRequest`** ("This API is not supported
    for MSA accounts"), `/users/delta` → **`401 UnknownError`** with an empty message.
    Neither is a `403`. Any degradation-to-`Unavailable` rule that keys on `403` alone
    therefore fails a personal account outright — and the `401` maps to
    `FailureClass::Authentication`, which tells a host to re-authenticate over a source
    that simply does not exist for this account type.
16. **A malformed `$deltatoken` is `400 BadRequest` ("Badly formed token"), not `410`.**
    Graph documents `410 Gone`/`resyncRequired` for an *expired* token; a syntactically
    bad one is a plain `400`. A listing whose stored link is answered either way starts
    over. The fixtures pin both answers (`error/*_delta_token_bad.json`,
    `error/sync_state_invalid.json`); the `410` is Graph's to another listing's token, since
    an expiry cannot be forced on demand (a fresh token never ages out mid-test).
17. **Unset string fields are `null` on an API-created contact and `""` on a
    hand-created one.** The two captured contacts differ this way across `title`,
    `middleName`, `generation`, and `jobTitle`, so normalization must treat empty string
    and absent identically. Unset addresses are `{}` (an empty object, never `null`), and
    `homePhones` is `[]`.
18. **`birthday` comes back as a full timestamp with a non-midnight time.** A contact
    created with `"1815-12-10T00:00:00Z"` reads back as **`"1815-12-10T11:59:00Z"`** —
    Graph stores a birthday as an instant anchored near local noon, not a date. The
    engine's `Anniversary.date` is documented as *JSContact date text*, and the Google
    adapter emits `YYYY-MM-DD` there, so a verbatim copy of this string puts two
    different formats in one neutral field (and risks a day-shift when the anchor time
    crosses midnight in the reader's zone).
19. **`categories` is selected and written but never read back.** `CONTACT_SELECT` asks
    for `categories`, `contact_write` maps `ContactField::Keywords` → `categories`, and
    the captured contact really carries `["Fixture", "Engineering"]` — but
    `contact_normalize` has no `categories` branch, so keywords are lost on the way in.
    Graph advertises `ContactField::Keywords` as supported, making the round-trip lossy.
20. **Whose copy it is decides whether the organizer is in `attendees`.** In the
    **organizer's own** copy Graph omits them (`event_single.json`: one guest, and
    `responseStatus.response: "organizer"`). In an **invitee's** copy it names them twice —
    as `organizer` *and* as an `attendees[]` entry whose `status.response` is `"none"`
    (`event_invitation.json`). `"none"` there is "not tracked", not "has not answered":
    Graph never records a response from an organizer. So `participants` merges the pair by
    address (roles unioned) and keeps the owner's implied acceptance, while a real guest's
    `"none"` still projects as `NeedsAction`. Capturing this needed a *second* account —
    Graph cannot fake an invitation, since an event created in a mailbox always has that
    mailbox as organizer (`tests/live_calendar_rsvp.rs`).
21. **The RSVP action endpoint has no precondition.** `POST …/events/{id}/accept` accepts
    and ignores a matching `If-Match` (`202`) and answers a malformed one with
    `500 ErrorInternalServerError` — never a `412`. That is why Graph advertises
    `RsvpControls::guard = WriteGuard::Absent` while its event `PATCH` is `Enforced`.
22. **Declining removes the event from the invitee's calendar** (Outlook's default), so a
    later `GET` of it is `404 ErrorItemNotFound` — not a stale-guard failure. A test that
    answers more than once must decline last.
23. **An occurrence is named by its date in the series' own zone, and that name ignores
    `Prefer: outlook.timezone`.** `cancelledOccurrences` and an exception's `occurrenceId`
    are both `OID.<master>.<YYYY-MM-DD>`, and the date stays put whatever zone is asked for,
    while the event's `start` follows the header. Read a 23:30 Amsterdam series in
    `Pacific/Auckland` and it starts on the 6th while its ids still say the 5th. So the
    master is re-read in its own `originalStartTimeZone` — the fixture is that request —
    which is why its `start.timeZone` is a Windows name rather than the display zone's IANA
    one. `cancelledOccurrences` is also **absent from every collection response** even when
    `$select`ed by name (`/events` and the delta both), which is why it costs a request per
    master rather than riding the page.

24. **`uid` and `iCalUId` are two different identities, and only `uid` is the iCalendar
    one.** For anything the mailbox organizes they agree. For a meeting organized outside
    Exchange they do not: `uid` holds the organizer's own `UID` and `iCalUId` holds the
    `PidLidGlobalObjectId` Exchange wrapped it in (`…vCal-Uid…<UID as hex>…`). The pair also
    parts company within one series — every `occurrence` and `exception` gets its own
    instance-stamped `iCalUId`, while `uid` stays the series'. Like `cancelledOccurrences`,
    `uid` is **not selectable**: a `$select` naming it answers without it. It is present
    unasked on a `calendarView`/delta page's `seriesMaster` and `singleInstance` entries and
    on a create/patch echo — `event_external_invitation.json` is the shape that separates the
    two.

16. **Photo routes are resource-kind specific, and every failure is a 404 except the
    one that is a 400.** `photos/{size}/$value` exists on `user`
    (`/me`, `/users/{id}`) and **not** on `contact`: asking a contact for a size is
    `400 RequestBroker--ParseUri`, "Resource not found for the segment 'photos'". A
    contact has only `photo/$value`. Among the 404s, `ImageNotFound` (user) and
    `ErrorItemNotFound` (contact) both mean "there is no image", while
    `ErrorInvalidImageId` means "that size is not one we offer" — same status,
    opposite cause. So a mis-set size cannot be told from a photoless address book by
    status alone; it would draw a monogram everywhere and fail nothing. Captured as
    `error/photo_image_not_found.json` and `error/photo_invalid_size.json`, and the
    reason the adapter falls back to the unsized resource on any sized 404.

17. **`reportMessage` answers a property bag, and its move flag is ignored.** The action
    returns `{"properties":[{"key":"Status","value":"Success"}]}` rather than the
    documented `message`, so an adapter that parses a message here fails on every call.
    `IsMessageMoveRequested: false` does not keep the message in place either — it moves
    to Junk regardless, with both the JSON boolean and the string `"false"` (the doc's own
    example form) tried. And only `junk`/`notJunk`/`phish` are accepted; the documented
    `unknown` and `unknownFutureValue` are both `400`. Details in `graph.md`.

## Shared-mailbox findings (captured, not assumed)

Probed read-only against a real Microsoft 365 tenant (`tools/graph-oauth --profile m365`) on
2026-09-22, with a shared mailbox the account holds Full Access to. Where a finding repeats an
earlier probe (PR #89) it says so, and where Graph has since changed it says that too.

1. **Graph will not say that a mailbox exists but is not shared with you.** The probe
   `GET /users/{addr}/mailFolders/inbox` has produced three different `404` codes and no
   `403`: `ErrorInvalidUser` (not a principal), `MailboxNotEnabledForRESTAPI` (inactive,
   soft-deleted or on-premises) and `ErrorItemNotFound` — "Default folder Inbox not found" —
   which #89 recorded for a group. #89 probed every mailbox of a tenant, unshared ones
   included, and got no `403`, so a mailbox never shared with the caller is a `404` as well
   and "not resolvable by you" is all a resolver can report. (Which of the three codes an
   unshared *user* mailbox gets was not recorded; the classification does not depend on it.) `403
   ErrorAccessDenied` is a *different* failure, the credential's grant falling short of the
   route: `/users/{shared}/mailboxSettings` answers it even with `MailboxSettings.ReadWrite`
   granted and Full Access to the mailbox, while `/me/mailboxSettings` answers `200`.
   Re-observed 2026-09-22 for `ErrorInvalidUser` and the `mailboxSettings` `403`.
2. **An encoded `/` is still a path separator: Graph decodes the segment once and re-parses
   the path.** `/users/a@b.example%2FmailFolders%2Fsentitems/mailFolders/inbox` answers `400
   "Resource not found for the segment 'mailFolders'"`, and `a%2Fb@…` answers `400 "Unexpected
   segment"`. Every other encoded character arrived as data — `%3F`, `%23`, `%3C`/`%3E`, `;`
   come back inside an `ErrorInvalidUser` message — and `%252F` is decoded exactly once, to a
   literal `%2F`. So `principal::MailboxAddress` refuses `/` and `\` and encodes the rest.
3. **`..` segments are refused by Graph today, and were not always.** Every traversal shape
   tried — `..%2Fme`, `%2e%2e%2fme`, `a%2F..%2F..%2Fme`, `..%5Cme` — answers `400 "The
   request URL must not contain '..' path segments."`, and `/users/me` answers `400
   TargetIdShouldNotBeMeOrWhitespace`. The #89 probe recorded `/users/..%2Fme/mailFolders/inbox`
   answering **`200` with the signed-in user's own Inbox**. The guard is Microsoft's and
   recent, which is exactly why the adapter does not lean on it (finding 2).
4. **The same mailbox has the same Inbox id by every route.** `/me/mailFolders/inbox`,
   `/users/{own upn}/…` and `/users/{own address in upper case}/…` returned one id; the shared
   mailbox's differed. `/users/{own address}` answers `200` like a shared mailbox, so the
   resolver compares Inbox ids to refuse the caller's own mailbox under any address or alias.
   The folder id is the same with and without `Prefer: IdType="ImmutableId"`.
5. **Addresses are case-insensitive on this route.** The probe answered the same mailbox for
   the address in upper case.
6. **Sending as the shared mailbox works, and files there.** One real email, with the user's
   leave (2026-09-23, `live_shared_send.rs`): `POST /users/{shared}/sendMail` (MIME) answered
   `202`. The copy was filed in the shared mailbox's Sent Items with `from` the shared address
   and the pre-generated `Message-ID` kept; the signed-in user's own Sent Items got none.
   `sender` named the delegate, and the delivered message's source had `Sender:` the delegate
   beside `From:` the shared mailbox, so "on behalf of" is on the wire. The recipient's client
   still displayed `From` alone. No fixture: the copy carries three real addresses and nothing in
   it drives a normalizer change.
7. **`sender` is an address only when the recipients are selected with it.** The same copy read
   with `$select=from,sender` gave the delegate's X.500 `legacyExchangeDN`
   (`/O=EXCHANGELABS/…/CN=RECIPIENTS/CN=…`) as `sender.emailAddress.address`; add `toRecipients`
   and it was the delegate's SMTP address. `MESSAGE_SELECT` keeps the recipients for that reason,
   and a unit test holds it there.

## The throttle fixture is a captured refusal, not an invented one

`mail/throttled_mailbox_concurrency.json` was captured from a **real Microsoft 365 mailbox**
(#216), not the throwaway personal account the rest of this directory comes from: a personal
Outlook mailbox is too small to provoke one. It carries no identifiers, so nothing needed
scrubbing beyond dropping the response's `request-id`/`client-request-id` GUIDs and the
`x-ms-ags-diagnostic` server-info header, which name the datacenter and role instance that
served *this* account's request.

What matters about it and is not in the file:

```
HTTP/1.1 429
Retry-After: 7
Content-Type: application/json; odata.metadata=minimal; …
```

- **`Retry-After` is present**, and Graph named values from 2 to 10 seconds across 107
  observed refusals. Guessing shorter than a number the server named is what turns one
  throttle into several (`docs/agent-guidance/http-throttling.md`).
- **There are no `Rate-Limit-*` headers.** The reason lives in the body and nowhere else, so
  the only way to know *which* ceiling was hit is to read `error.code`.
- **`ApplicationThrottled` is a concurrency refusal, not a quota one.** It says the account
  had too many requests *in flight*, not too many this window — the distinction the fan-out
  fix turned on, and one a bare `429` cannot make.

The free/busy and room fixtures are **not captures**: they follow the shapes in Microsoft's
reference for `getSchedule` and `findRooms`, anonymised to `example.com`, until a live run
replaces them (`tests/live_free_busy.rs`).

| Fixture | Call | Protects |
| --- | --- | --- |
| `free_busy/get_schedule.json` | `POST /me/calendar/getSchedule` | busy, tentative, oof and workingElsewhere items read, `free` dropped |
| `free_busy/get_schedule_errors.json` | the same, for addresses it cannot answer | `error.responseCode` read as a reason, never its message |
| `rooms/find_rooms.json` | `GET /beta/me/findRooms` | rooms read as name and address |
