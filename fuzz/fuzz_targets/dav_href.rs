#![no_main]

//! Fuzz the canonical DAV href: arbitrary text goes through `DavHref::collection`, `member` and
//! `respell`. The invariants are panic-freedom and the canonical form's own: what is accepted
//! respells to itself, and a member and a collection of the same text agree on the path.

use engine_core::dav_href::{DavHref, HrefContext};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(raw) = std::str::from_utf8(data) else {
        return;
    };
    let cx = HrefContext::at_home("https://dav.example.net/").expect("a fixed home");
    if let Ok(respelled) = DavHref::respell(raw) {
        assert_eq!(DavHref::respell(&respelled).as_deref(), Ok(respelled.as_str()));
    }
    if let Ok(collection) = DavHref::collection(raw, &cx) {
        assert!(collection.is_collection());
        assert_eq!(
            DavHref::respell(collection.as_str()).as_deref(),
            Ok(collection.as_str())
        );
        assert_eq!(
            DavHref::collection(collection.as_str(), &cx).as_ref(),
            Ok(&collection)
        );
    }
    if let Ok(member) = DavHref::member(raw, &cx) {
        assert!(!member.is_collection());
        assert_eq!(DavHref::respell(member.as_str()).as_deref(), Ok(member.as_str()));
        assert_eq!(DavHref::member(member.as_str(), &cx).as_ref(), Ok(&member));
    }
});
