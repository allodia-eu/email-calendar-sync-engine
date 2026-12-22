//! A write that takes several steps, and what a failure means once one of them was made.

use crate::{ProviderError, ProviderResult};

/// Whether a write of several steps has made one of them.
///
/// The write notes each step the server carried out ([`made`](Self::made)) and passes its end
/// through [`end`](Self::end), so that every failure after the first step, one of a read between
/// two steps included, leaves the write unconfirmed. Starting it again would make the first step
/// a second time, over whatever another client has done since.
///
/// A step that found its work already done (a folder that was gone) is not one that was made.
#[derive(Debug, Default)]
pub struct Steps {
    made: bool,
}

impl Steps {
    /// Notes that the server carried out a step, or may have carried out a part of one.
    pub fn made(&mut self) {
        self.made = true;
    }

    /// The end of the whole write.
    ///
    /// # Errors
    ///
    /// The failure in `result`, needing confirmation where a step was made
    /// ([`ProviderError::after_a_step_was_made`]).
    pub fn end<T>(&self, result: ProviderResult<T>) -> ProviderResult<T> {
        if self.made {
            result.map_err(ProviderError::after_a_step_was_made)
        } else {
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use engine_core::error::FailureClass;

    use super::*;

    #[test]
    fn a_failure_needs_confirming_only_once_a_step_was_made() {
        let failed = || ProviderResult::<()>::Err(ProviderError::retryable("later"));
        let mut steps = Steps::default();
        let before = steps.end(failed()).unwrap_err();
        assert!(!before.requires_confirmation());
        assert_eq!(before.class(), FailureClass::Retryable);
        steps.made();
        let after = steps.end(failed()).unwrap_err();
        assert!(after.requires_confirmation());
        assert!(after.detail().contains("later"));
        assert!(steps.end(Ok(())).is_ok());
    }
}
