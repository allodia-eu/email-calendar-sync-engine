//! An account's Sieve scripts as JMAP lists them (RFC 9661 §2), and the one answer to "does the
//! out-of-office reply run": shared by the rules (`crate::rules`) and the reply
//! (`crate::vacation`), so the two never decide it differently.
//!
//! On a server that runs the reply as a script of its own (RFC 9661 §4), an account runs one
//! script at a time (§2.1), so the reply's and the user's rules cannot both be active. The
//! engine keeps the rules script active and has it `include` the reply's script while the reply
//! is on; a delivery test on Stalwart showed the included `vacation` action fires and the rules
//! run (`docs/design/filters-and-out-of-office.md`, "Settled by live tests"). The include is
//! the rules script's first command, so no rule's `stop` or `discard` keeps the reply from
//! running.
//!
//! From 1.2 Stalwart's script also holds the account's server-side rules, and holds the reply off
//! under `if false` while it is switched off (`engine_sieve::dialect::scripts::holds_reply_off`).
//! So whether the server's script runs ([`server_script_runs`]), which the rules keep by including
//! it, and whether the reply runs ([`reply_runs`]) are two answers.

use engine_core::{ids::BlobId, rules::MailRule};
use engine_sieve::dialect::{
    include,
    scripts::{Choice, Listed, holds_reply_off, rules_script},
};
use serde_json::{Value, json};

use crate::{
    error::JmapError,
    executor::Executor,
    request::{CallId, Request},
    session::Session,
    session_accounts::JmapAccountId,
};

/// The names a server keeps the reply's script under, the one a server uses now first.
///
/// Observed on Stalwart, where the first `VacationResponse/set` creates the script: `vacation`
/// before 1.2, `managed` from 1.2. Not fixed by RFC 9661, which names none. `live_rules_reply`
/// pins the name, so a server that renames it turns a test red rather than silently losing
/// replies.
pub(crate) const REPLY_SCRIPTS: [&str; 2] = ["managed", "vacation"];

/// Whether `name` is one the server keeps the reply's script under ([`REPLY_SCRIPTS`]).
fn is_reply_script(name: &str) -> bool {
    REPLY_SCRIPTS.contains(&name)
}

pub(crate) use engine_sieve::dialect::{include::ComposeError, scripts::RULES_SCRIPT};

/// One script as `SieveScript/get` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Script {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) active: bool,
    pub(crate) blob: String,
}

/// The account's scripts, and the state they were listed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Scripts {
    pub(crate) state: String,
    pub(crate) list: Vec<Script>,
}

/// Adds `SieveScript/get` for every script of `account` to `request`.
pub(crate) fn list_call(request: &mut Request, account: &JmapAccountId) -> CallId {
    request.invoke(
        "SieveScript/get",
        json!({ "accountId": account, "ids": null, "properties": ["name", "isActive", "blobId"] }),
    )
}

