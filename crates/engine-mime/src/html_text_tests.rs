use super::html_to_text;

#[test]
fn paragraphs_and_breaks_read_as_before() {
    for (html, text) in [
        (
            "<p>Away until Monday.</p><p>Call the office.</p>",
            "Away until Monday.\nCall the office.",
        ),
        ("one<br>two<br/>three", "one\ntwo\nthree"),
        ("one<br><br>two", "one\n\ntwo"),
        ("<p>I am <b>away</b>.</p>", "I am away."),
        ("Hello world", "Hello world"),
        ("  spaced \n\t out  ", "spaced out"),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}

#[test]
fn every_block_ends_a_line() {
    for (html, text) in [
        ("<div>Back.</div><div>Ask Sam.</div>", "Back.\nAsk Sam."),
        ("<div>Back.</div>\n<div>Ask Sam.</div>", "Back.\nAsk Sam."),
        (
            "<ul><li>one</li><li>two</li></ul><ol><li>three</li></ol>",
            "one\ntwo\nthree",
        ),
        (
            "<h1>Away</h1><blockquote>quoted</blockquote>after",
            "Away\nquoted\nafter",
        ),
        ("above<hr>below", "above\nbelow"),
        ("text<div>block</div>tail", "text\nblock\ntail"),
        (
            "<table><tr><td>a</td><td>b</td></tr><tr><th>c</th><td>d</td></tr></table>",
            "a b\nc d",
        ),
        (
            "<section><article><header>h</header><p>p</p><footer>f</footer></article></section>",
            "h\np\nf",
        ),
        (
            "<pre>x</pre><address>y</address><dl><dt>t</dt><dd>d</dd></dl>",
            "x\ny\nt\nd",
        ),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}

#[test]
fn an_empty_line_counts_once_and_none_leads_or_trails() {
    for (html, text) in [
        // A rich editor's empty line.
        (
            "<div>Back.</div><div><br></div><div>Ask Sam.</div>",
            "Back.\n\nAsk Sam.",
        ),
        // A break that ends its block adds no line.
        ("<div>Back.<br></div><div>Ask Sam.</div>", "Back.\nAsk Sam."),
        ("<p>a</p><p><br></p><p><br></p><p>b</p>", "a\n\nb"),
        ("a<br><br><br><br>b", "a\n\nb"),
        ("<br><br><div><div>a</div></div><br><br>", "a"),
        ("<p></p><p>a</p><p></p>", "a"),
        ("", ""),
        ("<div><br></div>", ""),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}

#[test]
fn entities_decode_and_hidden_content_stays_out() {
    for (html, text) in [
        ("caf&eacute; &amp; &#233;&#x41;&lt;b&gt;", "café & éA<b>"),
        ("a&nbsp;b", "a\u{a0}b"),
        ("AT&T &unknown; & x", "AT&T &unknown; & x"),
        ("a&#10;b&#13;c", "a b c"),
        (
            "<head><title>T</title><style>p{}</style></head><body>Body</body>",
            "Body",
        ),
        (
            "<style type=\"text/css\">div { x: 1 }</style>Shown",
            "Shown",
        ),
        ("<script>var s = \"</div><p>\";</script>Shown", "Shown"),
        ("<template><p>no</p></template>yes", "yes"),
        ("<!-- <p>no</p> -->yes<!DOCTYPE html><?xml x?>", "yes"),
        ("<a href=\"x>y\" title='a>b'>link</a>", "link"),
        ("1 < 2 and 3 <4", "1 < 2 and 3 <4"),
        ("<P>Upper</P><DIV>Case</DIV>", "Upper\nCase"),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}

#[test]
fn the_text_holds_no_nul_and_no_carriage_return() {
    for html in ["<p>a&#0;b</p>", "a&#x0;b", "a\0b"] {
        assert_eq!(html_to_text(html), "a\u{fffd}b", "{html:?}");
    }
    assert_eq!(html_to_text("a\r\nb\rc"), "a b c");
}

/// Runs `html_to_text` on `html` and fails if it takes long enough to be quadratic: a linear
/// scan of a few megabytes takes well under a second even unoptimised, a quadratic one minutes.
fn bounded(html: &str) -> String {
    let started = std::time::Instant::now();
    let text = html_to_text(html);
    let took = started.elapsed();
    assert!(
        took < std::time::Duration::from_secs(20),
        "{} bytes took {took:?}",
        html.len()
    );
    text
}

#[test]
fn a_document_of_many_comments_or_raw_elements_is_read_in_one_pass() {
    assert_eq!(bounded(&"<!---->".repeat(700_000)), "");
    assert_eq!(bounded(&format!("{}x", "<!-- a --!>".repeat(400_000))), "x");
    assert_eq!(bounded(&"<title></title>".repeat(300_000)), "");
    assert_eq!(
        bounded(&format!("{}x", "<style></STYLE >".repeat(300_000))),
        "x"
    );
    assert_eq!(bounded(&"<script>-</script>".repeat(300_000)), "");
    // Unclosed: each runs to the end, once.
    assert_eq!(bounded(&"<!-- x".repeat(500_000)), "");
    assert_eq!(bounded(&"<a b=\"".repeat(500_000)), "");
}

#[test]
fn a_quote_opens_only_an_attribute_value() {
    for (html, text) in [
        (
            "<a href=https://x.test/it's>here</a> and more, it's fine",
            "here and more, it's fine",
        ),
        (
            "<table><tr><td nowrap\">a</td><td>b</td></tr></table>",
            "a b",
        ),
        ("x<img alt=Don't>y", "xy"),
        ("<p title = 'a>b' class=\"c\">kept</p>", "kept"),
        ("<p data-x='unclosed>lost", ""),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}

#[test]
fn preformatted_text_keeps_its_lines_and_spaces() {
    for (html, text) in [
        (
            "<pre>\nline one\n  indented  two\n\nfour</pre>after",
            "line one\n  indented  two\n\nfour\nafter",
        ),
        ("<pre>\r\nkept\r\n</pre>", "kept"),
        ("<listing>\n a  b</listing>", " a  b"),
        ("<textarea>\nx\n y</textarea>", "x\n y"),
        ("<p>a   b</p><pre>c   d</pre>", "a b\nc   d"),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}

#[test]
fn a_line_of_no_break_spaces_is_blank() {
    for (html, text) in [
        ("<p>a</p><p>&nbsp;</p><p>b</p>", "a\n\nb"),
        ("<p>&nbsp; &nbsp;</p><p>a&nbsp;</p><p>&nbsp;b</p>", "a\nb"),
        ("<p>a</p><p>&nbsp;</p><p>&nbsp;</p><p>b</p>", "a\n\nb"),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}

#[test]
fn a_namespaced_tag_is_its_whole_name() {
    assert_eq!(html_to_text("a<o:p>b</o:p>c<p:x>d"), "abcd");
    assert_eq!(html_to_text("a<br/>b<br />c"), "a\nb\nc");
}

#[test]
fn the_head_holds_only_what_comes_before_the_body() {
    for (html, text) in [
        ("<html><head><meta charset=utf-8><p>Hello", "Hello"),
        ("<p>Hi</p><head>tail", "Hi\ntail"),
        ("<head><title>T</title>Text ends it", "Text ends it"),
        (
            "<head><link rel=x><style>p{}</style></head><body>Body</body>",
            "Body",
        ),
        ("<head><meta charset=utf-8></head>after", "after"),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}

#[test]
fn comments_and_raw_text_end_where_a_parser_ends_them() {
    for (html, text) in [
        ("a<!-->b-->c", "ab-->c"),
        ("a<!--->b", "ab"),
        ("<script>x</script_>y</script>z", "z"),
        ("<style>a{}</style-x>b</style>c", "c"),
        ("<script>a</script\n>b", "b"),
        // An escaped `<script>` inside a script: its `</script>` does not end the outer one.
        ("<script><!--<script>x</script>y--></script>z", "z"),
        ("<script><!--x</script>y", "y"),
    ] {
        assert_eq!(html_to_text(html), text, "{html}");
    }
}
