//! `mint` against a golden table and against the provider's old `resource_name`: a `UID` the new
//! rule writes verbatim kept its name, so an id the engine minted for it before does not change.

use core::fmt::Write;

use sha2::{Digest, Sha256};

use super::{DavHref, HrefContext};

/// The old rule, as `provider-caldav` had it: encode every byte but `unreserved`, put `@ : ( )`
/// back, and hash the `UID` when the name passes 251 bytes or the `UID` holds a `/`.
fn resource_name(uid: &str) -> String {
    let mut encoded = String::new();
    for &byte in uid.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            write!(encoded, "%{byte:02X}").unwrap();
        }
    }
    let encoded = encoded
        .replace("%40", "@")
        .replace("%3A", ":")
        .replace("%28", "(")
        .replace("%29", ")");
    if encoded.len() <= 251 && !uid.contains('/') {
        return encoded;
    }
    hashed(uid)
}

fn hashed(uid: &str) -> String {
    let mut name = String::from("sha256-");
    for byte in Sha256::digest(uid.as_bytes()) {
        write!(name, "{byte:02x}").unwrap();
    }
    name
}

fn book() -> DavHref {
    DavHref::collection("/dav/card/work/", &HrefContext::unbound()).unwrap()
}

fn minted(uid: &str) -> String {
    DavHref::mint(&book(), uid.as_bytes(), "vcf").to_string()
}

#[test]
fn golden_verbatim_names() {
    for uid in [
        "plain",
        "u@example.com",
        "@",
        ":",
        "urn:uuid:00124367-cad7-8ac6-b2e4-ccfa4a8c9779",
        "040000008200E00074C5B7101A82E00800000000",
        "-._~",
        "a.b_c-d~e@x:y",
    ] {
        assert_eq!(minted(uid), format!("/dav/card/work/{uid}.vcf"), "{uid:?}");
        assert_eq!(
            resource_name(uid),
            uid,
            "unchanged from the old rule: {uid:?}"
        );
    }
}

/// Every name that would need an escape or a `( )` is named by its hash: iCloud's CardDAV stores
/// an escaped name decoded and never serves it again, Google's calendar strands a `%20`, and
/// Yahoo's CardDAV drops `(` and `)`.
#[test]
fn golden_hashed_names() {
    let table = [
        (
            "a+b=c".to_owned(),
            "a905cf241ebaf447326121024ec60934437875c4022f5ffc7881a22f73891e9a",
        ),
        (
            "a".repeat(252),
            "03aaf5773717feae6f704bf2637ae0a9af8b1b26c3493ef29553818378773a04",
        ),
        (
            "a/b".to_owned(),
            "c14cddc033f64b9dea80ea675cf280a015e672516090a5626781153dc68fea11",
        ),
        (
            "@".repeat(252),
            "bca3ef50792679184bbb7c7938366a6e4ecf5fa72bd3efe55bf49fe5a6049802",
        ),
    ];
    for (uid, digest) in &table {
        assert_eq!(minted(uid), format!("/dav/card/work/sha256-{digest}.vcf"));
        assert_eq!(hashed(uid), format!("sha256-{digest}"));
    }
    for uid in [
        "(",
        ")",
        "@:()",
        "q!$&'*,;",
        "100%",
        "pct%41",
        "%",
        "caf\u{e9}",
        "\u{1f600}",
        "sp ace",
        "a?b#c",
        "tab\tnl\n",
        "a+b",
    ] {
        assert_eq!(
            minted(uid),
            format!("/dav/card/work/{}.vcf", hashed(uid)),
            "{uid:?}"
        );
    }
}

#[test]
fn a_minted_name_never_holds_an_escape_or_a_sub_delim() {
    let mut uids: Vec<String> = (0u8..=127)
        .map(|byte| format!("a{}", char::from(byte)))
        .collect();
    uids.extend(["caf\u{e9}", "x y", "a%41", "(z)"].map(str::to_owned));
    for uid in &uids {
        let name = minted(uid);
        let name = name.trim_start_matches("/dav/card/work/");
        assert!(
            name.bytes().all(|byte| byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'@' | b':')),
            "{uid:?} -> {name}"
        );
    }
}

#[test]
fn the_old_and_new_rules_agree_on_every_verbatim_uid() {
    let mut uids = Vec::new();
    for length in [1, 100, 249, 250, 251, 252, 253, 300] {
        uids.push("a".repeat(length));
        uids.push(format!("{}@", "a".repeat(length)));
        uids.push(format!("@{}", "a".repeat(length)));
        uids.push(format!("{}:", "b".repeat(length)));
    }
    let mut hashed_count = 0;
    for uid in &uids {
        let name = resource_name(uid);
        hashed_count += usize::from(name.starts_with("sha256-"));
        assert_eq!(
            minted(uid),
            format!("/dav/card/work/{name}.vcf"),
            "{} bytes",
            uid.len()
        );
    }
    assert!(
        hashed_count > 0 && hashed_count < uids.len(),
        "{hashed_count} of {}",
        uids.len()
    );
}

#[test]
fn the_name_limit_is_exact() {
    let at = "a".repeat(251);
    assert_eq!(minted(&at), format!("/dav/card/work/{at}.vcf"));
    assert!(minted(&"a".repeat(252)).contains("sha256-"));
}
