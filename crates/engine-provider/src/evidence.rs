//! What a write reports: evidence of whether it was applied. The host decides recovery.
//!
//! Conflict, authentication, rate limit and retry delay stay facts of the [`ProviderError`]
//! beside the certainty, never folded into it.

use engine_core::{error::FailureClass, ids::ProviderKey};

use crate::{ProviderError, ProviderResult};

/// Why a write is known not to have been applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotApplied {
    /// Refused before anything left: local validation.
    Local,
    /// The server or protocol cannot give what was asked, such as a guarded write.
    Unsupported,
    /// The write never reached the server whole: no connection, no credential to present, or a
    /// read it needed first that failed. The server judged nothing about it, so the write itself
    /// need not change; the error's class says whether trying again can help.
    NeverSent,
    /// What the write was decided on no longer holds: the guard's state has moved, or the target
    /// is gone or filed elsewhere. Read again before deciding; the same write again is refused
    /// again, so the error is a [`Conflict`](FailureClass::Conflict), never a retryable one.
    Stale,
    /// The server refused it, the state it was decided on does not allow it (a message to delete
    /// for good that is not in Trash, where the adapter can tell), or it failed before anything
    /// was changed in a way the adapter does not tell apart. The error's class says whether trying
    /// again can help.
    Refused,
    /// The server answered that it is throttling.
    Throttled,
}

/// What became of a write.
#[derive(Debug)]
#[must_use]
pub enum WriteEvidence<R> {
    /// Definitely not applied: correct, refresh or retry within budget.
    Unapplied(NotApplied, ProviderError),
    /// Applied, with its receipt, which says what was kept where that can be less than was asked.
    /// Report the loss or repair the rest only.
    Applied(R),
    /// It may or may not have been applied: reconcile or ask, never replay blindly.
    Unknown(ProviderError),
    /// A batch with an answer per item: settle each by its own identity.
    Partial(Vec<(ProviderKey, WriteEvidence<R>)>),
}

impl<R> WriteEvidence<R> {
    /// Whether replaying the write could apply it twice.
    #[must_use]
    pub fn forbids_replay(&self) -> bool {
        match self {
            Self::Unapplied(..) => false,
            Self::Applied(_) | Self::Unknown(_) => true,
            Self::Partial(items) => items.iter().any(|(_, e)| e.forbids_replay()),
        }
    }

    /// The evidence in a [`Provider`](crate::Provider) write's answer.
    ///
    /// A `Provider` write that may have been made fails with
    /// [`ProviderError::needs_confirmation`], and any other failure means it was not made, so
    /// certainty follows from that one fact and never from the failure's class. The class says only
    /// why.
    pub(crate) fn of_provider(result: ProviderResult<R>) -> Self {
        let error = match result {
            Ok(receipt) => return Self::Applied(receipt),
            Err(error) if error.requires_confirmation() => return Self::Unknown(error),
            Err(error) => error,
        };
        let why = match error.class() {
            _ if error.is_credential_failure() => NotApplied::NeverSent,
            FailureClass::RateLimited => NotApplied::Throttled,
            FailureClass::Conflict => NotApplied::Stale,
            _ => NotApplied::Refused,
        };
        Self::Unapplied(why, error)
    }
}

/// The answers of a batch whose items are sent one by one, as they come in.
///
/// A failure that reaches every later item too ([`ProviderError::ends_batch`]: a throttle, a
/// refused credential) ends the batch: the items after it are not sent, and answer
/// [`NotApplied::NeverSent`] with that failure's class and wait.
///
/// # Examples
///
/// ```
/// use engine_core::ids::ProviderKey;
/// use engine_provider::{BatchEvidence, NotApplied, ProviderError, WriteEvidence};
///
/// let keys = ["m1", "m2"].map(|id| ProviderKey::new(id).unwrap());
/// let mut batch = BatchEvidence::<()>::new();
/// for key in &keys {
///     if batch.sends(key) {
///         let throttled = ProviderError::rate_limited("429", None);
///         batch.settle(
///             key,
///             WriteEvidence::Unapplied(NotApplied::Throttled, throttled),
///         );
///     }
/// }
/// let WriteEvidence::Partial(items) = batch.finish() else {
///     panic!()
/// };
/// assert!(matches!(
///     items[0].1,
///     WriteEvidence::Unapplied(NotApplied::Throttled, _)
/// ));
/// assert!(matches!(
///     items[1].1,
///     WriteEvidence::Unapplied(NotApplied::NeverSent, _)
/// ));
/// ```
#[derive(Debug)]
pub struct BatchEvidence<R> {
    settled: Vec<(ProviderKey, WriteEvidence<R>)>,
    ending: Option<ProviderError>,
}

impl<R> Default for BatchEvidence<R> {
    fn default() -> Self {
        Self {
            settled: Vec::new(),
            ending: None,
        }
    }
}

impl<R> BatchEvidence<R> {
    /// A batch with no answer yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `target`'s write is to be sent. When the batch has ended it is not, and has its
    /// answer already.
    #[must_use]
    pub fn sends(&mut self, target: &ProviderKey) -> bool {
        let Some(ending) = &self.ending else {
            return true;
        };
        let error = ending.reworded("not sent: an earlier failure ended the batch");
        let evidence = WriteEvidence::Unapplied(NotApplied::NeverSent, error);
        self.settled.push((target.clone(), evidence));
        false
    }

    /// Records what became of `target`'s write.
    pub fn settle(&mut self, target: &ProviderKey, evidence: WriteEvidence<R>) {
        if let WriteEvidence::Unapplied(_, error) = &evidence
            && error.ends_batch()
        {
            self.ending = Some(error.reworded("an earlier failure ended the batch"));
        }
        self.settled.push((target.clone(), evidence));
    }

    /// The batch's evidence: the one answer of a batch of one, else
    /// [`WriteEvidence::Partial`].
    pub fn finish(mut self) -> WriteEvidence<R> {
        match self.settled.pop() {
            Some((_, only)) if self.settled.is_empty() => only,
            last => {
                self.settled.extend(last);
                WriteEvidence::Partial(self.settled)
            }
        }
    }
}
