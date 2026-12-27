//! The rules that decide what one session may ask a server for: advertised vs enabled,
//! and what IMAP4rev2 supplies without either.

use super::*;

fn caps(list: &[&str]) -> Negotiated {
    Negotiated::from_capabilities(&list.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>())
}

#[test]
fn an_advertised_extension_is_available_without_enabling_it() {
    let session = caps(&["IMAP4rev1", "IDLE", "LIST-STATUS"]);
    assert!(session.has(Extension::Idle));
    assert!(session.has(Extension::ListStatus));
    assert!(!session.has(Extension::SpecialUse));
}

#[test]
fn capability_atoms_match_case_insensitively() {
    // RFC 9051 §6.1.1: capability names are case insensitive.
    assert!(caps(&["idle"]).has(Extension::Idle));
    assert!(
        caps(&["Imap4Rev2"])
            .enable_arguments()
            .contains(&"IMAP4rev2")
    );
}

#[test]
fn advertising_rev2_is_not_speaking_it() {
    // A dual-revision server behaves as rev1 until the client enables rev2, so the
    // capability alone must grant nothing — including the UTF-8 mailbox names that would
    // otherwise leave modified UTF-7 undecoded on the wire.
    let session = caps(&["IMAP4rev2", "IMAP4rev1"]);
    assert!(!session.rev2());
    assert!(!session.has(Extension::Idle));
    assert!(session.names_are_modified_utf7());
}

#[test]
fn enabling_rev2_supplies_every_extension_it_folded_in() {
    let mut session = caps(&["IMAP4rev2", "IMAP4rev1"]);
    session.confirm_enabled(&["IMAP4rev2".to_owned()]);

    assert!(session.rev2());
    // RFC 9051 Appendix E item 2: folded in, so available with no atom of their own.
    assert!(session.has(Extension::Idle));
    assert!(session.has(Extension::ListStatus));
    assert!(session.has(Extension::SpecialUse));
    // …and names stop being modified UTF-7 (§5.1, Appendix E item 16).
    assert!(!session.names_are_modified_utf7());
}

#[test]
fn qresync_is_not_folded_into_rev2_and_still_needs_its_own_enable() {
    // rev2 took only QRESYNC's CLOSED response code (Appendix E item 9); the extension
    // itself remains RFC 7162's, with its own capability and its own ENABLE.
    let mut session = caps(&["IMAP4rev2", "QRESYNC"]);
    session.confirm_enabled(&["IMAP4rev2".to_owned()]);
    assert!(session.rev2());
    assert!(
        !session.has(Extension::Qresync),
        "rev2 does not grant QRESYNC"
    );

    session.confirm_enabled(&["QRESYNC".to_owned()]);
    assert!(session.has(Extension::Qresync));
}

#[test]
fn an_extension_that_needs_enabling_is_not_had_by_advertising_it() {
    // The trap RFC 5161 exists to prevent: the server offers QRESYNC and sends nothing
    // different until the client says so.
    let session = caps(&["QRESYNC"]);
    assert!(!session.has(Extension::Qresync));
    assert_eq!(session.enable_arguments(), ["QRESYNC"]);
}

#[test]
fn a_bare_enabled_response_enables_nothing() {
    let mut session = caps(&["IMAP4rev2", "QRESYNC"]);
    session.confirm_enabled(&[]);
    assert!(!session.rev2());
    assert!(!session.has(Extension::Qresync));
}

#[test]
fn one_enable_carries_the_dialect_and_every_extension_that_needs_one() {
    let session = caps(&["IMAP4rev2", "IMAP4rev1", "QRESYNC", "IDLE", "LIST-STATUS"]);
    // The dialect leads; IDLE and LIST-STATUS need no announcement, so they are absent.
    assert_eq!(session.enable_arguments(), ["IMAP4rev2", "QRESYNC"]);

    // Nothing to enable at all is an empty list, and the caller issues no command.
    assert_eq!(
        caps(&["IMAP4rev1", "IDLE"]).enable_arguments(),
        [] as [&str; 0]
    );
}

#[test]
fn special_use_is_asked_for_wherever_it_is_advertised_whatever_the_dialect() {
    // rev1 + the extension: the attributes come only when a return option asks (RFC 5258 §3).
    let rev1 = caps(&["IMAP4rev1", "SPECIAL-USE"]);
    assert!(rev1.must_request_special_use());

    // rev1 without it: nothing to ask with, and nothing that would answer.
    assert!(!caps(&["IMAP4rev1"]).must_request_special_use());

    // rev2 **still asks**, because the dialect is not what decides this. rev2 folds the
    // attributes into base `LIST` data (RFC 9051 §7.3.1) and defines no return option — but
    // a rev2 server that also advertises RFC 6154 keeps RFC 6154's rule, and Dovecot's rev2
    // does exactly that: it strips every role from an extended `LIST` that did not ask.
    // Reading "folded in" as "will arrive unbidden" costs every folder its role there.
    let mut rev2 = caps(&["IMAP4rev2", "SPECIAL-USE"]);
    rev2.confirm_enabled(&["IMAP4rev2".to_owned()]);
    assert!(rev2.must_request_special_use());

    // rev2 that never advertised RFC 6154: `has` is true (rev2 folded the attributes in),
    // yet the return option must **not** be sent — a client may not send an option the
    // server has not advertised, and the server must answer `BAD` (RFC 9051 §6.3.9). So the
    // gate is what was advertised, never what the session may use.
    let mut folded_only = caps(&["IMAP4rev2"]);
    folded_only.confirm_enabled(&["IMAP4rev2".to_owned()]);
    assert!(folded_only.has(Extension::SpecialUse));
    assert!(!folded_only.must_request_special_use());
}

