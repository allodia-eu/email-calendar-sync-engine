//! What a refused `CREATE` or `RENAME` comes to.

use engine_provider::{ProviderError, TargetRefusal};

use crate::error::ImapError;

/// A refused `CREATE` or `RENAME`: the server refusing the name where `names_it` (its `[CANNOT]`
/// is about the name, not about where the folder would go), else the error as classified. The
/// server's error is the `source` either way.
pub(super) fn refusal(err: ImapError, names_it: bool) -> ProviderError {
    if names_it && err.refuses_name() {
        ProviderError::refused_by_target(TargetRefusal::NameRefused).with_source(err)
    } else {
        err.into()
    }
}

/// Why a `RENAME` did not go through.
pub(super) enum Refused {
    /// The server cannot put a folder there (`[CANNOT]`), which a trash can recover from. Holds
    /// the error to report otherwise.
    Cannot(ProviderError),
    /// Anything else, already classified.
    Other(ProviderError),
}

impl From<Refused> for ProviderError {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Cannot(err) | Refused::Other(err) => err,
        }
    }
}

/// The path of the folder holding `path`, by `delimiter`; `None` at the top.
pub(super) fn parent_path<'a>(path: &'a str, delimiter: Option<&str>) -> Option<&'a str> {
    delimiter
        .and_then(|d| path.rsplit_once(d))
        .map(|(parent, _)| parent)
}
