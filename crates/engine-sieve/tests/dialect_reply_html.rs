//! An out-of-office reply with an HTML body, as a rule of the script
//! (`engine_sieve::dialect::reply`): `vacation :mime` with a `multipart/alternative` reason, a text
//! part and an HTML part. Roundcube's forms write no `:mime`, but its parser keeps the flag and
//! writes it back, after `:from` (`fixtures/roundcube/reply_mime.sieve`, `README.md` there).

use engine_core::{
    time::UtcDateTime,
    vacation::{AutoReply, VacationResponse},
};
use engine_sieve::dialect::{
    DialectErrorKind,
    reply::{ReplyRefusal, ScriptReply, read_reply, write_reply},
};

const MIME: &str = include_str!("fixtures/roundcube/reply_mime.sieve");
const WINDOW: &str = include_str!("fixtures/roundcube/reply_window.sieve");

fn at(text: &str) -> UtcDateTime {
    text.parse().expect("a UTC instant")
}

fn read(script: &str) -> VacationResponse {
    match read_reply(script) {
        ScriptReply::Read { reply, .. } => *reply,
        other => panic!("expected a reply read, got {other:?}"),
    }
}

fn bodies(text: Option<&str>, html: &str) -> VacationResponse {
    let mut reply = AutoReply::default().with_subject("Away").with_html(html);
    reply.text = text.map(str::to_owned);
    VacationResponse::default().with_reply(reply).turned_on()
}

fn refusal(result: Result<String, engine_sieve::dialect::DialectError>) -> ReplyRefusal {
    match result.expect_err("refused").kind() {
        DialectErrorKind::Reply(reason) => reason,
        other => panic!("expected a reply refusal, got {other:?}"),
    }
}

/// A reply rule over `vacation`'s arguments and reason, as the plugin lays one out.
fn rule(vacation: &str) -> String {
    format!(
        "require [\"vacation\"];\r\n# rule:[Out-of-Office]\r\nif true\r\n{{\r\n\t{vacation};\r\n}}\r\n"
    )
}

#[test]
fn an_html_reply_is_written_as_vacation_mime_with_a_text_and_an_html_part() {
    let written = write_reply("", &bodies(Some("I am away."), "<p>I am <b>away</b>.</p>")).unwrap();
    assert_eq!(
        written,
        rule(
            "vacation :subject \"Away\" :mime text:\r\n\
             Content-Type: multipart/alternative; boundary=\"=_alternative\"\r\n\
             \r\n\
             --=_alternative\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             Content-Transfer-Encoding: quoted-printable\r\n\
             \r\n\
             I am away.\r\n\
             --=_alternative\r\n\
             Content-Type: text/html; charset=utf-8\r\n\
             Content-Transfer-Encoding: quoted-printable\r\n\
             \r\n\
             <p>I am <b>away</b>.</p>\r\n\
             --=_alternative--\r\n\
             .\r\n"
        )
    );
}

#[test]
fn the_plugin_keeps_an_html_reply_as_written_and_it_reads_back() {
    // `:days`, `:subject` and `:from`, then `:mime`, in the plugin's order.
    let reply = read(MIME);
    assert!(reply.enabled);
    assert_eq!(reply.window.start, Some(at("2030-01-02T09:00:00Z")));
    assert_eq!(reply.window.end, Some(at("2030-01-09T17:30:01Z")));
    assert_eq!(reply.reply.subject.as_deref(), Some("Away"));
    assert_eq!(
        reply.reply.text.as_deref(),
        Some("I am away.\nBack on the ninth.")
    );
    assert_eq!(
        reply.reply.html.as_deref(),
        Some("<p>I am away.</p>\n<p>Back on the <b>ninth</b>. Café</p>")
    );
    assert_eq!(write_reply(MIME, &reply).unwrap(), MIME);
}

#[test]
fn every_html_reply_reads_back_as_written() {
    let long = format!(
        "<p>{}</p>",
        "Back on the ninth, with a long line. ".repeat(8)
    );
    for (text, html) in [
        (Some("I am away."), "<p>I am away.</p>"),
        (Some("Away."), "<p>I am away.</p>"),
        (Some("Two\nlines\n"), "<p>Two</p>\n<p>lines</p>\n"),
        (Some(""), "<p>x</p>"),
        (Some(".\n..dots"), "<p>.</p>\n."),
        (Some("Grüße, 🙂"), long.as_str()),
        // `&#0;` decodes to a NUL, which the derived text holds as U+FFFD.
        (None, "<p>a&#0;b</p>"),
        (Some("x"), "<p>a&#x0;b</p>"),
    ] {
        let reply = bodies(text, html);
        let written = write_reply(WINDOW, &reply).unwrap();
        let back = read(&written);
        // A text that is the HTML's derived text reads back as HTML alone: the two write the
        // same rule.
        let mut expected = reply.reply.clone();
        expected.text = text
            .filter(|text| *text != engine_mime::html_to_text(html))
            .map(str::to_owned);
        assert_eq!(back.reply, expected, "{text:?}");
        assert_eq!(write_reply(WINDOW, &back).unwrap(), written, "{text:?}");
        // The other rule, byte for byte.
        assert!(written.ends_with(&WINDOW[WINDOW.find("# rule:[Invoices]").unwrap()..]));
        assert_eq!(write_reply(&written, &back).unwrap(), written, "{text:?}");
    }
    let off = bodies(Some("Off."), "<p>x</p>").turned_off();
    let back = read(&write_reply("", &off).unwrap());
    assert_eq!((back.enabled, back.reply), (false, off.reply));
}

