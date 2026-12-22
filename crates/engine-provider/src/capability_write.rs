//! What an adapter promises about every write it makes, whatever it changes.

use crate::Capabilities;

impl Capabilities {
    /// Marks every write that is not a send as recorded where it leaves: the adapter's transports
    /// call [`before_change`](crate::before_change) (or commit the current
    /// [`ChangeLog`](crate::ChangeLog)) immediately before the first byte the server could act on.
    ///
    /// The outbox then knows that a write cut off before that reached nothing, and makes it
    /// again. Without this flag it records the hand-over before it calls the adapter at all, so a
    /// write cut off while it connected counts as one that may have been made and is never
    /// repeated: safe, and the change is lost.
    #[must_use]
    pub const fn with_changes_recorded(mut self) -> Self {
        self.changes_recorded = true;
        self
    }

    /// Whether the adapter records every write where it leaves.
    #[must_use]
    pub const fn changes_recorded(self) -> bool {
        self.changes_recorded
    }
}
