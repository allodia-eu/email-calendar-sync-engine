# Rust Guidance

This repo treats the Rust API Guidelines as the default review standard:
<https://rust-lang.github.io/api-guidelines/about.html>

Use the checklist during API review:
<https://rust-lang.github.io/api-guidelines/checklist.html>

## API Design

- Follow Rust casing and naming conventions: modules/functions/methods in `snake_case`, types/traits in `UpperCamelCase`, acronyms like `Jmap`, `Imap`, `Uuid`.
- Use `as_`, `to_`, and `into_` according to conversion cost and ownership.
- Getter methods should usually be named after the field, not `get_*`.
- Public types implement useful common traits where correct: `Debug`, `Clone`, `Eq`, `PartialEq`, `Ord`, `PartialOrd`, `Hash`, `Default`, `Serialize`, `Deserialize`.
- Public errors must be meaningful. Prefer structured error enums with clear variants over stringly errors.
- Public structs should normally have private fields plus constructors/builders that preserve invariants.
- Use sealed traits when downstream implementations would constrain future evolution.
- Expose intermediate results when it avoids duplicate expensive parsing, normalization, or network work.

## Type Safety

- Newtype all ids and provider references: `AccountId`, `MessageId`, `EventId`, `MailboxId`, `CalendarId`, `ProviderKey`, `SyncStateId`.
- Do not use boolean parameters for behavior choices. Use enums or dedicated option types.
- Use `bitflags` only for true bitset flags. Do not force free-form provider keywords into fixed enums.
- Preserve provider-native data in explicit raw types, such as `RawMime`, `RawIcal`, and `RawJsCalendar`.
- Avoid `Option<T>` when the absence has multiple meanings; use an enum with named states.

## Documentation

- Every public module has crate/module docs explaining scope and invariants.
- Public fallible functions document `# Errors`.
- Public panic paths document `# Panics`.
- Unsafe functions or unsafe trait impls document `# Safety`.
- Rustdoc examples should use `?` rather than `unwrap`.

## Toolchain

One pinned Rust version builds this repo everywhere: the channel in `rust-toolchain.toml`. rustup
honours it for every cargo invocation inside the checkout, and CI parses the same file, so a
version bump is a one-line edit there (in its own PR, see "Why the gate is shaped this way"
below) and never a YAML edit. The sole exception is `cargo fmt`, which runs on the pinned nightly
because `rustfmt.toml` uses nightly-only options. `rust-version` in the root `Cargo.toml` is a
separate thing: the MSRV floor the crates promise, not what CI builds with.

## Build time and disk

`cargo clean` is a symptom, not a maintenance task. If you are cleaning to free disk, something is
configured wrong — find it instead. A clean throws away the cache that separates a 30-second
rebuild from a five-minute one, so a workflow that needs one regularly pays that toll over and over.

The default is the trap. rustc emits full debug info (`debug = 2`) for **everything**, dependencies
included, and nothing in a stock workspace turns it down. Measured on a Surface Pro X (SQ1, 8
cores, arm64), `cargo test --workspace --all-features --no-run` from an empty target dir:

|                                      | before | after |
|--------------------------------------|-------:|------:|
| Cold build                           |  4m51s | **3m18s** |
| `target/` after that build           |  11 GB | **3.7 GB** |
| Rebuild after touching `engine-core` |    64s | **29s** |

Of that 11 GB baseline, 4.4 GB was PDBs under `debug/deps` — six test binaries carried one over
120 MB apiece — and another 4.4 GB was `debug/incremental`, most of it the same information again.
Running the whole gate (clippy + build + test + doc are separate unit graphs) now lands at 4.8 GB,
with 1.0 GB of PDBs.

The fix is the `[profile.dev]` block in the root [`Cargo.toml`](../../Cargo.toml) — our crates at
`line-tables-only`, dependencies at `debug = 0`. The rationale is written there; the short version
is that a panic backtrace needs a file and a line (which `line-tables-only` keeps) and a debugger
needs the rest (which nobody here uses on `rustls` or bundled SQLite). Read that comment before
changing it, and note that the other common reading of "optimize the dependencies" —
`[profile.dev.package."*"] opt-level = 3` — makes builds *slower*, not faster.

Two things this deliberately does **not** break, both verified rather than assumed:

- **Coverage.** `cargo llvm-cov` is source-based: `-C instrument-coverage` embeds the region map in
  the binary and `llvm-cov` never reads DWARF. `cargo llvm-cov -p engine-core --all-features
  --summary-only` returns identical figures either side of the change.
