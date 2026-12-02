//! The properties of the canonical form, over every byte, every pair of the awkward bytes and
//! 100,000 seeded strings. No property-testing dependency: a fixed xorshift generator.

use super::{DavHref, canonical};

/// The bytes that need the most care: the ones a server lists literally or in lower case, the
/// ones with a meaning in a URI, the escape introducer and a non-ASCII byte.
const AWKWARD: [u8; 16] = [
    b'%', b'+', b'=', b'!', b'$', b'&', b'\'', b'*', b',', b';', b'@', b':', b'(', b')', b' ', 0xc3,
];

fn is_literal(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~@:()".contains(&byte)
}

/// `bytes` as one segment, every byte escaped, in the case given.
fn escaped(bytes: &[u8], upper: bool) -> String {
    bytes
        .iter()
        .map(|byte| {
            if upper {
                format!("%{byte:02X}")
            } else {
                format!("%{byte:02x}")
            }
        })
        .collect()
}

fn canonical_segment(raw_segment: &str) -> String {
    let href = DavHref::respell(&format!("/c/{raw_segment}")).unwrap();
    href.strip_prefix("/c/").unwrap().to_owned()
}

/// The bytes a canonical segment names.
fn named_by(segment: &str) -> Vec<u8> {
    canonical::read_segment(segment)
}

#[test]
fn every_byte_has_the_one_spelling_in_either_case() {
    for byte in 0..=255u8 {
        let expected = if is_literal(byte) {
            char::from(byte).to_string()
        } else {
            format!("%{byte:02X}")
        };
        // `/` is the separator, and `.` alone is a dot segment: both are covered below.
        if byte == b'.' {
            continue;
        }
        for upper in [true, false] {
            let raw = escaped(&[byte], upper);
            // `%2F` stays `%2F`: it never becomes a separator.
            assert_eq!(
                canonical_segment(&raw),
                expected,
                "byte {byte:#04x} as {raw}"
            );
        }
        if byte.is_ascii() && !matches!(byte, b'/' | b'?' | b'#' | b'%') {
            let raw = char::from(byte).to_string();
            assert_eq!(canonical_segment(&raw), expected, "byte {byte:#04x} raw");
        }
    }
}

#[test]
fn every_pair_of_awkward_bytes_is_one_spelling() {
    for &first in &AWKWARD {
        for &second in &AWKWARD {
            let bytes = [first, second];
            let upper = canonical_segment(&escaped(&bytes, true));
            assert_eq!(
                upper,
                canonical_segment(&escaped(&bytes, false)),
                "{bytes:?}"
            );
            assert_eq!(named_by(&upper), bytes, "{bytes:?}");
            assert_eq!(canonical_segment(&upper), upper, "idempotent {bytes:?}");
            let mut written = String::new();
            canonical::write_segment(&bytes, &mut written);
            assert_eq!(written, upper, "{bytes:?}");
        }
    }
}

/// A fixed xorshift64 generator, so a failure repeats.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % bound as u64).unwrap()
    }
}

/// A raw path of random pieces: escapes of either case, stray `%`, awkward and plain characters,
/// non-ASCII text and separators.
fn random_path(rng: &mut Seeded) -> String {
    const PIECES: [&str; 22] = [
        "a", "Z", "0", "-", ".", "_", "~", "@", ":", "(", ")", "+", "=", "!", "%", "%2", "%2b",
        "%2F", "%C3%a9", "\u{e9}", " ", "%+f",
    ];
    let mut path = String::from("/");
    for _ in 0..=rng.below(12) {
        match rng.below(8) {
            0 => path.push('/'),
            _ => path.push_str(PIECES[rng.below(PIECES.len())]),
        }
    }
    path
}

#[test]
fn a_hundred_thousand_random_paths() {
    let mut rng = Seeded(0x9e37_79b9_7f4a_7c15);
    let mut kept = 0;
    for _ in 0..100_000 {
        let raw = random_path(&mut rng);
        let Ok(canonical) = DavHref::respell(&raw) else {
            // A leading `//` or a dot segment: the only refusals this alphabet can reach.
            assert!(
                raw.starts_with("//") || raw.split('/').any(|s| s == "." || s == ".."),
                "{raw:?}"
            );
            continue;
        };
        kept += 1;
        assert!(canonical.is_ascii(), "{raw:?}");
        assert_eq!(
            DavHref::respell(&canonical).as_deref(),
            Ok(canonical.as_str()),
            "{raw:?}"
        );
        // The kind follows the input's trailing slash, and the segments stay in number.
        assert_eq!(canonical.ends_with('/'), raw.ends_with('/'), "{raw:?}");
        assert_eq!(
            canonical.matches('/').count(),
            raw.matches('/').count(),
            "{raw:?}"
        );
        // Every byte is either literal or a well-formed upper-case escape.
        let mut at = 0;
        let bytes = canonical.as_bytes();
        while at < bytes.len() {
            if bytes[at] == b'%' {
                assert!(
                    bytes[at + 1..at + 3]
                        .iter()
                        .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(b)),
                    "{canonical}"
                );
                at += 3;
            } else {
                assert!(is_literal(bytes[at]) || bytes[at] == b'/', "{canonical}");
                at += 1;
            }
        }
    }
    assert!(kept > 80_000, "{kept}");
}

#[test]
fn random_bytes_survive_a_round_trip_and_stay_apart() {
    let mut rng = Seeded(0x2545_f491_4f6c_dd1d);
    let mut seen = std::collections::BTreeMap::new();
    for _ in 0..20_000 {
        let length = rng.below(6) + 1;
        let bytes: Vec<u8> = (0..length)
            .map(|_| u8::try_from(rng.below(256)).unwrap())
            .collect();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let spelled = canonical_segment(&escaped(&bytes, rng.below(2) == 0));
        assert_eq!(named_by(&spelled), bytes);
        if let Some(earlier) = seen.insert(spelled, bytes.clone()) {
            assert_eq!(earlier, bytes, "two byte strings met");
        }
    }
}

#[test]
fn the_one_place_two_raw_spellings_meet_is_a_percent_that_starts_no_escape() {
    assert_eq!(canonical_segment("100%"), canonical_segment("100%25"));
    assert_eq!(canonical_segment("%2B"), canonical_segment("+"));
    assert_ne!(canonical_segment("%2F"), canonical_segment("%252F"));
    assert_ne!(canonical_segment("%25"), canonical_segment("%2525"));
}
