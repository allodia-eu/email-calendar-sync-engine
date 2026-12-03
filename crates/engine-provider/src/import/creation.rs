//! The order a target stored its messages in: [`CreationMark`].

use core::{cmp::Ordering, fmt};

/// Where a stored message stands in the order its folder created messages in, as a target's
/// own identifier for it says
/// ([`MailImporter::creation_mark`](super::MailImporter::creation_mark)).
///
/// Two marks compare only when they come from one **epoch**: one folder under one validity of
/// its identifiers. Across epochs [`partial_cmp`](PartialOrd::partial_cmp) answers `None`, so a
/// host cannot read an order out of keys that have none between them (IMAP's `UIDVALIDITY`
/// changing renumbers a folder). Within an epoch a greater mark was created later.
///
/// The mark is a fact about a key the adapter issued, not about the message's dates: a message
/// imported with an old received date is still the newest one stored.
///
/// # Examples
///
/// ```
/// use std::cmp::Ordering;
///
/// use engine_provider::import::CreationMark;
///
/// let first = CreationMark::new("folder@7", 3);
/// let second = CreationMark::new("folder@7", 9);
/// assert_eq!(first.partial_cmp(&second), Some(Ordering::Less));
/// // The folder was renumbered in between: no order between the two.
/// assert_eq!(first.partial_cmp(&CreationMark::new("folder@8", 9)), None);
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CreationMark {
    epoch: Box<str>,
    position: u64,
}

impl CreationMark {
    /// A mark at `position` in `epoch`, an adapter's own name for the folder and validity its
    /// identifiers count within.
    #[must_use]
    pub fn new(epoch: impl Into<String>, position: u64) -> Self {
        Self {
            epoch: epoch.into().into_boxed_str(),
            position,
        }
    }
}

impl PartialOrd for CreationMark {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (self.epoch == other.epoch).then(|| self.position.cmp(&other.position))
    }
}

/// The epoch names a folder, so it is shown as a key is: only where the build shows values.
impl fmt::Debug for CreationMark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreationMark")
            .field("epoch", &engine_core::redact::Content(&self.epoch))
            .field("position", &self.position)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_of_one_epoch_order_by_position() {
        let (a, b) = (CreationMark::new("e", 1), CreationMark::new("e", 2));
        assert_eq!(a.partial_cmp(&b), Some(Ordering::Less));
        assert_eq!(b.partial_cmp(&a), Some(Ordering::Greater));
        assert_eq!(a.partial_cmp(&a.clone()), Some(Ordering::Equal));
    }

    #[test]
    fn marks_of_different_epochs_have_no_order() {
        let (a, b) = (CreationMark::new("e1", 1), CreationMark::new("e2", 2));
        assert_eq!(a.partial_cmp(&b), None);
        assert_ne!(a, b);
    }

    #[test]
    fn debug_hides_the_epoch_where_the_build_does() {
        let shown = format!("{:?}", CreationMark::new("secret-folder", 4));
        assert_eq!(
            shown.contains("secret-folder"),
            engine_core::redact::SHOWS_VALUES
        );
    }
}
