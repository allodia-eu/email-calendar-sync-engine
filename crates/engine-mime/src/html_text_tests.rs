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
