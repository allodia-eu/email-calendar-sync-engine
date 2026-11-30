use super::*;

fn read(entity: &str) -> (Option<String>, Option<String>) {
    let bodies = read_text_entity(entity).unwrap_or_else(|| panic!("read: {entity:?}"));
    (bodies.text, bodies.html)
}

#[test]
fn an_entity_holds_the_text_then_the_html_each_quoted_printable() {
    assert_eq!(
        alternative_entity("I am away.", "<p>I am <b>away</b>.</p>"),
        "Content-Type: multipart/alternative; boundary=\"=_alternative\"\r\n\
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
         --=_alternative--"
    );
}

#[test]
fn quoted_printable_escapes_what_it_must_and_breaks_long_lines_softly() {
    let entity = alternative_entity("a=b café \nend\t\n", "<p>x</p>");
    assert!(
        entity.contains("\r\n\r\na=3Db caf=C3=A9=20\r\nend=09\r\n\r\n--=_alternative\r\n"),
        "{entity:?}"
    );

    let long = "word ".repeat(40);
    let html = format!("<p>{}</p>", "é".repeat(60));
    let entity = alternative_entity(&long, &html);
    for line in entity.split("\r\n") {
        assert!(line.len() <= 76, "{line:?}");
    }
    // A soft break never splits an escape.
    assert!(!entity.contains("=\r\nC3") && !entity.contains("=C\r\n"));
    assert_eq!(read(&entity), (Some(long), Some(html)));
}

#[test]
fn the_boundary_cannot_appear_in_a_quoted_printable_body() {
    let text = "--=_alternative\r\n--=_alternative--";
    let entity = alternative_entity(text, text);
    assert_eq!(read(&entity), (Some(text.into()), Some(text.into())));
}

#[test]
fn every_written_entity_reads_back_as_written() {
    for (text, html) in [
        ("", ""),
        ("one", "<p>one</p>"),
        ("two\nlines\n", "<p>two</p>\n<p>lines</p>\n"),
        ("crlf\r\nends", "<p>crlf</p>\r\n"),
        (".leading dot\n.", "<p>.</p>"),
        ("trailing  \n\t", "<p>  </p>  "),
        ("Grüße, 你好, 🙂", "<p>Grüße, 你好, 🙂</p>"),
    ] {
        let written = read(&alternative_entity(text, html));
        let lf = |value: &str| value.replace("\r\n", "\n");
        assert_eq!(
            (written.0.as_deref().map(lf), written.1.as_deref().map(lf)),
            (Some(lf(text)), Some(lf(html))),
            "{text:?}"
        );
    }
}

/// The bytes Stalwart writes for a JMAP reply with a text and an HTML body (observed on the
/// harness, `vacation :mime`'s reason as stored).
const STALWART: &str = "Content-Type: multipart/alternative;\r\n \
    boundary=\"18ec972a5704329c_57457c71946e867a_1bb49a70d28cf267\"\r\n\r\n\
    --18ec972a5704329c_57457c71946e867a_1bb49a70d28cf267\r\n\
    Content-Type: text/plain; charset=\"utf-8\"\r\n\
    Content-Transfer-Encoding: 7bit\r\n\r\n\
    I am away.\r\n\
    --18ec972a5704329c_57457c71946e867a_1bb49a70d28cf267\r\n\
    Content-Type: text/html; charset=\"utf-8\"\r\n\
    Content-Transfer-Encoding: quoted-printable\r\n\r\n\
    <p>I am <b>away</b>. Caf=C3=A9</p>\r\n\
    --18ec972a5704329c_57457c71946e867a_1bb49a70d28cf267--\r\n";

#[test]
fn another_writer_s_alternative_and_a_single_text_part_read_too() {
    assert_eq!(
        read(STALWART),
        (
            Some("I am away.".into()),
            Some("<p>I am <b>away</b>. Café</p>".into())
        )
    );
    assert_eq!(
        read(
            "Content-Type: text/plain; charset=\"utf-8\"\r\n\
             Content-Transfer-Encoding: 7bit\r\n\r\nI am away."
        ),
        (Some("I am away.".into()), None)
    );
    assert_eq!(
        read("MIME-Version: 1.0\r\nContent-Type: text/html\r\n\r\n<p>x</p>"),
        (None, Some("<p>x</p>".into()))
    );
    assert_eq!(
        read(
            "Content-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: base64\r\n\r\nQ2Fm6Q==\r\n"
        ),
        (Some("Café".into()), None)
    );
}

