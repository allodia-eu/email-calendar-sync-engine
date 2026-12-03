//! Offline tests for [`FailureCause`]: what a code may be, and how a cause reads.

use super::*;

#[test]
fn a_code_has_the_shape_of_an_identifier_and_nothing_else() {
    for fine in [
        "ErrorItemNotFound",
        "invalidProperties",
        "no-uid-conflict",
        "QUOTA",
        "a",
        "urn:ietf:params:jmap:error:limit",
        "Microsoft.Graph.Error_1",
        &"a".repeat(64),
    ] {
        assert!(CauseCode::new(fine).is_some(), "{fine}");
    }
    for hostile in [
        "",
        "1leadingDigit",
        "-lead",
        "two words",
        "alice@example.com",
        "a/b",
        "<script>",
        "tab\tseparated",
        "line\nbreak",
        "line\r",
        "nul\0",
        "caf\u{e9}",
        "\u{202e}rtl",
        "quote\"d",
        "[CODE]",
        &"a".repeat(65),
    ] {
        assert!(CauseCode::new(hostile).is_none(), "{hostile:?}");
    }
}

#[test]
fn a_cause_reads_as_its_status_code_and_qualifier() {
    assert_eq!(FailureCause::http(404).to_string(), "HTTP 404");
    assert_eq!(
        FailureCause::http(403)
            .with_code("ErrorAccessDenied")
            .to_string(),
        "HTTP 403 ErrorAccessDenied"
    );
    assert_eq!(
        FailureCause::http(400)
            .with_code("limit")
            .with_qualifier("maxSizeRequest")
            .to_string(),
        "HTTP 400 limit maxSizeRequest"
    );
    assert_eq!(
        FailureCause::reply(ReplyStatus::No)
            .with_code("CANNOT")
            .to_string(),
        "NO CANNOT"
    );
    assert_eq!(FailureCause::reply(ReplyStatus::Bad).to_string(), "BAD");
    assert_eq!(FailureCause::reply(ReplyStatus::Bye).to_string(), "BYE");
}

#[test]
fn prose_given_as_a_code_or_qualifier_is_dropped_and_the_status_kept() {
    let cause = FailureCause::http(409)
        .with_code("folder Payroll exists")
        .with_qualifier("bob@example.com");
    assert_eq!(cause.status(), CauseStatus::Http(409));
    assert_eq!(cause.code(), None);
    assert_eq!(cause.qualifier(), None);
    assert_eq!(cause.to_string(), "HTTP 409");
    assert!(!format!("{cause:?}").contains("Payroll"));
}

#[test]
fn an_enhanced_status_code_has_its_own_shape() {
    for fine in ["5.7.8", "4.2.2", "2.0.0", "5.1.10", "5.7.999"] {
        assert!(CauseCode::enhanced(fine).is_some(), "{fine}");
        // The letter-first shape stays closed to it.
        assert!(CauseCode::new(fine).is_none(), "{fine}");
    }
    for bad in [
        "", "5", "5.7", "5.7.8.1", "3.0.0", "5.7.x", "5.7.1000", "5..8", "5.7.8 ", "a.b.c",
    ] {
        assert!(CauseCode::enhanced(bad).is_none(), "{bad:?}");
    }
    let cause = FailureCause::smtp(550).with_enhanced_code("5.7.8");
    assert_eq!(cause.to_string(), "SMTP 550 5.7.8");
    assert_eq!(
        FailureCause::smtp(535)
            .with_enhanced_code("nope")
            .to_string(),
        "SMTP 535"
    );
}

#[test]
fn a_reason_a_registry_does_not_list_reads_as_other() {
    assert_eq!(
        FailureCause::reply(ReplyStatus::No)
            .with_other_code()
            .to_string(),
        "NO other"
    );
}

#[test]
fn an_input_that_is_no_code_leaves_an_earlier_value_as_it_was() {
    let cause = FailureCause::http(400)
        .with_code("limit")
        .with_qualifier("maxSizeRequest")
        .with_code("not a code")
        .with_qualifier("also not")
        .with_enhanced_code("nope");
    assert_eq!(cause.to_string(), "HTTP 400 limit maxSizeRequest");
    let smtp = FailureCause::smtp(550)
        .with_enhanced_code("5.1.1")
        .with_enhanced_code("garbage");
    assert_eq!(smtp.to_string(), "SMTP 550 5.1.1");
}
