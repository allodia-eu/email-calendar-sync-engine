# Waiting on a silent server

**Every wait on a server is bounded by one of four categories in
`engine_provider::Deadlines`, and every transport uses the same values.** A server that
accepted the connection and then says nothing (a paused process behind a port forwarder, a
captive portal, a stalled middlebox, a NAT mapping that died) reports nothing either. Left
unbounded, a sync holds its lane and a send sits in no queue anyone can retry or edit.

## The bounds

`Deadlines::STANDARD` is the one value. A host cannot choose another: each figure is a
judgement about servers rather than about a device, and a bound tuned per platform would make
one provider's silence a failure on one device and a hang on another. The suites need no
other value either, because they run on tokio's paused clock.

| Category | Value | What it bounds | Why this value |
|---|---|---|---|
| `dial` | 30 s | each of the TCP connect (name lookup included on HTTP) and the TLS handshake | A few round trips to a server that is up. Unbounded, a connect waits out the OS's SYN retries (over two minutes on Linux) and a handshake waits forever. |
| `reply` | 1 min | an answer the server owes to a request it has in full: a greeting, each line of an IMAP response, each SMTP reply before the message, the head of an HTTP response | Servers answer an interactive client in well under a second. RFC 5321 §4.5.3.2's five minutes are written for relays between busy MTAs. |
| `stall` | 1 min | each piece of a transfer under way: each read of a body, each 8 KiB (IMAP, SMTP) or 16 KiB (HTTP) piece of a body being sent | A bound on silence, never on size, so a large body that keeps moving is never cut off. |
| `submission` | 10 min | the answer to a request that submits a message: SMTP's reply to the final `.`, a JMAP `EmailSubmission/set`, a Graph `sendMail`, a Gmail `messages.send` | RFC 5321 §4.5.3.2.6. The server may still be filtering, and this is the one wait whose expiry cannot say what happened, so a shorter bound asks the user "did it send?" about a server that was merely slow. |

`dial` is shorter than `reply` on purpose: an HTTP request without a body counts its reply
bound from the send, connect included, which is only sound while the connect gives up first.
`Deadlines`' own tests pin that order.

## Where each transport applies them

- **IMAP and SMTP** (`provider-imap/src/deadline.rs`): asking the account's credential source,
  and asking it for a replacement after a refusal, each take `dial`, because the ask is part of
  the dial (`engine_provider::with_credential`); `connect` and `handshake` take `dial`;
  `Connection::read_line` takes `reply`, so the greeting and every command's response are
  bounded without a call site having to remember; a `BODY[]` fetch reads under `stall`; every
  write goes out through `deadline::write`, 8 KiB a piece under `stall`; `smtp::converse`
  waits `submission` for the end of data.
- **HTTP** (`engine-http/src/authenticated.rs`, `deadline.rs`): a request that carries the
  account's credential asks the credential source for it, and for a replacement after a `401`,
  each under `reply` (`engine_http::AuthenticatedClient::send`), because the ask is part of the
  request and nothing has been sent yet, a submission's included. After a `401`, up to 64 KiB
  of the refusal's body is read before the replacement is asked, for five seconds at most and
  best effort: a cut-off or trickling body leaves the refusal standing, never a lost answer. The client every adapter builds with
  `engine_http::client(tls, user_agent)` carries `dial` as reqwest's connect timeout, which
  covers the lookup, the connect and the handshake together. `send_retrying` hands reqwest
  the request body in pieces and watches them go: `stall` between pieces, then `reply` (or `submission`,
  for an `Exchange::Submission`) once the last one is out. `Sent::bytes` and `Sent::text`
  read each chunk under `stall`.

reqwest's own `timeout` and `read_timeout` are not used. `timeout` bounds the whole request,
and `read_timeout` starts with the request and is not reset while the body goes out; either
would cut off a slow upload of a large attachment.

### Two streams are silent on purpose

