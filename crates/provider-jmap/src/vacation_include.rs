//! The reply while the user's rules run: kept in the server's reply script, run by the rules
//! script's `include` (`crate::sieve_scripts`).
//!
//! On Stalwart the reply is a script of its own, and turning it on activates that script, which
//! switches the user's rules off (RFC 9661 §2.1). So while a script of the user's runs, the reply
//! is written with `VacationResponse/set`, the rules script is made the active one again in the
//! same request, and the rules script's `include` of the reply's script, added or taken out after,
//! is what runs it. The flag is written as asked: Stalwart before 1.2 ran an included reply
//! whatever its flag said, and from 1.2 keeps a reply switched off under `if false`, so an
//! included reply runs only where its flag is on. Turning the flag off switches no script, so
//! nothing is made active again then.
//!
//! What is possible is decided before anything is sent ([`path`]). Where the running script
//! already says what the reply should, only the words are written. Adding the include needs the
//! condition (`jmap.md`, "the condition"): the account lists `include`, and the `SieveScript` and
//! `VacationResponse` states read in one response are one counter; where it fails, or the script
//! cannot take the include, the reply goes on with the server's own flag, and the receipt says
//! what that did to the rules. Taking the include out needs only the script, so turning the
//! reply off never answers success through the flag while the running script still includes it:
//! a script that cannot be read or rewritten then is refused before anything is written.
//!
//! Two requests, because Stalwart does not resolve a result reference for `ifInState`: it
//! ignored `#ifInState` pointing at the first call's `newState` even when that call failed
//! (`docs/spec-deviations.md`, STALWART-7). The first also lists the scripts, so the include names
//! the reply's script as the server named it (`crate::sieve_scripts::REPLY_SCRIPTS`). The second
//! is guarded by the state the first left, so nothing that landed between them is overwritten. If
//! the first lands and the second does not, the reply's words are stored and the include is as it
//! was: the write answers [`requires_confirmation`](ProviderError::requires_confirmation), and the
//! caller reads the reply again before writing again.

use engine_core::{
    vacation::{RulesEffect, VacationReceipt},
    version::VacationVersion,
};
use engine_provider::{ProviderError, ProviderResult};
use serde_json::{Value, json};

use crate::{
    error::{JmapError, set_refusal},
    executor::Executor,
    request::{Request, capability},
    rules::{self, sieve_account},
    session_accounts::JmapAccountId,
    sieve_scripts::{
        self, ComposeError, Script, Scripts, includes_reply, reply_name, reply_runs,
        server_script_runs,
    },
};

/// What the include path needs: the scripts listed, the running one, and its text.
pub(crate) struct Prepared {
    listing: rules::Listing,
    running: Script,
    text: String,
}

/// How a reply is written, decided before anything is sent.
pub(crate) enum Path {
    /// With the server's own flag, as without rules: no script of the user's runs, or the reply
    /// is to go on and the running script cannot take the include.
    Flag {
        /// Whether a script of the user's runs now, which turning the reply on by the flag
        /// switches off (RFC 9661 §2.1).
        rules_running: bool,
    },
    /// Through the running script: the words, then, where `toggle`, the include added or taken
    /// out.
    Include { prepared: Prepared, toggle: bool },
}