fn alternative(first: &str, second: &str) -> String {
    format!(
        "Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\n{first}\r\n--b\r\n{second}\r\n--b--\r\n"
    )
}

#[test]
fn an_entity_read_as_anything_less_than_it_is_is_not_read() {
    let text = "Content-Type: text/plain\r\n\r\nx";
    let html = "Content-Type: text/html\r\n\r\n<p>x</p>";
    let attachment =
        "Content-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERg==";
    for (case, entity) in [
        ("no header block", "x".to_owned()),
        ("no Content-Type", "\r\nx".to_owned()),
        ("a part without a Content-Type", alternative("\r\nx", html)),
        ("HTML first", alternative(html, text)),
        ("two text parts", alternative(text, text)),
        ("an attachment", alternative(text, attachment)),
        (
            "a third part",
            format!(
                "Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\n{text}\r\n--b\r\n{html}\r\n--b\r\n{html}\r\n--b--\r\n"
            ),
        ),
        (
            "mixed",
            alternative(text, html).replace("multipart/alternative", "multipart/mixed"),
        ),
        (
            "a nested alternative",
            alternative(
                text,
                &alternative(text, html).replace("boundary=b", "boundary=c").replace("--b", "--c"),
            ),
        ),
        (
            "a disposition",
            alternative(text, &html.replace("\r\n\r\n", "\r\nContent-Disposition: attachment; filename=a.html\r\n\r\n")),
        ),
        (
            "another header",
            alternative(text, &html.replace("\r\n\r\n", "\r\nContent-ID: <a@example.com>\r\n\r\n")),
        ),
        ("a header at the top", format!("Subject: Away\r\n{text}")),
        ("flowed text", "Content-Type: text/plain; format=flowed\r\n\r\nx".to_owned()),
        ("enriched text", "Content-Type: text/enriched\r\n\r\nx".to_owned()),
        ("an unknown charset", "Content-Type: text/plain; charset=x-unknown\r\n\r\nx".to_owned()),
        (
            "malformed UTF-8",
            "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n=FF".to_owned(),
        ),
        (
            "malformed quoted-printable",
            "Content-Type: text/plain\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n=ZZ".to_owned(),
        ),
        (
            "an unknown transfer encoding",
            "Content-Type: text/plain\r\nContent-Transfer-Encoding: x-uuencode\r\n\r\nx".to_owned(),
        ),
        (
            "a repeated Content-Type",
            "Content-Type: text/plain\r\nContent-Type: text/html\r\n\r\nx".to_owned(),
        ),
        (
            "an unclosed alternative",
            alternative(text, html).replace("--b--\r\n", ""),
        ),
    ] {
        assert_eq!(read_text_entity(&entity), None, "{case}: {entity:?}");
    }
}

#[test]
fn a_line_breaks_softly_only_past_76_characters_and_a_trailing_space_is_escaped_in_reach() {
    let x = |n: usize| "x".repeat(n);
    // 76 characters fit; 77 break after 75, the soft break's `=` the 76th.
    assert_eq!(quoted_printable(&x(76)), x(76));
    assert_eq!(quoted_printable(&x(77)), format!("{}=\r\nxx", x(75)));
    // A space ending the line is escaped: at column 74 the escape still fits, at 75 and 76 it
    // goes to a line of its own.
    assert_eq!(
        quoted_printable(&format!("{} ", x(73))),
        format!("{}=20", x(73))
    );
    assert_eq!(
        quoted_printable(&format!("{} ", x(74))),
        format!("{}=\r\n=20", x(74))
    );
    assert_eq!(
        quoted_printable(&format!("{} ", x(75))),
        format!("{}=\r\n=20", x(75))
    );
    // An escape is never split: one that would pass column 75 moves whole to the next line.
    assert_eq!(
        quoted_printable(&format!("{}é", x(73))),
        format!("{}=\r\n=C3=A9", x(73))
    );
}