#[test]
fn list_myrights_is_had_only_where_advertised_on_either_dialect() {
    // RFC 8440 is neither folded into rev2 nor announced with `ENABLE`: it only adds a
    // `LIST` return option, which a server that never advertised it answers with `BAD`.
    assert!(!Extension::ListMyrights.folded_into_rev2());
    assert!(!Extension::ListMyrights.needs_enable());
    assert!(caps(&["IMAP4rev1", "LIST-MYRIGHTS"]).has(Extension::ListMyrights));
    assert!(!caps(&["IMAP4rev1", "ACL"]).has(Extension::ListMyrights));
}

/// Yahoo's capability line after login, verbatim.
const YAHOO: &[&str] = &[
    "IMAP4rev1",
    "ID",
    "MOVE",
    "NAMESPACE",
    "XYMHIGHESTMODSEQ",
    "UIDPLUS",
    "LITERAL+",
    "CHILDREN",
    "UNSELECT",
    "X-MSG-EXT",
    "OBJECTID",
    "IDLE",
    "ENABLE",
    "UIDONLY",
    "X-UIDONLY",
    "LIST-EXTENDED",
    "LIST-STATUS",
    "SPECIAL-USE",
    "MESSAGELIMIT=1000",
    "PARTIAL",
    "APPENDLIMIT=41697280",
    "COMPRESS=DEFLATE",
];

#[test]
fn uid_mode_is_asked_for_where_advertised_and_holds_only_once_confirmed() {
    // RFC 9586: UIDONLY changes what the server sends, so it takes an `ENABLE`, and a server
    // that limits a mailbox's view without it (Yahoo's default) shows only part of it.
    let mut session = caps(YAHOO);
    assert_eq!(session.enable_arguments(), ["UIDONLY"]);
    assert!(!session.has(Extension::UidOnly));
    session.confirm_enabled(&["UIDONLY".to_owned()]);
    assert!(session.has(Extension::UidOnly));
}

#[test]
fn the_message_limit_is_read_from_the_capability() {
    // RFC 9738: the most messages one command may touch.
    assert_eq!(caps(YAHOO).message_limit(), Some(1000));
    assert_eq!(caps(&["IMAP4rev1"]).message_limit(), None);
    assert_eq!(caps(&["MESSAGELIMIT=many"]).message_limit(), None);
}

#[test]
fn a_fetch_never_names_more_than_the_message_limit() {
    assert_eq!(caps(YAHOO).within_message_limit(0), 1000);
    assert_eq!(caps(YAHOO).within_message_limit(5000), 1000);
    assert_eq!(caps(YAHOO).within_message_limit(200), 200);
    assert_eq!(caps(&["IMAP4rev1"]).within_message_limit(0), 0);
}

#[cfg(feature = "import")]
#[test]
fn the_largest_message_a_server_takes_is_its_appendlimit() {
    // RFC 7889: `APPENDLIMIT=<n>` holds for every mailbox. A bare `APPENDLIMIT` says only that
    // limits differ per mailbox (asked through `STATUS`), so it states no account-wide size.
    assert_eq!(caps(YAHOO).append_limit(), Some(41_697_280));
    assert_eq!(caps(&["IMAP4rev1", "APPENDLIMIT"]).append_limit(), None);
    assert_eq!(caps(&["IMAP4rev1"]).append_limit(), None);
}

