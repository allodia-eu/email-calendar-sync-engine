//! How a server says it dealt with only part of the messages a command named (RFC 9738).
//!
//! `MESSAGELIMIT` counts the messages a command reads. A server that stops there answers `OK`
//! with the code on its completion, or on an untagged `NO` where the completion has another code
//! to carry (§3.1), and one that will not begin answers a tagged `NO`. Taken for the whole, such
//! an answer would remove the mail it leaves out.

use crate::{
    error::{ImapError, ServerReply},
    transport::Response,
};

/// Whether an answered command says it was cut off.
pub(crate) fn says_cut_off(response: &Response) -> bool {
    completion_says_cut_off(&response.detail)
        || response
            .untagged()
            .iter()
            .any(|line| line_says_cut_off(line))
}

/// Whether `detail`, what follows a completion's status, says so.
pub(crate) fn completion_says_cut_off(detail: &str) -> bool {
    opens_with_code(detail.as_bytes())
}

/// Whether `line`, an untagged response without its `* `, says so.
pub(crate) fn line_says_cut_off(line: &[u8]) -> bool {
    line.get(..3)
        .is_some_and(|status| status.eq_ignore_ascii_case(b"NO "))
        && opens_with_code(&line[3..])
}

fn opens_with_code(text: &[u8]) -> bool {
    const CODE: &[u8] = b"[MESSAGELIMIT";
    text.get(..CODE.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(CODE))
}

/// Whether a `NO` refuses the command for the number of messages it names: with RFC 9738's code,
/// or with the `LIMIT` Yahoo sends (`docs/spec-deviations.md`, YAHOO-12).
pub(crate) fn refused_for_size(reply: &ServerReply) -> bool {
    reply.opens_with("LIMIT") || reply.opens_with("MESSAGELIMIT")
}

/// The failure of a command that names no more than the server allows, or on a server that states
/// no limit, and was cut off all the same.
pub(crate) fn cut_off() -> ImapError {
    ImapError::protocol("an answer cut off at a message limit the command kept to")
}