| Stream | Its bound instead | Why |
|---|---|---|
| IMAP `IDLE` (`idle::idle_wait_change`) | the watch's keep-alive (28 min by default, RFC 2177), after which `DONE` is sent and its completion waits `reply` | Silence is what `IDLE` is. |
| JMAP EventSource (`watch::quiet_bound`) | the `ping` interval the watcher asked for, plus `reply` for the ping that is owed | RFC 8620 §7.3 has the server ping whenever the interval passes without an event, so a longer silence is a dead connection. |

## Classification: a timeout is a lost connection, and a send is never repeated

A bound that fires fails the operation exactly as a connection lost at that point does. For
everything but a submission and a calendar or contact write that is the class the transport
already gave a lost connection: `Retryable` on every adapter (`ImapError::Io`, and each HTTP
adapter's `transport_class`, which is `Retryable` for everything but a body that did not
decode). A calendar or contact write follows the submission rule below, for the reason
`providers.md` gives: its caller must not be told nothing changed when something may have.

**A submission is the exception, and the reason the HTTP funnel reports more than a
timeout.** `engine_http::SendError::may_have_been_received` is `false` only when the server
cannot have had the whole request: the connect or handshake never completed (a reqwest
connect error), or the server stopped taking the body before its end. Anything later, a
silent reply included, may have sent the message, so `into_submission_error` in each mail
adapter turns it into `ProviderError::needs_confirmation`, which the outbox parks as
`PendingOutcome::NeedsConfirmation` and never retries. reqwest cannot say whether a request
head reached a pooled connection's server, so the funnel assumes it may have: the answer
that never sends a message twice.