- **Backtraces.** `line-tables-only` is exactly the level that keeps file and line in a panic.

Need a real debugger? `cargo build --profile debugger` gets full info, and lands in
`target/debugger/` so it doesn't evict the warm `debug/` cache.

If the loop still drags on Windows, one per-machine win that must **not** be committed (it is true
of one box, not of a contributor's or a runner's): link with `lld-link.exe` via a
`.cargo/config.toml` in a parent directory of the checkout, as the product core's
`docs/debugging.md` describes.

### Worktrees each build their own `target/`

A `.claude/worktrees/*` checkout is a separate Cargo workspace and builds in a `target/` of its
own: its first build compiles the whole dependency tree, and it holds several GB from then on.
Removing the worktree removes its build with it.

Do not point checkouts at one shared directory to save that, by `build-dir` or `CARGO_TARGET_DIR`.
This repository did, and stopped. Cargo names a workspace crate's artifact, and the fingerprint
guarding it, from the workspace-relative path, so every checkout collides on one entry and
freshness comes down to mtimes against a relative file list: a checkout whose sources predate
another checkout's last build is handed that checkout's binary, and a suite reports `ok` for an
assertion this tree cannot satisfy. Keeping that safe took a claim-and-clean step in front of the
gate that rebuilt this repository's crates on every switch and covered nothing typed by hand.

### Share the compile work with kache

Sharing the work between worktrees is a compiler cache's job, and only one that keys on content
with each checkout's paths mapped away helps. [kache](https://github.com/kunobi-ninja/kache) does:
it maps the workspace, target directory and Cargo home to placeholders before hashing. sccache keys
on absolute paths, and every rustc call names the build directory, so it misses across worktrees.
Set kache up once per machine; `kache init` writes the `rustc-wrapper` into your own
`~/.cargo/config.toml`, which is where it belongs, since a tracked one would break every build
without it, CI's included:

```sh
cargo install kache --locked
kache init
kache doctor --probe        # compiles a throwaway crate and proves a local hit
```

Nothing depends on it: a build without it is the same build, only slower.

A cold `cargo build --workspace --all-features` in a fresh `.claude/worktrees/*` worktree, its
`target/` empty, on Windows arm64 with Defender's real-time scan off:

| | |
|---|---|
| no cache (`RUSTC_WRAPPER=`) | 115 s |
| kache, filled by the main checkout's gate | **51 s**, 145 crates hit, 2 missed |

Two things decide whether a worktree hits:

- **The same cargo configuration.** A worktree under `.claude/worktrees/` also reads the main
  checkout's [`.cargo/config.toml`](../../.cargo/config.toml), so an array there is passed twice
  and no hash matches; that file keeps every value a string for that reason.
- **What kache can cache at all.** On Windows it does not cache a link, so test binaries and
  executables are linked in every worktree, and MSVC's `cl.exe` passes through, so `ring`'s and
  bundled SQLite's C is compiled every time. macOS and Linux cache executables and build scripts as
  well, which is why nothing compiled may carry an absolute path from `env!`
  ([`.cargo/config.toml`](../../.cargo/config.toml) says how to read one instead).

When a result cannot be squared with the diff, rule the cache out by running that build with
`RUSTC_WRAPPER=` set to nothing. `kache explain <crate>` says why a crate missed, and
`kache key explain` / `kache key diff` (kache 2.2) name the key inputs that differ between two
invocations, a remap prefix or a path among them.

**Coverage is not a reason to turn the cache off.** Measured on Linux with kache 2.2:
`cargo llvm-cov -p engine-core --all-features` run without kache, with it, and with it in a second
worktree at the same commit reported the same totals and the same file list each time. The
dependencies came from the cache, and the instrumented workspace crate was compiled in each
checkout, so a cached unit cannot carry another checkout's source paths into the report. A total
that looks wrong, or counts every line about twice, is stale profile data in
`target/llvm-cov-target` from an earlier run of other code: `cargo llvm-cov clean` (the whole of
it, not `--workspace`) before measuring. Running with `RUSTC_WRAPPER=` instead only rebuilds
everything from source and hides the real cause.

Two settings in your own kache config pay off once several worktrees build here:

- **A cache budget that holds what the worktrees share.** The default is 5% of the disk, capped at
  100 GiB; with three worktrees building, a 47 GiB budget evicted 11.8 GiB in one afternoon, the
  shared dependencies included. `kache config set cache.local_max_size 100GiB`.
