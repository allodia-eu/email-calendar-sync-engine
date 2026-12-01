#!/bin/sh
# Self-bootstrapping entrypoint for the deterministic Stalwart test harness.
#
# Stalwart (v0.16 onward, v1 included) has no declarative config file: a fresh
# server boots into "bootstrap mode" and is configured through its JMAP management API, after
# which it must restart to come up as a full server. This wrapper drives that
# sequence non-interactively and deterministically, then seeds the shared
# dataset, so `docker compose up` yields an identical, ready server every time:
#
#   1. start the server (bootstrap mode if the store is empty),
#   2. complete setup via `x:Bootstrap/set` (no ACME/auto-TLS), restart to full,
#   3. create the test accounts via `x:Account/set` (idempotent),
#   4. create the `support` **group** mailbox and put alice in it, so alice's
#      credential reaches a store it does not own (the shared-mailbox fixture),
#   5. seed mail (IMAP over TLS), calendars (CalDAV), and contacts (CardDAV),
#   6. write a readiness marker and run the server in the foreground.
#
# It is idempotent: on a re-run against an already-bootstrapped data volume it
# skips bootstrap and skips existing accounts, and the content seeder clears
# before it appends. See docs/agent-guidance/stalwart-harness.md.
set -eu

CONFIG="${STALWART_CONFIG:-/etc/stalwart/config.json}"
HTTP="http://127.0.0.1:8080"
ADMIN_USER="admin"
ADMIN_PW="${HARNESS_ADMIN_PW:-harness-admin-pw}"
MARKER="/var/lib/stalwart/.harness-ready"

log() { printf '[harness] %s\n' "$1"; }

# One JMAP management call. $1 is the methodCalls array body (without brackets).
jmap() {
  curl -s -u "$ADMIN_USER:$ADMIN_PW" -H 'Content-Type: application/json' \
    -X POST "$HTTP/jmap" \
    -d "{\"using\":[\"urn:ietf:params:jmap:core\",\"urn:stalwart:jmap\"],\"methodCalls\":[$1]}"
}

start_server() {
  stalwart --config "$CONFIG" &
  SRV=$!
}

stop_server() {
  kill "$SRV" 2>/dev/null || true
  wait "$SRV" 2>/dev/null || true
}

wait_http() {
  i=0
  until curl -sf "$HTTP/healthz/live" >/dev/null 2>&1; do
    i=$((i + 1))
    [ "$i" -gt 90 ] && {
      log "server HTTP never became ready"
      return 1
    }
    sleep 1
  done
}

# Bootstrap mode lists the singleton Bootstrap object; normal mode answers it under
# `notFound`. Ask for it by id (v1 answers other singletons' `ids: null` with an empty
# list) and match the id, never one of its fields: v1 renamed `serverHostname` to
# `defaultHostname`, and a check keyed on the old name read every fresh v1 server as
# already bootstrapped, skipped setup, and died on a missing domain. Anything else — an
# error, a non-JSON body — fails loudly rather than being read as either mode.
in_bootstrap_mode() {
  resp=$(jmap '["x:Bootstrap/get",{"ids":["singleton"]},"c0"]')
  if printf '%s' "$resp" | grep -q '"id":"singleton"'; then
    return 0
  elif printf '%s' "$resp" | grep -q '"notFound":\["singleton"\]'; then
    return 1
  fi
  log "unexpected x:Bootstrap/get answer: $resp"
  exit 1
}

# Id of the auto-created default domain (the only domain), parsed from the
# single-line JSON. No jq/python in the image, so this stays grep/sed.
domain_id() {
  jmap '["x:Domain/get",{"ids":null,"properties":["name"]},"c0"]' \
    | grep -oE '"id":"[^"]+"' | head -1 | cut -d'"' -f4
}

account_exists() {
  jmap '["x:Account/get",{"ids":null,"properties":["name"]},"c0"]' \
    | grep -q "\"name\":\"$1\""
}

