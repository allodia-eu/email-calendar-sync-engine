# Agent Instructions

These instructions are mandatory for every coding agent in this repository. Think before coding, keep changes simple, edit surgically, and define verifiable success criteria before implementation.

## North Star

Build a standalone Rust PIM engine for mail/calendar sync, search, indexing, and writes. Native apps and server integrations are host adapters; they must not leak product-specific shortcuts into `engine-core`.

Read the matching doc in `docs/agent-guidance/` before the work it covers:

- `north-star.md`: the product and architecture north star.
- `rust.md`: any Rust edit; also build time, disk, kache, and why the gate is shaped as it is.
- `modeling.md`: domain models.
- `providers.md`: protocol/provider code.
- `jmap.md`: the JMAP client (`engine-provider`, `provider-jmap`, `engine-sync`).
- `imap-smtp.md`: the IMAP/SMTP client (`provider-imap`, the submission paths in `engine-provider`/`engine-sync`).
- `caldav.md`: the CalDAV client (`provider-caldav`, the calendar sync path in `engine-provider`/`engine-sync`, `docker/sabredav/`).
- `contacts.md`: contacts (`engine_core::contact`, the vCard layer `engine-vcard`, contact scopes or provider code, the people index, recipient observations, contact-facing `engine-api` methods).
- `graph.md`: Microsoft Graph mail (`provider-graph`, the Graph mail sync path, `tools/graph-oauth/`).
- `google.md`: Gmail + Google Calendar (`provider-google`, the Gmail/Calendar sync paths, `tools/google-oauth/`).
- `http-throttling.md`: how an HTTP provider answers a `429` (`engine-http`, a provider's transport send path, a host's throttle reporting).
- `deadlines.md`: how long a provider waits on a server (`engine_provider::Deadlines`, a transport's connect/read/write, `engine-http`'s send funnel, how a timed-out submission is classified).
- `tls.md`: TLS trust (`engine-tls`, a provider's transport/`connect` construction, a host's certificate-trust wiring).
- `oauth.md`: OAuth for hosts (`engine-oauth`: sign-in, discovery, registration, the stored grant and when it is refreshed), or a host's grant store, refresh guard or suspension hold.
- `store-and-sync.md`: the store trait, sync orchestration, the outbox.
- `search.md`: the query AST/DSL, the search executor, projection→index rows.
- `search-coverage.md`: search result completeness, provider-search fallback.
- `mime.md`: MIME body extraction (`engine-mime`, `MessageBody`, body fetch/caching in `engine-provider`/`engine-sync`/`store-sqlite`).
- `html.md`: making message HTML safe to render (`engine-html`: sanitiser, inline `cid:` images, the strict-CSP reading document, dark-scheme transform and reflow, print page, link-scheme policy), or how a host renders it.
- `threading.md`: email threading (`Message.thread_id`, `Thread`, the message-id graph, the assignment inside the apply, `Engine::rebuild_thread_index`).
- `calendar-semantics.md`: timezones, recurrence, scheduling (iTIP/iMIP).
- `stalwart-harness.md`: the Stalwart Docker harness, seed fixtures, protocol smoke tests (`docker/stalwart/`, `crates/stalwart-harness`).
- `engine-api.md`: the host facade (`engine-api`) and the bindings/reference-host seams (UniFFI, C ABI, CLI host).

## Hard Rules

- Files must stay under 500 lines. Split by responsibility before crossing that limit. CI-enforced
  by [`scripts/ci/check-file-length.sh`](scripts/ci/check-file-length.sh).