#[test]
fn a_role_on_create_is_had_only_where_advertised_on_either_dialect() {
    // RFC 6154 §3: a client MUST NOT send `CREATE … (USE …)` unless the server advertises
    // `CREATE-SPECIAL-USE`, which is a capability apart from `SPECIAL-USE`. RFC 9051 folds in
    // only SPECIAL-USE's list of attributes (Appendix E item 2), and its `CREATE` takes no
    // parameters (§9, `create`), so a rev2 session has it no more than a rev1 one. The
    // parameter changes nothing the server sends unbidden, so there is nothing to `ENABLE`.
    assert!(!Extension::CreateSpecialUse.folded_into_rev2());
    assert!(!Extension::CreateSpecialUse.needs_enable());
    assert_eq!(Extension::CreateSpecialUse.atom(), "CREATE-SPECIAL-USE");

    let mut rev2 = caps(&["IMAP4rev2", "SPECIAL-USE"]);
    rev2.confirm_enabled(&["IMAP4rev2".to_owned()]);
    assert!(rev2.has(Extension::SpecialUse));
    assert!(!rev2.has(Extension::CreateSpecialUse));
    assert!(!caps(&["IMAP4rev1", "SPECIAL-USE"]).has(Extension::CreateSpecialUse));
    assert!(caps(&["IMAP4rev1", "CREATE-SPECIAL-USE"]).has(Extension::CreateSpecialUse));
    assert!(
        !caps(&["IMAP4rev1", "CREATE-SPECIAL-USE"])
            .enable_arguments()
            .contains(&"CREATE-SPECIAL-USE")
    );
}

#[test]
fn a_create_may_give_a_role_only_where_it_is_advertised_and_roles_can_be_read_back() {
    assert!(caps(&["IMAP4rev1", "SPECIAL-USE", "CREATE-SPECIAL-USE"]).may_create_with_role());
    // Advertised, but no role could be read back to tell a retry or confirm the role.
    assert!(!caps(&["IMAP4rev1", "CREATE-SPECIAL-USE"]).may_create_with_role());
    // rev2 makes the role attributes base `LIST` data (RFC 9051 §7.3.1).
    let mut rev2 = caps(&["IMAP4rev2", "CREATE-SPECIAL-USE"]);
    rev2.confirm_enabled(&["IMAP4rev2".to_owned()]);
    assert!(rev2.may_create_with_role());
    // Roles listed, none settable (Dovecot's capability).
    assert!(!caps(&["IMAP4rev1", "SPECIAL-USE"]).may_create_with_role());
}

#[test]
fn a_server_search_needs_sort_esort_esearch_and_a_non_synchronizing_literal() {
    let all = ["SORT", "ESORT", "ESEARCH", "LITERAL+"];
    assert_eq!(caps(&all).mail_search(), Some(Literals::Plus));
    for missing in 0..all.len() {
        let mut have = all.to_vec();
        have.remove(missing);
        assert_eq!(caps(&have).mail_search(), None, "without {}", all[missing]);
    }
    assert_eq!(
        caps(&["SORT", "ESORT", "ESEARCH", "LITERAL-"]).mail_search(),
        Some(Literals::Minus)
    );
    // Both: the one with no length limit.
    assert_eq!(
        caps(&["SORT", "ESORT", "ESEARCH", "LITERAL-", "LITERAL+"]).mail_search(),
        Some(Literals::Plus)
    );
}

#[test]
fn rev2_folds_in_esearch_and_literal_minus_but_not_sort() {
    // RFC 9051 Appendix E item 3: `ESEARCH` and `LITERAL-` are base protocol. `SORT` and
    // `ESORT` are not, so a rev2 server that names neither offers no search.
    let mut session = caps(&["IMAP4rev2", "IMAP4rev1", "SORT", "ESORT"]);
    assert_eq!(session.mail_search(), None);
    session.confirm_enabled(&["IMAP4rev2".to_owned()]);
    assert_eq!(session.mail_search(), Some(Literals::Minus));
    assert!(
        caps(&["IMAP4rev2", "SORT", "ESORT"])
            .mail_search()
            .is_none()
    );
    let mut bare = caps(&["IMAP4rev2"]);
    bare.confirm_enabled(&["IMAP4rev2".to_owned()]);
    assert!(!bare.has(Extension::Sort) && bare.has(Extension::Esearch));
}

#[test]
fn the_new_extensions_need_no_enable() {
    let session = caps(&[
        "IMAP4rev2",
        "SORT",
        "ESORT",
        "ESEARCH",
        "LITERAL+",
        "LITERAL-",
    ]);
    assert_eq!(session.enable_arguments(), ["IMAP4rev2"]);
}

#[test]
fn moving_and_expunging_by_uid_are_reported_where_advertised_or_folded_into_rev2() {
    let reported = |session: &Negotiated| {
        let mut both = session.available_extensions();
        both.retain(|atom| ["MOVE", "UIDPLUS"].contains(atom));
        both
    };
    assert_eq!(reported(&caps(&["IMAP4rev1", "MOVE"])), ["MOVE"]);
    assert_eq!(reported(&caps(&["IMAP4rev1", "UIDPLUS"])), ["UIDPLUS"]);

    // RFC 9051 Appendix E item 2 folds both in, once the session speaks rev2 and not before.
    let mut rev2 = caps(&["IMAP4rev2", "IMAP4rev1"]);
    assert_eq!(reported(&rev2), [] as [&str; 0]);
    assert_eq!(rev2.enable_arguments(), ["IMAP4rev2"]);
    rev2.confirm_enabled(&["IMAP4rev2".to_owned()]);
    assert_eq!(reported(&rev2), ["MOVE", "UIDPLUS"]);
}
