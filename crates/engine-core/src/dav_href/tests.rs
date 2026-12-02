//! Tables for the canonical form: spellings, origins, refusals, minting, containment.

use super::{DavHref, DavHrefError, HrefContext};

fn home() -> HrefContext {
    HrefContext::at_home("https://dav.example.net/dav/").unwrap()
}

fn member(raw: &str) -> String {
    DavHref::member(raw, &home()).unwrap().to_string()
}

fn collection(raw: &str) -> String {
    DavHref::collection(raw, &home()).unwrap().to_string()
}

#[test]
fn every_spelling_of_one_name_is_one_href() {
    let spellings = [
        "/c/a+b.ics",
        "/c/a%2bb.ics",
        "/c/a%2Bb.ics",
        "/c/a%2B%62.ics",
    ];
    for raw in spellings {
        assert_eq!(member(raw), "/c/a%2Bb.ics", "{raw}");
    }
    for raw in ["/c/caf\u{e9}.ics", "/c/caf%C3%A9.ics", "/c/caf%c3%a9.ics"] {
        assert_eq!(member(raw), "/c/caf%C3%A9.ics", "{raw}");
    }
    for raw in [
        "/c/u%40example.org.ics",
        "/c/u@example.org.ics",
        "/c/u%40example.org.ics",
    ] {
        assert_eq!(member(raw), "/c/u@example.org.ics", "{raw}");
    }
    assert_eq!(member("/c/%41%7E.ics"), "/c/A~.ics");
}

#[test]
fn the_probed_names_have_one_canonical_spelling_per_server() {
    // Stalwart lists the sub-delims literal, SabreDAV and Nextcloud in lower-case hex.
    let stalwart = "/dav/cal/carol%40test.local/work/q!$&'*,;.ics";
    let sabre = "/dav/cal/carol@test.local/work/q%21%24%26%27%2a%2c%3b.ics";
    let minted = "/dav/cal/carol@test.local/work/q%21%24%26%27%2A%2C%3B.ics";
    let want = "/dav/cal/carol@test.local/work/q%21%24%26%27%2A%2C%3B.ics";
    for raw in [stalwart, sabre, minted] {
        assert_eq!(member(raw), want, "{raw}");
    }
}

#[test]
fn an_escape_is_read_once() {
    assert_eq!(member("/c/pct%2525.ics"), "/c/pct%2525.ics");
    assert_eq!(member("/c/pct%25.ics"), "/c/pct%25.ics");
    assert_eq!(member("/c/a%2Fb.ics"), "/c/a%2Fb.ics");
}

#[test]
fn a_percent_that_starts_no_escape_is_a_literal_percent() {
    assert_eq!(member("/c/100%.ics"), "/c/100%25.ics");
    assert_eq!(member("/c/100%25.ics"), "/c/100%25.ics");
    assert_eq!(member("/c/%zz.ics"), "/c/%25zz.ics");
    assert_eq!(member("/c/%4"), "/c/%254");
}

#[test]
fn an_escape_takes_two_hex_digits_and_no_sign() {
    // `u8::from_str_radix("+f", 16)` is `Ok(15)`.
    assert_eq!(member("/c/%+f"), "/c/%25%2Bf");
    assert_eq!(member("/c/%-1"), "/c/%25-1");
}

#[test]
fn a_collection_ends_in_a_slash_and_a_member_does_not() {
    assert_eq!(collection("/dav/cal/work"), "/dav/cal/work/");
    assert_eq!(collection("/dav/cal/work/"), "/dav/cal/work/");
    assert!(DavHref::collection("/a", &home()).unwrap().is_collection());
    assert!(!DavHref::member("/a/b", &home()).unwrap().is_collection());
    assert_eq!(
        DavHref::member("/a/b/", &home()),
        Err(DavHrefError::TrailingSlash)
    );
    assert_eq!(
        DavHref::member("/", &home()),
        Err(DavHrefError::TrailingSlash)
    );
}

#[test]
fn interior_empty_segments_are_kept() {
    assert_eq!(member("/a//b"), "/a//b");
}