- **Identifiers in fixtures and docs use reserved names, never a real domain:** `example.com` /
  `.net` / `.org` (RFC 2606 §3), anything under `.test`, `.example`, `.invalid` or `.localhost`
  (RFC 2606 §2), or the harness's `test.local` (RFC 6762). CI-enforced by
  [`scripts/ci/check-fixture-identifiers.sh`](scripts/ci/check-fixture-identifiers.sh).
  It gets broken during **live debugging**: the best fixtures are observed server bytes, and those
  carry the account owner's identity. A public repository keeps them for good (a force-push leaves
  the old commit served by SHA). Anonymise **as you write the fixture**: keep the byte *shape* (a
  fold that splits a parameter name must still split it) and replace only the identifiers. A real
  domain that is structurally required (Google's `<opaque>@google.com` iCalUID) goes in `exempt()`
  in that script, with its reason.
- Clippy's `cognitive_complexity` is an error at its default threshold of 25: a function over it is
  split, or carries an `allow` with its reason beside it.
- Prefer small, testable modules over broad abstractions.
- Do not add speculative features, knobs, or provider shortcuts.
- **No patchwork.** When a fix would put a second mechanism beside one that exists (another flag,
  marker, retry or special case for a job something already does), change or streamline the existing
  one so that it covers the case, and leave one. A refactor that a fix needs is part of the fix.
- **A change to how stored data is read raises the reader version of the scopes it affects**, and
  no other (`SyncScope::reader_version`; `store-and-sync.md`, "Reading a scope again when its
  reader changes").
- Do not refactor unrelated code. Mention unrelated issues in the final answer instead.
- Do not write provider-specific assumptions into generic types unless a primary spec or provider doc proves they are universal (see "Provider-neutral by default", a required step).
- Lock identity, sync, store, search, and recurrence invariants in tests before writing implementation code.
- Keep public Rust APIs idiomatic by defaulting to the Rust API Guidelines: <https://rust-lang.github.io/api-guidelines/about.html>.
- Use newtypes for identities and protocol-specific references. Do not pass raw strings where a type can prevent mixing account ids, provider ids, mailboxes, events, or cursors.
- Avoid `unsafe`. If unavoidable, isolate it, document `# Safety`, and add tests around the safe boundary.
- **`cargo clean` is a symptom, not a maintenance task.** If you clean to free disk, something is
  misconfigured; find it. The settings that keep `target/` small are `[profile.dev]` in the root
  [`Cargo.toml`](Cargo.toml); read `rust.md` → "Build time and disk" before changing a profile.
  Never put a build fix in the workflow file: a fix that lives in CI helps nobody building locally.
  The one exception: a `target/` bloated to tens of GB is slower than a cold build, and
  `rm -rf target` is then a legitimate one-time reset (`rust.md` → "When the gate is slow").

## Provider-neutral by default

A bug reported against one provider is a claim about **one provider**, not the scope of the fix.

**Before designing a fix for a provider-specific symptom, survey the same surface across every
adapter that has it** (`provider-jmap`, `provider-imap`, `provider-caldav` + CardDAV,
`provider-graph`, `provider-google`) and write the result down as a table. Do it *before*
proposing a fix; the survey routinely changes the fix.

**State the result in the final summary:** which providers share the gap, and whether the fix
landed in the neutral layer or in an adapter. If in an adapter, say why the others genuinely
differ. "I checked and they differ" is fine; not having checked is not.

The bar is highest for anything a **host can see**. A neutral verb, capability, error class, or
type crossing `engine-api` must describe the *problem*, not the provider that surfaced it. If a
host has to ask "which provider is this?", the engine has pushed its job outward.

Example: #93 ("a JMAP RSVP schedules no iTIP `REPLY`") produced two JMAP-scoped issues before a
one-`grep` survey showed conflict handling was detection-only on *every* provider and mail writes
had no guard at all. Both were superseded by #99, a neutral write result for all providers.

**The tell:** if a fix names a provider in its type, capability, error, or issue title, check
whether the other providers have the same hole.

## Documentation Currency

`docs/agent-guidance/` is the durable baseline, not a one-time sketch. A large or architectural change MUST update the affected guidance docs in the same change, so code and docs never drift:

- When a change alters a decision, a trait or type signature, a crate's responsibility, an invariant, or where something lives, reconcile every guidance doc that states otherwise.
- If a new decision supersedes a doc's wording, rewrite the wording and record the rationale when it is non-obvious. Code and docs disagreeing is a bug to fix.
- In the final summary, list which guidance docs you updated and why, or state that none needed changes.
- If the change came from a provider-specific symptom, the final summary also carries the cross-provider survey.
- A server departing from its RFC is recorded in [`docs/spec-deviations.md`](docs/spec-deviations.md), the one authoritative list, in the same change that copes with it; the code that copes cites the entry's id. The doc says how to add one.

## Test-Driven Workflow

- For Rust behavior changes, write or update tests before implementation.
- Aim for 100% meaningful coverage on Rust engine/model/search/sync logic. If a line is not worth testing, question whether it belongs.
- Every bug fix needs a failing test first.
- Every provider behavior needs a fixture or integration test tied to primary docs or an observed provider transcript.

## Handle what was observed, fail safe on the rest

**Code that handles a server's misbehaviour needs evidence that the misbehaviour happens.** Evidence
is a transcript from a real server (recorded as a fixture or reproduced by a live test), a
provider's own documentation, or a "MAY" or "SHOULD" in the governing specification that a named
server is known to use.

- **A fault that is only imagined gets the simplest safe ending, not a recovery.** Remove nothing,
  keep the cursor where it was or mark the pass unproven, and let the next pass try again. No retry
  ladder, no second strategy, no new cursor state for it.
- **Safety is one rule in one place.** Where an answer could be incomplete, one check decides
  whether a pass may remove local data, and everything else goes through it. A second guard for a
  case that check already makes harmless is not added.
- **A review finding of the kind "a server could answer X" is weighed the same way.** If X would
  lose or corrupt data, the fix is the fail-safe ending above, with one test. If X only costs a
  later pass, it is written down in the provider's guidance page and left.
- **A change that adds a second path for a job says in the same change when the first one goes**,
  and removes it there when it can. Two readers of one folder mean every rule is written twice.
- **Say what a recovery costs before writing it:** the lines, the states it adds to a cursor, and
  what a person loses without it. If that last answer is "one more pass", do not write it.
- **Two independent reviews at most for one change.** The first reviews the work, the second the
  fixes. If the second still finds something that would lose or corrupt data, stop adding guards:
  either the design is wrong (go back to it and make the rule one check in one place), or the
  findings are imagined faults (apply the bullets above). A third review is the owner's decision.
- **Watch the size.** Before filing, state the source lines the change adds and removes, tests and
  docs apart, and the functions whose cognitive complexity it raises above 25
  (`cargo clippy -- -W clippy::cognitive_complexity`, or `rust-code-analysis-cli -m` per function).
  A function over 25 is split or justified in the pull request. Per-function numbers do not show
  everything: new cursor states, new files and a second path are counted and named too.

## Test against the real server — non-negotiable

**Do not ship a provider feature or fix until it has run against that provider's real server.**
The offline fakes (`MockStream`, the JMAP fake executor, the Graph fixture-replay server) reply
with canned bytes **whatever request they receive**, so a green offline run proves the response
parsing and says nothing about the request (a malformed `UID FETCH`, a bad JMAP method, a wrong
CalDAV `REPORT` body). Coverage does not help: a line can be 100% covered by a test whose fake
would accept any bytes. Real servers reject what no spec reading predicts (Gmail 400s an unknown
label id, rewrites the caller's `Message-ID`, needs `/upload/` for `messages.insert`). Where
practical, also tighten the offline fake to assert the shape it was sent.

| Protocol | Real server | How |
|---|---|---|
| JMAP · IMAP · CalDAV · CardDAV | the Dockerized **Stalwart** harness (`docker/stalwart`) | `scripts/ci/stalwart-live.sh` / the `stalwart-live` skill; `crates/provider-{jmap,imap}/tests/live_*.rs` |
| CalDAV · CardDAV (a second implementation) | the **SabreDAV** fixture (`docker/sabredav`) | `crates/provider-caldav/tests/live_sabredav.rs`, `live_sabredav_contacts.rs` |
| CalDAV · CardDAV (a real deployment) | the **Nextcloud** fixture (`docker/nextcloud`) | `crates/provider-caldav/tests/live_nextcloud.rs`, `live_nextcloud_contacts.rs` |
| Gmail · Google Calendar · Google People | a **throwaway Google test account** | `tools/google-oauth` mints the token; `crates/provider-google/tests/live_*.rs` |
| Microsoft Graph | a **test Microsoft account** | `tools/graph-oauth` mints the token; `crates/provider-graph/tests/live_*.rs` and `src/fetch_window_live_tests.rs` |
| Zoom (meetings only) | a **test Zoom account** | a user token from the Zoom app's PKCE sign-in; `crates/provider-zoom/tests/live_zoom_meetings.rs` |
| IMAP/SMTP **SASL OAuth** (`OAUTHBEARER`, `XOAUTH2`) | a **throwaway Gmail account**; a **Yahoo test account** once its mail scope is approved | `tools/google-oauth token` (default scope `https://mail.google.com/`) and `tools/yahoo-oauth`; `crates/provider-imap/tests/live_imap_oauth.rs`. Both servers advertise both mechanisms (Yahoo's docs say otherwise), so the client's preference picks the mechanism. |

The live tests are env-gated, which makes them easy to forget. Before a provider change is done:

1. Run that provider's `live_*` tests, and **add one** when the change introduces a request shape or
   server behaviour no existing live test exercises.
2. **Capture the real response as a fixture** (`tests/fixtures/`, scrubbed of PII per that
   directory's README) and wire it into an offline test.
3. **Prove the new check can fail:** revert the fix, watch the test go red, restore.
4. **A live test that asserts an *absence* must first prove it is not something we failed to
   send.** Send the request that *asks* for X, show the difference, and pin **both** directions. A
   cross-protocol control arm is not this proof. (#93 recorded "Stalwart sends no iTIP `REPLY`" as
   server behaviour when `provider-jmap` had never sent `sendSchedulingMessages`; see #102.)
5. If a live run genuinely cannot be done, say so explicitly in the PR and name what is unverified.

## Parallel work on one machine

Worktrees share one CPU, memory, and set of harness servers; three gates at once took 20–40 min
each instead of 7.

- **One full gate at a time on the machine**, queued behind a lock (`flock <lockfile> <gate>`), and
  `CARGO_BUILD_JOBS` below the core count while more than one build runs.
- **While iterating, test and lint only the crates you touched** (`cargo test -p`,
  `cargo clippy -p … --all-targets --all-features`). The full gate runs once per branch, before
  the push.
- **Gate a branch in its own checkout**; use a second worktree for the branches below the top of a
  stack rather than checking them out in turn.
- **The tests run once per gate:** on a busy machine, the `cargo llvm-cov` run plus
  `cargo test --doc` can stand in for the plain `cargo test`. Alone on a machine, run the gate as
  written.
- **Keep the compiler cache on** (`rust.md` → "Share the compile work with kache"), coverage included.
- **Before splitting work into streams, list the files each will touch.** Parallel streams keep
  meeting in: the `Provider` trait and its `Box` forwarding (`engine-provider/src/provider.rs`,
  `boxed.rs`); the tables of `providers.md` and the account table of `stalwart-harness.md`; the ids
  of `docs/spec-deviations.md` (assign a new id at merge time); files near the 500-line limit; a
  type both streams need. Land shared pieces first as a small PR, or run those streams one after
  another.

## Stacked pull requests

**Chained work goes in a stack, not in parallel PRs off `main`.** A PR that depends on another
sets its base to that branch (`gh pr create --base <the-branch-below>`), and the stack merges
bottom-up. Otherwise B's diff silently carries A's commits, and once A squash-merges every PR
above it conflicts.

⚠️ A correct `--base` is not a stack. Register it in the same step that opens the PRs:

```sh
gh stack link <bottom-branch> <next> … <top-branch>   # bottom-up, trunk-most first; idempotent
```

Run every `gh stack` command non-interactively: `view` needs `--json`, `submit` needs `--auto`,
and `init`/`add`/`checkout` need their branch names as arguments, or they hang on a prompt.

**When a branch below merges by squash**, rebase the rest past it naming the old base
(`git rebase --onto origin/main <old-base-sha> <branch>`, then the next branch onto that), and gate
again before the force-push.

## Required Verification

**Run this full gate and make it pass before every `git push`.** It mirrors the CI "Format, lint,
build, test, docs" job exactly; the reasons behind each line are in `rust.md` → "Why the gate is
shaped this way".

```sh
scripts/ci/check-file-length.sh       # every tracked *.rs must be <= 500 lines
scripts/ci/check-fixture-identifiers.sh   # no real domains in fixtures or docs
scripts/ci/check-dav-id-construction.sh  # provider-caldav builds every DAV id from a DavHref
scripts/ci/fmt.sh                     # fix formatting first, on the nightly CI pins
export CARGO_BUILD_WARNINGS=deny      # match CI: warnings are errors
scripts/ci/fmt.sh --check             # must now be clean
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo build --workspace --all-features
cargo test --workspace --all-features
cargo test --config 'profile.dev.package.engine-core.debug-assertions=false' \
  --all-features --lib -p engine-core -p engine-provider -p provider-graph -p provider-jmap
cargo doc --workspace --all-features --no-deps
```

- **Format on nightly, then verify.** `rustfmt.toml` uses nightly-only options, which stable
  silently ignores; CI pins `nightly-2026-10-28` (`.github/workflows/ci.yml`). rustfmt does not
  reformat inside macro bodies, so hand-wrap long lines in `try_stream!` / `async_stream!`.
- **Everything else runs on the channel in [`rust-toolchain.toml`](rust-toolchain.toml).** Bumping
  it is its own PR. It is not the MSRV (`rust-version` in `Cargo.toml`).
- **Deny warnings with `CARGO_BUILD_WARNINGS=deny`, never `RUSTFLAGS="-D warnings"`**, which
  doubles every artifact in `target/`.
- **The second `cargo test` checks the redacted `Debug`** of ids and cursors
  (`engine_core::redact`). Add a crate to its `-p` list when one of its types uses
  `redact::Content`.
- **`--all-features` is required**: without it 59 of 91 test binaries are not built, and a suite
  that does not run reads like one that passed.
- **Never point two checkouts at one build directory** (`build-dir`, `CARGO_TARGET_DIR`): Cargo
  hands one the other's binaries. Share compile work through kache instead.

### Coverage (catch a dip before the PR)

The line-coverage floor and the per-diff patch target live only in **`codecov.yml`**
(`coverage.status.project.default.target`, `…patch.default.target`). The offline metric excludes
the live/harness tests and `dav-cli`, mirroring CI's `COVERAGE_IGNORE`:

```sh
cargo llvm-cov clean        # profile data of an earlier run would be counted again
cargo llvm-cov --no-report --workspace --all-features
threshold="$(yq '.coverage.status.project.default.target' codecov.yml | tr -d '%')"   # single source
cargo llvm-cov report --fail-under-lines "$threshold" \
  --ignore-filename-regex 'stalwart-harness/|dav-cli/|provider-jmap/tests/|provider-imap/tests/|provider-caldav/tests/|provider-graph/tests/'
```

New/changed lines must clear the patch target too. Drive a provider's thin HTTP/TLS transport with
a mock HTTP server / fake executor rather than leaving it to the live tests (`provider-jmap`'s
`lib_tests.rs` + `watch_tests.rs` are the pattern). Uncovered lines:
`cargo llvm-cov -p <crate> --all-features --show-missing-lines`.

If a command cannot run, say exactly why and what remains unverified.

## Breaking changes

Don't be afraid to make breaking changes. We're in early product development and prefer
a breaking change over workarounds/patchwork if that's cleaner for the future.
Just make sure to ask the developer if it's OK for you to make that breaking change
before actually implementing it.
