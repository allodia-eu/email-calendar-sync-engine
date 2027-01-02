# Provider Guidance

Provider code is allowed to be messy internally, but must present clean capabilities and changes to the engine.

## Implementation Order

Recommended first provider spine:
1. Reproducible Stalwart Docker protocol harness. **Implemented** (step 3).
2. JMAP read/write against Stalwart. **Implemented** (step 4); `jmap.md` is
   authoritative for the client (`engine-provider`/`provider-jmap`/`engine-sync`).
   Mail read/sync, submission (**with attachments**), on-demand raw-source fetch,
   **mail writes** (`edit_mail` via `Email/set`), **push** (EventSource `Watch`), and
   **calendar writes** (`CalendarEvent/set` — create/patch/destroy) are all implemented.
   Participant *RSVP* is implemented (`CalendarEvent/set` on `participationStatus`). Its calendar writes carry **no
   lost-update guard**, and say so (`WriteGuard::Absent`); see `jmap.md`.
3. IMAP/SMTP + CalDAV/CardDAV against the same Stalwart fixture. The **IMAP/SMTP
   mail half is implemented** (step 5a); `imap-smtp.md` is authoritative for the
   `provider-imap` client. **CalDAV calendar read/sync (step 5b) and writes
   (step 5c) are implemented** under `provider-caldav`; `caldav.md` is
   authoritative. **iTIP/iMIP inbound parse/reconcile/trust/apply + the RSVP write
   primitive (step 5d) are implemented** in `engine_core::scheduling` +
   `provider_caldav::imip` (`calendar-semantics.md`/`caldav.md`); the residual
   scheduling deferrals (mail-sync wiring, Scheduling-Inbox `REPORT`, client-iMIP
   SMTP delivery, `ClientImip` persistence) remain. **CardDAV contacts are
   implemented** as a separate `CardDavProvider` sharing only the DAV transport
   with CalDAV.
4. External cloud providers. **Microsoft Graph mail read/sync is implemented**
   under `provider-graph`; `graph.md` is authoritative. Graph's mail sync is
   per-folder (no account-wide message delta), so it follows the IMAP/CalDAV
   container+member shape (a folder-bound provider + `GraphFolderList`/`GraphFolder`
   scopes), not JMAP's account-global one — and unlike JMAP, an incremental `delta`
   returns *partial* changed objects that the adapter re-fetches. It is the first
   adapter validated without the Stalwart fixture: deterministically by a
   fixture-replay HTTP server over scrubbed real captures, plus an optional
   token-gated live test. Graph **submission** (`sendMail` in MIME format) and
   **calendar read/sync + writes** (`calendarView`/delta, `If-Match`-guarded
   create/patch/delete) are also implemented. **Google (Gmail + Google Calendar) is
   implemented** under `provider-google`; `google.md` is authoritative. Unlike Graph,
   Gmail's mail sync is **account-global** (`historyId`, JMAP-like — one
   `GmailMessages` scope, no per-folder fan-out; labels are multi-membership), and
   Google Calendar is **IANA-native** with **RRULE masters** (no Windows-zone table,
   no pre-expanded `calendarView`). Gmail has read/sync + on-demand source + writes +
   send; Google Calendar has read/sync + `If-Match`-guarded writes. Graph
   personal/org/directory contacts and Google Connections/Other
   Contacts/directory/groups are implemented as independent contact sources,
   with optional permissions degrading per source. Same replay + token-gated
   live validation pattern as mail/calendar.
5. Optional further external-provider smoke tests against real hosted or
   self-managed servers.

If product pressure changes the order, the domain model tests still need JMAP and JSCalendar coverage before IMAP assumptions land.

## Provider Contract

- Provider adapters return normalized `SyncUpdate` values plus opaque next cursors.
- Contact adapters implement the separate `ContactsProvider` contract. Discovery
  and source-bound card sync are separate scopes; writes carry neutral
  `ContactDraft`/`ContactPatch` intent, name one destination, and refetch the
  server-canonical card without advancing the normal cursor. Capabilities report
  reads, groups, photos, and contact-write guard strength independently. JMAP and
  Graph are `WriteGuard::Absent`; Google and CardDAV are
  `WriteGuard::Enforced`. A card's `uid` (`Uid`) is the vCard/JSContact `UID` the
  source carries: CardDAV's `UID`, JMAP's `uid`, and none from Google People or Graph,
  which carry no such identity; a provider id is never put there. A CardDAV or JMAP
  create of a draft without one mints one from the whole draft
  (`engine_provider::content_uid_of`): a fallback that keeps a retried create stable, not an
  identity; a host that has one (a migration host) sets `uid` itself (`contacts.md`).
- **A new capability is its own trait, reached through an accessor on `Provider` that
  defaults to `None`** (`north-star.md`, Key Decisions). `Provider::mail_importer() ->
  Option<&dyn MailImporter>` is the first: an adapter that implements the trait answers
  `Some(self)`, one that cannot implements nothing and answers `None`, and the answer is
  both the capability check and the means to act on it, so no flag in `Capabilities` has to
  agree with a method that rejects. `Provider::vacation() -> Option<&dyn Vacation>` (below,
  "Out-of-office") is the second, `Provider::mail_rules() -> Option<&dyn MailRules>` (below,
  "Mail rules") the third, and `Provider::rules_importer() -> Option<&dyn RulesImporter>`
  (behind `import`; below, "Importing rules and the reply") the fourth.
  `Provider::free_busy() -> Option<&dyn FreeBusy>` (asking when other people are busy) and
  `Provider::rooms() -> Option<&dyn Rooms>` (the rooms an account can book) follow
  (`calendar-semantics.md`, "Free/busy"). `Box<dyn Provider>`
  delegates every accessor, so a host
  holding the box reaches the capability without knowing the adapter.

  The accessor is what makes a sub-trait affordable. A bare sub-trait costs a host what a
  rejecting default does not: Rust will not upcast `dyn Provider` to `dyn Sub`, so a host
  that wants the verb has to widen its trait object where the box is *built* and then
  through every signature naming the bound. Measured on one host when `report_message`
  moved off such a sub-trait onto `Provider`: 97 changed files became 36, with no behaviour
  difference. An accessor removes that cost, because the capability is reached *through*
  `dyn Provider` rather than by casting it. So a sub-trait without an accessor is still
  wrong.

  The verbs that predate this keep their rejecting defaults and `Capabilities` gates until
  the planned capability-trait split moves them, as one migration with a guide per host
  kind (`north-star.md`, "Direction"). Do not move one ahead of that piecemeal.
  `ContactsProvider` stays the data-domain contract it is.

  **A *super*trait is a different thing and does not carry that cost.** `CalendarWrites`
  holds the five calendar verbs and the read of the addresses they schedule as,
  `CalendarSync` the calendar scopes and the two calendar fetches (`calendar_scope`,
  `event_scope`, `sync_calendars`, `sync_events`), `MailboxWrites` the folder-tree verb, and
  `Provider: CalendarSync + CalendarWrites + MailboxWrites`, so a `dyn Provider`
  still exposes them, a host's bound is unchanged, and nothing upcasts. What it exists
  for is the 500-line file limit: the trait *is* `provider.rs`, so a file that cannot be
  split any other way splits here, along the line a data domain already draws. The price
  is real but bounded and inside this repo — every adapter writes one explicit impl,
  empty where it cannot write calendars, and every caller of a moved verb imports the
  trait. Reach for it when `provider.rs` is at the limit, not to make a verb optional:
  the rejecting default already does that.
- **`MeetingService` is its own trait, not a `Provider` verb**, because what implements it is
  not a provider: a Jitsi server has no account, and a Nextcloud server's Talk is a service
  beside its calendar rather than a calendar adapter. A host builds one per service it can make
  meetings with and holds it apart from its providers, so nothing upcasts
  (`calendar-semantics.md`, "Meeting services").
