//! Time as a stored record writes it: whole seconds since 1970, by the device's clock.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The largest integer a record may hold: every JSON reader has it exactly.
pub(crate) const MAX_INTEGER: u64 = (1 << 53) - 1;

/// A moment, in whole seconds since 1970-01-01T00:00:00Z.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(u64);

impl Timestamp {
    /// The moment `seconds` after the epoch. One past what a record can hold is the last it can.
    #[must_use]
    pub const fn from_unix(seconds: u64) -> Self {
        Self(if seconds > MAX_INTEGER {
            MAX_INTEGER
        } else {
            seconds
        })
    }

    /// Seconds since the epoch.
    #[must_use]
    pub const fn as_unix(self) -> u64 {
        self.0
    }

    /// This moment and `wait` more.
    #[must_use]
    pub const fn after(self, wait: Duration) -> Self {
        Self::from_unix(self.0.saturating_add(wait.as_secs()))
    }

    /// How long ago `earlier` was, or `None` when it is still to come.
    #[must_use]
    pub const fn since(self, earlier: Self) -> Option<Duration> {
        match self.0.checked_sub(earlier.0) {
            Some(seconds) => Some(Duration::from_secs(seconds)),
            None => None,
        }
    }
}

/// The device's wall clock, as a port so a test can set it.
///
/// The wall clock and not a monotonic one: the waits it measures outlive the process and are
/// stored. It can be changed under the library, which reads every stored time with that in mind.
pub trait Clock: Send + Sync + core::fmt::Debug {
    /// The time now.
    fn now(&self) -> Timestamp;
}

/// [`Clock`] over the operating system's.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        // A clock set to before 1970 reads as 1970: every stored time is then in the future, which
        // the schedule takes as elapsed.
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Timestamp::from_unix(since.as_secs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timestamp_never_leaves_what_a_record_can_hold() {
        let last = Timestamp::from_unix(u64::MAX);
        assert_eq!(last.as_unix(), MAX_INTEGER);
        assert_eq!(last.after(Duration::MAX), last);
        assert_eq!(Timestamp::from_unix(1).since(last), None);
        assert_eq!(
            Timestamp::from_unix(9).since(Timestamp::from_unix(4)),
            Some(Duration::from_secs(5))
        );
    }

    #[test]
    fn the_system_clock_is_past_the_day_this_was_written() {
        assert!(SystemClock.now() > Timestamp::from_unix(1_790_000_000));
    }
}
