//! What an IMAP, ManageSieve or SMTP refusal tells a host: its status and code, and none of its
//! words.

use core::fmt::Write as _;

use engine_provider::ProviderError;

use super::*;
use crate::managesieve::{
    error::SieveError,
    response::{Quota, ResponseCode},
};

const HOSTILE: &str = "Folder Payroll for bob@example.com SECRET-TEXT";

/// Every text a host can read off `error`: its detail, `Display` and `Debug`, and the same of
/// each error on its `source` chain.
fn texts(error: &ProviderError) -> String {
    let mut all = format!("{} {} {error:?}", error.detail(), error);
    let mut next = std::error::Error::source(error);
    while let Some(source) = next {
        let _ = write!(all, " {source} {source:?}");
        next = source.source();
    }
    all
}

fn said(error: impl Into<ProviderError>) -> Option<String> {
    error.into().cause().map(ToString::to_string)
}

#[test]
fn a_refusal_carries_its_status_and_the_registered_code_it_names() {
    assert_eq!(
        said(ImapError::no("[CANNOT] CREATE failed")).as_deref(),
        Some("NO CANNOT")
    );
    assert_eq!(
        said(ImapError::no("[overquota] full")).as_deref(),
        Some("NO OVERQUOTA")
    );
    assert_eq!(
        said(ImapError::no("[ALREADYEXISTS foo] x")).as_deref(),
        Some("NO ALREADYEXISTS")
    );
    assert_eq!(said(ImapError::no("no such folder")).as_deref(), Some("NO"));
    assert_eq!(
        said(ImapError::bad("[PARSE] syntax")).as_deref(),
        Some("BAD PARSE")
    );
    assert_eq!(
        said(ImapError::bye("[ALERT] going away")).as_deref(),
        Some("BYE ALERT")
    );
}

#[test]
fn a_bye_line_read_whole_names_its_code() {
    assert_eq!(
        said(ImapError::bye("* BYE [ALERT] going away")).as_deref(),
        Some("BYE ALERT")
    );
    assert_eq!(
        said(ImapError::bye("* BYE going away")).as_deref(),
        Some("BYE")
    );
}

#[test]
fn a_code_outside_the_registry_is_kept_nowhere_not_even_in_debug() {
    let error = ImapError::no("[XSECRET-bob] words");
    assert!(!format!("{error:?}").contains("XSECRET"), "{error:?}");
    let known = ImapError::no("[LIMIT] words");
    let ImapError::No(reply) = known else {
        panic!("a NO")
    };
    assert!(reply.opens_with("LIMIT"));
}

#[test]
fn a_code_the_registry_does_not_list_is_other() {
    assert_eq!(
        said(ImapError::no("[XCUSTOM-CODE] x")).as_deref(),
        Some("NO other")
    );
    assert_eq!(
        said(ImapError::no("[Payroll for bob] x")).as_deref(),
        Some("NO other")
    );
}

#[test]
fn a_sign_in_refusal_keeps_its_code_and_an_oauth_status() {
    let refused = ImapError::refused_sign_in(ServerReply::completion(
        ReplyStatus::No,
        "[AUTHENTICATIONFAILED] bad",
    ));
    assert_eq!(said(refused).as_deref(), Some("NO AUTHENTICATIONFAILED"));
    let limited = ImapError::refused_sign_in(ServerReply::completion(ReplyStatus::No, "[LIMIT] x"));
    assert_eq!(said(limited).as_deref(), Some("NO LIMIT"));
}

#[test]
fn an_smtp_refusal_carries_its_reply_code_and_enhanced_status_code() {
    let refused = crate::smtp_auth::refusal(535, "5.7.8 Authentication credentials invalid", None);
    assert_eq!(said(refused).as_deref(), Some("SMTP 535 5.7.8"));
    let oauth = crate::smtp_auth::refusal(535, "5.7.8 no", Some("invalid_token"));
    assert_eq!(said(oauth).as_deref(), Some("SMTP 535 5.7.8 invalid_token"));
    let plain = crate::smtp_auth::refusal(454, "temporary problem", None);
    assert_eq!(said(plain).as_deref(), Some("SMTP 454"));
    let rejected =
        crate::smtp::classify(550, "5.1.1 <bob@example.com>: Recipient address rejected");
    let crate::smtp::Disposition::RejectedPermanent(reply) = rejected else {
        panic!("a 550 is permanent");
    };
    assert_eq!(
        reply.cause().map(ToString::to_string).as_deref(),
        Some("SMTP 550 5.1.1")
    );
}

#[test]
fn a_manage_sieve_refusal_carries_its_status_and_code() {
    let quota = SieveError::Refused {
        command: "PUTSCRIPT",
        code: Some(ResponseCode::Quota(Quota::MaxSize)),
    };
    assert_eq!(said(quota).as_deref(), Some("NO QUOTA MAXSIZE"));
    let gone = SieveError::Refused {
        command: "GETSCRIPT",
        code: Some(ResponseCode::Nonexistent),
    };
    assert_eq!(said(gone).as_deref(), Some("NO NONEXISTENT"));
    let bare = SieveError::Refused {
        command: "PUTSCRIPT",
        code: None,
    };
    assert_eq!(said(bare).as_deref(), Some("NO"));
    let other = SieveError::Refused {
        command: "PUTSCRIPT",
        code: Some(ResponseCode::Other),
    };
    assert_eq!(said(other).as_deref(), Some("NO other"));
}

#[test]
fn a_failure_with_no_answer_has_no_cause() {
    assert!(
        ProviderError::from(ImapError::protocol("garbled"))
            .cause()
            .is_none()
    );
    assert!(
        ProviderError::from(ImapError::Io(std::io::Error::other("reset")))
            .cause()
            .is_none()
    );
}

#[test]
fn no_text_a_host_can_read_holds_what_the_server_wrote() {
    let hostile_completion = format!("[{HOSTILE}] {HOSTILE}");
    let errors = [
        ImapError::no(&hostile_completion),
        ImapError::no(HOSTILE),
        ImapError::bad(&hostile_completion),
        ImapError::bye(HOSTILE),
        ImapError::refused_sign_in(ServerReply::completion(ReplyStatus::No, HOSTILE)),
        crate::smtp_auth::refusal(535, HOSTILE, Some(HOSTILE)),
        crate::smtp_auth::refusal(450, HOSTILE, None),
        crate::smtp_auth::refusal(504, HOSTILE, None),
        ImapError::protocol(format!("unexpected line: {}", echoed(HOSTILE))),
    ];
    for error in errors {
        let error: ProviderError = error.into();
        let all = texts(&error);
        for leak in ["SECRET", "bob", "Payroll", "example.com"] {
            assert!(!all.contains(leak), "{leak} in {all}");
        }
    }
    let rejected = crate::smtp::classify(550, HOSTILE);
    let all = format!("{rejected:?}");
    assert!(!all.contains("SECRET") && !all.contains("bob"), "{all}");
    // A line the engine did not expect names its length, not its text.
    assert_eq!(echoed(HOSTILE), "<46 bytes>");
    assert_eq!(echoed("OK"), "<2 bytes>");
}