- **`kache config set cache.auto_clean_superseded_executables 2`** keeps the two newest builds of
  each test binary, which is the ballast "When the gate is slow" below measures. Its
  daemon ranks builds by when Cargo last wrote them, so a test built under several feature sets
  may be relinked once.

## The gate

The commands are in `AGENTS.md` → "Required Verification". This section is why they are written
that way, and what to check when they are slow.

### Why the gate is shaped this way

- **Format first, on the pinned nightly.** Skipping `cargo fmt` (or running `--check` without
  fixing) has failed CI on many PRs; a freshly hand-written line that overflows the width is the
  usual culprit, and CI catches it even though the code compiles. The workspace
  [`rustfmt.toml`](../../rustfmt.toml) uses nightly-only options (crate-granular grouped imports,
  `wrap_comments`, `style_edition = "2024"`, `error_on_line_overflow`, …), so a plain stable
  `cargo fmt` silently ignores them. CI pins the nightly so its output is reproducible locally;
  bump that pin **and** re-run fmt when adopting a newer nightly. `rustfmt` does not reformat
  inside macro bodies, so a long line inside `try_stream!` / `async_stream!` trips
  `error_on_line_overflow` and has to be hand-wrapped.
- **The toolchain bump is a standalone PR** because a new release can add default-warn lints, and
  the workspace denies all warnings: the bump is where those get fixed, rather than a red build on
  someone's unrelated change.
- **Warnings are denied through Cargo, not `RUSTFLAGS`.** `CARGO_BUILD_WARNINGS=deny` (Cargo's
  `build.warnings`) fails any build, clippy, test or doc run in which one of this workspace's
  crates emits a lint warning, including one replayed from a crate that was already built.
  `RUSTFLAGS="-D warnings"` does the same job but is part of every unit's fingerprint,
  dependencies included: measured on `engine-http`, turning it on recompiled all 129 units, and
  turning it off again compiled none, because the two settings keep **two complete sets of
  artifacts** side by side. `build.warnings` changes no fingerprint, so the gate and a hand-typed
  command share one set.
- **The second `cargo test` is the redacted `Debug`.** An id's or a cursor's own `Debug` prints its
  value only where engine-core is built with debug assertions (`engine_core::redact`,
  `modeling.md`), so the plain test run only ever sees the shown form, and an impl reverted to
  `#[derive(Debug)]` would stay green. This run builds engine-core without them and runs the unit
  tests of the crates whose types use `redact::Content`. The override names engine-core alone,
  because it is engine-core's build that decides, which keeps the third-party dependency tree
  shared with the first run (one extra build of the workspace crates, about 300 MB). It goes
  through `profile.dev`, whose `package` overrides `profile.test` inherits (see the comment in the
  root [`Cargo.toml`](../../Cargo.toml)), so it reaches every unit of the run.
- **`--all-features` is not decoration.** A plain `cargo test --workspace` builds 32 test binaries
  here; with `--all-features` it builds 91. The difference is whole suites, the scale fixture's
  among them, that simply do not run.
- **Every checkout builds in its own `target/`**; see "Worktrees each build their own `target/`"
  above.

### When the gate is slow

The suite runs in **under 20 seconds**. Everything else a `cargo test --workspace --all-features`
costs is building 96 test binaries and *starting* them, so a slow gate is a machine problem, not a
test problem. Measure before assuming otherwise:

```sh
grep -c "^test result:"   run.log   # suites finished, out of ~96
grep -oE "finished in [0-9.]+s" run.log | grep -oE "[0-9.]+" | awk '{s+=$1} END {print s" s"}'
```

Three things have each cost multiples here, none of them visible in a profiler:

- **macOS Gatekeeper, which is usually the biggest.** `syspolicyd` assesses every locally built
  executable the first time it runs, hashing the whole file, and `XProtectService` scans it too.
  96 freshly linked test binaries means 96 first-run assessments, in another process: low CPU in
  yours, constant disk reads, nothing to profile. One measured run was **35.8 minutes wall for
  19.3 seconds of tests.** The fix is Apple's developer exemption and is per-machine: **System
  Settings → Privacy & Security → Developer Tools**, add the app that *hosts* the build (the
  terminal, or the editor you launch it from), then restart it. The exemption follows the
  responsible process, so it covers cargo, rustc and every test binary under it; nothing can be
  registered per binary, since their hashes change every build. It does not disable Gatekeeper;
  `spctl --master-disable` is not the answer. Same commit, same 19 crates rebuilt, before and
  after: **35.8 min → 7.8 min.**
