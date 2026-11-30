use super::sanitize_inert_without_media as clean;

#[test]
fn pictures_and_other_media_go_with_what_they_hold() {
    for (html, inert) in [
        (
            "<p>Away<img src=\"data:image/png;base64,iVBORw0KGgo=\" alt=\"sun\"> until Monday.</p>",
            "<p>Away until Monday.</p>",
        ),
        (
            "<p>a<img src=\"https://example.com/p.png\">b</p>",
            "<p>ab</p>",
        ),
        (
            "<picture><source srcset=\"a.webp\"><img src=\"a.png\"></picture><p>text</p>",
            "<p>text</p>",
        ),
        (
            "<video poster=\"p.png\"><source src=\"v.mp4\"><track src=\"t.vtt\">No video.</video>x",
            "x",
        ),
        ("<audio src=\"a.mp3\">No audio.</audio>x", "x"),
        (
            "<object data=\"a.swf\">fallback</object><embed src=\"b.swf\">x",
            "x",
        ),
        (
            "<map name=\"m\"><area href=\"https://example.com\" shape=\"rect\"></map><area>x",
            "x",
        ),
    ] {
        assert_eq!(clean(html), inert, "{html}");
    }
}

#[test]
fn a_css_url_loses_its_declaration_and_nothing_else() {
    for (html, inert) in [
        (
            "<div style=\"color: red; background: url(https://example.com/bg.png) no-repeat; font-weight: bold\">x</div>",
            "<div style=\"color: red; font-weight: bold\">x</div>",
        ),
        (
            "<p style=\"background-image:url('data:image/png;base64,iVBO')\">x</p>",
            "<p>x</p>",
        ),
        // An escaped `url` is still one, as is a list item marker or an image set.
        (
            "<p style=\"list-style-image: u\\72 l(a.png); color: blue\">x</p>",
            "<p style=\"color: blue\">x</p>",
        ),
        (
            "<p style=\"background: image-set('a.png' 1x); --icon: url(a.png);margin:0\">x</p>",
            "<p style=\"margin:0\">x</p>",
        ),
        (
            "<style>p { color: red; background: url(bg.png); } @import \"remote.css\"; \
             @media screen { div { background-image: url(x.png) } } \
             @font-face { font-family: F; src: url(f.woff) }</style><p>x</p>",
            "<style>p { color: red; } @media screen { div {} } @font-face { font-family: F;}</style>\
             <p>x</p>",
        ),
    ] {
        assert_eq!(clean(html), inert, "{html}");
    }
}

#[test]
fn everything_else_is_the_inert_allowlist() {
    for html in [
        "<p>Back on <b>Monday</b>. <a href=\"https://example.com\" rel=\"noopener noreferrer\">Ask Sam</a>.</p>",
        "<div style=\"color: red\">x</div>",
        "<style>p { color: red }</style><p>x</p>",
    ] {
        assert_eq!(clean(html), crate::sanitize_inert(html), "{html}");
        assert_eq!(clean(html), html, "{html}");
    }
    assert_eq!(
        clean("<script>alert(1)</script><p onclick=\"x()\">a</p>"),
        "<p>a</p>"
    );
}

#[test]
fn a_rule_nested_too_deep_to_walk_goes_whole_and_the_next_one_stays() {
    let deep = format!(
        "a{{{}color:red{}b{{color:blue}}",
        "{".repeat(75),
        "}".repeat(76)
    );
    assert_eq!(
        clean(&format!("<style>{deep}</style><p>x</p>")),
        "<style>b{color:blue}</style><p>x</p>"
    );
}

#[test]
fn a_declaration_whose_text_names_a_load_goes_however_it_is_spelled() {
    for (html, inert) in [
        // A string a careless reader would end early.
        (
            "<style>a{content:\"\\\"; background:url(http://x.test/p)\"}</style>",
            "<style>a{}</style>",
        ),
        // A backslash before a line break inside a string.
        (
            "<style>a{content:\"x\\\n\"; background:url(http://x.test/p)}b{color:red}</style>",
            "<style>a{}b{color:red}</style>",
        ),
        // A character reference a careless reader would decode inside a style block.
        (
            "<style>a{background:&#117;rl(http://x.test/p);color:red}</style>",
            "<style>a{color:red}</style>",
        ),
        (
            "<p style=\"filter:progid:DXImageTransform.Microsoft.AlphaImageLoader(src='x.png'); color:red\">x</p>",
            "<p style=\"color:red\">x</p>",
        ),
        (
            "<p style=\"behavior: x; width: expression(1); color: red\">x</p>",
            "<p style=\"color: red\">x</p>",
        ),
        (
            "<style>a{color:red/* a note */}/* gone */</style>",
            "<style>a{color:red}</style>",
        ),
    ] {
        assert_eq!(clean(html), inert, "{html}");
    }
}

#[test]
fn a_style_tag_written_in_an_attribute_is_escaped_and_starts_no_sheet() {
    assert_eq!(
        clean("<p title=\"<style>\">x</p><style>a{background:url(http://x.test/p)}</style>"),
        "<p title=\"&lt;style&gt;\">x</p><style>a{}</style>"
    );
}