/// How to write a reply that is to be `enabled` ([module docs](self)), decided before anything
/// is sent, so nothing is half-written for a reason known in advance.
///
/// - Where the running script already says what the reply should (it includes the reply, or not),
///   only the words are written.
/// - Turning the reply on adds the include where the condition holds and the script can take it;
///   otherwise the server's own flag, whose effect on the rules the receipt reports.
/// - Turning it off takes an include out, which needs only the script, not the shared counter: a
///   script that may include the reply and cannot be read, or cannot be rewritten without it, is
///   refused, because the flag would answer "off" while the include kept the reply running.
///
/// # Errors
///
/// The listing's or the download's own class; `item_unavailable` for a script that includes the
/// reply and cannot be rewritten without it.
pub(crate) async fn path(executor: &dyn Executor, enabled: bool) -> ProviderResult<Path> {
    let session = executor.session();
    if !rules::reachable(session) {
        return Ok(Path::Flag {
            rules_running: false,
        });
    }
    let listing = rules::list(executor).await?;
    let Some(running) = listing.scripts.rules_running().cloned() else {
        return Ok(Path::Flag {
            rules_running: false,
        });
    };
    let account = sieve_account(session)?;
    let text = match sieve_scripts::download(executor, account, &running.blob).await {
        Ok(text) => text,
        // It may include the reply: switching it off by the flag could leave it running.
        Err(err) if !enabled => return Err(err.into()),
        Err(_) => {
            return Ok(Path::Flag {
                rules_running: true,
            });
        }
    };
    let toggle = includes_reply(&text) != enabled;
    // Whether the script can take the include, or be written without it, does not depend on the
    // name the include gives the reply's script, which the write learns once the words are in.
    let composed = compose(&text, reply_name(&listing.scripts), enabled);
    if toggle && enabled && (!listing.include_usable(session) || composed.is_err()) {
        return Ok(Path::Flag {
            rules_running: true,
        });
    }
    if toggle && let Err(err) = composed {
        return Err(ProviderError::item_unavailable(format!(
            "the rules script runs the reply and cannot be rewritten without it: {err}"
        )));
    }
    Ok(Path::Include {
        prepared: Prepared {
            listing,
            running,
            text,
        },
        toggle,
    })
}

/// The running script's text with the include of the script `reply` for `on`.
fn compose(text: &str, reply: &str, on: bool) -> Result<String, ComposeError> {
    let user = sieve_scripts::user_rules(text);
    sieve_scripts::compose(text, &user, reply, on)
}

/// Whether the reply runs through the running rules script, as `scripts` say: `false` where that
/// script, or the reply's, cannot be read, so the reply reads as its own flag says.
pub(crate) async fn runs(executor: &dyn Executor, scripts: &Scripts) -> bool {
    let text = match scripts.rules_running() {
        Some(_) => match rules::rules_text(executor, scripts).await {
            Ok(text) => Some(text),
            Err(_) => return false,
        },
        None => None,
    };
    if !server_script_runs(scripts, text.as_deref()) {
        return false;
    }
    let Some(reply) = sieve_scripts::reply_text(executor, scripts).await else {
        return false;
    };
    reply_runs(scripts, text.as_deref(), Some(&reply))
}

