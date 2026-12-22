# JMAP offline fixtures

Real JMAP JSON **captured from the deterministic Stalwart harness** (v0.16, unless a row
says it was re-captured on v1) (`docker/stalwart/`, account `alice@test.local`) and committed so the
parse/normalize and orchestration tests run offline with no Docker. They are the
ground truth the normalizers and the generic fetch orchestration are tested
against; the live integration tests re-verify the same invariants against the
running server.

**Secrets:** none. Authentication is an HTTP request header, never part of these
response *bodies*; the only addresses present are the harness's throwaway
`@test.local` accounts. The server holds no real data (see
`docs/agent-guidance/stalwart-harness.md`). Determinism rule: tests assert on
harness-controlled content (subjects, `Message-ID`s, iCalendar UIDs, membership,
roles), never on the server-assigned opaque ids these files happen to contain.

Two shapes are stored: a **method result** (the `args` object of one
`methodResponse`, with a `list`) for normalization tests, and a full
**response document** (`{ methodResponses, sessionState }`) for orchestration
tests driven through a fake executor.

| Fixture | Captured from | Protects |
| ------- | ------------- | -------- |
| `mailbox_get.json` | `Mailbox/get` result | Mailbox normalization: roles (`inbox`/`sent`/`trash`) and the roleless custom `Archive`/`Projects`. |
| `email_get.json` | `Email/get` result (all 9 seed emails) | Email normalization: the COPY as one multi-membership object, the duplicate-`Message-ID` pair as two distinct objects, missing `Message-ID`, keywords, the move. |
| `email_get_importance.json` | `Email/get` result (`EMAIL_PROPERTIES`) for five messages appended to a scratch mailbox, captured on v1 | The importance headers as `header:…:asText` properties: `Importance: High` with `X-Priority` beside it, `X-Priority` alone, neither, `Importance` twice (answered with the last, as RFC 8621 §4.1.3 says), and `X-MSMail-Priority` alone; a missing header answers `null`. The mailbox was deleted after the capture. |
| `mailbox_snapshot_response.json` | `[Mailbox/query, Mailbox/get]` response | A one-page queried snapshot. |
| `email_snapshot_response.json` | `[Email/query, Email/get(#ids)]` response | Member snapshot via result back-reference. |
| `email_changes_response.json` | `[Email/changes, Email/get(#created), Email/get(#updated)]` response | Empty-delta orchestration (the changes→get back-reference path). |
| `submit_context_response.json` | `[Mailbox/get, Identity/get]` response | Resolving the Drafts/Sent mailboxes + submission identity before a send. |
| `submit_send_response.json` | `[Email/set, EmailSubmission/set]` response | Submission: the created email key, plus the implicit `Email/set` from `onSuccessUpdateEmail` (two responses share call id `1`). |
| `submit_context_shared_identities_response.json` | `[Mailbox/get, Identity/get]` response, alice **after** joining the `support` group | Two submission identities, the *group's* listed first. Taking the first submitted `From: alice@` under `support@` and Stalwart answered `forbiddenFrom`; the identity is matched to the draft's `From`. |
| `session_shared_accounts.json` | `GET /jmap/session` as alice, verbatim (re-captured on Stalwart v1.0.2 with the shared-calendar fixture) | Shared-account discovery: four `accounts` entries (her own `c`, bob's read-only INBOX share `d`, dave's share of a calendar and an address book `f`, the `support` group `g`). Every shared one lists mail *and* calendars in `accountCapabilities` (STALWART-1). Bob's and dave's report `isReadOnly: true` and list no `submission`, `sieve`, `vacationresponse`, `quota` or `emailpush`; the group share reports `false` and keeps them all. |
| `shared_accounts_probe_response.json` | `Mailbox/get` + `Calendar/get` + `AddressBook/get` with `ids: []` for `d`, `f`, `g`, as the adapter batches them (re-captured on Stalwart v1.2.1 with the shared-address-book fixture) | What each store really holds: bob's calendars and contacts and dave's mail answer `accountNotSupportedByMethod`; dave answers a calendar and an address book, the group all three. |
| `participant_identity_shared_response.json` | `ParticipantIdentity/get` on the group's account `g` | The identities are the *user's* on any account (alice and the group), so a bound client narrows them to the owner's. |
| `calendar_get_shared_read_only.json` | `Calendar/get` on dave's account `f` | A shared calendar's `myRights`: read and free/busy, nothing else; `isSubscribed: false`. |
| `mailbox_snapshot_shared_read_only_response.json` | `[Mailbox/query, Mailbox/get]` response with bob's shared `accountId` | Per-folder rights: one Inbox whose `myRights` grants `mayReadItems` and nothing else. Its counts are whatever the scheduling suite had delivered; nothing asserts them. The `Mailbox/get` half is observed; the `Mailbox/query` half is written around it, since a snapshot became query + get after the capture. |
| `submit_keyword_update_response.json` | `[Email/set]` update response (`live_sent_copy_keywords`; the account and email ids replaced by `submit_send_response.json`'s) | Setting a send's `sent_copy_keywords` on its filed copy: an applied update answers `updated` with the id mapped to `null`. |
| `email_set_report_response.json` | `[Email/set]` response for a report | One `Email/set` carrying **both** the `keywords/$junk` patch and the `mailboxIds` move — the report and its filing cannot land half-applied. Replayed through the fake executor, so its call id is the adapter's `0` rather than the capturing probe's. |
| `vacation_get_response.json` | `[VacationResponse/get]` with `ids: ["singleton"]`, as `carol@` on v1.0.2, after the reply was set | Reading a reply: every property, `state` as the version, the window as `UTCDate`s. |
| `vacation_set_response.json` | `[SieveScript/get, VacationResponse/set, SieveScript/get]` as the adapter sends it, `carol@` with no script of her own | Writing a reply: `newState`, and the server's own `vacation` script appearing, active, after the write (`RulesEffect::Untouched`: nothing of the user's ran before). |
| `vacation_set_deactivates_response.json` | The same request, with a script of `carol@`'s own active | The server switching the user's script off to run the reply: `RulesEffect::Deactivated`. |
| `vacation_set_off_response.json` | The same request turning the reply off, with `carol@`'s own script still off from the reply going on | `RulesEffect::StillDeactivated`: nothing runs after, though the account has a script of its own. |
| `vacation_set_clears_response.json` | The same request writing a reply with no subject, only a start and no HTML over a full one | Every part left out is sent `null`; the reply's own script stays active (`Untouched`). |
| `vacation_get_cleared_response.json` | `[VacationResponse/get]` right after | The cleared parts read back as `null`. |
| `vacation_set_stale_response.json` | The same request with a superseded `ifInState` | `stateMismatch` as a method error between two script listings that still answer. |
| `sieve_get_rules_and_reply_response.json` | `[SieveScript/get]` (`name`, `isActive`, `blobId`), as `carol@` on v1.0.2, with the reply's script and the engine's `rules` script, the rules running | Which script holds the rules, whether the reply runs, the `state` as the rules' version. |
| `sieve_set_create_rules_response.json` | `[SieveScript/set]` creating `rules` with `onSuccessActivateScript: "#r"` and `ifInState` | A first write: `created`, active, and `newState`. |
| `sieve_set_update_rules_response.json` | `[SieveScript/set]` updating the rules script's blob, guarded | A write over the script read: `updated` and `newState`. |
| `sieve_set_stale_response.json` | The same with a superseded `ifInState` | `stateMismatch` as a method error: a `Conflict`. |
| `sieve_set_invalid_response.json` | `[SieveScript/set]` updating the running script with an unterminated regular expression | Stalwart's `invalidScript` (RFC 9661 says `invalidSieve`), state unmoved; its description quotes the script and is never carried. |
| `vacation_set_kept_off_response.json` | `[VacationResponse/set]` writing the words with `isEnabled: false` while the rules run, guarded | The first of the two writes that switch the reply through the include. |
| `email_set_report_notfound_response.json` | `[Email/set]` response for an unknown id | The `notFound` `SetError` a stale report target produces → `Conflict`. |
| `mailbox_set_refusals_response.json` | Six `[Mailbox/set]` refusals (scratch account `carol@`) | How a folder edit is refused: `alreadyExists` with `existingId` on a create and an update, `invalidProperties` for a missing parent and for a cycle, `notFound`, `mailboxHasChild`. |
| `mailbox_set_role_refusal_response.json` | `[Mailbox/set]` creating a mailbox with `role: "sent"` in an account that has a Sent (scratch account `carol@`, `tests/live_mailbox_create_role.rs`); `accountId` and `sessionState` are placeholders, the `notCreated` entry is verbatim | RFC 8621 §2's one mailbox per role: Stalwart refuses with `invalidProperties` naming `role`, which the adapter reads against the folder list (another folder holds the role: `Conflict`). The `description` is the server's prose and is never read. |
| `email_import_response.json` | `[Blob/upload, Email/import]` response, captured on v1.0.2 as the scratch account `carol@` into a scratch mailbox deleted after | An import: two blobs inline, each referenced as `#b<n>` (the creation ids are respelled in the ten digits the importer now sends; the capture echoed `m0`, `m1`, `b0`, `b1`); `m0000000000` created (`id`, `blobId`, `threadId`, `size`), `m0000000001` refused `invalidProperties` naming `mailboxIds` (a mailbox that does not exist). The `blobId` the email carries differs from the uploaded one. |
| `email_import_blob_refused_response.json` | The same request with one blob's base64 malformed | Stalwart refuses the whole `Blob/upload` (`invalidArguments`), not the one blob, and the `Email/import` then fails whole with `invalidResultReference`. |
| `import_cursor_response.json`, `import_cursor_unknown_mailbox_response.json` | `[Mailbox/get, Email/get]` with `ids: []`, as the import cursor asks | The account's `Email` state, and a mailbox that does not exist listed in `notFound`. |
| `calendar_get.json` | `Calendar/get` result | Calendar-container normalization. |
| `calendarevent_get.json` | `CalendarEvent/get` result (all 6 seed events) | JSCalendar normalization: zoned/floating/all-day time model, recurrence rule + overrides, participants, virtual location. |
| `calendarevent_get_rule_parts.json` | `CalendarEvent/get` result for a `BYSETPOS` series PUT over CalDAV | That a real server really sends `bySetPosition`, so the rule parts deciding *which dates* a series generates are read rather than dropped. Its own capture rather than a seventh seed event, because the file above is asserted on wholesale as "all 6". |
| `calendar_snapshot_response.json` | `[Calendar/get]` response | Calendar container snapshot orchestration. |
| `event_snapshot_response.json` | `[CalendarEvent/query, CalendarEvent/get(#ids)]` response | Event member snapshot orchestration. |
| `participant_identity_get_response.json` | `[ParticipantIdentity/get]` response | The addresses the calendar account schedules as, read as its calendar user addresses. |
| `participant_identity_organiser_get_response.json` | `[ParticipantIdentity/get]` response | Meeting creation resolves the organiser's account identity by calendar address before writing participants. |
| `principal_get_directory_response.json` | `Principal/get` with `ids: null` and `properties` `id`, `type`, `name`, `capacity`, `capabilities`, as `alice@`, v1.2.1 | The directory an ordinary user can read: four principals (herself, bob, dave, the `support` group), each with its `calendarAddress` and `mayGetAvailability` under the calendars capability. `name` is the login, not a display name; `capacity` is accepted and not returned. |
| `principal_lookup_refused_response.json` | `[Principal/query` with a `calendarAddress` filter, `Principal/get` with a `#ids` reference to it, `Principal/query]` as `alice@`, v1.2.1 | A user's directory query is `forbidden`, the get whose reference cannot resolve is `invalidResultReference`, and every call is answered. |
| `principal_availability_response.json` | three `Principal/getAvailability` calls in one request as `alice@`, v1.2.1; call ids renumbered to the adapter's | Bob's day with a confirmed and a tentative period, Alice's confirmed one, and a `notFound` for an unknown id: an error answers its own call. The periods are from Bob's events the scratch seeding added, not the default harness's. |
| `principal_availability_too_large_response.json` | `Principal/getAvailability` over ten years as `alice@`, v1.2.1 | `tooLarge`, "The requested time span exceeds maxAvailabilityDuration". |

## Re-capturing

Bring up the harness (`cd docker/stalwart && docker compose up -d --wait`) and
re-issue the matching request against `http://127.0.0.1:18080/jmap/` with basic
auth. Calendar fixtures use fixed 2026 dates so occurrence expansion stays
stable; never re-capture against a server that has been mutated (e.g. after the
live submission test files mail in `Sent`).
