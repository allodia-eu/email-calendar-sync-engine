# OAuth for hosts (`engine-oauth`)

Read this before working on `engine-oauth`, or on a host's grant store, refresh guard, suspension
hold or token log.

A host that signs people in with OAuth needs the same hard parts as every other: the checks on the
redirect, finding the endpoints of a server nobody registered with, and above all keeping a grant
alive whose refresh token is good for one use. `engine-oauth` is those parts. **No adapter and no
other engine crate depends on it**: an adapter asks a `CredentialSource`, and what stands behind
that is the host's (`docs/design/credential-source.md`). A host that has a broker or an
administrator's credential never links this crate.

Nothing in it names an issuer, a product or a client id. Those, the scopes, the registered redirect,
the storage and every word a person reads are the host's. An issuer that needs special treatment
gets a general rule or a host's setting, never a branch on its name.

## Signing in

`Discovery` (or the host's own table) → `ClientConfig` → `SignIn::begin` → the host opens
`PendingSignIn`'s URL → the host hands the raw callback URL to `SignIn::complete` → `TokenSet` →
`Grant::sign_in`. Nothing waits for a person, so nothing is awaited across a foreign-function
boundary while a browser is open. A web host keeps the state and the verifier sealed, single-use and
bound to the browser, and rebuilds the request with `PendingSignIn::from_stored`.

- `state` is compared before anything else in the redirect is believed, an `error` included. A
  repeated parameter is refused. An `iss` that names another issuer ends the sign-in (RFC 9207).
- PKCE is `S256` always.
- Endpoints are `https`, or `http` on loopback.
- A document from elsewhere never leads to a loopback address or `localhost` as written: discovery
  follows such a URL only when the URL the host gave was one itself. A **name that resolves** to
  this machine is not seen there, and only `PublicOnly` refuses it.
- `AddressPolicy` says which addresses may be connected to, for discovery, registration and the
  token endpoint. An app on a person's device uses `Any`, since a mail server on the office network is
  a mail server. **A host on a server uses `PublicOnly`**: a stranger's metadata must not send it
  into its own network. It judges what a name resolves to, and does not use the environment's proxy.
  A self-hosted server whose issuer is on a private network needs `Any`, and then trusts the
  servers its users name.
- A protected resource's document is used only when the resource it describes is on the origin
  that was asked. RFC 9728 §3.3 wants the exact URL; servers answer for their root or a session URL.
- **A new sign-in without a refresh token does not replace a stored one**
  (`GrantError::NoRefreshToken`). Issuers leave it out for somebody who has consented before, and
  the crate cannot tell whether the same person signed in: throwing the stored one away loses a grant,
  and keeping it could join one person's refresh token to another's access token. The host asks again
  with what makes this issuer give one (`prompt=consent` at many). Where the issuer never gives one
  again, it calls `sign_out` and then `sign_in` with the same `TokenSet`, which needs no second round
  through the browser. That erases `host_data`, so the host passes its document again.
- **The ID token is not validated.** `TokenSet::unverified_id_token` says so. A host that signs
  people in by it uses a maintained OpenID Connect verifier.

## The token client

Every token request has a connection of its own, with no pool, is never repeated, follows no
redirect, and ends after 60 s. That is why it does not use `engine-http`'s send funnel, which
repeats a `429`: a refresh token is presented once per attempt, and a second copy that a library
sent on its own would look like theft to the issuer. `scope` is left out of a refresh unless
`TokenEndpoint::with_refresh_scope` says otherwise; RFC 6749 §6 permits both.

A refresh runs a **commit** on the connection, once it is up (TLS included) and before the first
byte of the request. It writes `sending` to the record, and only over the record as it was judged
under the guard: if another process has presented the token or stored an answer since, the guard was
not one. If the write fails or does not apply, the connection is closed with nothing sent.

## Keeping a grant: who, when, and in which order

`Grant` keeps one stored record. `access_token` gives a token that works, `access_token_refused` is
for a `401`, `access_token_at_start` is called once when a host starts, and `standing` says what to
show. `attempt.rs` holds one attempt: hold off suspension, take the guard, read the record under it,
connect, commit `sending`, send, store the answer if the record is still the one it answers, release,
and only then hand the token out. **A host that ends calls `Grant::finish` first**: a refresh begun
behind a caller's back dies with the runtime.

A store that refuses the answer (`settle.rs`) is asked again for 20 s, with at most a second
between two tries and 2 s for the last, and with the guard still held, so that no other process
presents the token this answer replaced. After that the guard goes, the caller gets
`GrantError::Store` with the store's own last reason, and a task goes on trying, at last once a minute,
whether or not anybody calls. Each of its writes has a suspension hold and at most 20 s.
`Grant::finish` has a hold too, tries as long as an attempt does, and says `Suspending` when the
system gives no time.

An answer with **another refresh token** is stored over whatever else happened to the one it
replaces, since it exists nowhere else. Any other answer is stored only over the very state its
request left: a write that landed and reported a failure does not count a refusal twice, and an old
access token does not replace a newer one. An answer that finds the record gone, another's or
overtaken is `AttemptResult::Dropped`: its scopes are not those of the sign-in there is.

The schedule is `schedule.rs`, a pure function of the record and the clock:

| After | The next attempt |
|---|---|
| tokens | in the last quarter of the access token's life |
| no readable answer (a `5xx` other than `503` is none), or a process that died waiting for one | at once, then after 5, 15, 30, 60 and 300 s, then every 15 min |
| a refresh token whose access token did not arrive | after 5 s |
| tokens that came after such a silence | not for 2 min: a stray copy may still arrive |
| a refusal of the grant | after 1 min, then every 10 min; after a silence, on that faster schedule |
| a server's `401` on the access token | now, or once the token is 2 min old |
| `429` or `503` | when the issuer says, up to 1 h; after 1 min if it does not say |
| an error the issuer calls temporary | after 1 min |
| any other error | after 10 min |
| a connection that did not come up | after 10 s; nothing is stored |
| a person is being asked to sign in | every hour, and at each start |

**A person is asked** (`Standing::SignInAgain`) when no access token works and either the grant was
refused three times, the last at least an hour after the first, or the issuer has answered with
other errors for a day. A success withdraws it. Everything before that is `Standing::Waiting`: an
issuer refuses a token it accepts an hour later often enough that one refusal proves nothing.

**What can still be lost**, at an issuer that forgives no repeat or only for a while:

- The issuer processed a request and its answer never arrived.
- A stray copy of an unanswered request arrives after the 2 min pause, or after the issuer's window for
  a repeat. Nothing bounds how long a network keeps one.
- The store of one process refuses the answer for over 20 s, and another process, whose store works,
  presents the old token before the first has stored it. Or the first process ends before then.
- A machine sleeps between storing that the token goes out and the first byte of the request, for
  longer than its claim lives. Another process may have refreshed by the time it wakes, and the old
  token still goes out.
- A guard that is not one: a claim shorter than `LONGEST_HOLD`, or a lock that lets a second holder of
  the same process in. Two requests can then be on their way at once.

An issuer that answers a repeat by **revoking** may end the person's sessions on other devices with
it. That is accepted: the repeat is what saves the grant at every other issuer.

**What never leads to a question.** An issuer that only ever answers `5xx`, or `200` with an error or
without tokens, gives no readable answer. The grant is tried every 15 min and stays "waiting".

**One token for every server.** A `401` from any server marks the access token as refused for all of
them, and it is replaced once it is 2 min old. A server that refuses tokens others accept therefore
keeps the others waiting for up to 2 min per token, and one that refuses every token does so again
for each. A host that knows a server to be at fault does not report its refusals.

**Clocks.** A stored time in the future ends its wait, so a clock set back cannot park a grant, and a
first refusal dated in the future starts its hour again. A clock put **forward** between refusals does
shorten the hour: the third refusal can then ask at once. The grant is still tried, and a success
takes the question back.

## The record

One JSON object in UTF-8, always replaced whole. Integers and times (seconds since 1970) are 0 to
2^53−1 without a fraction or an exponent. `GrantRecord` reads and writes it; a host needs it only to
move credentials it already has (`GrantRecord::new`).

| Member | Meaning |
|---|---|
| `v` | the format, 1 |
| `generation` | raised by each new sign-in, never by a refresh; at least 1 |
| `refresh_token` | absent for a credential that is no grant |
| `access_token`, `obtained_at`, `expires_at` | all three or none |
| `access_refused` | a server refused that token before it expired |
| `sending` `{tries, last}` | the refresh token went out this often with no readable answer known |
| `refusals` `{count, first, last}` | since the grant last worked; forgotten a week after the last |
| `recovered_at` | when tokens came after a silence |
| `not_before` | the issuer or an error asked to wait until then |
| `failing_since` | the start of an unbroken run of errors that are no refusal; forgotten after a week |
| `notice` | a person is being asked |
| `host_data` | a string of the host's, carried and never read |

- A `v` above ours is **newer**, whatever else is wrong: nothing in it is presented and nothing
  replaces it. Anything else outside the format, a name that occurs twice at any depth included, is
  **unreadable**, and a new sign-in may replace it.
- Unknown members are kept while the refresh token is the same, and dropped with it.
- An answer is written only over a record with the generation **and** the refresh token it was asked
  with. That fences a late one off from a sign-out, a new sign-in and another process.
- The scopes a refresh answer names are not in the record. They reach the host with
  `AttemptResult::Refreshed`, and a host that needs them keeps them in `host_data`.

## What a host provides

| Port | What it must promise |
|---|---|
| `GrantStore` | `replace` is one atomic step against every thread and process that shares the store. After a kill at any point `read` gives the whole old or the whole new record. A failed read is an error and **never** "none". Bytes are never logged. A store whose entries are too small keeps two self-checking slots. One whose calls block reads on its own thread, decides on the caller's, and writes on the condition that the bytes are unchanged. |
| `RefreshGuard` | one holder among everything that shares the store, **two holders in one process included** (a POSIX `fcntl` lock does not shut those out), released by the death of its process: a file lock, not a flag in a file. Machines that share only a database use a claim that the next one waits out, living at least `LONGEST_HOLD` (3 min). |
| `SuspensionHold` | where the system suspends processes, time to work in, or a refusal. Its `Awake` says how much is left (nothing is presented with under 10 s) and when it ends. The attempt, or the later write of an answer, is then dropped, the guard let go of, and the time after it. |
| `Clock` | wall-clock time; `SystemClock` unless a test needs another. |
| `RefreshObserver` | optional: one call per attempt, for the host's log. `unanswered_before` above 0 with its result is how a host learns whether an issuer forgives a repeat. |

The library keeps itself to `LONGEST_HOLD` by a clock that may stand still while a machine sleeps. The
conditions on both writes are for that case: whoever was overtaken before it stored that the token
goes out presents nothing, and of two answers the first stored wins. A sleep after that write is what
they do not cover.

The guard is not taken for a sign-out, a new sign-in or a change of `host_data`; they never wait for
a network.

**Mapping to `ProviderError`** in a `CredentialSource` over a grant: `SignInAgain`, `SignedOut`,
`NotRenewable` and `Record` are `authentication`; the rest is `retryable` (`tests/grant/broker.rs`). A `Waiting` from
`access_token_refused` is `None`, "no replacement".

## Tests

`tests/grant/` runs grants against an issuer on loopback that behaves in each of the five ways
issuers treat a replaced refresh token (never replaced, the same successor for a while, a new
successor for a while, refused, revoked), and loses, garbles or cuts answers on request.
`issuers.rs` runs every order of three faults against each. `killed.rs` (Unix only) kills a real
process at every step of a refresh and of a sign-out, over a record and a lock in files, and names
the cases in which a person has to sign in again. A change to the schedule changes the
table above and `schedule_tests.rs` with it.

No live run belongs to this crate: whether an issuer forgives a repeat can only be learnt by
spending a real grant. A host's store is tested by killing a process inside `replace`; the ports are
traits so that such a test needs no network.
