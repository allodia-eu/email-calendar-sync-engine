//! The IANA tzdata release a resolution used, recorded beside what it produced.

use core::fmt;

use serde::{Deserialize, Serialize};

/// The bundled IANA tzdata release an occurrence was expanded under.
///
/// Each materialized occurrence records this, and so does its scope's
/// [`ExpansionWindow`](super::ExpansionWindow): a build on a newer release finds the
/// scopes expanded under an older one and re-expands them (`calendar-semantics.md`), and
/// occurrences whose zones did not change stay byte-stable. It is a non-key column, so
/// re-expansion updates it in place. The value is the recurrence layer's bundled tzdb
/// version (e.g. `"2025b"`, from `jiff-tzdb`); this layer has no tzdata and treats it as
/// opaque text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TzdataVersion(Box<str>);

impl TzdataVersion {
    /// Wraps a bundled-tzdb version string.
    #[must_use]
    pub fn new(version: impl Into<String>) -> Self {
        Self(version.into().into_boxed_str())
    }

    /// Returns the version string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TzdataVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::TzdataVersion;

    #[test]
    fn a_release_reads_back_as_written() {
        let release = TzdataVersion::new("2026f");
        assert_eq!(release.as_str(), "2026f");
        assert_eq!(release.to_string(), "2026f");
    }
}