#[test]
fn the_home_origin_is_dropped_and_another_is_kept() {
    for raw in [
        "https://dav.example.net/dav/cal/a.ics",
        "HTTPS://Dav.Example.NET:443/dav/cal/a.ics",
        "https://dav.example.net:443/dav/cal/a.ics",
    ] {
        assert_eq!(member(raw), "/dav/cal/a.ics", "{raw}");
    }
    assert_eq!(
        member("https://other.example.org/cal/a.ics"),
        "https://other.example.org/cal/a.ics"
    );
    assert_eq!(
        member("http://dav.example.net/cal/a.ics"),
        "http://dav.example.net/cal/a.ics"
    );
    assert_eq!(
        member("https://dav.example.net:8443/cal/a.ics"),
        "https://dav.example.net:8443/cal/a.ics"
    );
}

#[test]
fn an_origin_is_written_the_way_url_writes_it() {
    let cx = HrefContext::unbound();
    let one = |raw: &str| DavHref::collection(raw, &cx).unwrap().to_string();
    assert_eq!(
        one("HTTPS://Host.Example.NET:443/p"),
        "https://host.example.net/p/"
    );
    assert_eq!(one("https://[::1]:8443/p/"), "https://[::1]:8443/p/");
    assert_eq!(
        one("https://b\u{fc}cher.example/p/"),
        "https://xn--bcher-kva.example/p/"
    );
    assert_eq!(
        one("https://p01-caldav.example.net:443"),
        "https://p01-caldav.example.net/"
    );
    assert_eq!(one("/p"), "/p/");
}

#[test]
fn the_home_is_the_origin_of_the_url_given() {
    let a = HrefContext::at_home("https://Dav.Example.net:443/some/base?x=1#y").unwrap();
    assert_eq!(a, HrefContext::at_home("https://dav.example.net/").unwrap());
    assert_eq!(
        DavHref::member("https://dav.example.net/p/a.ics", &a)
            .unwrap()
            .as_str(),
        "/p/a.ics"
    );
    for bad in [
        "",
        "/path",
        "ftp://dav.example.net/",
        "file:///p",
        "https://",
    ] {
        assert_eq!(
            HrefContext::at_home(bad),
            Err(DavHrefError::Authority),
            "{bad}"
        );
    }
}

#[test]
fn a_context_without_a_home_keeps_every_origin() {
    assert_eq!(
        DavHref::member("https://dav.example.net/p/a", &HrefContext::unbound())
            .unwrap()
            .as_str(),
        "https://dav.example.net/p/a"
    );
}

#[test]
fn refusals() {
    let cx = home();
    let refused = [
        ("", DavHrefError::Empty),
        ("a.ics", DavHrefError::NotAbsolute),
        ("mailto:a@example.com", DavHrefError::NotAbsolute),
        ("ftp://dav.example.net/a", DavHrefError::NotAbsolute),
        ("//dav.example.net/a", DavHrefError::NetworkPath),
        ("/a?x=1", DavHrefError::Query),
        ("/a#frag", DavHrefError::Fragment),
        ("https://dav.example.net?x/a", DavHrefError::Query),
        ("https://u:p@dav.example.net/a", DavHrefError::Userinfo),
        ("https://u@dav.example.net/a", DavHrefError::Userinfo),
        ("https:///a", DavHrefError::Authority),
        ("https://dav example.net/a", DavHrefError::Authority),
        ("https://dav.example.net\\x/a", DavHrefError::Authority),
        ("/a/./b", DavHrefError::DotSegment),
        ("/a/../b", DavHrefError::DotSegment),
        ("/a/%2E%2e/b", DavHrefError::DotSegment),
        ("/a/%2e", DavHrefError::DotSegment),
        ("/a/b\u{fffd}", DavHrefError::ReplacementCharacter),
    ];
    for (raw, error) in refused {
        assert_eq!(DavHref::member(raw, &cx), Err(error), "member {raw:?}");
        assert_eq!(
            DavHref::collection(raw, &cx),
            Err(error),
            "collection {raw:?}"
        );
    }
}

#[test]
fn an_escaped_replacement_character_is_a_name() {
    assert_eq!(member("/a/%EF%BF%BD"), "/a/%EF%BF%BD");
}