| Provider | Operation | Bound | A timeout (or lost connection) there is |
|---|---|---|---|
| every one | connect, TLS handshake | `dial` | `Retryable`: nothing reached the server |
| IMAP, SMTP | asking the credential source for a credential, or for a replacement after a refusal | `dial`, each ask | `Retryable`, and a credential failure (`ProviderError::is_credential_failure`): no session was opened and no message sent (SMTP's `AUTH` precedes `MAIL FROM`) |
| JMAP, CalDAV, CardDAV, Talk, Graph, Google (every HTTP adapter, on `AuthenticatedClient`) | asking the credential source for a credential, or for a replacement after a `401` | `reply`, each ask | `Retryable`, and a credential failure: the request was not sent, a submission included |
| IMAP | greeting, `LOGIN`, `AUTHENTICATE`, `CAPABILITY`, `ENABLE`, `STARTTLS`, `SELECT`/`EXAMINE`, `LIST`, `SEARCH`, metadata `FETCH`, `STORE`, `MOVE`, `EXPUNGE`, `CREATE`, `APPEND`'s continuation and completion, `IDLE`'s start and `DONE` | `reply` per line | `Retryable` |
| IMAP | a `BODY[]` literal, single or batched | `stall` per read | `Retryable` |
| IMAP | every write, an `APPEND` literal included | `stall` per 8 KiB | `Retryable` |
| SMTP | greeting, `EHLO`, `AUTH`, `MAIL`, `RCPT`, `DATA`'s `354` | `reply` | `Retryable` |
| SMTP | the message | `stall` per 8 KiB | `Retryable`: its end never left |
| SMTP | the final `.` itself (written after the hand-over) | `stall` | `NeedsConfirmation`: it may have reached the server |
| SMTP | the reply to the final `.` | `submission` | `NeedsConfirmation` |
| JMAP | session, method calls (sync, and every `/set` but a calendar or contact one), blob upload and download | `stall`, then `reply` | `Retryable` |
| JMAP | a `CalendarEvent/set` or `ContactCard/set` | `stall`, then `reply` | `NeedsConfirmation` once it may have been received, `Retryable` before |
| JMAP | the `Email/set` + `EmailSubmission/set` request | `stall`, then `submission` | `NeedsConfirmation` once it may have been received, `Retryable` before |
| JMAP | the EventSource stream | `ping` + `reply` per read | `Retryable`: the host reconnects |
| Graph | reads, deltas, `$value`, mail and draft writes (`PATCH`, `POST`, `DELETE`) | `stall`, then `reply` | `Retryable` |
| Graph | an event or contact create, patch, RSVP or delete | `stall`, then `reply` | `NeedsConfirmation` once it may have been received, `Retryable` before |
| Graph | `sendMail` | `stall`, then `submission` | `NeedsConfirmation` once it may have been received, `Retryable` before |
| Google | Gmail, Calendar and People reads, Gmail writes, drafts, `messages.insert` | `stall`, then `reply` | `Retryable` |
| Google | a Calendar or People create, patch, RSVP or delete | `stall`, then `reply` | `NeedsConfirmation` once it may have been received, `Retryable` before |
| Google | `messages.send` | `stall`, then `submission` | `NeedsConfirmation` once it may have been received, `Retryable` before |
| CalDAV, CardDAV | `PROPFIND`, `REPORT`, `OPTIONS`, `GET` | `stall`, then `reply` | `Retryable` |
| CalDAV, CardDAV | `PUT`, `DELETE`, a `PUT` the server schedules from included | `stall`, then `reply` | `NeedsConfirmation` once it may have been received, `Retryable` before (`caldav.md`) |

**Not every answer says what became of the write.** After a submission or a mail import may
have been received, a status that can follow a request carried out (any `5xx`, a `408`, a `3xx`)
is `NeedsConfirmation`, and so is an answer that cannot be read (`providers.md`, "A send or a mail import is refused only where
the answer says so"). After a calendar or contact write, only a gateway's `502` or `504` is,
which says the server behind it gave no answer, and an answer that cannot be read; every other
status is a refusal. A submission whose hand-over could not
be recorded never sends its end (`SendError::withheld`), so it was not received and is
`Retryable` (`store-and-sync.md` → "A send survives its process").

## Testing

Every suite runs on tokio's paused clock under a one-hour guard, so a bound costs no wall
time and a wait with none fails as a hang rather than hanging the run: `deadline_tests.rs`
in `engine-http`, each HTTP adapter and `provider-imap`, plus `deadline_imap_tests.rs`,
`deadline_submit_tests.rs` and the watch suites. `engine_http::test_server` (behind the
`test-server` feature, which only dev-dependencies turn on) is the silent and the trickling
server the HTTP adapters share, and its `read_request_blocking` is how their one-shot mocks
read a request: a mock that answers after a single `read` can close with the body still
unread, which resets the connection under the reply (a flaky `10053`/`10054` on Windows).

⚠️ **On the paused clock, bytes in flight lose to every timer.** tokio moves the paused clock
to the next timer whenever every task is waiting, and a task waiting for a socket counts as
waiting while the kernel is still delivering bytes to it. How soon loopback reports them is the
operating system's business: Linux usually reports them before the runtime next looks, macOS
often does not, and a reply then meets a one-minute bound it never spent ("the server sent
nothing for 60s", with the head on its way). Waiting longer or retrying would hide that, not
remove it, so no exchange a test expects to complete runs with the clock free:

- **The clock is held while the exchange happens.** A blocking task inhibits tokio's advance
  for as long as it runs; `engine_http::test_server::hold_clock` runs one until it is dropped,
  and `held_until(event, work)` holds it until an event the test names has happened. A test
  about a silent server holds it until the server has the request
  (`SilentServer::has_received`), so the silence is the only thing the clock passes; one whose
  connection is never answered holds it until the connection is accepted.
- **The trickling server holds it while its bytes are on their way**: from the start until the
  client has the head, and from each piece until the client has read it, so only the pauses
  between pieces pass on the clock. The client's side of that is the funnel counting each step
  a reply takes on its thread (`deadline::PROGRESS`, compiled only into test builds).
  `trickling_late` writes every piece late from another thread, which is what macOS does to
  loopback, and its test measures exactly the server's own pauses.
- A transfer the client sends is driven without a socket where it can be (the upload test polls
  the request body directly).
- `engine-http`'s throttle suites run with the bounds off on their thread
  (`send_test_support::client`), because they answer every request and test something else.
  IMAP's suites run over in-memory streams, which the paused clock measures exactly.

## Known gaps

- `dav-cli` and the live suites build reqwest clients from `reqwest_builder` directly and are
  not bounded. They are tools, and a hang there is visible to whoever is running them.
