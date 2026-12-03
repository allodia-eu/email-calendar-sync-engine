//! A multistatus read with `into_multistatus()` has not had its hrefs read against the request
//! that returned it, so its members and collections are unset. A caller that takes one that way
//! may read properties and nothing that names an id; one that needs ids calls `into_listing`.
//! Red when a file that reads an unlocated status also asks it for members.

#[test]
fn a_caller_of_into_multistatus_reads_no_member_from_it() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut checked = 0;
    for entry in std::fs::read_dir(src).expect("src") {
        let path = entry.expect("entry").path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.extension().is_none_or(|ext| ext != "rs")
            || name.ends_with("_tests.rs")
            || name == "response.rs"
        {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("source");
        let code = text.split("\n#[cfg(test)]").next().unwrap_or_default();
        if !code.contains(".into_multistatus()") && !code.contains("::into_multistatus") {
            continue;
        }
        checked += 1;
        for forbidden in [".member()", ".collection()", ".listed", "is_entry_of"] {
            assert!(
                !code.contains(forbidden),
                "{name} reads an unlocated status and asks it for {forbidden}"
            );
        }
    }
    assert!(checked >= 4, "the scan found its callers: {checked}");
}