ensure_account() { # local-name  description  password
  if account_exists "$1"; then
    log "account $1 already present"
    return 0
  fi
  resp=$(jmap "[\"x:Account/set\",{\"create\":{\"x\":{\"@type\":\"User\",\"name\":\"$1\",\"domainId\":\"$DOMAIN_ID\",\"description\":\"$2\",\"credentials\":{\"0\":{\"@type\":\"Password\",\"secret\":\"$3\"}},\"roles\":{\"@type\":\"User\"}}}},\"c0\"]")
  if ! printf '%s' "$resp" | grep -q '"created"'; then
    log "FAILED to create account $1: $resp"
    return 1
  fi
  log "created account $1"
}

# Server-assigned id of a principal, by local name. Asking for `name` alone keeps each
# entry flat (`{"name":"alice","id":"c"}`), so one grep per entry is safe without jq. Ids
# follow creation order and are not stable across a fresh bootstrap, which is why callers
# look them up rather than hard-coding one.
account_id() { # local-name
  jmap '["x:Account/get",{"ids":null,"properties":["name"]},"c0"]' \
    | grep -oE "\{\"name\":\"$1\",\"id\":\"[^\"]+\"\}" \
    | grep -oE '"id":"[^"]+"' | cut -d'"' -f4
}

# A **group** principal: a mailbox with no credentials of its own. Each member's JMAP
# session then lists it as an account with `isPersonal: false` (RFC 8620 §1.6.2), and each
# member's IMAP session shows it under the `Shared Folders` namespace (RFC 2342) — the
# vendor-neutral analogue of a Microsoft 365 shared mailbox, and what the engine's
# shared-mailbox discovery is tested against (docs/agent-guidance/stalwart-harness.md).
ensure_group() { # local-name  description
  if account_exists "$1"; then
    log "group $1 already present"
    return 0
  fi
  resp=$(jmap "[\"x:Account/set\",{\"create\":{\"g\":{\"@type\":\"Group\",\"name\":\"$1\",\"domainId\":\"$DOMAIN_ID\",\"description\":\"$2\"}}},\"c0\"]")
  if ! printf '%s' "$resp" | grep -q '"created"'; then
    log "FAILED to create group $1: $resp"
    return 1
  fi
  log "created group $1"
}

# Membership is recorded on the **member**: `memberGroupIds` is a set on the user
# principal, not a list on the group. Re-setting the same set is a no-op update, so this
# is idempotent across a warm start.
ensure_group_member() { # member-local-name  group-local-name
  member_id="$(account_id "$1")"
  group_id="$(account_id "$2")"
  [ -n "$member_id" ] && [ -n "$group_id" ] || {
    log "FAILED to resolve ids for member $1 / group $2"
    return 1
  }
  resp=$(jmap "[\"x:Account/set\",{\"update\":{\"$member_id\":{\"memberGroupIds\":{\"$group_id\":true}}}},\"c0\"]")
  if ! printf '%s' "$resp" | grep -q '"updated"'; then
    log "FAILED to add $1 to group $2: $resp"
    return 1
  fi
  log "$1 is a member of group $2"
}

listener_exists() { # name
  jmap '["x:NetworkListener/get",{"ids":null,"properties":["name"]},"c0"]' \
    | grep -q "\"name\":\"$1\""
}

# Add a STARTTLS listener (`useTls` with `implicitTls:false`; v0.16 spelled it
# `tlsImplicit`, which v1 refuses with `invalidPatch`) if absent. Stalwart
# supports STARTTLS on 143/587 but recommends implicit TLS (993/465), so a fresh
# bootstrap comes up with 993/465 only; we add 143/587 to exercise the engine's STARTTLS
# transports (which real, older servers require). Sets CREATED_LISTENER=1 when it creates
# one, so the caller restarts once to bind the new socket (a fresh bootstrap; a warm start
# already has them in its config).
ensure_starttls_listener() { # create-key  name  bind  protocol
  if listener_exists "$2"; then
    log "listener $2 already present"
    return 0
  fi
  resp=$(jmap "[\"x:NetworkListener/set\",{\"create\":{\"$1\":{\"name\":\"$2\",\"bind\":{\"$3\":true},\"protocol\":\"$4\",\"useTls\":true,\"implicitTls\":false}}},\"c0\"]")
  if ! printf '%s' "$resp" | grep -q '"created"'; then
    log "FAILED to create listener $2: $resp"
    return 1
  fi
  CREATED_LISTENER=1
  log "created STARTTLS listener $2 ($3, $4)"
}