- **Debug info in the profile that actually builds**: see the `[profile.test]` comment in
  [`Cargo.toml`](../../Cargo.toml). Setting it on `dev` alone does nothing for `cargo test`.
  Measured **368s → 149s** on `--no-run` after touching one crate.
- **Artifacts nothing reclaims.** Cargo prunes neither `target/debug/incremental` (a session dir
  per compilation context) nor superseded test executables: one day of iterating left a **34 GB**
  target holding **412** executables, on a disk at 96%. Measured, same commit, same trigger of 19
  recompiled crates:

  | target | wall | user | sys |
  |---|---|---|---|
  | 34 GB, disk at 96% | **479 s** | 83 s | 239 s |
  | 3.9 GB, disk at 88% | **21.7 s** | 43 s | 43 s |

  The first was waiting, not building. A **cold** build of all 189 crates from an empty target
  took **57 s**, so the bloated warm cache was 8× slower than no cache at all. `rm -rf target` is
  therefore a legitimate one-time reset once the dir has bloated; the advice against cleaning
  applies to a *healthy* target. It regrows fast (two builds took 3.9 GB back to 7.0 GB), so this
  is periodic; kache's `auto_clean_superseded_executables` (above) slows it down.

## Measuring at scale

The test suite's mailboxes hold single digits of messages, so every claim it makes about
correctness it makes about none of the costs. A read that scans the whole mailbox and a read that
seeks an index are indistinguishable at four messages; at four hundred thousand they are the
difference between an app that opens and one that does not. `crates/mailbox-fixture` is the
mailbox that tells them apart.

```sh
cargo bench -p mailbox-fixture                          # 10k messages — while iterating
ENGINE_BENCH_SCALE=100k cargo bench -p mailbox-fixture  # what CI runs
ENGINE_BENCH_SCALE=400k cargo bench -p mailbox-fixture  # the ~20 GB mailbox, opt-in (minutes)
```

Eight operations, each on a path a user waits on: the first page of the list, the deep window
behind it, completing the shown conversations, a flag-only apply, a page of a sync, a cold open,
the thread-derivation pass that runs after **every** account sync, and the list read a user takes
*while* that page is committing. Beside criterion's own statistics the run prints one table —
`n / p50 / p90 / p99 / max` — because the numbers that decide whether a mail list feels broken are
the tail ones, and a mean hides them.

That last one is there because the other seven each have the store to themselves, which is the one
condition a mail client is never in. A change that lets reads and writes overlap does not move a
single uncontended number, so without `mixed/read_under_apply` it would be unmeasurable — and an
improvement nothing can measure is one nothing can keep. Any concurrency work belongs beside a
bench that would notice it going away.

Three properties make those numbers mean something, and all three stop being true the moment
somebody "optimizes" the fixture:

- **It is deterministic.** A seed fixes the mailbox byte for byte, so a baseline captured today is
  comparable with one captured after a refactor. Two runs measuring two different mailboxes would
  report the difference between them as a regression.
- **It reaches the store through the ordinary sync path** — one provider per folder, then claim,
  project, apply, release. Inserting rows behind the engine's back would make the store look faster
  than any sync could ever be.
- **It is conversation-shaped and IMAP-shaped.** Real reference graphs across six folders, so a
  thread read is a thread read; one scope per folder, so the per-scope loop a windowed read pays
  for is actually paid. A JMAP-shaped fixture is a single `Email` scope and would hide it.

Reading the table needs one habit: **compare across sizes, not against a number you remember.** An
operation whose p50 grows tenfold from 10k to 100k is linear in mailbox size; one that does not
move is not. That ratio is the finding — the absolute milliseconds belong to whichever machine
happened to run it. The `n` column says how far to trust the p99 beside it.

A host reduces its own logged durations to this same table, against whatever mail a user actually
has. A change that improves the fixture and not the host's log has optimized something nobody
waits on.

## Linting

Code should be clean under:

```sh
cargo +nightly fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc --workspace --all-features --no-deps
```

Do not silence lints unless the suppression is narrower than the code it protects and includes a reason.

## File Shape

- Keep files below 500 lines.
- `mod.rs` files should wire modules, not hold large implementations.
- Prefer one responsibility per file: identities, recurrence, provider keys, query AST, sync cursor, etc.
- Tests may live next to code for pure model logic; larger fixture suites should live under crate-level `tests/`.

