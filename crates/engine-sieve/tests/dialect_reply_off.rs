//! Turning off a reply that has no body (#452): nothing to write where there is no rule, and the
//! rule kept as it was where there is one.

use engine_core::vacation::{AutoReply, VacationResponse};
use engine_sieve::dialect::reply::{ScriptReply, read_reply, write_reply};

const WINDOW: &str = include_str!("fixtures/roundcube/reply_window.sieve");
const DISABLED: &str = include_str!("fixtures/roundcube/reply_disabled.sieve");
const ONE_RULE: &str = include_str!("fixtures/roundcube/one_rule.sieve");

fn read(script: &str) -> VacationResponse {
    match read_reply(script) {
        ScriptReply::Read { reply, .. } => *reply,
        other => panic!("expected a reply read, got {other:?}"),
    }
}

#[test]
fn an_off_reply_with_no_body_writes_nothing_where_there_is_no_rule() {
    let off = VacationResponse::default();
    assert_eq!(write_reply("", &off).unwrap(), "");
    assert_eq!(write_reply(ONE_RULE, &off).unwrap(), ONE_RULE);
}

#[test]
fn an_off_reply_with_no_body_switches_the_rule_off_and_keeps_its_words() {
    let off = read(WINDOW).turned_off();
    let mut bare = off.clone();
    bare.reply = AutoReply::default().with_subject("Away");
    let written = write_reply(WINDOW, &bare).unwrap();
    assert_eq!(written, write_reply(WINDOW, &off).unwrap());
    let back = read(&written);
    assert!(!back.enabled);
    assert_eq!(back.reply, off.reply);
    assert_eq!(back.window, off.window);
}

/// A reply off with no body, over `script`: what is written, and what it reads back as.
fn bare_off(script: &str) -> String {
    let mut off = read(script).turned_off();
    off.reply = AutoReply::default();
    let written = write_reply(script, &off).unwrap();
    assert!(!read(&written).enabled);
    written
}

#[test]
fn turning_off_a_body_less_reply_keeps_the_stored_body_bytes() {
    let written = bare_off(WINDOW);
    assert!(
        written.contains("\tvacation :days 7 text:\r\nI am away.\r\nBack on the ninth.\r\n.\r\n;"),
        "{written:?}"
    );
    assert!(written.contains("if false # allof ("), "{written:?}");
    // Every other rule is as it was.
    assert!(written.ends_with(&WINDOW[WINDOW.find("# rule:[Invoices]").unwrap()..]));
    // A `:mime` body is kept whole, parts and encoding.
    let mime = bare_off(include_str!("fixtures/roundcube/reply_mime.sieve"));
    for kept in [
        ":mime text:\r\nContent-Type: multipart/alternative",
        "I am away.\r\nBack on the ninth.\r\n--=_alternative\r\n",
        "<p>Back on the <b>ninth</b>. Caf=C3=A9</p>\r\n--=_alternative--",
    ] {
        assert!(mime.contains(kept), "{kept:?} in {mime:?}");
    }
}

#[test]
fn an_off_reply_with_no_body_over_an_already_disabled_rule_is_the_rule_as_it_was() {
    let written = bare_off(DISABLED);
    assert!(written.contains("if false # allof ("), "{written:?}");
    assert!(written.contains("vacation \"Away.\";"), "{written:?}");
}

#[test]
fn a_reply_rule_that_is_not_first_is_switched_off_and_the_rules_before_it_stay() {
    let script = "require [\"fileinto\",\"vacation\"];\r\n# rule:[Invoices]\r\n\
                  if header :contains \"subject\" \"Invoice\"\r\n{\r\n\tfileinto \"Finance\";\r\n}\r\n\
                  # rule:[Out-of-Office]\r\nif true\r\n{\r\n\tvacation \"Gone.\";\r\n}\r\n";
    let written = bare_off(script);
    assert!(written.starts_with(&script[..script.find("# rule:[Out-of-Office]").unwrap()]));
    assert!(written.contains("if false # true\r\n"), "{written:?}");
    assert!(written.contains("vacation \"Gone.\";"), "{written:?}");
}

#[test]
fn a_bare_top_level_vacation_is_not_the_reply_rule_so_turning_the_reply_off_leaves_it_running() {
    // Outside the plugin's `if … { vacation … }` shape the dialect finds no reply: the account
    // reads as off, and an off write changes nothing, as for an account with no reply at all.
    let script = "require [\"vacation\"];\r\nvacation \"Away\";\r\n";
    assert_eq!(read_reply(script), ScriptReply::Absent);
    assert_eq!(
        write_reply(script, &VacationResponse::default()).unwrap(),
        script
    );
}