# Raise every inbound rate limiter out of the way (`x:MtaInboundThrottle`, one of the
# store-backed settings objects — Stalwart has had no config file for these since v0.16).
#
# Stalwart ships two enabled by default: 5/second per sender IP, and **25/hour per (sender
# domain, recipient)**. Both make a test's outcome depend on how many times the suite has
# already run, which is the opposite of what a deterministic fixture is for.
#
# The second one is the proven biter. RFC 6638 auto-scheduling mails *both* parties of every
# invitation, so the CalDAV scheduling suite spent that 25-message budget in about four runs
# — and past it Stalwart abandons the **whole** iTIP delivery, the attendee's calendar copy
# included, silently and with nothing in the log. Every scheduling test then timed out while
# the organizer's PUT still returned 201, which reads exactly like a code regression.
#
# Idempotent: a warm start just re-sets the same values. `reload_settings` applies them.
relax_inbound_throttles() {
  ids=$(jmap '["x:MtaInboundThrottle/get",{"ids":null,"properties":["description"]},"c0"]' \
    | grep -oE '"id":"[^"]+"' | cut -d'"' -f4)
  if [ -z "$ids" ]; then
    log "no inbound throttles reported; nothing to relax"
    return 0
  fi
  for id in $ids; do
    resp=$(jmap "[\"x:MtaInboundThrottle/set\",{\"update\":{\"$id\":{\"rate\":{\"count\":1000000,\"period\":1000}}}},\"c0\"]")
    if ! printf '%s' "$resp" | grep -q '"updated"'; then
      log "FAILED to relax inbound throttle $id: $resp"
      return 1
    fi
  done
  log "relaxed inbound rate limiters: $(printf '%s' "$ids" | wc -w | tr -d ' ') throttle(s)"
}

# Raise the HTTP limit on **unauthenticated** requests (`x:Http`'s `rateLimitAnonymous`,
# 100/minute per client IP by default) for the same reason as the throttles above: it makes a
# test's outcome depend on how recently the suites last ran.
#
# Two things every live run spends it on, measured: the readiness poll, `GET /healthz/live`
# once per test (`Harness::wait_until_ready`), and the first request of every DAV connection,
# which goes without the credential until the server asks for it (`provider-caldav`'s
# `CredentialScope`) and is answered `401` — 60 of those left 40 of the 100. One `live_caldav`
# run fits; back-to-back runs exhausted it, and every poll after that drew `429` until the
# readiness wait timed out (#333). Polling once per test binary would only have moved the
# problem to the DAV connects.
#
# Idempotent; `reload_settings` applies it.
relax_anonymous_http_limit() {
  resp=$(jmap '["x:Http/set",{"update":{"singleton":{"rateLimitAnonymous":{"count":1000000,"period":60000}}}},"c0"]')
  if ! printf '%s' "$resp" | grep -q '"updated"'; then
    log "FAILED to relax the anonymous HTTP rate limit: $resp"
    return 1
  fi
  log "relaxed the anonymous HTTP rate limit"
}

