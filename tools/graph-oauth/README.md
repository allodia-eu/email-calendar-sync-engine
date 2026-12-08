# graph-oauth

A tiny **local dev tool** to get Microsoft Graph OAuth tokens for a *throwaway
test account* and to capture real Graph JSON responses as offline test fixtures
for the `provider-graph` adapter.

It is intentionally **not** part of the engine workspace (it has its own
`[workspace]` table), so it never affects the engine's fmt/clippy/coverage gates.
The engine itself stays OAuth-agnostic — hosts own account onboarding
(`docs/agent-guidance/north-star.md`). Nothing product-specific is hardcoded.

## One-time Entra app registration

In <https://entra.microsoft.com> → **App registrations** → **New registration**:

1. **Supported account types:** *Accounts in any organizational directory and
   personal Microsoft accounts* (the `common` authority).
2. **Authentication → Add a platform → Mobile and desktop applications**, redirect
   URI **`http://localhost`** (a *public client*; no secret — the port is ignored
   for loopback matching).
3. **API permissions → Microsoft Graph → Delegated**: `offline_access`, `openid`,
   `profile`, `User.Read`, `Mail.ReadWrite`, `Mail.Send`, `Calendars.ReadWrite`,
   and (for shared-mailbox delegate access) `Mail.ReadWrite.Shared`,
   `Mail.Send.Shared`, `Calendars.ReadWrite.Shared`, `Contacts.ReadWrite.Shared`.
   For mail rules and automatic replies, add `MailboxSettings.ReadWrite`. For contacts, add
   `Contacts.ReadWrite`; for the independently optional tenant sources add
   `OrgContact.Read.All`, `User.ReadBasic.All`, and `ProfilePhoto.Read.All`.
   Tenant directory permissions may require administrator consent.
4. Copy the **Application (client) ID**.

> The `*.Shared` scopes are an Exchange Online (work/school) feature. A **personal**
> Microsoft account usually cannot consent to them — if `login` errors on consent,
> re-run with the non-shared set:
> `--scopes "offline_access openid profile User.Read Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.ReadWrite User.ReadBasic.All"`
>
> Keep `User.ReadBasic.All` in that fallback: it is what the contact-photo live tests
> read a directory user's photo through, and dropping it silently turns those into a
> pass against a token that could never have worked.

## Usage

Run from the repo root:

```sh
# 1. Sign in (opens the browser, catches the localhost redirect, saves tokens).
cargo run --manifest-path tools/graph-oauth/Cargo.toml -- login --client-id <APP_ID>

# 2. (any time) mint a fresh access token from the saved refresh token.
cargo run --manifest-path tools/graph-oauth/Cargo.toml -- refresh

# 3. Capture real Graph responses as fixtures (refreshes automatically).
cargo run --manifest-path tools/graph-oauth/Cargo.toml -- get /me
cargo run --manifest-path tools/graph-oauth/Cargo.toml -- get /me/mailFolders mailfolders.json
cargo run --manifest-path tools/graph-oauth/Cargo.toml -- get /me/contacts contacts.json
cargo run --manifest-path tools/graph-oauth/Cargo.toml -- get /contacts org-contacts.json
```

For **application** permissions (a host reading other users' or shared mailboxes, as a transfer
host does), `app-token` mints an app-only token by OAuth client credentials from
`.local/app-only.json` (`{"tenant_id", "client_id", "client_secret"}`, gitignored, or the path in
`GRAPH_APP_CONFIG`) and prints it alone. The registration needs a client secret and the
application permissions granted with admin consent (`MailboxSettings.Read` for rules and replies).

```sh
GRAPH_APP_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/graph-oauth/Cargo.toml -- app-token)"
```

Tokens are written to `tools/graph-oauth/.local/tokens.json` (gitignored). The
refresh token is sensitive even for a throwaway account — don't commit it.

Override defaults with `--authority`, `--scopes`, `--port`, or the env vars
`GRAPH_CLIENT_ID`, `GRAPH_AUTHORITY`, `GRAPH_SCOPES`, `GRAPH_TOKENS`.
