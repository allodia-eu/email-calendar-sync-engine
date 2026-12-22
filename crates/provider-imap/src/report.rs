//! Reporting a message as junk / not junk / phishing over IMAP.
//!
//! IMAP has no report command. The report is the IANA-registered keyword — `$Junk`,
//! `$NotJunk`, `$Phishing` ("IMAP and JMAP Keywords" registry, RFC 5788; `$Phishing`
//! per RFC 9979) — set with `UID STORE`, followed by a `UID MOVE` that files the
//! message. Two commands rather than JMAP's one, because IMAP keeps the flag and the
//! folder in different verbs.
//!
//! **The keyword is stored only if the mailbox keeps it**, and that is not a given: a server
//! that cannot keep it answers `UID STORE +FLAGS ($Junk)` with a plain `OK` and keeps nothing.
//! Whether it does is the one rule every keyword write follows ([`crate::permanent`]: named in
//! `PERMANENTFLAGS`, or `\*` there). The report would
//! read as delivered and be absent on the next `FETCH` — a silent success, and the
//! reason this path checks the response code before it writes rather than trusting the
//! `OK`. Stalwart advertises `\*` (verified live), so the refusal branch is the one
//! the harness cannot exercise.
//!
//! Both keywords in the contradicting pair are handled: the verdict's is added and its
//! opposite removed, so a message is never left asserting it is both junk and not.

use engine_core::{ids::ProviderKey, mail::Keyword};
use engine_provider::{MessageReport, ProviderError, ProviderResult, ReportReceipt, ReportVerdict};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    mutate::after,
    target::{reject_control_chars, select_message},
    transport::Connection,
};

/// The keyword a verdict sets, and the one it clears.
///
/// Spelled in the registry's canonical mixed case. IMAP keywords are
/// case-insensitive (RFC 9051 §2.3.2), so this is a readability choice, not a
/// correctness one — but it is the spelling a server operator will recognise in a log.
/// "Not junk" clears **both** accusations: the user is vouching for the message, and
/// leaving `$Phishing` set would keep the stronger claim standing against it.
const fn keywords_for(verdict: ReportVerdict) -> (&'static str, &'static [&'static str]) {
    match verdict {
        ReportVerdict::Junk => ("$Junk", &["$NotJunk"]),
        ReportVerdict::NotJunk => ("$NotJunk", &["$Junk", "$Phishing"]),
        ReportVerdict::Phishing => ("$Phishing", &["$NotJunk"]),
    }
}

/// Reports `report.target` over `connection`: keyword `STORE`, then `MOVE` into the
/// destination.
///
/// # Errors
///
/// - [`ProviderError::invalid_state`] if the target key is unparseable, a mailbox name carries a
///   control character, or the target mailbox does not keep the verdict keyword (by
///   `PERMANENTFLAGS`) — the report is refused rather than written into a flag the server will
///   discard.
/// - [`ProviderError::conflict`] if the target mailbox's `UIDVALIDITY` has moved, or the mailbox no
///   longer holds the message (the key is stale; re-sync, then retry).
/// - One that needs confirming ([`ProviderError::requires_confirmation`]) where a command's answer
///   was lost, or a later one failed once the keyword was set.
/// - A classified [`ProviderError`] from the underlying command otherwise.
pub(crate) async fn report_message<S>(
    connection: &mut Connection<S>,
    report: &MessageReport,
) -> ProviderResult<ReportReceipt>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let key = &report.target;
    let destination = report.destination.as_str();
    reject_control_chars(destination)?;
    let (mailbox, uid, selected) = select_message(connection, key).await?;

    let (set, clear) = keywords_for(report.verdict);
    let verdict = Keyword::new(set).expect("a report verdict keyword is a valid keyword");
    if !selected.permanent.keeps(&verdict) {
        return Err(ProviderError::invalid_state(format!(
            "{mailbox} does not keep the {set} keyword (PERMANENTFLAGS), so a report would be \
             accepted and discarded"
        )));
    }

    let uid_set = uid.to_string();
    connection
        .uid_store(&uid_set, &format!("+FLAGS.SILENT ({set})"))
        .await?;
    let cleared = connection
        .uid_store(&uid_set, &format!("-FLAGS.SILENT ({})", clear.join(" ")))
        .await;
    cleared.map_err(|err| after(true, err))?;

    // Only move when the message is not already where the verdict wants it; `UID MOVE`
    // into the mailbox that is currently selected is a copy-and-expunge onto itself on
    // some servers, and a no-op is cheaper than finding out which.
    if destination != mailbox {
        let moved = connection.uid_move(&uid_set, destination).await;
        moved.map_err(|err| after(true, err))?;
    }

    Ok(ReportReceipt::new(ProviderKey::clone(key)))
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