/// Writes the reply's words, `body`, while the user's rules run ([module docs](self)), then, where
/// `toggle`, the include.
pub(crate) async fn write(
    executor: &dyn Executor,
    vacation_account: &JmapAccountId,
    guard: Option<&VacationVersion>,
    prepared: &Prepared,
    toggle: bool,
    body: Value,
) -> ProviderResult<VacationReceipt> {
    let Prepared {
        listing,
        running,
        text,
    } = prepared;
    let scripts = &listing.scripts;
    // A reply read before the listing's state is stale: refused before anything is sent. (Where
    // the listing could not read the reply's state, the words' own `ifInState` refuses it.)
    if let (Some(version), Some(listed)) = (guard, listing.reply_state.as_deref())
        && version.as_str() != listed
    {
        return Err(ProviderError::conflict(
            "the out-of-office reply changed since it was read; read it again",
        ));
    }
    let account = sieve_account(executor.session())?;
    let on = body.get("isEnabled").and_then(Value::as_bool) == Some(true);

    // 1. The reply's words; where they switch it on, the rules script made the active one again,
    // which the flag switched off; and the scripts listed, for the name of the reply's.
    let mut arguments = json!({ "accountId": vacation_account, "update": { "singleton": body } });
    if let Some(version) = guard {
        arguments["ifInState"] = json!(version.as_str());
    }
    let mut request = Request::new([
        capability::CORE,
        capability::VACATION_RESPONSE,
        capability::SIEVE,
    ]);
    let set = request.invoke("VacationResponse/set", arguments);
    let restore = on.then(|| {
        request.invoke(
            "SieveScript/set",
            json!({ "accountId": account, "onSuccessActivateScript": running.id.as_str() }),
        )
    });
    let listed = sieve_scripts::list_call(&mut request, account);
    let response = executor
        .execute(&request)
        .await
        .map_err(JmapError::after_write)?;
    let result = response.result(&set).map_err(JmapError::after_write)?;
    if let Some(refusal) = set_refusal(result, "notUpdated", "singleton") {
        return Err(JmapError::refused("singleton", refusal).into());
    }
    let written = state(result, "newState")
        .ok_or_else(|| JmapError::unanswered("singleton", "updated", "notUpdated"))?;
    let after = response
        .result(&listed)
        .ok()
        .and_then(|result| sieve_scripts::parse(result).ok());
    // Each step left from the state the one before it left: nothing landed between them.
    let mut last = Some(written);
    if let Some(call) = &restore {
        let restored = response.result(call).ok();
        last = restored
            .filter(|restored| state(restored, "oldState") == last)
            .and_then(|restored| state(restored, "newState"));
        let runs_again = after.as_ref().is_some_and(|after| {
            after
                .list
                .iter()
                .any(|script| script.id == running.id && script.active)
        });
        if !runs_again {
            return Err(ProviderError::needs_confirmation(
                "the out-of-office reply was switched on, but the account's mail rules may not \
                 have been switched on again; read them again",
            ));
        }
    }
    let listed_state = scripts.state.as_str();
    let one_counter = state(result, "oldState") == Some(listed_state);
    let unbroken =
        one_counter && last.is_some() && after.as_ref().map(|a| a.state.as_str()) == last;
    if !toggle {
        let version = if one_counter {
            unbroken.then(|| last.map(VacationVersion::new)).flatten()
        } else {
            Some(VacationVersion::new(written))
        };
        return Ok(VacationReceipt::new(version, RulesEffect::Untouched));
    }
    let half_done = || {
        ProviderError::needs_confirmation(
            "the out-of-office reply's text was stored, but switching it on or off was not; \
             read it again before writing again",
        )
    };
    // 2. The include, guarded by the `SieveScript` state the first request left. Where the words
    // left from the listed state, the two types are one counter (as on Stalwart), and the first
    // request moved it: the guard is the state it left. Where they did not and the counters are
    // known to be one, something landed between the listing and the words (an unguarded write
    // does not check), and the script is not written over. Otherwise the counters are apart, and
    // the listed state guards it.
    let step_two = if one_counter {
        if !unbroken {
            return Err(half_done());
        }
        last.unwrap_or(written).to_owned()
    } else if listing.reply_state.as_deref() == Some(listed_state) {
        return Err(half_done());
    } else {
        listed_state.to_owned()
    };
    let reply = after.as_ref().map_or(reply_name(scripts), reply_name);
    let blob = match compose(text, reply, on) {
        Ok(text) => sieve_scripts::upload(executor, account, &text)
            .await
            .map_err(|_| half_done())?,
        Err(_) => return Err(half_done()),
    };
    let mut request = Request::new([capability::CORE, capability::SIEVE]);
    let set = request.invoke(
        "SieveScript/set",
        json!({
            "accountId": account,
            "ifInState": step_two,
            "update": { running.id.as_str(): { "blobId": blob.as_str() } },
        }),
    );
    let response = executor.execute(&request).await.map_err(|_| half_done())?;
    let result = response.result(&set).map_err(|_| half_done())?;
    if result
        .get("updated")
        .and_then(|updated| updated.get(running.id.as_str()))
        .is_none()
    {
        return Err(half_done());
    }
    let version = result
        .get("newState")
        .and_then(Value::as_str)
        .map(VacationVersion::new);
    Ok(VacationReceipt::new(version, RulesEffect::Untouched))
}

/// A state a `/set` answer names under `key` (`oldState`, `newState`).
fn state<'a>(result: &'a Value, key: &str) -> Option<&'a str> {
    result.get(key).and_then(Value::as_str)
}

#[cfg(test)]
#[path = "vacation_include_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "vacation_include_read_tests.rs"]
mod read_tests;