# Raise the limits a **migration-sized copy into one account** meets, so a host can copy a
# real mailbox in over JMAP and IMAP (the engine's importers; a migration host's own runs):
#
#   - `x:Http.rateLimitAuthenticated`: 1,000 signed-in requests a minute per account as shipped.
#     A copy of thousands of messages, or a read-back of each, passes that within a minute.
#   - `x:Jmap.uploadQuota` / `maxUploadCount`: 50 MB or 1,000 blobs per account, counted for an
#     hour (`uploadTtl`) whether the blob was imported or not. One real mailbox's large
#     messages pass that in minutes, and then every upload is `429` until the oldest expires.
#   - `x:Imap.rateLimit`: 2,000 commands a minute per account as shipped. Past it Stalwart
#     answers `NO [LIMIT] Too many requests, retry in N seconds` and closes the connection, so
#     an `APPEND` per message ends a copy a little over 2,000 messages in.
#
# Set to effectively unlimited, like the throttles above. The per-request limits stay as
# shipped (`maxUploadSize`, `maxConcurrentUploads`, `maxConcurrentRequests`): the session
# states them, the engine keeps to them, and a real server has them too.
#
# `provider-caldav/tests/live_concurrency.rs` measures the server's own rate refusals, so it
# sets `rateLimitAuthenticated` back to 1000/minute for its run and raises it again after, to
# `stalwart_harness::RAISED_REQUESTS_PER_MINUTE`: keep that constant equal to the value here.
#
# Idempotent; `reload_settings` applies it.
raise_per_account_limits() {
  resp=$(jmap '["x:Http/set",{"update":{"singleton":{"rateLimitAuthenticated":{"count":1000000,"period":60000}}}},"c0"]')
  if ! printf '%s' "$resp" | grep -q '"updated"'; then
    log "FAILED to raise the authenticated HTTP rate limit: $resp"
    return 1
  fi
  resp=$(jmap '["x:Jmap/set",{"update":{"singleton":{"uploadQuota":1000000000000,"maxUploadCount":1000000}}},"c0"]')
  if ! printf '%s' "$resp" | grep -q '"updated"'; then
    log "FAILED to raise the JMAP upload quota: $resp"
    return 1
  fi
  resp=$(jmap '["x:Imap/set",{"update":{"singleton":{"rateLimit":{"count":1000000,"period":60000}}}},"c0"]')
  if ! printf '%s' "$resp" | grep -q '"updated"'; then
    log "FAILED to raise the IMAP rate limit: $resp"
    return 1
  fi
  log "raised the per-account request and upload limits"
}

# Deliver mail that arrives over the plaintext SMTP port to the recipient's INBOX, at once.
#
# The harness has no DNS and no public sender: every message a test submits to port 25 is an
# unauthenticated one from a "remote" client, so Stalwart (a) ran the SPF, DKIM, DMARC and
# reverse-IP checks, each a DNS lookup that times out after 12 s here (a submission took ~40 s),
# and (b) scored the message with the spam filter on those failures and filed it in **Junk
# Mail**, not INBOX (#108: the message "never arrived" for a test that looked only in INBOX;
# JMAP queries without a mailbox filter found it). Neither check says anything about a mail
# client, so both are switched off: the verifications in `SenderAuth` and the spam filter at
# `MtaStageData`. Authenticated submission (587, 465) skips the sender checks, but its copy
# delivered to a local account was scored by the spam filter too. Idempotent;
# `reload_settings` applies them (without it the old values go on running).
deliver_inbound_plainly() {
  resp=$(jmap '["x:SenderAuth/set",{"update":{"singleton":{"dkimVerify":{"match":{},"else":"disable"},"spfEhloVerify":{"match":{},"else":"disable"},"spfFromVerify":{"match":{},"else":"disable"},"dmarcVerify":{"match":{},"else":"disable"},"reverseIpVerify":{"match":{},"else":"disable"}}}},"c0"]')
  if ! printf '%s' "$resp" | grep -q '"updated"'; then
    log "FAILED to switch off inbound sender authentication: $resp"
    return 1
  fi
  resp=$(jmap '["x:MtaStageData/set",{"update":{"singleton":{"enableSpamFilter":{"match":{},"else":"false"}}}},"c0"]')
  if ! printf '%s' "$resp" | grep -q '"updated"'; then
    log "FAILED to switch off the inbound spam filter: $resp"
    return 1
  fi
  log "inbound mail skips sender authentication and the spam filter"
}