#[test]
fn a_dot_inside_a_name_is_not_a_dot_segment() {
    assert_eq!(member("/a/.hidden"), "/a/.hidden");
    assert_eq!(member("/a/..x"), "/a/..x");
    assert_eq!(member("/a/b."), "/a/b.");
}

#[test]
fn mint_writes_the_uid_bytes_and_never_reads_them() {
    let book = DavHref::collection("/dav/card/work", &home()).unwrap();
    let mint = |uid: &str| DavHref::mint(&book, uid.as_bytes(), "vcf").to_string();
    assert_eq!(mint("plain"), "/dav/card/work/plain.vcf");
    assert_eq!(mint("a+b=c"), "/dav/card/work/a%2Bb%3Dc.vcf");
    assert_eq!(
        mint("u@example.org:(1)"),
        "/dav/card/work/u@example.org:(1).vcf"
    );
    assert_eq!(mint("pct%41"), "/dav/card/work/pct%2541.vcf");
    assert_eq!(mint("caf\u{e9} x"), "/dav/card/work/caf%C3%A9%20x.vcf");
    // A `/` is a name no SabreDAV or Nextcloud takes as `%2F`: the hash names it.
    assert_eq!(
        mint("a/b"),
        format!("/dav/card/work/sha256-{}.vcf", sha256_hex(b"a/b"))
    );
}

#[test]
fn mint_hashes_a_name_over_251_bytes() {
    let book = DavHref::collection("/c/", &home()).unwrap();
    let at_limit = "a".repeat(251);
    assert_eq!(
        DavHref::mint(&book, at_limit.as_bytes(), "ics").as_str(),
        format!("/c/{at_limit}.ics")
    );
    let over = "a".repeat(252);
    let hashed = DavHref::mint(&book, over.as_bytes(), "ics");
    assert_eq!(
        hashed.as_str(),
        format!("/c/sha256-{}.ics", sha256_hex(over.as_bytes()))
    );
    // Counted after encoding: 84 bytes that take three each.
    let wide = "+".repeat(84);
    let encoded = DavHref::mint(&book, wide.as_bytes(), "ics");
    assert!(encoded.as_str().starts_with("/c/sha256-"));
    assert_eq!(
        encoded.as_str().len(),
        "/c/sha256-".len() + 64 + ".ics".len()
    );
}