#[test]
fn html_alone_gets_a_text_part_derived_from_it_which_reads_as_no_text_of_its_own() {
    let html = "<p>I am <b>away</b>.</p><p>Back on the ninth.</p>";
    let written = write_reply("", &bodies(None, html)).unwrap();
    // The rule rests on the derivation: pinned, so a change to it shows here.
    assert_eq!(
        engine_mime::html_to_text(html),
        "I am away.\nBack on the ninth."
    );
    assert!(
        written.contains(
            "quoted-printable\r\n\r\nI am away.\r\nBack on the ninth.\r\n--=_alternative\r\n"
        ),
        "{written}"
    );
    let back = read(&written);
    assert_eq!(
        (back.reply.text, back.reply.html.as_deref()),
        (None, Some(html))
    );
    // A text of the reply's own that differs from the derived one stays its own.
    let own = read(&write_reply("", &bodies(Some("Away."), html)).unwrap());
    assert_eq!(own.reply.text.as_deref(), Some("Away."));
}

#[test]
fn a_text_reply_keeps_its_bytes_and_drops_mime_over_an_html_one() {
    let text = read(WINDOW);
    assert_eq!(write_reply(WINDOW, &text).unwrap(), WINDOW);
    let html = write_reply(WINDOW, &bodies(Some("x"), "<p>x</p>")).unwrap();
    assert_eq!(write_reply(&html, &text).unwrap(), WINDOW);
}

#[test]
fn another_writer_s_alternative_and_a_single_part_read() {
    // The reason Stalwart writes for a JMAP reply with both bodies.
    let stalwart = rule(
        "vacation :mime :subject \"Away\" \"Content-Type: multipart/alternative;\r\n \
         boundary=\\\"b1\\\"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=\\\"utf-8\\\"\r\n\
         Content-Transfer-Encoding: 7bit\r\n\r\nI am away.\r\n--b1\r\n\
         Content-Type: text/html; charset=\\\"utf-8\\\"\r\nContent-Transfer-Encoding: quoted-printable\r\n\
         \r\n<p>I am <b>away</b>. Caf=C3=A9</p>\r\n--b1--\r\n\"",
    );
    let reply = read(&stalwart).reply;
    assert_eq!(
        (reply.text.as_deref(), reply.html.as_deref()),
        (Some("I am away."), Some("<p>I am <b>away</b>. Café</p>"))
    );
    let plain = rule("vacation :mime \"Content-Type: text/plain; charset=utf-8\r\n\r\nAway.\"");
    let reply = read(&plain).reply;
    assert_eq!((reply.text.as_deref(), reply.html), (Some("Away."), None));
}

#[test]
fn a_mime_reason_the_reader_cannot_read_leaves_the_reply_unread() {
    for reason in [
        "\"x\"",
        "\"Content-Type: text/plain; format=flowed\r\n\r\nx\"",
        "\"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nx\r\n\
         --b\r\nContent-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERg==\r\n--b--\r\n\"",
        "\"Content-Type: text/plain; charset=x-unknown\r\n\r\nx\"",
        // A CR outside a line end, which no text the writer writes holds.
        "\"Content-Type: text/plain\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\na=0Db\"",
    ] {
        let script = rule(&format!("vacation :mime {reason}"));
        assert!(
            matches!(read_reply(&script), ScriptReply::Unreadable(_)),
            "{reason}"
        );
    }
    // `:mime` twice is no argument list the reader knows.
    let twice = rule("vacation :mime :mime \"Content-Type: text/plain\r\n\r\nx\"");
    assert!(matches!(read_reply(&twice), ScriptReply::Unreadable(_)));
}

#[test]
fn an_html_body_holding_what_no_sieve_string_can_is_refused() {
    for (text, html) in [
        (Some("x"), "<p>a\rb</p>"),
        (Some("a\rb"), "<p>x</p>"),
        (None, "<p>a\0b</p>"),
    ] {
        assert_eq!(
            refusal(write_reply("", &bodies(text, html))),
            ReplyRefusal::ForbiddenCharacter,
            "{html:?}"
        );
    }
    // A `${` where the script would expand it.
    let variables = "require [\"variables\"];\r\nset \"a\" \"b\";\r\n";
    assert_eq!(
        refusal(write_reply(variables, &bodies(Some("x"), "<p>${a}</p>"))),
        ReplyRefusal::Expanded
    );
    let empty = VacationResponse::default().with_reply(AutoReply::default().with_subject("Away"));
    assert_eq!(
        refusal(write_reply("", &empty.turned_on())),
        ReplyRefusal::NoText
    );
}

#[test]
fn a_mime_reason_in_a_script_with_lf_line_ends_reads() {
    let crlf = write_reply("", &bodies(Some("Away."), "<p>I am away.</p>")).unwrap();
    let lf = crlf.replace("\r\n", "\n");
    let reply = read(&lf).reply;
    assert_eq!(
        (reply.text.as_deref(), reply.html.as_deref()),
        (Some("Away."), Some("<p>I am away.</p>"))
    );
}