- The streaming primitive is `stream_email(account, cursor, window, fetch_batch, chunk_size) -> EmailStream`: a pull stream of `EmailChunk`s for one sync pass. Each chunk carries a `PassMode` (additive or reconcile, constant across the pass, except that a reconcile that cannot list its scope whole ends on an additive chunk and removes nothing), its `changed` upserts and explicit `removed` keys, a `present` id set (reconcile only — the orchestrator accumulates it to tombstone at end of pass), an optional `total`, and an `advance_to` cursor disposition: additive chunks checkpoint the cursor on **every** commit (so a killed cold backfill resumes where it stopped), reconcile chunks hold it until a final tombstoning chunk. The two knobs are decoupled (`store-and-sync.md`): `fetch_batch` bounds each network round trip, `chunk_size` bounds how many messages a chunk commits/reports — a large batch with a small chunk gives *both* few round trips *and* row-as-it-arrives commits. `sync_email` is a **default drain** over the stream (one combined `SyncUpdate`), so a new adapter implements one streaming method and gets both incremental streaming and whole-scope fetch for free; it drains under `default_sync_window` (the provider's default depth, e.g. an IMAP/Graph `with_since`), while the streaming path takes its `window` **per sync** so a host changes depth without reconnecting. That `window` is a `MailboxWindows`, the account's `SyncWindow` with any mailbox held further back: a folder-bound adapter fetches under its folder's `window_for`, and an account-wide one fetches the account's window and each `deepened` mailbox's own beside it, never the account's older mail as a whole (`store-and-sync.md`).
- `widen_email(account, cursor, widening, fetch_batch, chunk_size) -> EmailStream` streams what a `Widening` adds to the depth a scope's cursor covers, **keeping** that cursor. An adapter that can list a date range without giving up its delta cursor fetches only `widening.bands()` (a folder-bound one its `band_for(folder)`) as additive chunks that tombstone nothing, checkpoints its position in the band beside the kept cursor, ignores a position recorded for another band, carries a position through a delta that tombstones nothing and drops it on a reconcile, and says so with `Capabilities::with_band_widening` (IMAP, JMAP). The default **reopens**: `stream_email` with no cursor under `widening.to()`, correct for every adapter and what a transport whose cursor is bound to its window must do (Graph; Gmail until slice 2 of the design note). A caller applies either kind of chunk the same way and never branches on the capability, which exists for cost estimates (`docs/design/windows-and-widening.md`).
- `PageToken`/`SyncPage`/`SyncKind` are provider-**internal** paging helpers (an HTTP adapter re-chunks its own whole-page fetch into the stream with `split_page`), not trait surface. Whatever resumes an adapter's fetch — a JMAP walk's anchor or `Email/changes` state, IMAP UID range, Gmail/Graph page token or delta link — the adapter encodes and decodes it itself; the engine only round-trips the opaque `SyncState` cursor.
- Adapters own protocol pagination, retries, throttling, and provider quirks. Chunks should be ordered so the first ones are the most useful (mail newest-first), since a streaming host renders them as they commit. That order is a presentation order, not the order messages were created in: `MailImporter::creation_mark` is the one place a creation order is promised (below).
- **A pass that ends before the server's changes do says so.** The last chunk of an additive delta answers `EmailChunk::is_cut_short()` true when the adapter stopped short and advanced the cursor to where it got. Only the provider streams (`stream_email`) carry it. `engine-sync` reads it so that such a pass does not speak for the messages it did not report, and its report does not pass it on. A cut delta resumes from its cursor on the next pass (the JMAP contact and event syncs read a whole delta and never end short). JMAP does it when `Email/changes` answers `cannotCalculateChanges` past the first page: the pass ends at the last state it applied and the next one meets the same answer on its first page and recovers with a snapshot. A host that reads a pass as the whole difference since its cursor must not for a cut one. JMAP contacts and events are read whole: a delta stuck past its first page recovers with a snapshot, delivering none of it. Graph and Gmail recover only before their first page is committed (a restart as a snapshot) and fail the pass after it, so neither ends a delta early without an error; a Graph snapshot under a window ends cut short where it cannot list that window whole, and no later delta fetches what it missed (`graph.md`). IMAP's cursor ends a pass at its own UID range, never short.
- The store owns atomic application of changes, cursor persistence, and pending-op reconciliation. A streaming additive chunk commits as a delta and **checkpoints** the cursor (`ApplyBatch::with_cursor(Some)`); a reconcile pass commits intermediate chunks with the cursor held (`None`) and tombstones on the final chunk (`store-and-sync.md`).
- On-demand content fetch is one provider-neutral method, `fetch_message_source(account, &Message) -> RawMime`, gated by the `message_source` capability (distinct from read `mail` — an adapter can sync envelopes without downloading full bodies, like `submission` vs `mail`). It returns the whole raw RFC 5322 source (headers + every part); the engine extracts displayable text, inline CID parts, and downloadable attachments with `engine-mime`, and caches the raw in the store's content-addressed blob area, so one fetch serves body, inline resources, and attachment downloads (the north-star Tier-3 path). `&Message` carries everything an adapter needs to address it — the `id` key (IMAP `UID FETCH BODY.PEEK[]`; Graph's and Gmail's message id) and the `blob_id` (a JMAP download handle). A stale IMAP target (UID under a changed `UIDVALIDITY`) is a `Conflict` → re-sync then retry. It is driven by `engine_sync::fetch_message_body` / `fetch_inline_parts` / `fetch_message_attachments` / `fetch_message_attachment` (lease-free read-through caches, **not** outbox-mediated — reads need no durable op). (Method + capability in `engine-provider`; IMAP, JMAP, Graph and Gmail implement and advertise it: IMAP by `BODY.PEEK[]` (`imap-smtp.md`), JMAP by blob download (when the session offers a download URL), Gmail by `format=raw` or its IMAP half's `BODY.PEEK[]`, Graph by `/messages/{id}/$value`, which `tests/live_message_source.rs` proves read-only on a personal account and a work/school tenant.)
- **Storing a draft is two neutral verbs, and the key is the adapter's answer, not the caller's assumption.** `put_draft(account, &Draft, replacing: Option<&ProviderKey>, keywords: &BTreeSet<Keyword>) -> DraftReceipt` and `delete_draft(account, &ProviderKey)`, gated by the `mail_drafts` capability. A host hands over the same `Draft` it would submit, plus the draft this one supersedes and the keywords it should carry, and stores **whatever key comes back** (`DraftReceipt::key`) — because on three of the four adapters the key *moves* and on one it does not:

  | adapter | a re-save is | key after | why |
  |---|---|---|---|
  | IMAP | `APPEND`, then `UID STORE \Deleted` + `UID EXPUNGE` | **moves** | a stored message is immutable; two commands, no transaction |
  | JMAP | one `Email/set` carrying `create` **and** `destroy` | **moves** | an `Email` is immutable (measured, not assumed), but RFC 8620 §5.3 fixes create-before-destroy, so it is atomic |
  | Graph | `PATCH /me/messages/{id}`, plus the attachment collection | **stays** | a draft's `subject`/`body`/recipients are writable, and an attachment is a resource of its own |
  | Gmail | `drafts.update` | **stays** | the one transport with a draft object of its own, outliving each message it wraps |

  That is the whole reason this is one verb rather than a create and an update: the difference is real, it is not a capability a host could usefully branch on, and the engine absorbing it is the engine doing its job. Gmail's key is a **draft** id and its synced message carries a different one, which is safe only because these two verbs are the sole consumers of what `put_draft` returns.
  - **Rewrite in place wherever the transport allows it, and send only what changed.** A saved draft is saved *repeatedly*, so the cost that matters is the second and hundredth save, not the first. Creating a replacement and removing the original costs two requests, moves the key, and makes the draft jump to the top of the Drafts folder every time. Graph and Gmail can rewrite instead, and Graph goes further: an attachment is a resource of its own there, so a draft that gains or loses one sends just that attachment and keeps its message. Re-uploading every attachment on every save, or replacing the message to change one, is the thing to design out: a draft with a large file attached should not get more expensive each time it is saved. Where a transport *must* replace the message, the attachments can still be carried over: a JMAP replacement references the `blobId`s the stored draft already holds rather than sending the bytes again.
  - **Where it is two calls, the new copy comes first, and a failed removal does not fail the save.** The order decides which way a partial failure falls: append-then-remove leaves the user two drafts, remove-then-append can leave them none, and for a message nobody has sent a duplicate is recoverable while a loss is not. Returning an error after the new copy is stored would be worse still, because the caller retries and appends another. **Two calls means two requests**, even where the protocol takes both in one: a JMAP server judges the create and the destroy of one `Email/set` separately, and can refuse the first and make the second. A create whose answer was lost removes nothing.
  - **A draft's keywords are the whole set it should carry, answered per save** (`DraftReceipt::kept`, gated by `draft_keywords`), mirroring a Sent copy's (`sent_copy_metadata`): a request, never a reason to fail the save. Each transport keeps them where it keeps any keyword, and the read-back is the same path every synced message takes, so a host resuming a draft on another device sees them:

    | adapter | how the keywords are kept | a re-save |
    |---|---|---|
    | IMAP | on the `APPEND`, those Drafts' `PERMANENTFLAGS` keeps (named, or `\*`) | the new message carries what this save asked for |
    | JMAP | in the `Email/set` create, beside `$draft` and `$seen` | the same |
    | Graph | as named categories (`KeywordName`), set by a `PATCH` after the save, keeping the person's own | the rewritten message keeps its categories (live), so one no longer asked for is taken off |
    | Gmail | as hidden named labels (`KeywordName`), by `messages.modify` on the message the save answers with | `drafts.update` replaces the message and drops the label (live), so every save labels the new one |
  - **An absent draft is a successful delete.** Another client may have removed it, or an earlier attempt whose answer nobody saw. Getting this right is per-adapter and not guessable: JMAP answers a `notFound` `SetError`, Gmail and Graph a `404`, **and Graph also `403 ErrorCannotDeleteObject`** for a message that existed and was deleted. Both Graph answers were observed against a real mailbox, in both directions, and are pinned as fixtures.
  - **"Already gone" is read from the error code, never from the status, for every verb that removes something.** A `404` can also say that the mailbox cannot be opened (Graph's `MailboxNotEnabledForRESTAPI`, `ErrorInvalidUser`) or that a gateway knows no such page, and taking either as gone tells a person that something was deleted while it is still there. Graph's code is `ErrorItemNotFound` (`GraphError::says_item_gone`), Google's reason `notFound` (`GoogleError::says_gone`). Graph's `403 ErrorCannotDeleteObject` counts for a draft alone: it can also mean "not allowed", so deleting a message for good reports it.
  - **There is no lost-update guard**, and none is claimed. A draft has one author at a time in practice, the transports offer nothing to guard it with, and a `mail_drafts` flag that implied otherwise would be the same mistake `WriteGuard` exists to prevent on the calendar side.

- **Changing the folder tree is one neutral verb over four very different transports.** `MailboxWrites::edit_mailbox(account, &MailboxEdit) -> MailboxEditReceipt`, a supertrait of `Provider` (the `CalendarWrites` pattern: `provider.rs` is at the file-length limit), gated by `Capabilities::mailbox_writes`. `MailboxEdit` is `Create` (a name, a parent, and optionally a role; built by `MailboxEdit::create` or `create_with_role`, since the variant is `#[non_exhaustive]`), `Update` (rename, move, or both: the name and parent it is to have, `None` meaning the top), `Trash` (with the Trash folder and a name already chosen free there) and `Delete` (permanent, subtree included). The receipt names the folder the edit **resolved to**, because on IMAP that is not the key that went in.

  | adapter | create | rename or move | trash | delete | key moves? |
  |---|---|---|---|---|---|
  | IMAP | `CREATE` + `SUBSCRIBE` | `RENAME`; the subtree follows, subscriptions are moved | `RENAME` under Trash; where Trash is `\Noinferiors` or refuses with `[CANNOT]`, `UID MOVE 1:*` of each folder into Trash, then `DELETE` | `DELETE` deepest first | **yes**: the path is the key, for the folder and everything beneath it |
  | JMAP | `Mailbox/set` create, `isSubscribed: true` | update `name` + `parentId` | the same update, under Trash | one destroy of the subtree, deepest first, `onDestroyRemoveEmails: true` | no |
  | Graph | `POST …/{parent\|msgfolderroot}/childFolders` | `PATCH displayName`, then `POST …/move` | rename, then move into Deleted Items | `POST …/permanentDelete` | no |
  | Gmail | `labels.create` of `<parent's full name>/<name>` | `labels.patch` of every label beneath, then the label | each message filed nowhere else gets `TRASH` (`batchModify`), then `labels.delete` of the subtree | `labels.delete` of the subtree; the mail stays in All Mail | no |

  Gmail is the one transport that cannot file a folder inside Trash (a label cannot nest under a system label), so there `Trash` moves the mail and removes the labels, and its receipt names no folder. What the four share, and what the verb promises: nothing leaves the user's reach through `Trash`, and a message also filed elsewhere (a JMAP mailbox, a Gmail label) keeps that filing.
  - **A create that finds its folder already there, and a delete that finds nothing, succeed.** An earlier attempt was refused for now, or another client was first. JMAP's `alreadyExists` carries the `existingId`; IMAP's `[ALREADYEXISTS]` and Graph's duplicate answer are resolved by listing the parent.
  - **The adapter never judges staleness; the caller already has.** The outbox reads the folder list and refuses a change whose folder moved since the user saw it before this is called (`store-and-sync.md`). What an adapter still refuses is what only it can know: a name carrying its hierarchy separator (IMAP's is the server's, and may be `.`), a subfolder on a flat namespace, a system label.
  - **An adapter refuses exactly the names its own transport cannot carry, before it sends any change; the engine's portable name policy is applied only where a host asks for a name.** The policy (`engine_core::mail::validate_mailbox_name`: not empty, no control character, no `/`, no surrounding whitespace) is what a host offers its user, and the outbox applies it before enqueue; the adapters do not, so a host that mirrors folders can write any name the target holds (a folder `Q1/Q2` onto an IMAP server whose delimiter is `.`, which takes it as one level) and move or trash a folder whose current name another client chose. What each refuses, as `InvalidState` with the rule and never the name: IMAP an empty leaf, CR, LF or NUL, the server's delimiter and a top-level `INBOX`; Gmail an empty name and a `/`, which it would read as nesting; JMAP and Graph nothing of their own, since the server decides (RFC 8621 §2 leaves the name to it).
  - **A create can ask for a role, and only some targets can give one.** `MailboxEdit::create_with_role(name, parent, role)`; `Capabilities::mailbox_create_role` says whether the target can (never without `mailbox_writes`). A host that mirrors folders (a migration's Sent onto a target that has none) reads it first, and otherwise resolves the target's own folder for the role.

    | adapter | role on create | `mailbox_create_role` | a role it has no form for |
    |---|---|---|---|
    | JMAP | `Mailbox/set` `role` (RFC 8621 §2) | yes | not registered (`MailboxRole::jmap_role` is `None`): `ServerRecords`, `ChatHistory`, `Other` |
    | IMAP | `CREATE … (USE (\Archive))` (RFC 6154 §3) | only where `CREATE-SPECIAL-USE` is advertised (Stalwart yes, Dovecot no) | no attribute (`as_imap_special_use` is `None`): the inbox too |
    | Graph | none: the well-known folders exist already | no | — |
    | Gmail | none: the system labels exist already | no | — |

    **A role the target cannot set is refused before anything is sent, by one rule**, `MailboxEdit::role_as(&capabilities, form)`, which every adapter calls first with its **own** capabilities: a role asked of a target whose `mailbox_create_role` is `false` is `CreateRoleError::NotSupported` (a JMAP account that cannot change its folders included), and one the transport's naming (`MailboxRole::jmap_role`, `as_imap_special_use`) has no name for is `CreateRoleError::NoTransportForm`. So the gate a host reads and the gate the adapter applies are one. Both convert to `InvalidState` carrying the typed error as `source` (re-exported by `engine-api`), naming the rule and never the role, like a refused name; that is also what an unsupported verb is (`MailboxWrites`' default). Making the folder without the role instead would leave a host believing the target has one. Which roles have a form is decided in `engine-core`, once per transport, by those two functions.

    **Success is read back, not assumed.** After a create the server accepted, the adapter reads the new folder's role once (JMAP: from `created`, else one `Mailbox/get` of it; IMAP: one `LIST` of the path, asking `RETURN (SPECIAL-USE)` where `SPECIAL-USE` is advertised, since on rev2 without it the role is base `LIST` data), and a folder without it is `CreateRoleError::NotKept { mailbox }` (`InvalidState`). **`NotKept` is the one refusal with a side effect: the folder exists, without the role, under the id it carries.** The adapter finishes it as any create does (IMAP subscribes it) and never deletes it; a host records it as made, or deletes it, since a retry of the same create meets it by name and is a `Conflict`. This is what keeps a server that takes the request and drops the role (DOVECOT-1, were `USE` ever sent there) from reading as success.

    **A refusal by the server is told apart by the folder list, never by its prose.** A folder already there **with** the role (on JMAP the one `existingId` names, checked first since a server may normalise the name; else the one by that name and parent) is the retry of a create that landed and resolves to it; one **without** it is a `Conflict` (a create that asked for a role never resolves to a folder lacking it); another folder holding the role is a `Conflict` (JMAP allows one per role; RFC 6154 lets an IMAP server refuse it, and `[USEATTR]` says the refusal is about the role); a role nobody holds that the server still refuses is `InvalidState`. An IMAP server may instead move the role or let two folders share it (RFC 6154 §3): its choice, and the create succeeds.

    `engine-sync`'s outbox (`MailboxChange::Create`) carries no role: the sync host's user creates ordinary folders. A host that queues a role-bearing create later needs a `role` on `MailboxChange::Create`, its plan to check `mailbox_create_role` and that no listed folder holds the role (as it checks the name), and the create sent with `create_with_role`.
  - **A host learns before it asks which folders can hold one**, from `Mailbox::accepts_children`, so it need not offer what the adapter would refuse. `false` is the provider's word: IMAP `\Noinferiors` or no delimiter, JMAP `myRights.mayCreateChild`, a Gmail system label (and the synthetic archive home). Graph lets any folder hold folders. `true` promises nothing, so the refusals above stand.
  - **Verified live:** IMAP on Stalwart and on Dovecot (rev1 and rev2), JMAP on Stalwart, both in `tests/live_mailbox_writes.rs`. The role on create has its own `tests/live_mailbox_create_role.rs` in both crates: verified on Stalwart over JMAP and IMAP (both give the role and refuse a second folder one already held, as a `Conflict`), and on Dovecot rev1 and rev2, which do not advertise `CREATE-SPECIAL-USE`, so the adapter refuses. That refusal is load-bearing: Dovecot answers a `USE` sent anyway with `OK` and makes the folder without the role (`DOVECOT-1`, `imap-smtp.md`), so only the capability tells a host whether a role on create will hold. The Graph and Gmail live suites exist beside them and have not yet run against a real mailbox; their offline fixtures follow the documented shapes and say so.

- **Post-connect facts are one object.** `Provider::connection_info() -> ConnectionInfo` is the single seam a caller reads after an adapter connects: `{ capabilities, tls_version, http_version }`. There is no separate `capabilities()` method — capabilities are a *field* of the object, so the facts cannot drift apart. Callers must not switch on provider kind for normal behavior. `ConnectionInfo` is `Copy`, so it is returned by value and an adapter may either store it or compose it per call. The two version fields are independently optional because what an adapter can observe is asymmetric (`tls.md`): a `tokio-rustls` adapter (IMAP/SMTP) reports `tls_version` — read off its finished handshake — and never `http_version`; a `reqwest` adapter (JMAP/CalDAV/Graph/Google) reports both, and learns **both from a response** (`http_version` from `Response::version()`, `tls_version` from reqwest's `TlsInfo` extension, which the shared `reqwest_builder` asks for). TLS *policy* stays out of the object: the host chose it and already knows it. Both are the **most recently** observed response's version, recorded together at each transport's single send/collect funnel into one `engine_http::ObservedConnection` — *not* the first, because JMAP and CalDAV follow the well-known `30x` themselves and the redirector may be a different origin, over a different TLS session, from the endpoint that then serves every real request. So JMAP (session discovery) and CalDAV (discovery `PROPFIND`) have values as soon as `connect` returns and keep them accurate thereafter, while Graph and Google — which issue no request at connect — report `None` until their first fetch. An HTTP adapter's `tls_version` is also `None` on a plaintext `http://` hop, which is what the Stalwart harness serves.
- **`concurrent_fetches` is how many fetches are worth having in flight; it is not what
  enforces a ceiling.** It answers "would overlapping fetches through this provider help or
  merely contend", which is what a caller draining a work list needs. On `provider-imap` it is
  the account pool's worker capacity (its ceiling less the watches, read per call), because
  each fetch borrows its own pooled connection; on an HTTP adapter it is what the service
  tolerates. What *enforces* a bound is elsewhere and per account: the IMAP pool's permits,
  and on HTTP `engine_http::RequestGate`, narrowed by the adapter as it connects and enforced
  inside `send_retrying` where every request passes (`http-throttling.md`). Both facts come
  from the adapter, so a host still never switches on provider kind.
- **`sources_per_request` is how many message sources one `fetch_message_sources` call carries
  in a single request.** `1` (the default, which fetches one at a time through
  `fetch_message_source`) says a caller gains nothing from larger batches; `provider-imap`
  answers a batch with one `UID FETCH <set> (BODY.PEEK[])` per mailbox and reports 25;
  `provider-jmap` answers with one `Blob/get` (RFC 9404) where the mail account advertises the
  blob extension, and reports 25 there and 1 elsewhere (`jmap.md`). A warm cuts its work list
  into batches of this size and runs `concurrent_fetches` of them at once
  (`Engine::warm_message_sources`), so a first sync costs a round trip per batch rather than
  per message. Graph and Google keep the default and overlap single fetches; whether a batch
  endpoint of theirs can return the raw source this path caches is not yet surveyed.
- **The connect phase is observable; the connect *state* is not modeled.** `ConnectionInfo` reports the *outcome* of a connect — it is sync and infallible, so it can only describe a connection that already exists. What happened on the way there is reported as it happens, through a `ConnectObserver` an adapter's **config** carries (`ImapConfig`/`JmapConfig`/`CalDavConfig::with_connect_observer`, each holding an `Option<Arc<dyn ConnectObserver>>`). Carrying it on the config, rather than as a `connect` argument, means a host that rebuilds a provider from that config after a dropped session observes the redial for free. The default is no observer, so the seam is additive. The payload is a borrowed `ConnectStep<'_>`: `Redirected { from, to }` (one per well-known `30x` hop the adapter resolves itself), `TlsEstablished(TlsVersion)`, `Authenticated`, `Discovered { endpoint }`. Shape and no-op default (`IgnoreConnectSteps`) mirror `engine-sync`'s `SyncObserver`, including the blanket impl over `Fn`.
  - **Redaction is a type-level guarantee, not a convention.** `Redirected` and `Discovered` carry `Cow<'_, str>` and their variants are `#[non_exhaustive]`, so only `engine-provider` constructs them: an adapter must go through `ConnectStep::redirected`/`::discovered`, which strip the whole `userinfo@` component from a URL's authority. A `Location` or an advertised `apiUrl` may carry `user:pw@`, and these steps exist to feed logs, which `north-star.md` forbids secrets from reaching. A clean URL borrows; a `@` outside the authority (a path, a relative CalDAV href) is untouched.
  - **Steps, never states.** There is deliberately no `Disconnected`/`Connecting`/`Connected` machine in the engine: three of the four adapters are only constructible via a completed `connect()`, so `Connecting` is unobservable through any accessor, and `connection_info()` cannot detect a socket that has since died. A **host** owns that state machine; the engine gives it the inputs — the `connect()` future, its `Ok`/`Err`, the `FailureClass`, the `ConnectionInfo`, and these steps.
  - **What each adapter emits** is asymmetric for the same reasons `ConnectionInfo`'s version fields are (`tls.md`): `provider-imap` → `TlsEstablished` (the only adapter that can — it drives rustls directly), `Authenticated` after the credential is accepted (`LOGIN`, or a SASL `AUTHENTICATE` for an OAuth token — `imap-smtp.md`), then `Negotiated` with the dialect and usable extension set (the only adapter with a dialect to settle); `provider-jmap` → `Redirected` per hop, `Authenticated` on the session `2xx`, `Discovered` with the `apiUrl`; `provider-caldav` → `Redirected` per hop, `Discovered` with the calendar-home href (no auth step — credentials ride on each `PROPFIND`, there is no discrete exchange); `provider-graph` → **nothing**, because `GraphClient::connect` performs no I/O. Documented, not faked.
  - **`Negotiated` reports what the session may *use*, not what the server advertised** — on IMAP4rev2 that includes everything RFC 9051 folded into the base protocol, which is the difference a support report turns on. Both payloads name server software rather than the account, so unlike `Redirected`/`Discovered` they need no scrubbing and a host may log them verbatim.
- **Calendar writes are four neutral verbs that carry *intent*, never a protocol payload.** `create_event(account, &EventDraft)`, `patch_event(account, base: &Event, &EventEdit)`, `delete_event(account, &EventDeletion)` — gated by the `calendar_writes` capability — and `rsvp_event(account, base: &Event, &EventRsvp)`, gated by `calendar_rsvp`. A host states *what the user did* — a title, a new start, which occurrence — and the **adapter** renders it: CalDAV builds/patches an iCalendar document and `PUT`s it, JMAP posts a JSCalendar object or a JSON-pointer PatchObject. So a host never touches a `RawIcal`, an href or an `ETag` to edit an event, and never switches on provider kind. (**Implemented** in all four calendar adapters.)
  - **Invitation intent is neutral too.** `EventDraft::meeting` names the organiser and the required or optional invitees for a new meeting. `EventPatch::invitees` is a whole-series `InviteePatch` of upserts and removals. `CalendarAddress` validates and canonicalises addresses; `MeetingDraft::validate` refuses an empty roster, duplicates, the organiser appearing as an invitee, and a provider limit. Roster edits preserve response state and unknown provider fields from the stored raw event. They cannot edit the organiser.
  - `patch_event`'s `base` is the event **as the caller read it**, and it is load-bearing twice: it carries the provider-native payload the patch applies to (so an update never re-serializes the lossy projection — `calendar-semantics.md`), and the revision the write is guarded by. *Where* the surgery happens is the adapter's business and differs completely: CalDAV has no partial write, so the **client** must rewrite the stored `RawIcal` in place (`patch_event_ical` — fold-aware content-line editing, `DTEND`-vs-`DURATION` exclusion, `SEQUENCE` bookkeeping); JMAP's `update` *is* a patch, so the **server** does it. Only the intent (`EventPatch`/`PatchTarget`) is neutral, which is why the patcher stays in `provider-caldav`.
  - Two rules the neutral intent carries are genuinely universal, and an adapter that gets either wrong corrupts data behind a successful save: **a move must never resolve a zoned event to a UTC instant** (both iCalendar's `DTSTART;TZID=` and JSCalendar's `start`+`timeZone` state the wall clock separately from the zone; writing the instant moves the event for every reader elsewhere and re-times the series at the next DST boundary) — so a form change is *rejected*, not converted (`CalendarDateTime::has_same_form`, in `engine-core` precisely so the two adapters cannot drift). And **series-vs-one-occurrence is a question for the user, never a default** — hence `PatchTarget` has no `Default`.
  - **`rsvp_event` is a verb of its own for a reason the bytes hide: answering an invitation makes the server *tell the organizer*, and an edit does not.** Graph routes it through `POST /events/{id}/accept`, Google through `sendUpdates`, CalDAV and JMAP through a server that watches the participation status. Expressing it as an `EventEdit` of the attendee array would change the same field on every transport and schedule nothing. It has its own capability because an adapter can create and patch events without being able to schedule, and because two controls around it — a `comment` for the organizer, and choosing *not* to notify — are not universal: `Capabilities::calendar_rsvp() -> Option<RsvpControls>` states which the transport honours, **plus the guard on this specific request**, which is not always `calendar_write_guard` (Graph's action endpoint takes no `If-Match` while its `PATCH` does). An adapter **refuses** a control it cannot honour rather than dropping it — `RsvpControls::accept`, one shared implementation, so an adapter cannot advertise what it ignores or ignore what it advertises.
  - The address travels with the intent (`EventRsvp::attendee`) and an adapter uses it **verbatim**: identity is a *set*, and only the caller knows which member of it the invitation matched. An alias invitation that answered as the account's primary would match no attendee at all.
  - `put_event(account, &EventWrite)` — replace the whole stored document — is **not** part of that spine and is default-unsupported. Only a *document-oriented* transport has such a verb (CalDAV `PUT`; JMAP has none), and only an operation naturally expressed as a finished document should use it. An adapter may advertise `calendar_writes` and still leave it rejecting; the capability covers the neutral spine, not this escape hatch.
  - **`put_event` stores a document; it does not only *replace* one.** `EventWrite.guard` is a three-state `WritePrecondition` — `Unconditional` / `IfUnchanged(RevisionTokens)` / `IfAbsent` — because a create's precondition is the *inverse* of an update's: not "the revision I read is still current" but "nothing is there at all" (CalDAV `If-None-Match: *`, RFC 7232 §3.2). Collapsing the two would leave a **guarded create** unrepresentable, and the fallback a caller then reaches for is an unconditional write — which silently overwrites the copy an auto-scheduling server deposited a moment ago. `EventWrite::creating` is how an invitation that arrived as mail goes onto the calendar with its received `ORGANIZER`/`ATTENDEE`/`SEQUENCE` and extensions intact. Its address comes from `CalendarWrites::new_event_id(calendar, uid)`, the adapter's own naming rule (the one its `create_event` and importer use), so a host never mints one; it defaults to unsupported, like `put_event`, on a transport whose server names new events. `EventDraft::meeting` is the organiser-authored new-meeting path. Proven live on Stalwart, SabreDAV and Nextcloud.
- **"Can this transport express an answer?" and "will anyone be told?" are different questions.** `Capabilities::calendar_rsvp` answers the first. `Capabilities::calendar_scheduling` answers the second, and on CalDAV they come apart: RFC 4791 is calendar *access*, RFC 6638 adds scheduling on top, and on a server without it a rewritten `PARTSTAT` is stored correctly and the organizer is told nothing — the silent success `RsvpControls` exists to prevent, arriving from the transport instead of from a caller.
  - **CalDAV discovers it**, at connect: `OPTIONS` on the *calendar home* (not the connection base — a server's site root need not be a DAV resource; Stalwart's answers `302` with no `DAV:` header at all), then the `calendar-auto-schedule` token in the `DAV:` response header, matched as a whole token and case-insensitively (RFC 6638 §2). Both answers are real and live-pinned: the Stalwart and Nextcloud harnesses advertise it, the SabreDAV fixture does not. A response with no such token — whatever its status — is `false`, never a connect failure: a server may answer `OPTIONS` with a `405` and still read and write perfectly well.
  - **Graph, Google and JMAP are constants**, for two different reasons. Graph and Google schedule server-side with no opt-out a client can reach. JMAP reports `true` because `sendSchedulingMessages` makes it the *request's* choice and the adapter asks on every write — but there is nothing to *detect*: JMAP Calendars leaves scheduling to the implementation and offers no capability to probe, so a server that accepted the argument and quietly did nothing would look identical.
- **A capability cannot say "…and it works", so the RSVP receipt reports what actually happened.** `EventWriteReceipt::reply_delivery` carries a neutral `ReplyDelivery` — `Delivered` / `Failed` / `NotReported` / `Unrecognized` — answering *per answer, after the fact* what a connect-time capability cannot. **`NotReported` is not success**: branch on `ReplyDelivery::failed()`, the only actionable state. The four adapters genuinely differ, and this is a protocol difference rather than an adapter gap:

  | adapter | write response | reports delivery? |
  |---|---|---|
  | CalDAV | `204`/`201` | **yes, where it auto-schedules** — RFC 6638 §3.2.9 `SCHEDULE-STATUS`, read back off the stored object |
  | Graph | `202 Accepted`, **no body** | no — `202` is *queued*, not done |
  | Google | `200` + the patched event | no — confirms the write; `sendUpdates` is fire-and-forget |
  | JMAP | — | no — cannot send iMIP at all (`jmap.md`) |

  Graph, Google and JMAP therefore return `NotReported` honestly rather than claiming a delivery they never observed. The three that cannot report also *own* delivery end to end and surface their own failures into the user's mailbox, so a host loses nothing by their silence — which is precisely why silence must not read as either verdict.

- **When the server will not schedule, the caller must send the iTIP message itself — and not every transport can.** `Capabilities::scheduling_submission` says whether this one can. Read together with `calendar_scheduling` the pair answers the only question that matters to a host holding an invitation: *can this account answer it at all?* Neither means no, and saying so beats storing a `PARTSTAT` nobody will see.
  - The message is a `Draft` carrying a `DraftCalendar { ical, method }`, assembled as an **alternative body part** — a sibling of the text body inside `multipart/alternative`, with `method=` on its `Content-Type` (RFC 6047 §2.4) and no `Content-Disposition`. Not a `DraftAttachment`: an attachment part carries a disposition and cannot express `method=`, and an answer sent as one is filed as `invite.ics` rather than processed.
  - **IMAP/SMTP, Graph and Google are `true`** — all three submit assembled RFC 5322 bytes through `engine-rfc5322`, so they own every `Content-Type` parameter. **JMAP is `false` and refuses the draft**, because it hands the server a `bodyStructure` instead: an `EmailBodyPart`'s `type` is a media type *without* parameters, and RFC 8621 §4.1.3's raw `header:Content-Type` does not rescue it — driven against Stalwart, that shape makes the server emit **two** `Content-Type` fields (ours, then its own generated one), and every variant sends successfully while arriving unprocessable. Pinned in `provider-jmap/tests/live_imip.rs`; a server limitation, but the only JMAP server this repo can drive (`jmap.md`).
- **Which addresses the server schedules as is a read of its own, and it is per server, not per account.** `CalendarWrites::calendar_user_addresses(account) -> CalendarUserAddresses` answers `Known(addresses)`, `Including(addresses)`, `NotEnabled` or `Unknown` (the default). `Known` is the server's whole set, `Including` a part of it (the server schedules for addresses it does not name), so `recognises` reads both and `excludes` rules an address out only on `Known` or `NotEnabled`. RFC 6638 §3.1 has a CalDAV server act only for an `ORGANIZER` or `ATTENDEE` in the principal's address set, and one outside it gets no server-sent message and no `SCHEDULE-STATUS` saying so, so `calendar_scheduling` alone does not say the server will answer for a given address. CalDAV reads the principal's `calendar-user-address-set` (`caldav.md`); JMAP calls `ParticipantIdentity/get` on the calendars account, reading each identity's address the way a participant's is read (`calendarAddress`, or an earlier draft's `sendTo.imip`), and a server without the method is `Unknown`; Graph answers `Including` the mailbox address its sender identity carries (Exchange schedules for its proxy addresses too, unlisted); Google answers `Including` the id of the `primary` calendar, which is the account's address (its aliases are not listed, so nothing rules them out). Only email addresses are kept, bare, in the server's order; `recognises` compares them the way iCalendar addresses are compared. The two Stalwart transports **disagree** for a group member (observed on v0.16.24 and again on v1.0.2): JMAP gives the member a `ParticipantIdentity` for each group's address as well as its own, while the CalDAV principal's address set names its own alone — so the answer is the transport's, and both live suites pin it (`live_calendar_user`).
- **"Can write" and "can refuse a stale write" are different promises, and only the first is universal.** So `Capabilities::calendar_write_guard() -> Option<WriteGuard>` states which an adapter can keep, and a host reads it **before** writing. `WriteGuard::Enforced` (CalDAV) means a write naming a superseded revision is rejected — `If-Match` → `412`, proven live against both harness servers. `WriteGuard::Absent` (JMAP) means it is **not**: a `CalendarEvent` carries no per-object revision at all, and RFC 8620 §5.3's `ifInState` is scoped to the account's whole type state rather than the object, so it would reject a write because an *unrelated* event changed — the wrong instrument, not merely a broken one (Stalwart enforces it — `stateMismatch`, re-verified on v1.0.2 — which is exactly what makes that over-rejection concrete; `jmap.md`). Under `Absent` a stale edit silently wins, so "the write succeeded" does not mean "no concurrent edit was lost", and a host that cares must detect it above the engine. A neutral write API that *looked* like it gave optimistic concurrency everywhere would be the worst outcome available; this is the type that prevents it.
- **A shared store is just another account, so the seam is *discovery* and nothing else.** A credential can often open more than its own mailbox and calendar — a Microsoft 365 shared mailbox and its calendar, a JMAP account shared with the user, an IMAP store another user granted, a colleague's delegated calendar. The engine is already multi-account, so a host onboards such a store under an `AccountId` of its own, binds a provider to it with the same credential, and every sync/store/search path applies unchanged: **no new `SyncScope`, no cursor, no account kind, no SQL migration**. What was missing was the onboarding step — *which stores can I open, and what is in them?* — which is `Provider::list_shared_accounts()` and `resolve_shared_account(address)`, returning `SharedAccount { handle, domains, name, address }` (`engine-provider/src/shared.rs`; the host reaches both through `Engine::list_shared_accounts` / `resolve_shared_account`, which checks the typed address before any request). Neither takes an `&AccountId`: like `connection_info()`, what a credential can reach is a fact about the credential, identical whichever store the provider is bound to. (Named "shared mailbox" until the calendar case arrived; the seam was renamed rather than doubled, so one onboarding flow serves both.)
  - **Which verb answers is a capability, because the answer differs in kind.** `Capabilities::shared_accounts() -> SharedAccounts` is `Enumerable` (the server lists them; `resolve` then matches the list — the trait default does that, ASCII-case-insensitively, so JMAP and IMAP implement `list` alone), `ByAddress` (the server answers only for a named address), or `Unsupported`. A host reads it *before* onboarding: `Enumerable` affords a pick-from-a-list flow, `ByAddress` requires the user to type an address. Not a boolean for exactly that reason.
  - **`domains` says what the store offers, as far as the reporting provider can tell.** `StoreDomains` is a small set over `SearchDomain`, and each provider reports only the domains **it serves**: a JMAP provider, serving mail, calendars and contacts, can report all three; an IMAP provider reports mail; a CalDAV or Graph calendar provider reports calendars; a CardDAV provider reports contacts. A host that wants both domains of a Graph mailbox asks the Graph mail provider and the Graph calendar provider and onboards the store once, under one `AccountId`. It is never empty: a store offering nothing a provider serves is not listed by it.
  - **The list never contains the credential's own store, and `resolve` never returns it.** A host renders the list as "add another account" without filtering, and cannot onboard its own store twice by typing its own address.
  - **Binding is per adapter, under one name.** Each adapter takes back the `SharedAccountId` it handed out: `JmapConfig::with_shared_account`, `ImapAccount::with_shared_account`, `CalDavConfig::with_shared_account`, `CardDavConfig::with_shared_account`, `MailboxPrincipal::shared`. IMAP's is on the connected account rather than its config because an IMAP account is a connection budget (`imap-smtp.md`): the store is opened by the same login, so it must borrow the same pool, not dial a second one. The handle is opaque — a JMAP account id, an IMAP namespace path, a Graph address — and a URL or path detail must not leak into a neutral type. An address is not identity: a Microsoft 365 alias resolves to its target mailbox.
  - **In a bound store, the calendar user is the store's owner, not the credential.** `calendar_user_addresses` on a provider bound to a shared account answers for that store, and a meeting created there is organised as its owner. An answer naming the credential's own addresses would have a host recognise the wrong person's invitations; where the user may read the store but not schedule as its owner, the honest answer names nobody. `CalendarUserAddresses::is_for_store(owner, credential)` states the rule once, and each adapter's live test against a bound store holds its answer to it. Each adapter decides "may schedule as the owner" from what its protocol says: JMAP, whether one of the user's participant identities is the owner's; CalDAV, whether the store's home lists a calendar the user may write; Graph, whether the shared mailbox's default calendar reads `canEdit`. So dave's read-only calendar answers `NotEnabled` over JMAP and CalDAV alike.
  - **A `SharedAccount` carries no rights and no kind.** Rights, because the account-level signal is too coarse — live against Stalwart v1.0.2 a JMAP account sharing one writable and one read-only folder reports `isReadOnly: false` (v0.16 said `false` even when its only mailbox granted `lr`) — so rights live on each folder and each calendar, `Mailbox::access` and `Calendar::access` (`modeling.md`), once the store is bound and synced. Kind, because Graph's `userPurpose` is the only such vocabulary any adapter publishes and a delegated credential cannot read it for any mailbox but its own (`graph.md`).
  - **The survey, per provider** (every adapter, per "Provider-neutral by default"):

    | Adapter | Mechanism | `SharedAccounts` | Domains reported | Binding |
    |---|---|---|---|---|
    | JMAP | the session's `accounts` map, `isPersonal: false` (RFC 8620 §1.6.2); on a JMAP Sharing server, the shares the user subscribed to (RFC 9670). Each claimed domain is then **asked** (`Mailbox/get` / `Calendar/get` / `AddressBook/get`, `ids: []`, one request), because `accountCapabilities` overclaims (STALWART-1) | `Enumerable` when the server serves mail, calendars or contacts and an `accounts` map | mail, calendars, contacts — each where the store answers | every domain the shared account exposes is addressed at it |
    | IMAP | the other-users' and shared namespaces (RFC 2342), one store per owner below each | `Enumerable` when the session has `NAMESPACE` **and** `ACL` — a server without ACLs has no way for one user to share with another | mail | the folder list, every placement and a folder write's top level are scoped to that store; its connections come from the credential's pool |
    | Graph (mail) | none that lists; `/users/{address}` answers or does not | `ByAddress` | mail | `MailboxPrincipal::shared` roots every request at `/users/{address}` |
    | Gmail | delegation is real but needs a service account with domain-wide delegation, never a user token | `Unsupported` | — | — |
    | CalDAV | the user principal's CalendarServer proxy sets, and the principals its `principal-collection-set` lists, each kept only when its home lists a calendar the credential may read (`caldav.md`) | `Enumerable` when discovery knows the user's principal | calendars | discovery asks the store's principal: its home, and its address set as the calendar user |
    | CardDAV | the same two routes as CalDAV, each candidate kept only when its `addressbook-home-set` lists an address book the credential may read (`caldav.md`) | `Enumerable` when discovery knows the user's principal | contacts | discovery asks the store's principal for its address-book home, and fails the connect when it names none |
    | Graph (calendar) | none that lists; `/users/{address}/calendar` answers or does not (`graph.md`) | `ByAddress` | calendars | `MailboxPrincipal::shared` roots every calendar request at `/users/{address}` |
    | Graph (contacts) | none that lists; `/users/{address}/contactFolders/contacts` answers or does not (`graph.md`); the tenant's directory and organisational contacts belong to no mailbox and stay `Unsupported` | `ByAddress` on a personal source | contacts | `MailboxPrincipal::shared` roots the folder list, the delta and every write at `/users/{address}` |
    | Google Calendar | a share arrives in the user's own `calendarList`; another user's store needs domain-wide delegation (`google.md`) | `Unsupported` | — | — |
- Provider errors should classify retryable, authentication, rate-limit, invalid-state, conflict, and permanent failures.
- Provider adapters must expose whether a sync response is a delta or a complete snapshot.
- Provider object ids may not be stable across container moves; adapters expose a stable or immutable id as the `ProviderKey`, plus a version token (ETag, `changeKey`, MODSEQ) for concurrency.
- **One event that cannot be read does not stop its calendar.** All four calendar adapters name it
  (`UnreadableItem`: its key and a reason) and read the rest. The rule for what that means is in one
  place, `ScopeSync::with_unreadable`; an adapter only sorts its entries, with
  `engine_provider::readable`:
  - It is left as the store has it: not stored, not deleted, present in a snapshot. One the same
    delta removes is removed.
  - A series is one entry. When its master, its re-read or one edited occurrence cannot be read, the
    series is not stored, since a series without that part is drawn on the wrong days. CalDAV is
    the exception for one case: an edited occurrence whose `RECURRENCE-ID` does not parse is left
    out and the series is stored without it.
  - `EventSyncReport::unreadable` carries it to the host. The reason holds no value of the event
    (`UnreadableItem::new` takes out what an error quotes). The key can hold an address, so a host
    logs the count and the reasons.
  - **The cursor moves on.** Kept back, it would fetch the same page, or the whole calendar on a
    first sync, on every pass for as long as the event exists. The event comes again when it changes
    on the server, and when the scope is read afresh.
  - **So a change that lets an adapter read what it could not must ask for that re-read**, in the
    same change: raise `engine_store::NORMALIZER_VERSION` (`store-and-sync.md`), or the mark an
    adapter keeps in its own cursor where it has one that reaches every event scope (Graph's
    `cal_cursor::READING`, Google's `cal_fetch::CURSOR_VERSION`), which re-reads only its calendars.
    CalDAV's epoch does not do: a calendar whose collection tag has not moved is skipped before its
    cursor is read. Without it the skipped events stay missing.
  - An entry without a usable key, an answer that is no listing and a request that fails still fail
    the pass, and the cursor stays.

  The type and the rule are not about events: an adapter of another kind of object uses them by
  calling `with_unreadable` and giving its report the field. Contacts do not yet. The account mail
  feed keeps its own list (`FeedChanges::unreadable`, below), because it means something else there:
  a mail sync fails on such a message and keeps its cursor.
- Sync cursors are provider-specific (state strings, MODSEQ, sync-tokens, history ids, delta tokens); calendar sync may be inherently time-windowed (a date-bounded view). Such an adapter advertises `Capabilities::windowed_events` and takes the window from the engine (the `window` of `CalendarSync::sync_events`, which a transport fetching whole ignores), which records the window each cursor was opened over and reopens it over a wider one when a host reaches past it (`store-and-sync.md` → "The fetch window is the store's too"). Graph and Google are windowed; CalDAV and JMAP fetch a calendar whole.
- Providers that support push or idle signals emit wake hints; the engine still performs pull sync to fetch changes. This is a **provider-neutral** capability: the `idle` capability flag advertises it, and a `Watch` session (`engine-provider`) yields a `WatchEvent` stream (`Changed` | `KeepAlive`) for one scope. A watch event carries **no data** and is never a source of truth — it means only "run the scope's normal sync," which is the authoritative, idempotent reconciliation. So a missed/coalesced/spurious notification cannot corrupt the store; push only lowers the *latency* of seeing a change, and a poll-only host is fully correct. (**Implemented** for IMAP `IDLE` — `imap-smtp.md` — and for **JMAP EventSource** (`StateChange`, RFC 8620 §7.3) via `JmapWatcher` — `jmap.md`; a Graph webhook is a later slice over the same `Watch` contract.)

## One account, explicit endings (`Account`)

`engine_provider::Account` is the contract every kind of host moves to: a sync host that keeps a
store, a direct host that asks the server for each page, and a transfer host that reads one
account and imports into another. It stands beside `Provider`, which `engine-sync` drives: it reads
an adapter's mail through the feed where the `Provider` offers one (`Provider::mail_feed`, below).
It is provider-layer API, usable without a store, so `engine-api`, the store-backed facade of a
sync host, does not re-export it: a direct or transfer host depends on `engine-provider` and its
adapters (`engine-api.md`).
Each capability family is one accessor answering `Option`, and a present family may still refuse
one request or guarantee with a typed answer.

- **A pass ends explicitly.** `MailFeed::pass` yields changes, checkpoints and one terminal
  `PassOutcome`: `Exhausted { from, to }` (a delta with every change of the interval), `Complete`
  (a snapshot), `CutShort` (a delta that stopped early), `Progress` (the feed cannot tell) or
  `Listed` (a listing that cannot prove it is whole). A bare end of the stream is
  `PassFailure::Interrupted`, whatever it delivered. An adapter emits `Exhausted` only where it
  knows the server's changes ran out, including a server that ends a paged walk where the walk
  began (`jmap.md`, "The JMAP `Account`").
- **Only a finished pass may be decided from.** Absence proves something (a write that did not
  land, a message that is gone) only when the pass reached its end. `Collected::read` drives a pass
  and answers `Finished` or `Unfinished`, two types that share nothing, so a match arm cannot hand
  an unfinished pass to a function that takes a `Finished`; the compile-fail examples in
  `collected.rs` pin it. `Finished::covers` says whether the pass reports a message of that date in
  that folder at all: a delta the server could not calculate becomes a snapshot of the window, and
  a message from before the window is then missing from it whether it exists or not.
- **What a feed's ends prove is its `FeedGuarantee`**, and a level a reader does not know proves
  nothing (the enum is `#[non_exhaustive]`; ask `proves_absence`, or compare with the level needed).
  - `EndsExplicitly`: `Exhausted` and `Complete` mean what they say.
  - `ProgressOnly`: the adapter cannot tell a whole delta from one that stopped early. Its snapshots
    still say when they are whole.
  - `MayLag`: the adapter knows where the server's answer ended, and the server documents that an
    answer may lag behind what it has accepted. Such a feed is good enough to copy from: what it
    reports is true and a later pass reports what was late. A delta that may also have been cut
    ends as `Progress`: what was cut is in no later pass, and takes a new listing. The feed never
    judges whether a write landed, so neither kind of end makes a `Finished`: an exhausted delta
    stops as `Stopped::MayLag`, and a complete snapshot reads as `Stopped::Listed`, whose keys are
    no present set. `GraphAccount` says so (`graph.md`, "The Graph `Account`").
- **A pass is read whole or step by step.** `Collected` holds it all. `PagedPass` hands on each item
  as it arrives, for a host that records page by page and must not hold a first sync in memory. It
  ends in `FinishedPages` or `UnfinishedPages`, by the same rule, and only a `FinishedPages` permits
  a deletion for being absent. It holds no changes, because they were handed on before it.
  - Both refuse an answer for another scope, baseline or window than asked, with a permanent
    failure. An adapter's `Complete` names the `MailboxWindows` it was given, unchanged: a present
    set of a narrower window would have the older mail deleted.
  - A `PagedPass` that failed stays failed: every further call returns that failure.
- **A feed states its scopes without asking the server.** `MailFeed::scopes` is synchronous, and a
  pass over a scope it does not list is refused, so the scopes are fixed when the feed is made:
  - A protocol with one state for the account's mail (JMAP, Gmail) lists that one scope, and
    `scope_for` answers it for every folder.
  - A protocol that syncs mail per folder (IMAP, Graph) is bound to its folders. The feed of a
    `Provider` bound to one folder lists that folder's scope alone, which is the provider's
    `email_scope`. The feed of a whole account is made with the folder list its host last read, and
    lists one scope for each, in that order. `scope_for` answers `None` for any other folder: a
    folder that appears later takes a new feed, and one that is gone fails its own pass, with the
    server's answer.
  - A feed never lists a scope it has not been given, nor accepts one it does not list.
- **`Provider::mail_feed` is the switch, per adapter, of how its mail is synced.** `Some` means that
  the sync layer reads this adapter's mail through the feed; `None`, the default, that it reads
  `stream_email`. `JmapProvider` and `ImapProvider` answer `Some` (`jmap.md`, "The JMAP `Account`";
  `imap-smtp.md`, "The feed of a folder"). An adapter that has a feed and is not to be synced
  through it offers the feed by its `Account` alone, as Graph's does.
  - The feed offers the provider's `email_scope` at `RAW_STATE_FEED`: its cursors are the ones
    `stream_email` takes and returns, so an account goes from one to the other and back without a
    new sync, and `stream_email` stays implemented beside it.
  - A feed stores a cursor inside a delta, so `stream_email` must be able to resume there and still
    end whole: its end lets the store settle a change whose answer was lost. JMAP's walks once more
    for that where the server is behind (`jmap.md`). An engine whose `stream_email` does not, an
    older release a host went back to, takes the resumed walk's end for whole. On a server that
    fixes that end when the walk begins (STALWART-20 in `spec-deviations.md`), it can show a change
    the server made after that as not made, until its next pass.
  - `engine-sync` reads only a feed whose guarantee proves absence, and any other adapter's stream:
    a pass that never proves its end would never remove a message the server dropped, nor settle a
    change whose answer was lost (`store-and-sync.md`, "A pass over a feed").
  - `widen_email` stays the way to widen, whichever way the delta is read.
  - A wrapper that forwards `Provider` by hand forwards `mail_feed` too, or its mail stays on
    `stream_email`, without a word.
- **A total is for a progress display** (`FeedChanges::total`): how many messages the pass expects,
  where the adapter knows. It rides on each item, says nothing about the end, and an item that holds
  only a total holds no change (`FeedChanges::is_empty`).
- **A pass that fails late keeps its progress.** `Collected::read` fails with a `ReadFailure`: the
  failure, and beside it what had arrived up to the last checkpoint, to record and resume from.
- **A large pass is read for what the host keeps of it.** `Collected::read` holds every message:
  500,000 with ordinary envelopes took 2.2 GiB at the peak. `Collected::read_reduced` maps each
  message as it arrives and holds only the result (0.1 to 0.2 GiB for a size and a date, or two
  ids), netted by the message's id, with the same `Finished` and `Unfinished`. It is a map and not
  a running total, because a message listed and then destroyed in one pass is taken back out of the
  result, which nothing could do to a total. `Finished::into_changes` and
  `Unfinished::into_seen` hand the result over by value.
- **What an unfinished pass saw is recorded before resuming.** Its `resume` checkpoint lies behind
  every change in `Seen`, a destroy it names included, and the resumed pass does not repeat them.
  `NetChanges` nets a pass's items, so a message created and then destroyed within one is only
  destroyed.
- **A message that cannot be read is named, never dropped and never the pass's failure**
  (`FeedChanges::unreadable`, `Seen::unreadable`): the server holds it, so a host keeps what it has
  of it and records that it is missing or out of date. No later pass names it unless it changes
  again. One the server holds and gives no content for is named apart, in `FeedChanges::withheld`
  (`Seen::withheld`): there the fault is the server's, and a host treats the message the same way,
  but a sync goes on past it where it fails on an unreadable one (`store-and-sync.md`).
  `Finished::covers` answers `false` for a pass that names either, because the message a host looks for
  may be that one. A list page names its own (`ListPage::unreadable`). A bridged feed never names
  one: its `Provider` fails, or passes over it in silence (IMAP's `stream_email`, `imap-smtp.md`).
- **`Stopped::Listed` says whether destroys were lost.** The feed listed the scope instead of its
  changes, without proof that the listing is whole. A host records what it saw and resumes, and
  deletes nothing for being absent. The outcome carries what the listing followed
  (`ListedAfter`):
  - `NoCheckpoint`, a first sync. A host whose copy of the scope was empty when the listing began
    lost nothing, except from a Graph feed, its own or bridged, that could not list its window
    whole: that one may have missed messages, and the outcome does not say so (`graph.md`). A host
    that dropped its checkpoint and kept its messages (to widen a window) is in the next case, and
    only the host knows so.
  - `LostCheckpoint`: the feed was given a checkpoint and could not continue from it. What the
    server destroyed between that checkpoint and the start of the listing is in no pass, so the
    copy can hold messages the server no longer has, and nothing may rest on their presence. What
    is destroyed after the listing began comes by the next deltas.

  The listing begins where its adapter took the new position: for the Gmail API the `historyId`
  read when the backfill restarted, some passes before the one that says `Listed`; for Graph the
  start of the pass itself; for IMAP the `UIDNEXT` and `HIGHESTMODSEQ` read when the interrupted
  backfill began. The doubt lasts until a `Finished` covers everything. A bridged Gmail API feed
  never yields one: it takes an adapter with an `Account` of its own. Nor does any Graph feed, whose
  answers may lag, so a host that must be sure asks for each message it doubts. An IMAP feed yields
  one on its next pass, with QRESYNC or without.
- **A checkpoint is bound to its scope and feed version.** `FeedScope` holds the stored `SyncScope`
  and, beside it and never inside it, the version of the feed that wrote the cursor; a checkpoint
  of another scope or version is refused before any I/O (`refuse_mismatch`). The stored key stays
  byte-identical, so no account is fetched again: `bridge_tests.rs` reads every recorded scope and
  cursor (`store-sqlite/tests/fixtures/README.md`) through these types.
- **A write answers with evidence.** `WriteEvidence` is `Applied`, `Unapplied` (with why:
  `NotApplied`), `Unknown` or, for a batch, `Partial` with an answer per item. The host decides
  recovery, and never replays what `forbids_replay`. The error beside `Unapplied` keeps every fact
  the adapter gave it, a send's `ProviderError::refused_the_message` included; the contract has no
  accessor for submission, which stays `Provider::submit_email`. The evidence rests on the rule
  below ("A write is refused only where the answer says so"), not on the error's class. An adapter
  that sends a batch item by item collects it in `BatchEvidence`, which ends it at a failure that
  reaches every later item (`ProviderError::ends_batch`) and answers those as never sent.
- **A guard is the state of the read that justified the write** (`unless_changed_since`). It
  refuses a write decided on a stale read; it is not a lock, since a server may compare the state
  when a call starts and store later. An adapter whose server cannot guard answers
  `NotApplied::Unsupported` and applies nothing.
- **A list is the server's** (`MailQueries`): a page of one mailbox, a row per message or per
  conversation, for a host that keeps no copy. A conversation carries its messages from every
  mailbox, and the page the account's mailboxes as id and role, so a host can tell a copy in Sent
  or Trash. It is a read for drawing: rows are not whole messages, and no pass starts from its
  state. The mailboxes are read anew with every page, so a role changed elsewhere is never shown
  from memory: on JMAP that is one call in the page's own request, and an account with more
  mailboxes than one `Mailbox/get` takes pays the requests of a mailbox sync on every page.
  A page starts at a position or after a row (`ListFrom`). A host that continues a list uses the
  row, which mail arriving or leaving above does not shift; when the row itself is gone the page is
  the list's first and says so (`ListPage::from_top`), and the host replaces what it holds.
  Sorting, filtering and text search over the same accessor are designed in
  `docs/design/query-and-engine-direct.md`. Bridged adapters have none.

**`Bridged` serves any `Provider` as an `Account` until its adapter has one**, claiming only what
the old stream proves. A delta that ends after its first page looks the same whether the second
was never delivered or never existed, so a bridged delta is `Progress` at best, and never yields a
`Finished`. A chunk marked cut short is `CutShort`, and a reconcile's final chunk is `Complete`
unless the adapter marked it `with_unproven`: a reconcile that may lack a message or change the
server had accepted before it began is `Listed`, and its keys are no present set to delete by. The
mark on an additive chunk ends a pass as `Listed` too: the rest of a listing an earlier pass began
(IMAP), a listing that could not read its scope whole, or a delta the server's cap may have cut
(Graph, both). The last chunk of those two is marked cut
short as well, but `Listed` wins, so the outcome does not tell a host that messages were missed.

| Adapter | `Account` | A delta's end | A snapshot's end | A guarded edit |
|---|---|---|---|---|
| JMAP | `JmapAccount` | `Exhausted`, or `CutShort` past the first page | `Complete` | `ifInState` |
| IMAP | bridged; the feed of one folder is `ImapProvider::folder_feed` | `Progress`; the folder feed `Exhausted`, with QRESYNC. Without it every pass is a snapshot | `Complete`: everything below the `UIDNEXT` read in the pass, with its flags (`imap-smtp.md`, "What proves a pass whole"). `Listed` for a backfill that was interrupted and resumed, which saw only the rest of the keys, and for a pass whose keys do not number the folder | refused as unsupported |
| Google over IMAP | bridged | `Progress` | `Complete`: every message in the window, or, where a count fell, the arrivals and changed states up to the pass's start and then the keys | refused as unsupported |
| Google API | bridged | `Progress` | `Listed`: the reconcile lists keys and reads no history (`google.md`) | refused as unsupported |
| Graph | `GraphAccount`, the feed alone | `Exhausted` at a new link, `Progress` where the round may have been cut, a retryable failure without a link; none finishes a pass (`MayLag`) | `Listed`: the answer can be behind (`graph.md`) | no writes; bridged, refused as unsupported |

## Import

Importing stores an object that already exists in a target, as it was: the bytes it has, the
state it carries (keywords, mailboxes, arrival time), and no scheduling message to anyone. It is
not a sync write. A sync write is a user's change, made through the outbox; it may re-assemble
the object (a draft gets a fresh `Date:`) and it schedules meetings. Any host that stores an
existing object uses import: a migration moving a mailbox between providers, a webmail storing
an uploaded `.eml` in a folder, an app importing a file. It lives behind the `import` feature in
traits of its own (`engine_provider::import`), so the sync `Provider` contract is unchanged by
it. An adapter that can import implements the trait; there is no capability flag.

- **Mail: `MailImporter`.** `import_messages` takes a batch of `MessageImport` (raw bytes,
  mailboxes, and a `MessageMetadata`) and answers each message in order. An answer is `Ok`
  (stored, or already there, with the metadata the target kept, so a target that keeps less says
  so per field), `requires_confirmation` (sent, unanswered: it may be stored), or any other error
  (not stored; `item_unavailable` when the target will never take that message).
  `import_cursor` reads the target's cursor for a mailbox before a batch's first write, so a host
  that crashed mid-batch finds what was stored through the target's own `stream_email` delta.
  `mail_import_limits` is what the target states (largest message, mailboxes per message);
  `MailImportLimits::check` is the one rule every adapter refuses an over-limit message by.
- **A guarded import: `MailImporter::import_guarded`** (`guards_imports` says whether the target
  has one; the default stores nothing). It stores only while the account's mail is where the
  checkpoint of the read by which the host knows the batch is not there has it, and hands back the
  checkpoint that guards the next batch; one of another account is refused before anything is
  sent. It exists for an import whose answer was lost: the request may still reach the target
  after the host has read the account and sent the batch again, and the changed state then refuses
  it. A message refused for that answers `Conflict` and was not stored. `next: None` means an
  outcome is open, the account moved, or the guard was another account's (nothing was sent, and
  each answer is `Permanent`), so the host reads a finished pass of this account first. It is not
  a lock: a target may compare the state when a request starts and store later.
- **The metadata is the one every write that stores a message uses**
  (`engine_core::mail::MessageMetadata`, above under drafts and Sent copies), and
  `Message::metadata` maps a message read at a source onto it. The import types are
  `#[non_exhaustive]`, built through constructors and `with_*` methods, so a new field breaks no
  caller.
- **How a host reaches it: `Provider::mail_importer`.** It answers the adapter as a
  `&dyn MailImporter`, or `None` where the adapter cannot import (the default), so a host holding
  a `Box<dyn Provider>` imports without knowing the concrete adapter, and the answer and the
  means to act on it are one value. This is how a capability is reached from here on: an
  accessor on `Provider` that defaults to `None`, delegated by the `Box<dyn Provider>` impl.
  `Box<dyn MailImporter>` and `Arc<dyn MailImporter>` are importers too, for code generic over
  `I: MailImporter`.
- **Which of a folder's messages is the newest one stored: `MailImporter::creation_mark(&key)`.**
  A pure, defaulted method (`None`) giving a `CreationMark`: opaque, comparable only within one
  epoch (one folder under one validity of its ids; across epochs `partial_cmp` is `None`, so no
  order is read out of keys that have none between them). A host compares the marks of identical
  messages to link a write in flight to the newest copy, not the owner's older one. It is about
  the key, not the dates (an import keeps the source's `received_at`). IMAP reads it from the key
  (`imap:v<validity>:u<uid>@<folder>`: UIDs only grow within one `UIDVALIDITY`, RFC 9051
  §2.3.1.1; proven live on Stalwart and both Dovecot servers with received dates reversed,
  `live_imap_creation_mark.rs`). JMAP answers `None`: ids are opaque, and no sort `Email/query`
  offers is creation (`receivedAt` is the carried date). Graph and Gmail do not import, so have
  no importer to ask; a Graph `createdDateTime` is not read until a target needs it. A host
  that needs an order on a target that answers `None` has none to use, and must not mark the
  message to make one: an import stores the bytes as they were.
- **Who implements it:** IMAP (`APPEND`, `imap-smtp.md` → "Import") and JMAP (`Email/import`,
  `jmap.md` → "Import"); Graph and Gmail are sources only. Rules and the reply import through a
  sibling, `RulesImporter` (below, "Importing rules and the reply").
- **What every importer must do is checked once**: `engine_provider::import::conformance` (the
  `import-conformance` feature, for live suites) imports a dated message with keywords and an
  undated control, and reads both back through the sync seam: bytes, the mailbox asked for, a
  message stored now rather than already there, the arrival time as sent (and the control's
  within a day of the clock running the check), the receipt saying exactly which keywords were
  stored, and a delta from the import cursor listing exactly the imports. Its own offline test
  shows each claim fail, by name, against a target that breaks it. Each adapter's live suite runs it against its servers and adds only what is its
  own. An adapter that imports runs it; a claim every importer makes belongs there, not in one
  suite.
- **Events: `CalendarImporter`** (`docs/design/calendar-and-contact-import.md`). `import_events`
  takes a batch of `EventImport` (one event's raw iCalendar, overrides included, and its
  calendar) and answers each in order, as mail does. Two things differ, and the data decides both:
  an event is matched by its `UID`, so one its calendar already holds is answered
  `ImportedEvent::existing` and never stored twice; and an event's state is inside its document,
  so there is no `kept` until a target that keeps less of it (Graph, Google) is built. An import
  **tells nobody**: that is the contract, not an option, and each adapter says how it keeps it.
  `calendar_import_limits` and `import_cursor` are per calendar, because CalDAV states both per
  collection. Reached through `Provider::calendar_importer`, which an adapter answers only where
  it can keep the import silent. CalDAV implements it, offered where the server advertises
  `calendar-auto-schedule` or has nothing to schedule with (no scheduling inbox or outbox;
  `caldav.md` → "Import"). The item is UTF-8 text, as `RawIcal` is.
- **Cards: `ContactImporter`**, the calendar half's shape for the same reasons. What a card
  adds is its vCard version: `ContactImportLimits` names the versions a book takes
  (`engine_core::contact::VcardVersion`), and `check` refuses a card in another rather than
  converting it: a host converts with `engine_vcard::parse` and `engine_vcard::write`, and a card
  read from a source with no vCard (Graph, Google People) is written by `engine_vcard::write` in a
  version the book takes (`contacts.md` → "vCard"). Reached through
  `Provider::contact_importer`. CardDAV implements it (`contacts.md` → "CardDAV").
- **Bringing an imported object up to date: `replace_events` and `replace_contacts`** on the same two
  traits. Each stores the source's changed object whole over the copy, only while the copy is at
  the version the host last saw (`last_seen`), and tells nobody. `ReplaceOutcome` is what the
  target said: `Replaced` with the new revisions (empty where it named none: read the copy),
  `Changed`, `Gone`, or `WouldNotify` (the target itself tells the copy's parties of changes, so
  storing over it would send them a message); only `Replaced` wrote anything. A lost answer is
  `requires_confirmation`, never sent again: the host reads the copy to decide. Any other error
  wrote nothing. The host pairs an object with the copy that has its `UID`: SabreDAV and
  Nextcloud store another one without complaint. Where the copy is read first (an event, on a
  server that schedules), another `UID` there is a `Conflict`, unwritten. CalDAV and CardDAV implement both; the default refuses. Mail has none: a
  message's bytes do not change, and its keywords and mailboxes have sync verbs.
- **Creating a container is not import.** `CalendarCollections::create_calendar` (outside the
  `import` feature, reached through `Provider::calendar_collections`) makes a new calendar from a
  name, a description and a colour, and answers it as the target holds it, which is the receipt of
  what was kept. A sync host creating a calendar for its user and a transfer host creating one to
  import into are the same act, as mail import shares `MailboxWrites::edit_mailbox`. A time zone
  joins `NewCalendar` with an event-to-iCalendar writer that builds `VTIMEZONE` from tzdb (not
  yet in the engine). `AddressBookCollections::create_address_book` (through
  `Provider::address_book_collections`) does the same for address books.
- **When the target's own state refuses, the reason is named, once for every adapter and every
  kind of object.** `ProviderError::refused_by_target(TargetRefusal)` (`engine-provider`,
  `error.rs`) is `FailureClass::InvalidState`: not retryable as it stands, and with no wait,
  because waiting changes nothing; the host changes the state, then sends again.
  `ProviderError::target_refusal()` reads the reason back, and the detail is the engine's own
  words, never the server's. A rate limit is never one of these: an upload quota that clears
  by the hour is `RateLimited`, with its wait.

  | Reason | Meaning | What clears it |
  |---|---|---|
  | `StorageFull` | The account's storage is full. | Freeing space, or a larger quota. |
  | `NoSuchContainer` | The container the object names (mailbox, calendar, address book) does not exist. | Creating it, or naming one that does. |
  | `ReadOnlyContainer` | The credential may not write into the container (read-only or shared). | Granting the right, or another container. |
  | `NameRefused` | The target will not make a folder of that name: its transport cannot carry it (refused before anything is sent, `ProviderError::refused_name`, which `From<MailboxNameError>` uses) or the server refused it. | Another name. |

  Each adapter's mapping, one line per adapter:

  | Adapter | `StorageFull` | `NoSuchContainer` | `ReadOnlyContainer` |
  |---|---|---|---|
  | IMAP (any `NO`, `error.rs`) | `NO [OVERQUOTA]` (RFC 9208) | `NO [TRYCREATE]` (RFC 3501), `NO [NONEXISTENT]` (RFC 5530) | `NO [NOPERM]` (RFC 5530) |
  | JMAP (`Email/import`, `import/wire.rs`) | `overQuota`, as a `SetError` or a method error (RFC 8621 §4.8) | `invalidProperties` naming only `mailboxIds`; a mailbox the import cursor cannot find | `forbidden` |
  | CalDAV, CardDAV (a write's answer, `write_refusal.rs`) | `507`; `DAV:quota-not-exceeded` (RFC 4331) | `404`; a `409` naming no precondition (RFC 4918 §9.7.1: Stalwart's missing calendar) | `403` naming `DAV:need-privileges` (SabreDAV); a plain `403` (Stalwart's read-only share, Nextcloud's birthday calendar, observed) |

  `NameRefused` comes from a folder create or rename, not an import. Where the server's answer
  can be told from any other refusal, it maps; where it cannot, the refusal stays what it was:

  | Adapter | Maps to `NameRefused` | Stays as it was |
  |---|---|---|
  | IMAP (`CREATE`, `RENAME`) | `NO [CANNOT]` (RFC 5530; Dovecot, a name too long or malformed); the adapter's own refusals before sending (empty, the delimiter, a top-level `INBOX`) | a bare `NO` (Stalwart answers one to a name too long or too deep, and equally to a permission or a quota, so there a refused name cannot be told from any other refusal), `[LIMIT]`, `[CONTACTADMIN]` |
  | JMAP (`Mailbox/set`) | `invalidProperties` naming exactly `["name"]` (Stalwart, over its length limit) | any other `invalidProperties` (a parent, a role) |
  | Gmail (`labels.create`, `labels.patch`) | `400 invalidArgument` (over 225 characters, or a system label's name); the adapter's own refusals before sending (empty, `/`) | everything else |
  | Graph (`POST childFolders`, `PATCH` of the name) | `400 ErrorFolderSavePropertyError` on a request carrying only `displayName` (names of 262 and 1,006 characters) | the same code on any other request, every other folder write error, by status |

  The mapped answers are proven live: `live_mailbox_name_refusal.rs` (IMAP: Dovecot maps, Stalwart
  does not), and `live_mailbox_writes.rs` for JMAP and Gmail, and for Graph the owner-run
  `live_folder_name_refusal.rs` (2026-12-03, `graph.md`). Like the other reasons, a mapped
  error keeps the server's own error as its `source` where the adapter had one, and its detail
  is the engine's words; the `source` chain is still the server's text (an open follow-up).
- **Every other situation an import meets has one class too**, the same on every adapter:

  | Situation | Answer |
  |---|---|
  | Stored, or already there | `Ok`; `already_there` for a link (JMAP `alreadyExists`), with the key |
  | Over a limit the target states, or the message refused as such (too large, too many mailboxes or keywords, not a message) | `item_unavailable` (`Permanent`) |
  | The target's own state (above) | `refused_by_target`, `InvalidState` |
  | Throttled, an upload quota included | `RateLimited`, with the server's wait |
  | A refused credential | `Authentication` |
  | No credential could be had (the source failed, or the credential may not go there) | the source's class, and `is_credential_failure` |
  | Sent, and the answer lost | `requires_confirmation`: find it from the import cursor before sending again |
  | Not sent, because an earlier failure ended the batch | `import::not_sent(ending)`: a throttle (with its wait) or a refused credential carries over, and an ending where no credential could be had carries over whole (its class, its wait, `is_credential_failure`), so a credential that may never go there stays `Permanent`; anything else is `Retryable` |
  | A transient fault | `Retryable` |

  A throttle, a refused credential, or no credential at all ends the batch on every adapter,
  since it reaches every message after it; a refusal of one message never does. The rule is one
  function, `ProviderError::ends_batch`, so a source that is down or hung is asked once per batch,
  not once per message at a deadline each.

## Out-of-office (`Vacation`)

An account's automatic reply is a setting, not a message: every host kind writes it directly,
guarded by the version it read, never through the outbox, and the store keeps no copy
(`docs/design/filters-and-out-of-office.md`, decision 1). The model is
`engine_core::vacation` (`modeling.md`); the capability is `engine_provider::Vacation`, reached
through `Provider::vacation()`, which answers `Some` only for an account that has a reply the
adapter can reach.

- **`read_vacation`** answers the reply with its `version`. **`set_vacation(precondition, new)`**
  writes every modelled part of `new`, a part left out cleared, under a precondition the caller
  spells out: `VacationPrecondition::IfUnchanged(&read)` is guarded by the read reply's version
  where `vacation_write_guard()` is `Enforced`, and refused before sending if that reply carries
  none (`Permanent`), so a guard is never quietly dropped; `Unconditional` is a deliberate
  overwrite. A stale read is a `Conflict`; a lost answer is `requires_confirmation` (read before
  writing again).
- **A part the account cannot hold is refused, never dropped.** `vocabulary(account)` (async,
  per account, as `mail_import_limits` is) states what the account holds: its `WindowSupport`
  (none, either end, both ends), a subject, its `ReplyBodies` (one, or text and HTML), the
  audiences, an outside reply. `VacationVocabulary::lost_parts` is the one rule for what a reply
  would lose, and `refuse_unheld_vacation` is how every adapter refuses, before sending, a lost
  part or a window that ends at or before its start: `item_unavailable`, naming the parts and
  never their words, so a host tells "change the reply" from "may have landed". A reply limited to
  contacts written as one to everyone would answer every stranger.
- **The receipt says what the write did to the account's rules** (`RulesEffect`). On a JMAP
  server that runs the reply as a Sieve script of its own, turning it on switches the user's own
  filter script off, silently, and turning it off leaves it off (observed on Stalwart); the
  adapter observes both and reports `Deactivated`, then `StillDeactivated`, so a host can offer to
  switch the rules back on. The engine never does it for them. `Unknown` is an adapter that cannot
  see the rules, or could not show that nothing else changed between its listings.

| Adapter | Reply | Guard | Vocabulary | Rules effect |
|---|---|---|---|---|
| JMAP (`VacationResponse`, RFC 8621 §8) | **Implemented** (`jmap.md` → "Out-of-office") | `Enforced` (`ifInState`) | either end, subject, text and HTML; everyone; one reply | observed through JMAP Sieve, else `Unknown` |
| IMAP + ManageSieve | **Implemented** (`imap-smtp.md` → "Rules and the reply over ManageSieve"): Roundcube's reply rule in the rules' script | `Absent`, with a stale read refused in the write's session | either end where `date` and `relational` are listed, subject, text and HTML (`vacation :mime`); everyone; one reply | `Untouched`: one script holds both |
| Graph (`automaticRepliesSetting`) | **Implemented** (`graph.md` → "Mail rules and the out-of-office reply"): read canonically, the zoned schedule as instants; written with a `PATCH` of `mailboxSettings`, applied by Graph after it answers, so the receipt names no version | `Absent` (no ETag), with a stale read refused after reading again | both ends, no subject, one (HTML) body; organization, organization and contacts; outside reply | `Untouched` |
| Gmail (`VacationSettings`) | **Implemented** (`google.md` → "Filters and the vacation reply"): written with a `PUT` of the whole setting, the window rounded to the millisecond and never wider | `Absent` (no ETag), with a stale read refused after reading again | either end, subject (a prefix), one body (Gmail drops the text where HTML is set); contacts, and on a Workspace account organization and contacts in organization | `Untouched` |
| CalDAV / CardDAV | n/a | | | |

On a JMAP server that runs the reply as a script of its own, the JMAP adapter keeps the user's
rules running: while a script of the user's runs, the reply runs through its `include` of the
reply's script, and the receipt is `Untouched` (`jmap.md` → "Out-of-office"). `Deactivated` and
`StillDeactivated` remain for what another client does with the server's own flag.

## Mail rules (`MailRules`)

An account's rules are a setting too, written whole and directly, guarded by the version read
(decision 1). The model is `engine_core::rules` (`modeling.md`); the capability is
`engine_provider::MailRules`, reached through `Provider::mail_rules()`.

- **`read_rules`** answers the `RuleSet`: the rules in order, the `RuleSetVersion`, and the
  provider's own form (`RawRules`). **`replace_rules(base, rules)`** writes the whole set, built on
  `base`: its version guards the write where `rules_write_guard()` is `Enforced` (a `base` without
  one is refused before sending, `guard_version`), and its raw form supplies every rule the caller
  did not change, byte for byte.
- **What the account cannot hold is decided first**, by `plan_rules` in edit mode against
  `rule_vocabulary(account)`, and the `RulesReceipt` carries each rule's `RuleOutcome`; adapters
  add only what the server alone refuses: a script over its size limit or one it calls invalid
  (`item_unavailable`), an account with no room for it (`refused_by_target(StorageFull)`). A stale
  base is a `Conflict`; a lost answer is `requires_confirmation`. A transport that stores rules
  one by one (Graph, Gmail) goes on past a rule the server refuses, but not past a throttle, a
  refused credential or no credential at all, which reach every later rule as they reach every
  later message of an import (`ProviderError::ends_batch`, kept by `RuleWriteEnding`): each rule
  after it is answered unsent, with that class. It lists each rule not written in the
  receipt's `failures` (`RuleWriteFailure`: which rule, its class, whether it may have landed, and
  whether no credential could be had for it, `credential_failure`, and a throttle's wait,
  `retry_after`);
  one that stores the set at once fails whole. A rule listed there says so on its outcome too
  (`LossReason::NotWritten`). What a target holds part by part but not together is a `RuleLimit`
  of its vocabulary, so the plan, not the writer, decides it.
- **An edit that is not kept does not apply.** On a transport that stores rules one by one
  (Graph, Gmail), a rule not kept, by the plan or because its write failed, leaves the rule it was
  read as where it is, and the receipt names it (`RulesReceipt::left_as_read`): one answer,
  `RuleListing::left_as_read`. The Sieve targets still leave such a rule out of the script they
  write; the same treatment there is a follow-up.
- **A write never switches stored rules on or off** (`RuleSet::activation`, `RulesStored`), and
  says on the receipt whether the rules it wrote run (`RulesReceipt::activation`) and what it did
  to a running reply (`ReplyEffect`).
- **A rule names a folder in one way per account, decided here**: `RuleMailbox::for_folder(folder,
  folders, vocabulary)` answers how a rule files into one of the account's listed folders (by role
  where it alone has the role and the account files by role, else by id, else by path where the
  vocabulary says the folder ids are paths, `RuleVocabulary::with_folder_ids_as_paths`), or `None`
  (a virtual collection among others); `RuleMailbox::folder_in` answers which listed folder a read
  rule names. Each adapter's writer and reader round-trip what it
  answers (`rules_folder_tests.rs` in each). No path is made up where the ids are not paths.
- **Rule values are content**: names, addresses, folders, test values. Errors and `Debug` carry
  kinds, positions and counts only.

| Adapter | Rules | Guard | Vocabulary |
|---|---|---|---|
| JMAP (Sieve, RFC 9661) | **Implemented** (`jmap.md` → "Mail rules") | `Enforced` (`ifInState` on `SieveScript`) | the dialect's, from the account's `sieveExtensions` and `maxNumberRedirects` |
| IMAP + ManageSieve | **Implemented** (`imap-smtp.md` → "Rules and the reply over ManageSieve"): the same dialect, one script with the reply | `Absent`; a stale read (a SHA-256 of the script list and the script) is refused in the write's own session | the dialect's, from the `SIEVE` and `MAXREDIRECTS` the server lists once signed in |
| Graph (`messageRule`) | **Implemented** (`graph.md` → "Mail rules and the out-of-office reply"): read typed or native per predicate; written rule by rule by position, a change that drops a part as a new rule in its place, each failure in the receipt's `failures` and on the rule's outcome | `Absent`: no `@odata.etag` and a stale `If-Match` ignored (observed); a stale read (a SHA-256 of the listing) is refused after reading again, though the listing can lag a write | fixed (`provider-graph`'s `rules::vocabulary`), with `RuleLimit`s |
| Gmail (filters) | **Implemented** (`google.md` → "Filters and the vacation reply"): criteria read typed (a word match of Gmail's own, `TextOp::Words`) from a small search subset or kept whole; written filter by filter, a change as a new filter before the old is deleted, a filter Gmail already holds kept rather than sent again, a rule not written leaving the filter it was read as | `Absent`: a filter has no ETag and no update; a stale read (a SHA-256 of the listing) is refused after reading again | fixed (`provider-google`'s `rules::vocabulary`): no stop, order, name or disabled rule; one forward, one user label and at least one criterion per filter; exact exceptions; values as phrases; the order approximated |
| CalDAV / CardDAV | n/a | | |

### Importing rules and the reply (`RulesImporter`, the `import` feature)

A transfer host carries a source's rules and reply to a target through
`engine_provider::import::RulesImporter`, reached through `Provider::rules_importer()` wherever the
target offers its rules (`filters-and-out-of-office.md`, "Import").

The contract: **never change what the target already had, and be safe to run again.**

- **One import for every target.** An adapter implements the trait with `import::append_rules` and
  `import::import_reply` over its own `MailRules` and `Vacation`; it adds only what it alone knows,
  which of the target's folders exist. So the import writes through `replace_rules` and
  `set_vacation`, and script choice, the guard, the reply's include and activation are decided
  where an edit decides them. Where an edit would stop what runs and say so (a reply stopped by
  new rules, rules switched off by a reply), the import refuses instead (`item_unavailable`); JMAP
  hands the engine's import a view whose writes refuse there.
- **Rules are appended after the target's own, never replacing or reordering them**, planned in
  `Import` mode: a rule that sends mail out of the account is stored disabled unless the host arms
  forwarding. Folder ids go through the host's `FolderMap` (source id to target id), which the
  importer takes: a mapped id is written as the target's, and one the map does not hold, or whose
  target folder is gone, loses its action as `MissingMailbox`. A rule carried whole that names a
  folder by id, runs another script or holds `${` is not imported. Where the target's own edit
  would not write its rules back as they are, nothing is imported (`item_unavailable`). An
  imported rule is written as a rule of no script (its origin cleared).
- **Safe to run again**: a planned rule the target already holds an equal typed rule for is not
  written again, one held rule for each handed in, and the receipt lists it (`already_held`). It
  is compared as the target will read it back once written, and a rule carried whole is planned
  with the facts its own text gives: both through the `ImportDialect` the adapter passes (for a
  Sieve target, `engine_sieve::dialect::read_back` and `facts_from_text`).
- **The answer** is a `RulesReceipt` whose outcomes are indexed by the rules handed in; it also
  says where the rules went (`Unwritten` where nothing was left to add), whether they run, and
  which were already held.
- **The preflight list** of decision 2 is `engine_core::rules::held_forwarding(rules, target)`:
  the rules the import holds back because they send mail out, decided by `plan_rules` alone.
- **A reply is imported only where the target holds none** (off, with nothing to say), answered
  without a write where it already says the same as the target holds it (line ends and the
  window's fraction of a second aside), and refused (`item_unavailable`) over any other: a host
  that means to replace a target's reply calls `set_vacation` itself. A part the target cannot
  hold refuses the reply whole (`refuse_unheld_vacation`).

| Target | Rules import | Folders by id |
|---|---|---|
| JMAP (Sieve) | **Implemented** (`jmap.md` → "Mail rules") | through the host's map, the mapped target ids asked of the server (`Mailbox/get`, chunked by `maxObjectsInGet`) |
| IMAP + ManageSieve | **Implemented** (`imap-smtp.md` → "Rules and the reply over ManageSieve") | none: folder ids are names, not RFC 8474 `MAILBOXID`s, so the vocabulary offers no filing by id and such a rule loses that action; a host names an IMAP target's folders by path |
| Graph, Gmail | Sources only, for now | |

## Stalwart Test Spine

Use Stalwart Docker for deterministic local and CI tests across JMAP, IMAP, SMTP, CalDAV, and CardDAV. **Implemented** as build-order step 3 under `docker/stalwart/` (compose + a self-bootstrapping entrypoint that drives Stalwart's registry setup (v0.16 onward; the harness pins v1.0.2) through its management API, plus a curl seeder) and `crates/stalwart-harness` (readiness + gated smoke suite); `stalwart-harness.md` is authoritative for its design, the bootstrap flow, the per-fixture invariants, the gating contract, and the determinism rules. The harness must seed one shared dataset that every protocol sees:
- Domain and account credentials.
- Mailboxes/folders and labels where supported.
- Messages with duplicate/missing Message-ID cases, attachments, flags/keywords, and moved/copied messages.
- Calendars with one-off events, recurring events, exceptions, attendees, and virtual locations.
- Contacts/address-book entries for shared JMAP/CardDAV parity. The generic and
  adapter behavior is covered offline now; adding these objects to the live
  Stalwart seed remains the harness follow-up tracked in `stalwart-harness.md`.

The JMAP suite must cover (all **implemented** — see `jmap.md`):
- Session discovery and capability detection.
- `Email/changes` with `Email/get` back-references.
- `Mailbox/changes`, `Thread/get`, and state cursor persistence.
- `cannotCalculateChanges` leading to invalidation/full resync.
- Multiple mailbox membership and keyword updates.
- `Email/set` draft creation.
- `EmailSubmission/set` with `onSuccessUpdateEmail`.
- CalendarEvent read/write with JSCalendar recurrence, participants, and virtual locations.
  (Read **and** write: `CalendarEvent/set` create/patch/destroy, including a
  `recurrenceOverrides` edit of one occurrence — all proven live, because the offline fake
  cannot validate a request shape.)
- Provider search fallback for locally incomplete bodies.
- Push/EventSource or equivalent state-change wake hints where available.
  (**Implemented**: `JmapWatcher` over the session `eventSourceUrl` maps
  `StateChange` events onto the neutral `Watch` stream — `jmap.md`.)

## IMAP/SMTP/CalDAV Requirements

Run the first deterministic IMAP/SMTP/CalDAV tests against Stalwart. Add external-provider smoke tests later for provider drift, not as the first correctness gate.

- IMAP identity includes mailbox, UIDVALIDITY, and UID.
- UIDVALIDITY reset invalidates the scope and triggers rediscovery.
- CONDSTORE/QRESYNC paths are optional capabilities, not assumptions. (**Implemented**
  in `provider-imap`: when the server advertises QRESYNC the delta reconciles flag
  changes + expunges via `CHANGEDSINCE`/`VANISHED`; a server without it reconciles by
  reading every held message's flags and the set still present — `imap-smtp.md`.)
- IMAP `IDLE` (RFC 2177) push is an optional capability too, advertised by the `idle`
  flag. (**Implemented** in `provider-imap`: an `ImapWatcher` holds a *dedicated*
  standing connection that turns the `IDLE`/`DONE` keep-alive loop into the neutral
  `Watch` stream — `imap-smtp.md`. A non-`IDLE` server simply isn't watchable, and the
  host polls.)
- IMAP SEARCH is a provider-search fallback when local body coverage is incomplete.
  (The read half exists for a host with no store: `ImapAccount::mail_search`, where the session
  has `SORT`, `ESORT`, `ESEARCH` and a non-synchronizing literal, searches one folder or many on
  the server and returns UIDs newest arrival first, with `arrivals` and `messages` for the hits
  — `imap-smtp.md`, "Searching on the server". It is not yet wired to the coverage fallback or
  to a `MailQueries` accessor.)
- A send that may have reached the server and then lost its answer (SMTP after the final
  `.`; a JMAP, Graph or Gmail submission once its request may have been received) must
  enter `NeedsConfirmation`; never blind-retry. A timeout there is the same case
  (`deadlines.md`).
- **A write is refused only where the answer says so.** Once its request may have been
  received, a status that can follow a request carried out
  (`engine_http::may_follow_acceptance`: any `5xx`, a `408`, an unfollowed `3xx`) and any answer
  that cannot be read is `ProviderError::needs_confirmation`: the server can have carried the
  request out and failed afterwards. A `5xx` is a refusal in one case only, a body or status the
  table below names, such as a JMAP request-level problem type, which is given before any call
  runs. Any other status is a refusal and keeps its class, however
  little of its body arrived, and so does a request that was never received whole
  (`SendError::may_have_been_received`): a connect or handshake that did not complete, or an
  answer given before the server had all of it. A body under one of the open statuses counts as
  a refusal only where the protocol defines it as one, because a refusal read wrongly repeats the
  write and an unknown read wrongly only asks:

  | Adapter | Where | A refusal under an open status | Unknown beyond an open status and a lost answer |
  |---|---|---|---|
  | JMAP | `JmapError::into_submission_error` (a send), `after_import` (`Email/import`), `after_write` through `executor::write` (everything else) | a request-level problem type of RFC 8620 §3.6.1 (`limit`, `notRequest`, `notJSON`, `unknownCapability`): no call ran | a body that is not a JMAP response, a missing call, `serverPartialFail`, an object named in neither map or created without an id |
  | Graph | `GraphError::into_submission_error` (`sendMail`), `into_write_error`, `unread_answer`, `optional_answer` | none: a message answered `ApplicationThrottled` has been reported delivered (`graph.md`) | a success whose body the adapter needs and that is absent, stops short or does not read; `sendMail`'s documented answer is empty |
  | Google | `GoogleError::into_submission_error` (`messages.send`), `into_write_error`, `unread_answer`, `optional_answer` | none: Google documents its rate limits under `403` and `429` only | a success whose body the adapter needs and that is absent, stops short or does not read |
  | CalDAV, CardDAV | `CalDavError::after_write`, from `DavClient::send_write` and `HttpResponse::into_write_etag` | `501`, a method the server does not do (RFC 9110 §15.6.2); `507`, a representation it cannot store (RFC 4918 §11.5) | nothing: a write needs only its status and `ETag` header, so a lost body changes nothing |
  | IMAP `APPEND` | `AppendFailure` | none: only a tagged `NO` or `BAD` refuses | any other end once the closing CRLF may have left |
  | IMAP, any other changing command | `Connection::write_command`; `SUBSCRIBE` and `UNSUBSCRIBE`, which only follow a folder change already made, are plain commands whose answer changes nothing | none: only a tagged `NO` or `BAD` refuses | any other end once the command may have left |
  | SMTP | `smtp::Disposition` | not HTTP: a `4xx` or `5xx` reply to the end of the message is the server's refusal | a reply that never came, does not parse, or is neither `2xx`, `4xx` nor `5xx` (a stray second `354`) |

  **Whether the server refused this very message is a fact of its own**
  (`ProviderError::refused_the_message`), for a host that sends without an outbox and has to tell a
  person that the message did not go. It is set where the protocol answers for the message: a JMAP
  `notCreated` for the message or its submission, and an SMTP reply of `4xx` or `5xx` to the end of
  the message. It is not set for a method error, an HTTP status, an SMTP refusal of an earlier
  command, a timeout or an unreadable answer, though class and cause can be the same (`forbidden`
  as a `SetError` and as a method error). Graph's `sendMail` and Gmail's `messages.send` answer
  with an HTTP status and nothing else, so a send through either never has it.
  The fact is on the error the sending call returns (`SyncError::Provider` through the outbox).
  The outbox stores a failed send's class, and neither this fact nor the provider's detail
  (`PendingOutcome::Failed` has room for neither), so a row read back later (`PendingOpRow`) and a
  drain pass's report (`DrainOutcome`) lack both.

  JMAP's `serverFail` is a refusal: RFC 8620 §3.6.2 says it made no changes. Each adapter
  classifies where the exchange happens, never earlier, so a validation, a read or an upload
  before the write keeps its own class, and a `5xx` there is retried. A rule the account stores
  one by one says it per rule (`RuleWriteFailure::outcome_unknown`), and only for the rule's own
  request, not for a lookup before it.

  **No write is an exception because repeating it looks harmless.** A CalDAV or CardDAV import's
  `PUT` only creates, at a name derived from the `UID`, and still the next attempt would bring back
  an object somebody deleted or moved in between, or write over an edit where a server ignores the
  create guard.
- **A write of several steps is not started again once one was made.** The adapter notes each step
  the server carried out and passes the end through `engine_provider::Steps`, so every later
  failure needs confirming: a refusal, a lost answer, and a read between two steps that failed. A
  step made twice lands on whatever another client has done since. This holds for every verb of
  several requests, folder and label verbs alike:

  | Adapter | Verbs of several steps |
  |---|---|
  | IMAP | `SetKeywords` with both sides, a permanent delete, a draft's removal, a report, a folder's delete and its trash by emptying, a label's delete |
  | JMAP | a folder tree over `maxObjectsInSet`, or destroyed in part; a label's delete |
  | Graph | a folder rename with a move, a label's rename, recolour and delete, a draft with attachments |
  | Google | a folder's rename, trash and delete (one request per label), a label's removal from messages |

  A draft re-save is the exception on purpose: once the new copy is stored, a failure to remove the
  old one is not reported at all. A step that finds its work done (a folder already gone) is not one
  that was made. Among several failures, one that may have been made outranks a refusal, so an
  earlier refusal never hides it.
- **An unknown write is never repeated by the engine.** A host has to tell a person either "not
  saved" or "not confirmed", and only the adapter knows which is true; `ApiError::may_have_applied`
  is the host's one question (`engine-api.md`), and the outbox holds a send or a
  draft save and lets any other write go, but retries neither (`store-and-sync.md`).
- **A submission records its hand-over immediately before its point of no return**, through
  the `HandOver` that `submit_email` receives, and writes the irreversible byte only once the
  record succeeded (`store-and-sync.md` → "A write survives its process"). A
  `SubmissionReceipt` cannot be built without the proof `HandOver::commit` returns. The point
  is the latest byte without which the server cannot deliver, chosen per transport, and every
  earlier step is safe to repeat:

  | Transport | Point of no return | Safe to repeat before it |
  |---|---|---|
  | SMTP (IMAP accounts) | the `.` line that ends `DATA` (`SmtpStream::write_terminator`, which takes the proof) | dial, TLS, `EHLO`, `AUTH`, `MAIL`/`RCPT`, all of the message text |
  | JMAP | the last piece of the body of the request carrying `EmailSubmission/set` | the context read, every blob upload, the connect and that request's head |
  | Graph | the last piece of the `sendMail` body | the connect, the head, all but the end of the base64 message |
  | Gmail | the last piece of the `messages.send` body | the connect, the head, all but the end of the `raw` message |

  The HTTP transports cross it inside `engine_http`: an `Exchange::Submission` carries the
  `HandOver`, and the funnel holds the body's last piece until it is committed. reqwest asks
  for a body only on a connection that is up, so a process that ends while connecting, or
  while a large message is still going up, is on the side where the send is simply retried.
  A server acts on a request only once it has all of it, which is what makes the last piece,
  not the first, the line. A request with no body (none submits today) commits before it is
  sent.
- **Every other write records its hand-over at the same place, once, before its first change.** The
  outbox puts the record around the call (`recording_changes`), and the transport picks it up where
  the bytes leave (`before_change`, `ChangeLog::current`), so no trait method carries it. It is
  visible only while that call is polled, so an adapter makes its changes inside the call, never on
  a task it spawned.

  | Transport | Where | Not recorded |
  |---|---|---|
  | HTTP (`engine_http`) | before the last piece of the body of any `Exchange::Ordinary` whose method can change something; before the connect for one with no body, so a `DELETE` cut off while connecting counts as one that may have been made | `GET`, `HEAD`, `OPTIONS`, `PROPFIND`, `REPORT`, and an `Exchange::Query`: a JMAP request of reads alone, a blob upload |
  | IMAP | before the command (`Connection::write_command`), and before the CRLF that ends an `APPEND` | every other command, `SUBSCRIBE` and `UNSUBSCRIBE` among them |

  An adapter whose transports all do this says so (`Capabilities::with_changes_recorded`: all of
  those here). For one that does not, the outbox records before it calls the adapter at all: safe,
  and a write cut off while it connected is then never made again.
- SMTP per-recipient acceptance/rejection before DATA must be represented.
- Sent folder placement must reconcile by generated Message-ID.
- Mail mutations (mark-read/flag, labels, move, delete) are one provider-neutral method, `edit_mail(account, &MailEdit) -> MailEditReceipt`, gated by the `mail_writes` capability (distinct from read `mail`, like `calendar_writes` vs `calendars`). `MailEdit` mirrors the independent mail axes (`modeling.md`): `SetKeywords{add,remove}` (the `$seen`/`$flagged` state, and a keyword label), `SetMailboxes{add,remove}` (filing in and out of mailboxes beside the current one: a Gmail label; JMAP too; refused by IMAP and Graph), `SetCategories{add,remove}` (Graph only; refused elsewhere), `MoveTo{destination, source}` (membership, and the mechanism behind a Trash "delete"; with a `source`, a multi-membership provider (Gmail, JMAP) takes the message out of that mailbox alone and keeps its other mailboxes, so a Gmail move keeps the person's labels), and `Delete` (permanent). `MailEdit::set_labels` splits a change of `LabelId`s into one edit per axis. The receipt of a `MoveTo` says the key the message has now (`moved_key`) where the provider said or guarantees it, and `None` where it is not known, never a guess. It is outbox-driven by `engine_sync::edit_mail`, exactly like the calendar writes. JMAP maps all three to one `Email/set` (keywords/mailboxIds patch or `destroy`), and takes a message to delete that is filed outside Trash too out of Trash alone, as the server has it filed then (`jmap.md`); IMAP maps them to `UID STORE`, `UID MOVE`, and `UID STORE \Deleted` + `UID EXPUNGE`. A stale target (an IMAP UID under a changed `UIDVALIDITY`, or one its mailbox no longer holds) is a `Conflict` → re-sync then retry. (Shape + capability + trait method **implemented** in `engine-provider`; the IMAP adapter implements it (`imap-smtp.md`), as does the JMAP adapter, folding all three edits onto one `Email/set` (`jmap.md`).)
- **Reporting a message as junk / not junk / phishing is its own verb**, `report_message(account, &MessageReport) -> ReportReceipt` on `Provider`, optional the way every other write is — a rejecting default, gated by `Capabilities::mail_report() -> Option<ReportControls>` and outbox-driven by `engine_sync::report_message`. Not a `MailEdit` variant: an edit changes an object, a report tells the *provider* something — and on Graph it leaves the account — the same split the calendar side draws between `patch_event` and `rsvp_event`. Every transport also **files** the message (Junk for junk/phishing, the Inbox for not-junk); they differ only in who moves it, so `MessageReport::destination` is the caller's resolved mailbox and the adapters that need it use it. (**Implemented** in all four mail adapters, each live-verified.)
  - **`ReportControls` carries two things a bare flag could not**, both established against real servers rather than read off a spec. `verdicts` — Gmail has **no phishing verdict** (its label set has no member and `messages.modify` answers `400 Invalid label`), so an adapter asked for one it lacks **refuses** via the shared `ReportControls::accept` rather than filing it as junk. `evidence` — `Acknowledged` on Graph, whose action answers with a status; `Convention` on JMAP, IMAP and Gmail, where we set a keyword or a label and the protocol offers no way to learn whether anything trained on it. RFC 8621 §4.1.1's "clients SHOULD set `$junk` … to help train" is a *client*-side SHOULD with nothing to probe, which is the same shape as JMAP `calendar_scheduling`: a server that ignored it would look identical. A host reads `evidence` to decide what it may honestly claim reporting achieves.
  - **No transport blocks the sender.** Outlook's own dialog says it does, and Graph's deprecated `markAsJunk` did; the `reportMessage` action that replaced it was observed not to (`graph.md`). So there is deliberately no `blocks_sender` field — adding one now would be a knob with a single value. A provider that blocks is what earns it, because that is a promise a user must be shown before they press the button.
- **Who the account sends *as* is its own read, and its write is not universal.** `sender_identities(account) -> Vec<SenderIdentity>` on `Provider` returns the addresses the account may send from with the display name the server holds for each, and `set_sender_name(account, &SenderIdentityId, &str)` changes one. Gated by `Capabilities::sender_identities() -> Option<IdentityControls>`, which is three answers and not a flag, because the transports genuinely differ about **who owns the name**:
  - **`None`** — the provider has no identity object at all (IMAP/SMTP). The name is the host's alone, and the host puts it in the `From` header itself.
  - **`ReadOnly`** — the server holds it and the account holder may not change it. A Graph mailbox's display name is a directory attribute a tenant administrator owns, so an editor offered there offers an edit that cannot land.
  - **`Writable`** — the server holds it and the account holder may change it (JMAP `Identity/set`, Gmail `sendAs.patch`).

  Neither `Some` variant promises a given server will *accept* a write, and neither could: a captured Stalwart `Identity/get` carries `mayDelete` and no "may write" of any kind, and a Gmail token may simply lack the settings scope. A capability says which door exists, never that it opens — the same honesty `ReportEvidence` carries. A refusal therefore arrives as a classified error, and the two kinds stay apart: `forbidden` is `Permanent` (stop asking), an unknown identity is `Conflict` (re-read and retry).

  **Nothing here decides what goes on the wire.** Every adapter assembles the `From` from the caller's `Draft`, so a host's own copy of the name is what reaches the recipient and the server's copy is a courtesy to the account's other clients. That is also why neither call touches the store: a sender name is host preference, not synced PIM state. The order of the returned list is the provider's and carries no meaning — match an address (`addresses_match`), never take the first entry. (**Implemented** in JMAP — live-verified against the harness — Graph and Gmail; IMAP and CalDAV advertise `None`.)
- CalDAV/CardDAV sync uses RFC 6578 sync-token where supported; otherwise CTag plus per-resource ETag diffing. (**Implemented** for the sync-token path in `provider-caldav`; the CTag fallback is a documented follow-up — `caldav.md`.)
- CalDAV writes use ETags and `If-Match`; conflicts refetch before merge. (**Implemented** in `provider-caldav` — the neutral create/patch/delete verbs render as a conditional `PUT` (`If-None-Match`/`If-Match`) + `DELETE`, outbox-driven by `engine_sync::create_calendar_event`/`patch_calendar_event`/`delete_calendar_event`, a `412` → `Conflict`; `caldav.md`. This is the transport that can actually promise the guard — `WriteGuard::Enforced`.)
- iTIP/iMIP scheduling is distinct from ordinary event storage. (**Implemented** for the inbound half: detect (`find_calendar_part`) → parse (`provider_caldav::imip::parse`) → `reconcile`/trust → apply, and the outbound half as the neutral `rsvp_event` verb across all four adapters. The CalDAV Scheduling-Inbox `REPORT`, client-iMIP SMTP delivery, and `ClientImip` local-origin persistence stay deferred; `calendar-semantics.md`.)

## What a refusal answered (`ProviderError::cause`)

The class says what to do, and the detail is the engine's own words. What the server answered is
`ProviderError::cause()`, a `FailureCause` (`engine-provider`, `cause.rs`): a status
(`CauseStatus::Http(u16)`, `Reply(No | Bad | Bye)` for IMAP and ManageSieve, `Smtp(u16)`), the
machine code the server named, and a qualifier that narrows it. It is the same shape on every
adapter, safe to log, show and send on, and `None` where no answer is behind the failure (a
credential that could not be had, a connection that never opened). A host that has to say why a
server refused reads it; it never reads a server's text, which no engine error carries.

**It cannot hold server text.** A code is a `CauseCode`, which only exists as a token: ASCII
letters, digits and `_ . : -`, starting with a letter, at most 64 bytes (an RFC 3463 enhanced
status code has its own checked constructor, `CauseCode::enhanced`). Prose a server echoes (a
subject, an address, a name) is not of that shape and is dropped, and the status is kept. Where a
protocol has a closed registry the adapter maps into it, and a value outside it reads as `other`,
so a server cannot choose the word: IMAP and ManageSieve response codes, DAV preconditions, and JMAP's problem types. `Display` shows the same value as the cause, never a looser reading of the body. Where
the vocabulary is open (Graph `error.code`, Google `reason`, JMAP error types) only the shape
rule applies, so a server can still choose which well-formed token it sends; it cannot send
anything with a space, `@` or `/`, but a single word could pass. Real servers send fixed
identifiers there.

Each adapter reads its answer in one place, and every error it builds from a refusal goes through
it (`carrying`, or the `From` into `ProviderError`):

| Adapter | Read in | Status | Code and qualifier |
|---|---|---|---|
| Graph | `GraphError::cause` | HTTP status | `error.code` |
| Google | `GoogleError::cause` | HTTP status | `error.errors[0].reason`, else `error.status` |
| JMAP | `JmapError::cause` | HTTP status; `200` for a method or set error | the problem `type` of the body's top level, from RFC 8620's four (`unknownCapability`, `notJSON`, `notRequest`, `limit`) else `other`, with its `limit` as qualifier; a method or `SetError` `type`, with the one property a `SetError` names |
| CalDAV, CardDAV | `CalDavError::cause` | HTTP status | the `DAV:error` precondition, from the RFCs' set; a concurrency refusal's `limit` |
| IMAP | `ImapError::cause` | `NO`, `BAD`, `BYE` | the leading `[CODE]`, from the IANA registry; an OAuth error's `status` as qualifier |
| ManageSieve | `SieveError::cause` | `NO` | the response code; a quota's kind as qualifier |
| SMTP (sign-in and submission) | `ImapError::cause`, `Disposition` | the reply code | the enhanced status code; an OAuth error's `status` |

Read live, by status and code only: Stalwart JMAP `HTTP 200 accountNotFound` (a method error),
`HTTP 400 unknownCapability` (a problem) and `HTTP 200 notFound` (a set error), and `HTTP 401`
for a wrong password (its body says `about:blank`, which names no type);
CalDAV `HTTP 404` (SabreDAV, Nextcloud) or `HTTP 409` (Stalwart) for a calendar that is not
there, and `HTTP 412` for a held name (SabreDAV and Nextcloud name no precondition the RFCs
define, so it reads `other`); IMAP `NO CANNOT` (Dovecot) against a bare `NO` (Stalwart) for a
refused folder name; ManageSieve `NO` and `NO NONEXISTENT` on both servers; SMTP `550 5.1.1`
(Stalwart, an unknown local recipient); Graph `HTTP 400 ErrorInvalidIdMalformed` and `HTTP 401
InvalidAuthenticationToken`; Google `HTTP 401 authError`.

Nothing else is shown from a refusal either. `Display`, `Debug` and the `source` chain of every
adapter's error carry the status and the cause and never the body or the server's words: a body is
a `ServerText`, whose `Debug` is its length; a JSON failure is a `JsonFault`, which names a
position and a kind and not the value it refused; an HTTP client's own error is stripped of the
request's address (`engine-http`).

## Credentials and remote-content URLs

Some URLs an adapter fetches are **not** server-issued endpoints — they come from
remote *content* that a hostile or compromised source controls: a vCard
`PHOTO;VALUE=uri`, a JSContact resource `uri`, a Graph/People photo link. Such a URL
may name any host.

**Never attach the account's `Authorization` header to a URL without first checking
its origin.** Use `engine_provider::same_origin(url, base)`: credentials travel only
to the origin the account is configured against; anything else is fetched
anonymously. This costs nothing in practice — Google serves contact photos publicly
from `googleusercontent.com`, and a card's relative href resolves onto the account's
own origin — while removing the path by which one shared address book could exfiltrate
a user's CardDAV password or OAuth token.

Two traps this rule exists for:
- `Url::join(base, href)` returns an **absolute foreign URL unchanged**, so resolving
  an href against the base does not confine it to the base.
- A same-origin *prefix* is not a same-origin host: `dav.example.com.evil.test` must
  not match `dav.example.com`. `same_origin` compares scheme, host, and effective port
  for equality — never a prefix or substring.

Adapters therefore expose a `get_bytes_unauthenticated` alongside the authenticated
byte fetch, and the client picks between them by origin.

**The guard is about who named the URL, not about which origin it is.** A host named by
*content* never gets the credential. A host the account's **own server** redirects
discovery to is the opposite case: it is that server saying where its resources live.
`provider-jmap`'s `fetch_session` adopts the new origin and the credential follows, through
the same checks as every JMAP request (`engine_http::AuthenticatedClient`): no credential over
plaintext HTTP except to loopback from an account configured on loopback, and none to an origin the account's
`CredentialSource` does not permit (`docs/design/credential-source.md`, "Host binding");
`provider-caldav` trusts it and sends the credential once it asks with a `401` challenge
(`DavExecutor::trust_origin`, RFC 9110 §11.5). Both adapters resolve a `Location`
against the URL that issued it (RFC 9110 §10.2.2, `engine_provider::redirect_target`) and
refuse a hop that leaves TLS, except one to the same host and port, which is
taken over TLS instead: a server behind a TLS-terminating proxy builds its redirects as if it
were served in plaintext, and the host has just answered over TLS. Resolving a redirect against the *configured base* instead
is what one of these adapters shipped: it turned a provider whose apex redirects to its
mail host into an unconnectable account.

**When no credential could be had, the error says so, on every adapter and every operation.**
`ProviderError::is_credential_failure()` is `true` when the credential source failed or did not
answer within its deadline, did not permit the origin, or the engine refused to present the
credential (plaintext off loopback, an origin discovery would move to that the credential may not
go to, a kind or a byte the protocol cannot carry, another account than the connection pool's).
Every HTTP adapter checks its credential before it goes on a header, in one place:
`engine_http::present_token` takes a token of visible ASCII only (RFC 6750's `b64token` and the
wider tokens real issuers mint), and `present_basic` refuses a username holding a colon (RFC 7617
§2) or a control character in either part. Without the check a token holding CR, LF or a byte
past ASCII failed every send as a `Retryable` transport error. IMAP's `LOGIN` checks its quoted
strings the same way (`imap-smtp.md`).
The class stays the source's. A host tells a source's `Retryable` (a token endpoint or broker
that cannot be reached) from a transport's this way, and does not drop a sound connection for
it. It is set once, by `CredentialFailure` (`engine-provider`, `credential/ask.rs`), never by an
adapter; the adapters only pass it through (`docs/design/credential-source.md`, "Where the
failure lies"):

| Adapter | Where it reaches `ProviderError` | Paths that reword and keep it |
|---|---|---|
| IMAP, SMTP, ManageSieve | `ImapError::Credential`, passed through as the source gave it | a fetch batch's copy for each message (`fetch_batch.rs`); a fetch is not repeated on a new connection after one |
| JMAP | `JmapError::Credential` | an import's failure for each message and the batch's `not_sent`; a held-back `Blob/get`'s answer for each message |
| CalDAV, CardDAV, Talk | `CalDavError::Credential`, discovery's refused origins included | `content_free` on the import and collection paths |
| Graph | `GraphError::Credential`, a submission's and a write's included | none |
| Google | `GoogleError::Credential`; the Gmail IMAP half as IMAP | the IMAP bodies' copy for each message not yet answered |

A server refusing a credential, or offering no way to present one, is not this fact: it is the
server's answer, and a host reads its class.

**Why no credential could be had is said too,** for a host to word its answer:
`ProviderError::credential_failure()` is a `CredentialFailureKind`, set by the same constructor
that marks the failure and the same on every adapter. `Source`: the source failed or missed its
deadline, and the class says what to do. `Insecure`: the credential would leave TLS because the
configured address is plaintext off loopback; the person gives the account a secure address.
`LedToInsecure`: the credential would leave TLS on another address, from a configured address
the rule accepts (plaintext off loopback reached by discovery, a session or a link, or a CalDAV
shared principal the host stored in plaintext; plaintext loopback named to an account on
`https`; or a redirect from HTTPS to plaintext on another host or port, or back to the URL that
issued it); usually the server's operator serves that address over TLS, or the account is
pointed straight at a secure address for the same service where one exists, or the host replaces
a stored principal by discovering again. No password prompt can help either.
`NotPermitted`: the host's policy refuses the origin (`permits`, the deprecated credential-host
policy), on the configured address or one the server led to; the policy or the address changes.
`Form`: the credential cannot be presented as it is (a kind the protocol cannot carry, a byte it
cannot frame, a Basic username with a colon, a password JMAP re-frames as a token that holds a
space); the person changes the stored credential. `Account`: the source answered for another
account than the pool's, a host's mistake. A rules receipt's `RuleWriteFailure::credential_failure`
stays a flag: the write reads the rules first with the same credential, so a refusal there ends
it with its kind, and a later request's refusal is reported by the flag alone
(`docs/design/credential-source.md`).

Placeholder substitution into a URL **template** (RFC 8620 §6.2 `downloadUrl`) has the
same shape of hazard: percent-encode every substituted value (RFC 6570 level-1 simple
expansion) so a payload-supplied media type cannot introduce `?`, `#`, `&`, or `/../`
and re-point the request. JMAP ids are already unreserved, so encoding is a no-op for
them; it is the non-id values that matter.

## Fixtures

Fixtures must be deterministic and scrubbed of secrets. Captured live transcripts should record:
- Provider name/version when known.
- Account/server capability responses.
- Exact request/response flow.
- Why the fixture exists and which invariant it protects.
