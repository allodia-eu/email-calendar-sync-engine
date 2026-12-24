# Search Architecture

How a query becomes a ranked answer. `north-star.md` states the Search Contract;
this document is authoritative for the layering, the DSL, the projection→table
mapping, and the executor. `search-coverage.md` is authoritative for the coverage
model. Read both before touching search.

## Two halves

Search splits into a **store-agnostic** half and a **per-store** half so a second
backend (Postgres) reuses the portable pieces and only re-implements execution.

- **`engine-search`** (store-agnostic, no I/O, no SQL): the query **AST**
  (`query.rs`), the textual **DSL parser** (`parse.rs`) and its inverse for mail
  (`render.rs`, `MailQuery`'s `Display`), **reciprocal-rank fusion**
  (`rrf.rs`), **coverage assembly** (`coverage.rs`, onto
  `engine_core::coverage::SearchCoverage`), and the **result types**
  (`result.rs`).
- **`engine-core::search_index`** (store-agnostic projection): pure
  `project_message`/`project_event` turn a normalized object into its derived
  rows. This is the "compute" the store must never do.
- **per-store executor** (`store-sqlite::search_ops`): compiles the AST to native
  SQL — indexed structured filters + FTS5 `MATCH`/`bm25()` — fuses with RRF, and
  assembles coverage. `SqliteStore::search_mail`/`search_calendar` are the entry
  points; search is **per account** (pass that account's scopes).

## Searching on the server

The executor above searches the engine's own store. A host with no store of its own asks the
server: JMAP through `Email/query`, Gmail through `X-GM-RAW` (`GmailMail::search`), and IMAP through
`MailSearch` (`imap-smtp.md`, "Searching on the server"), which turns the same `MailQuery` into
one `UID SORT` and refuses what IMAP cannot state (an attachment filter, a location, a mailbox or
label term) rather than dropping it. The sorted, paged `MailQueries` that will put them behind one
trait is `docs/design/query-and-engine-direct.md`.

## A list paged alike by the store and the servers

`engine-search` also holds the unfiltered list of mail (`MailListQuery`), for which one contract
binds every answerer:

- **The order is total and the same everywhere**: arrival descending, then provider key bytes
  descending, then source descending; undated mail last (`engine_core::mail::MailPosition`).
- **`merge` is the only place a page is made.** An answerer gives each source's next rows
  (`SourceRows`) and nothing else, so cutting, continuing, coverage and the flag for rows that
  belong above earlier ones cannot differ between them.
- **A `Continuation` holds the place each source has been read down to**, never how far it was
  fetched and never a server's anchor, cursor or offset. Rows fetched and not used are fetched
  again. That is what lets another process, or the other answerer, go on from it.
- **Every source that answered moves to the last place of the page**, whichever source gave that row
  (`Walk::pass`). Left at its own last row, a source would take in a message moved to it from
  another mailbox and give it twice. Two stay behind: a source that could not be read, and one the
  page went on without at its end, whose place is then that end (`ListStart::Before`). Moved along,
  the second would lose its older mail for good, unsaid, if a sync fetched it or its account was
  given on a later page.
- **A host with a store reads a list with `Engine::list_mail`** and decides nothing between two
  pages. It reads each source from the store down to where the copy ends and from the account's
  server below that, in one merge, so a row has its place whoever gives it. `Engine::query_mail`
  (the store alone) and `engine_provider::query_page` (the servers alone, for a host without a
  store) are the plain reads beside it. Two answerers a host switches between by a rule of its own
  do not make one list: whichever is asked holds back mail the other has.
- **What a source has beyond its end is said with a `Rest`**, and that alone decides whether the
  list waits there (a copy's date, a crowded second). It waits for whoever gives the rest, or the
  others' older mail would stand above it: `Here`, `Elsewhere`, and a server that `Failed` in a way
  that passes by itself (`FailureClass::is_retryable`). It does not wait for what nobody gives, or
  one account would hide the others' mail: `Nowhere`, and a server that needs somebody to act, such
  as one that wants a new sign-in. A source with no copy, read from its server before, is waited
  for alike, at its place. A list that is past the end or place already does not wait for a failure
  there: the rest comes out of its place all the same. **Only JMAP answers from a server today**, so for an IMAP, Graph or Gmail
  account `Nowhere` is where the copy ends.
- **Going past a copy whose rest is `Nowhere` flags nothing**, since nobody has more. Past a crowded
  second or a refusal every page is flagged: the server has more.
- **A page the store has whole asks no server**, and any other asks each account once for all of its
  mailboxes (`MailQueries::page_after` takes them together).
- **`QueryPage::onward`** is what a host acts on: the next page now, later (it passes by itself: a
  server that failed, a mailbox not synced yet), from somebody else (the plain reads only), once
  somebody has acted (`Blocked`: the failure's class in the coverage says what), or none. A list
  that has ended may still lack mail nobody gives, which is in its coverage.
- **`reaches_above` flags every exception to "each message once, in order".** A page that reads a
  source from above where another of its account has been read to goes by where a message is filed
  now, and that can give one twice or leave one out. `QueryPage` documents each kind, and
  `list_mail_tests.rs` (`engine-api`) holds every repeat and omission of its lists to one of them: a
  new kind is a change of the promise.
- **It is checked before any I/O** (`Walk::resume`): length, version, authority, expiry, then the
  sources and order. It is not sealed. A changed form takes a new `VERSION`.
- **A new answerer passes `engine_search::conformance`.** A new case states its pages by hand, from
  the rule; one that computes them would agree with the bug.

## The DSL

Per-domain operators (`north-star.md` Search Contract), parsed into the AST:

- **mail:** `from to cc subject has_attachment before after mailbox label keyword`
- **calendar:** `calendar attendee organizer rsvp location has_conference before
  after`

Rules (`parse.rs`): only a **known keyword** before a colon is an operator —
anything else (`http://x`, `3:1`, a typo) is free text, so there is no
"unknown-operator" failure. Quoting binds spaces (`subject:"q report"`) and takes `\"` and `\\` escapes;
`before:`/`after:` take `YYYY-MM-DD`; `has_*:` take an explicit bool; `rsvp:` maps
to `ParticipationStatus` (open enum, unknown values preserved). `subject:`/
`location:` are full-text scopes, not structured filters — they execute through
FTS, matching the schema below.

A host that builds a query from fields (a search form) writes it with
`MailQuery`'s `Display`, so the person sees the syntax they could have typed and
the engine stays the one owner of quoting. It reads back what it wrote: a
value of any content, `"`, `\`, spaces and non-ASCII included, round-trips
(`MailQuery::parse(&q.to_string()) == q`); only an empty value is left out. Inside
quotes `\"` is a quote and `\\` a backslash; a backslash anywhere else is itself, so
a Windows path or `DOMAIN\user` typed unquoted reads as before. A host searching
for a label by id (`label:<id>`) can therefore pass any category name. Text stored before
escapes existed wrote `C:\dir\` as `"C:\dir\"`, which is unbalanced under the escape
rules; an input that is `UnbalancedQuote` under them is read once more with a backslash
never special, so such stored text still parses. FTS terms are quoted with `"` doubled
(`quote_term`), so a quote in a value cannot reach the `MATCH` expression.

## Projection → schema mapping

`project_message`/`project_event` produce the derived rows; the store writes them
into the V2 schema (`store-sqlite::schema::V2`). The mapping:

| Filter | Table / column |
|---|---|
| `from: to: cc:` / `attendee: organizer:` | `mail_address(field, addr)` / `event_participant(role, addr)` junctions |
| `mailbox: label: keyword:` / `calendar:` | `membership(kind, value)` junction (`category` rows for a Graph category) |
| `before: after:` (mail) | `message.date_utc` |
| `before: after:` (calendar) | `event_occurrence` time range |
| `subject:`/`location:` + free text | FTS5 external-content (`fts_doc` → `fts_index`) |
| `has_attachment:`/`has_conference:` | `message`/`event_index` scalar |
| `rsvp:` | `event_index.my_partstat` |

Projection decisions (settled with the user):

- **`message.date_utc` is when the message arrived**: `received_at`, or the instant
  this device first stored it where the server gave none (`store-and-sync.md`), so
  `before:`/`after:` and the order of the hits never follow the `Date` header.
- **`label:` takes a label's id** (`LabelId`, `modeling.md`): `label:keyword:x`,
  `label:mailbox:x` or `label:category:x`, matching the `keyword`, `mailbox` or
  `category` membership row of that value. Any other value is a mailbox id, so
  `label:x` still means `mailbox:x`. A Graph category is matched by its name
  ignoring ASCII case, as Graph matches it. `membership.value` for a mailbox is the collection **id**
  (not a display name); name→id resolution is a host concern. `keyword:`
  membership values are lowercased to match the canonical keyword form.
- **`rsvp:` is "how *I* responded".** `project_event` takes the account's own
  addresses (`OwnerAddresses`) and records the matching participant's status as
  `event_index.my_partstat`. Identity is per account, so a single instance with
  several accounts (including several of the same provider) resolves "me"
  independently for each.
- **Addresses are normalized** (`engine_core::search_index::normalize_addr`,
  trimmed + lowercased) on **both** the storage and query sides, so a scoped
  `from:`/`to:`/`cc:` query address matches the stored one. A **whole address**
  (`local@domain`) matches exactly; **any other value** (a name, part of one, a
  domain) matches every stored address or display name containing it, ignoring
  ASCII case (`search_ops/address.rs`), so `from:dennis` finds every sender
  called or addressed that and `from:a@example.com` never finds
  `ba@example.com`. Separately, the address text is also folded into the FTS `body`
  (see "FTS5"), so an *unscoped* search-box term prefix-matches an address.
- **`OccurrenceRow`s are defined in `search_index` and not projected by it**: expanding
  recurrence to UTC instants needs bundled tzdata, so it lives in `engine_recurrence::expand`
  (`calendar-semantics.md`), which the ingest/maintenance path runs before the store
  call. The executor consumes the materialized `event_occurrence` rows unchanged;
  calendar `before:`/`after:` matches occurrences within the host horizon.

## FTS5

External-content FTS5 (`fts_index`) over a reshaped `fts_doc` carrying a stable
integer rowid and typed `subject`/`body`/`location` columns; triggers keep the
index in sync with `fts_doc`. Tokenizer is **`porter unicode61`** (CJK/trigram
later), ranked by **`bm25()`** (smaller = better; the executor orders ascending).
The projection's field-tagged text folds onto the three columns: `subject` and
`location` map by name, every other field (body, preview, future attachment text)
folds into `body`, so unscoped free text still matches it. One shared index serves
both domains; the executor restricts by `scope_key`.

**Sender/recipient addresses are part of the indexed text.** `project_message`
folds each `from`/`to`/`cc` address's email **and** display name into the mail
`body` field (alongside preview/reply text), so a bare search-box term matches an
address — essential because a metadata-tier message (e.g. IMAP) has an empty body,
and the only searchable identity is the address. The `unicode61` tokenizer splits
`info@allodia.eu` into `info`/`allodia`/`eu` and case-folds, so a typed `allodia`
matches. This is in addition to the structured `mail_address` rows, which still
back the scoped `from:`/`to:`/`cc:` filters (the fold does not replace them).

## Executor

`store-sqlite::search_ops` compiles a query to:

1. a **structured-filter predicate** — `EXISTS` on the junctions plus scalar/date
   conditions, **AND** across filters and **OR** within a repeated one (an `IN`
   list), correlated to the base index table;
2. an optional **FTS5 `MATCH`** — every term is a quoted-phrase **prefix** query
   (`"term"*`): the quoting keeps user input from injecting FTS operators, and the
   trailing `*` makes search-as-you-type match partial words (a typed `allo`
   matches `allodia`). Scoped terms carry a column filter (`subject:"allo"*`).
   Ranked by `bm25()`.

Ranked candidate lists fuse with **RRF** (`engine_search::fuse`). For **mail**, free
text matches **two** FTS sources fused together: the scope-derived `fts_index`
(subject + folded address text) and the lease-free **`message_body_fts`** over the
on-demand-fetched body text (`store-and-sync.md`). The body source is mail-only,
matches the *unscoped* terms (its single `plain` column has no `subject:`/`location:`
qualifier). Each unscoped term may be met by the body or by the message's own `fts_index`
row, and the body must meet at least one, so `office week` finds a message with *office* in
its subject and *week* in its body. A body hit must still meet the query's scoped terms,
checked against the same row, so `plan subject:quarterly` never lists a message whose
subject lacks the word. It is joined to `message` (live, in-scope keys only) and
`message_body.account` (IMAP keys can collide across accounts) — so a body row for a
deleted message or another account never surfaces. A purely `subject:`-scoped query
does not search the body. Calendar has the single FTS source. A query with no text
falls back to a deterministic order (mail by date desc, calendar by key). The result
is ranked provider keys (`SearchResults`) plus assembled coverage; the fused list is
truncated to the limit.

## Coverage

`engine_search::assemble` remote-compensates each scope then conservatively rolls
up (`search-coverage.md`). The v1 executor reports each searched scope as
**locally complete**: real gap detection (unsynced/unindexed objects from partial
sync, recurrence-horizon bounds, remote augmentation) arrives with sync-state and
occurrence-horizon integration. The assembly path is wired so those facts compose
in without changing callers.

## Deferred (wired seams, not yet implemented)

- **Vector KNN.** The `embedding` table exists; the `sqlite-vec` extension
  (`vec0` KNN, per-platform bundling, `load_extension`) is a later **Cargo-feature
  -gated** source that joins the same RRF fusion. "FTS works before vectors"
  (`north-star.md`).
- **Coverage gap detection** and **on-demand beyond-horizon expansion** with
  `TemporalCoverage::Bounded` reporting. Occurrence materialization within the
  horizon now exists (`engine-recurrence`, ingest/maintenance via `engine-cli`); the
  read-path expansion past the horizon and the temporal-coverage reporting are the
  follow-up (`search-coverage.md`).