# Have the running server apply the settings written above. A settings `set` is stored and
# answered `updated`, but the server goes on enforcing the old value until it reloads or
# restarts (measured on v1.0.2: `rateLimitAuthenticated` lowered to 1000/minute, then 1,100
# requests in three seconds all passed; after `ReloadSettings`, the 1,001st drew `429`). A fresh
# bootstrap restarts below to bind the STARTTLS listeners, which hid this; a warm start on a
# volume written by an older entrypoint does not restart, and without this would keep the old
# limits.
reload_settings() {
  resp=$(jmap '["x:Action/set",{"create":{"r":{"@type":"ReloadSettings"}}},"c0"]')
  if ! printf '%s' "$resp" | grep -q '"created":{"r"'; then
    log "FAILED to reload settings: $resp"
    return 1
  fi
  log "reloaded settings"
}

trap 'stop_server; exit 0' TERM INT

rm -f "$MARKER"
log "starting Stalwart"
start_server
wait_http

if in_bootstrap_mode; then
  log "completing first-run bootstrap (internal directory, no ACME/auto-TLS)"
  jmap '["x:Bootstrap/set",{"update":{"singleton":{"requestTlsCertificate":false,"generateDkimKeys":false}}},"c0"]' >/dev/null
  log "restarting into full server"
  stop_server
  start_server
  wait_http
else
  log "store already bootstrapped; skipping setup"
fi

DOMAIN_ID="$(domain_id)"
[ -n "$DOMAIN_ID" ] || {
  log "could not resolve default domain id"
  exit 1
}
log "default domain id: $DOMAIN_ID"

ensure_account alice "Alice Tester" "${HARNESS_ALICE_PW:-harness-alice-pw}"
# Bob and Carol hold none of the seeded dataset, which is what makes them usable as the
# two parties of a scheduling run: RFC 6638 auto-scheduling has the server *mail* both the
# attendee (an invitation) and the organizer (the reply), and those arrive in the INBOX.
# Pointing that at Alice would break the exact seed counts the mail suites assert on, so
# the scheduling scenarios run entirely between these two scratch accounts.
ensure_account bob "Bob Tester" "${HARNESS_BOB_PW:-harness-bob-pw}"
ensure_account carol "Carol Tester" "${HARNESS_CAROL_PW:-harness-carol-pw}"
# Dave shares one calendar with Alice, read-only, and nothing else: the calendar-only half of
# the shared-store fixture (Bob's INBOX is the mail-only half). seed.sh makes the share.
ensure_account dave "Dave Tester" "${HARNESS_DAVE_PW:-harness-dave-pw}"

relax_inbound_throttles
relax_anonymous_http_limit
raise_per_account_limits
deliver_inbound_plainly
reload_settings

# The shared-mailbox fixture's first half: a credential-less group mailbox alice belongs
# to, so she holds every right on it. The second half — bob granting alice read-only
# access to *his* INBOX, which is what proves rights belong to the folder rather than the
# account — is an IMAP `SETACL`, so it lives in seed.sh with the rest of the IMAP seeding.
ensure_group support "Support Shared Mailbox"
ensure_group_member alice support

# STARTTLS listeners for the IMAP (143) and SMTP submission (587) transports the
# provider speaks in addition to implicit TLS. A newly created listener needs a server
# restart to bind its socket; a warm start already has them in its persisted config.
CREATED_LISTENER=0
ensure_starttls_listener imapstarttls imap "[::]:143" imap
ensure_starttls_listener submission submission "[::]:587" smtp
if [ "$CREATED_LISTENER" = 1 ]; then
  log "restarting to bind the new STARTTLS listeners"
  stop_server
  start_server
  wait_http
fi

log "seeding shared dataset"
SEED_DIR="${SEED_DIR:-/harness/seed}" /bin/sh /harness/seed.sh

touch "$MARKER"
log "harness ready"

wait "$SRV"