fn sha256_hex(bytes: &[u8]) -> String {
    use core::fmt::Write;

    use sha2::{Digest, Sha256};
    let mut hex = String::new();
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

/// `href` with the hex digits of every escape in lower case, as SabreDAV and Nextcloud list it.
fn lower_hex(href: &str) -> String {
    let mut out = String::new();
    let mut left = 0u8;
    for ch in href.chars() {
        out.push(if left > 0 {
            ch.to_ascii_lowercase()
        } else {
            ch
        });
        left = if ch == '%' { 2 } else { left.saturating_sub(1) };
    }
    out
}

#[test]
fn a_minted_href_is_what_a_listing_of_it_canonicalises_to() {
    let book = DavHref::collection("/dav/cal/carol%40test.local/work/", &home()).unwrap();
    for uid in [
        "a+b",
        "q!$&'*,;",
        "u@example.org",
        "sp ace",
        "caf\u{e9}",
        "pct%25",
        "(x):y",
    ] {
        let minted = DavHref::mint(&book, uid.as_bytes(), "ics");
        assert_eq!(DavHref::member(minted.as_str(), &home()).unwrap(), minted);
        let listed = lower_hex(minted.as_str());
        assert_eq!(
            DavHref::member(&listed, &home()).unwrap(),
            minted,
            "{listed}"
        );
    }
}

#[test]
fn mint_takes_a_member_as_the_collection_it_was_meant_for() {
    let not_a_slash = DavHref::member("/c/work", &home()).unwrap();
    assert_eq!(
        DavHref::mint(&not_a_slash, b"u", "ics").as_str(),
        "/c/work/u.ics"
    );
}

#[test]
fn is_inside_is_strict_and_by_whole_segment() {
    let cx = home();
    let book = DavHref::collection("/c/work/", &cx).unwrap();
    let inside = |raw: &str| DavHref::member(raw, &cx).unwrap().is_inside(&book);
    assert!(inside("/c/work/a.ics"));
    assert!(inside("/c/work/sub/a.ics"));
    assert!(!inside("/c/workshop/a.ics"));
    assert!(!inside("/c/other/a.ics"));
    assert!(!inside("/c/work"));
    assert!(!book.is_inside(&book));
    assert!(!DavHref::collection("/c/", &cx).unwrap().is_inside(&book));
    let foreign = DavHref::member("https://other.example.org/c/work/a.ics", &cx).unwrap();
    assert!(!foreign.is_inside(&book));
    let member = DavHref::member("/c/work/a", &cx).unwrap();
    assert!(
        !DavHref::member("/c/work/a/b", &cx)
            .unwrap()
            .is_inside(&member)
    );
}

#[test]
fn respell_rewrites_a_path_and_keeps_an_origin_as_it_is() {
    let table = [
        (
            "/dav/cal/carol%40test.local/work/",
            "/dav/cal/carol@test.local/work/",
        ),
        ("/c/a%2bb.ics", "/c/a%2Bb.ics"),
        ("/c/a+b.ics", "/c/a%2Bb.ics"),
        ("/c/work", "/c/work"),
        ("/c/work/", "/c/work/"),
        (
            "https://other.example.org/c/a%2bb",
            "https://other.example.org/c/a%2Bb",
        ),
        ("https://other.example.org", "https://other.example.org/"),
        (
            "HTTPS://Other.Example.ORG:443/c/",
            "https://other.example.org/c/",
        ),
        (
            "https://p01-caldav.example.net:443/c/",
            "https://p01-caldav.example.net/c/",
        ),
        ("http://H.example.org:80/c", "http://h.example.org/c"),
        ("https://[::1]:8443/p", "https://[::1]:8443/p"),
        (
            "https://b\u{fc}cher.example/p/",
            "https://xn--bcher-kva.example/p/",
        ),
    ];
    for (stored, want) in table {
        assert_eq!(DavHref::respell(stored).as_deref(), Ok(want), "{stored}");
    }
    for stored in [
        "",
        "a",
        "//x",
        "/a?b",
        "/a#b",
        "/a/../b",
        "https://u@h.example/a",
        "https:///a",
        "https://host:abc/p",
        "https://ho st/p",
    ] {
        assert!(DavHref::respell(stored).is_err(), "{stored}");
    }
}

#[test]
fn respell_leaves_a_canonical_href_alone() {
    let cx = home();
    for raw in [
        "/dav/cal/carol%40test.local/work/",
        "https://other.example.org:8443/c/a+b.ics",
        "/c/caf\u{e9}",
        "/c/100%",
    ] {
        let one = DavHref::member(raw, &cx)
            .or_else(|_| DavHref::collection(raw, &cx))
            .unwrap();
        assert_eq!(
            DavHref::respell(one.as_str()).unwrap(),
            one.as_str(),
            "{raw}"
        );
    }
}

#[test]
fn an_id_is_made_from_a_href_and_is_never_empty() {
    let href = DavHref::member("/c/a+b", &home()).unwrap();
    let event = crate::ids::EventId::from(href.clone());
    assert_eq!(event.as_str(), "/c/a%2Bb");
    assert_eq!(String::from(href.clone()), "/c/a%2Bb");
    assert_eq!(href.as_ref(), "/c/a%2Bb");
    assert_eq!(crate::ids::DavCollectionId::from(href).as_str(), "/c/a%2Bb");
}

#[test]
fn debug_follows_the_redaction_rule() {
    let href = DavHref::member("/c/a", &home()).unwrap();
    let shown = format!("{href:?}");
    assert_eq!(shown.contains("/c/a"), crate::redact::SHOWS_VALUES);
}

#[test]
fn every_error_says_something_different_and_names_no_href() {
    let errors = [
        DavHrefError::Empty,
        DavHrefError::NotAbsolute,
        DavHrefError::NetworkPath,
        DavHrefError::Authority,
        DavHrefError::Userinfo,
        DavHrefError::Query,
        DavHrefError::Fragment,
        DavHrefError::DotSegment,
        DavHrefError::ReplacementCharacter,
        DavHrefError::TrailingSlash,
    ];
    let said: std::collections::BTreeSet<_> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(said.len(), errors.len());
}