/// A `SieveScript/get` answer's scripts and state.
pub(crate) fn parse(result: &Value) -> Result<Scripts, JmapError> {
    let malformed = || JmapError::protocol("a SieveScript/get answer this client cannot read");
    let state = result
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(malformed)?;
    let list = result
        .get("list")
        .and_then(Value::as_array)
        .ok_or_else(malformed)?
        .iter()
        .map(|script| {
            let text = |name: &str| script.get(name).and_then(Value::as_str).map(str::to_owned);
            Some(Script {
                id: text("id")?,
                name: text("name")?,
                active: script.get("isActive")?.as_bool()?,
                blob: text("blobId")?,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(malformed)?;
    Ok(Scripts {
        state: state.to_owned(),
        list,
    })
}

impl Scripts {
    /// The reply's script, where the server keeps one: under the name a server uses now where an
    /// account holds both, as one first set up before a server upgrade may.
    pub(crate) fn reply(&self) -> Option<&Script> {
        REPLY_SCRIPTS
            .iter()
            .find_map(|&name| self.list.iter().find(|script| script.name == name))
    }

    /// The active script, where it holds the user's rules rather than the reply.
    pub(crate) fn rules_running(&self) -> Option<&Script> {
        self.list
            .iter()
            .find(|script| script.active && !is_reply_script(&script.name))
    }

    /// The script that holds the account's rules, as every adapter chooses it
    /// (`engine_sieve::dialect::scripts::rules_script`), the reply's script known by its name.
    /// `None`: the rules are empty, and a write creates [`RULES_SCRIPT`].
    pub(crate) fn rules(&self) -> Option<&Script> {
        let listed: Vec<Listed<'_>> = self
            .list
            .iter()
            .map(|script| Listed {
                name: &script.name,
                active: script.active,
                server_reply: Some(is_reply_script(&script.name)),
            })
            .collect();
        match rules_script(&listed) {
            Choice::Script(at) => self.list.get(at),
            _ => None,
        }
    }
}

/// Whether the engine may run the reply through the rules script's `include`, on what this
/// response shows: the account lists `include`, and `state`, the `SieveScript` state, is the
/// `VacationResponse` state `reply_state` read in the same response, so the two are one counter
/// and the reply's words live in a script the rules can include. Both hold on Stalwart; where
/// either does not, the reply is written with the server's own flag (`jmap.md`, "the
/// condition").
pub(crate) fn include_usable(session: &Session, state: &str, reply_state: Option<&str>) -> bool {
    let lists_include = session.sieve.as_ref().is_some_and(|sieve| {
        sieve
            .extensions
            .iter()
            .any(|extension| extension.eq_ignore_ascii_case("include"))
    });
    lists_include && reply_state == Some(state)
}

/// Whether the server's reply script runs: it is active, or the active rules script, whose text
/// is `running_text`, includes it. The rules keep running it where it runs, which keeps whatever
/// it holds running: the reply, and from Stalwart 1.2 the account's server-side rules.
pub(crate) fn server_script_runs(scripts: &Scripts, running_text: Option<&str>) -> bool {
    let Some(reply) = scripts.reply() else {
        return false;
    };
    reply.active || (scripts.rules_running().is_some() && running_text.is_some_and(includes_reply))
}

/// Whether the reply runs: the server's script runs ([`server_script_runs`]), and its text,
/// `reply_text` where it was read, does not hold the reply off. The one answer the reply's read
/// and the rules' write both use.
pub(crate) fn reply_runs(
    scripts: &Scripts,
    running_text: Option<&str>,
    reply_text: Option<&str>,
) -> bool {
    server_script_runs(scripts, running_text) && !reply_text.is_some_and(holds_reply_off)
}

/// Whether a script's text includes the reply's script, under any name a server keeps it
/// (`engine_sieve::dialect::include`, one answer for every adapter).
pub(crate) fn includes_reply(text: &str) -> bool {
    REPLY_SCRIPTS
        .iter()
        .any(|name| include::includes_script(text, name))
}

/// The user's rules in a script's text: every rule but the include of the reply, under any name.
pub(crate) fn user_rules(text: &str) -> Vec<MailRule> {
    let [first, others @ ..] = REPLY_SCRIPTS;
    include::without_include(text, first)
        .into_iter()
        .filter(|rule| {
            !others
                .iter()
                .any(|name| include::is_include_rule(rule, name))
        })
        .collect()
}

/// `rules` written over `base`, with the include of the reply's script, `reply`, first where
/// `reply_on`, and without it otherwise. An include `base` already has is copied as it was;
/// `:optional`, so a reply script someone destroyed (Stalwart lets a client destroy it once
/// inactive, STALWART-3) does not fail delivery.
pub(crate) fn compose(
    base: &str,
    rules: &[MailRule],
    reply: &str,
    reply_on: bool,
) -> Result<String, ComposeError> {
    include::compose(base, rules, Some(reply), reply_on)
}

/// The name of the reply's script `scripts` list, or the name a server uses now where none is
/// listed yet.
pub(crate) fn reply_name(scripts: &Scripts) -> &str {
    scripts
        .reply()
        .map_or(REPLY_SCRIPTS[0], |script| script.name.as_str())
}

/// A script's text, downloaded by its blob id.
pub(crate) async fn download(
    executor: &dyn Executor,
    account: &JmapAccountId,
    blob: &str,
) -> Result<String, JmapError> {
    let template = executor
        .session()
        .download_url()
        .ok_or_else(|| JmapError::session("server advertised no downloadUrl"))?;
    let url = crate::blob::fill_download(
        template,
        account.as_str(),
        blob,
        "application/sieve",
        "script.sieve",
    );
    let bytes = executor.download(&url).await?;
    // RFC 5228 §2.1 lets a script hold other octets; such a script cannot be carried as text,
    // so it is refused rather than altered.
    String::from_utf8(bytes).map_err(|_| JmapError::protocol("a Sieve script that is not UTF-8"))
}

/// The text of the reply's script, where the server keeps one and it can be downloaded.
pub(crate) async fn reply_text(executor: &dyn Executor, scripts: &Scripts) -> Option<String> {
    let reply = scripts.reply()?;
    let account = crate::rules::sieve_account(executor.session()).ok()?;
    download(executor, account, &reply.blob).await.ok()
}

/// Uploads a script's text, answering its blob id (RFC 9661 §2.2: the upload URL).
pub(crate) async fn upload(
    executor: &dyn Executor,
    account: &JmapAccountId,
    text: &str,
) -> Result<BlobId, JmapError> {
    let template = executor
        .session()
        .upload_url()
        .ok_or_else(|| JmapError::session("server advertised no uploadUrl"))?;
    let url = crate::blob::fill_upload(template, account.as_str());
    executor
        .upload(&url, "application/sieve", text.as_bytes())
        .await
}

#[cfg(test)]
#[path = "sieve_scripts_tests.rs"]
mod tests;
