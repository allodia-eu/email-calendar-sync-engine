//! The hand-over record of a write that sends no message: an edit, a draft, a folder, an event, a
//! contact.
//!
//! It is the record [`HandOver`] is for a send, written at the same place (immediately before the
//! first byte the server could act on) for the same reason: whoever finds the write after a crash
//! has to know whether the server may have made it. A send's `HandOver` is an argument of
//! `submit_email`. The other verbs are many, each makes its changing requests somewhere inside
//! the adapter, and most make several, so here the outbox puts the record **around** the call
//! ([`recording_changes`]) and the transport picks it up where the bytes leave ([`before_change`],
//! or [`ChangeLog::current`]).
//!
//! It is current only while the call it surrounds is being polled, on the thread that polls it: a
//! future the adapter spawned on another task does not see it. An adapter therefore makes its
//! changes within the call, and says that it records them
//! ([`Capabilities::with_changes_recorded`](crate::Capabilities::with_changes_recorded)); for one
//! that does not say so the outbox writes the record before the call.

use core::{cell::RefCell, convert::Infallible, future::poll_fn, pin::pin};
use std::sync::Arc;

use futures_util::future::{Either, select};
use tokio::sync::watch;

use crate::{
    error::{ProviderError, ProviderResult},
    hand_over::HandOver,
};

thread_local! {
    /// The log of the call being polled on this thread.
    static CURRENT: RefCell<Option<ChangeLog>> = const { RefCell::new(None) };
}

/// The record of the write being made, from inside a transport.
#[derive(Debug, Clone)]
pub struct ChangeLog(Arc<watch::Sender<Stage>>);

#[derive(Debug, Default)]
enum Stage {
    /// Nothing that changes anything has been about to leave.
    #[default]
    Closed,
    /// A transport waits for the record.
    Asked,
    /// It is written: the change may go.
    Recorded,
    /// It could not be written, and why (`HandOver::commit`'s detail): the change must not go.
    Refused(String),
}

impl ChangeLog {
    /// The log of the call being polled on this thread, or `None` outside
    /// [`recording_changes`]: a tool or a test calling an adapter with nothing to record into.
    ///
    /// Taken while the call is polled, it may be committed from anywhere afterwards.
    #[must_use]
    pub fn current() -> Option<Self> {
        CURRENT.with_borrow(Clone::clone)
    }

    /// Records that a change is about to leave, once per call: a later change of the same call
    /// finds it recorded.
    ///
    /// # Errors
    ///
    /// As [`HandOver::commit`]. The change must then not leave.
    pub async fn commit(&self) -> ProviderResult<()> {
        self.0.send_if_modified(|stage| {
            let first = matches!(stage, Stage::Closed);
            if first {
                *stage = Stage::Asked;
            }
            first
        });
        let mut stages = self.0.subscribe();
        let answered = stages
            .wait_for(|stage| matches!(stage, Stage::Recorded | Stage::Refused(_)))
            .await
            .expect("this handle holds the sender");
        match &*answered {
            Stage::Refused(why) => Err(ProviderError::retryable(why.clone())),
            _ => Ok(()),
        }
    }

    /// Answers the first [`commit`](Self::commit) with `hand_over`'s. Never returns: it runs
    /// beside the call and is dropped with it.
    async fn drive(&self, hand_over: &HandOver<'_>) -> Infallible {
        let mut stages = self.0.subscribe();
        stages
            .wait_for(|stage| matches!(stage, Stage::Asked))
            .await
            .expect("this handle holds the sender");
        self.0.send_replace(match hand_over.commit().await {
            Ok(_proof) => Stage::Recorded,
            Err(why) => Stage::Refused(why.detail().to_owned()),
        });
        core::future::pending().await
    }
}

/// Records, in the write being made, that a change is about to leave: what a transport calls
/// immediately before the first byte the server could act on. Does nothing outside
/// [`recording_changes`].
///
/// # Errors
///
/// As [`ChangeLog::commit`].
pub async fn before_change() -> ProviderResult<()> {
    match ChangeLog::current() {
        Some(log) => log.commit().await,
        None => Ok(()),
    }
}

/// Runs `call`, one write through a provider, committing `hand_over` when a transport inside it is
/// about to let the first change leave.
pub async fn recording_changes<F: Future>(hand_over: &HandOver<'_>, call: F) -> F::Output {
    let log = ChangeLog(Arc::new(watch::Sender::new(Stage::default())));
    let mut call = pin!(call);
    let scoped = pin!(poll_fn(|cx| {
        let _current = Current::enter(&log);
        call.as_mut().poll(cx)
    }));
    let drive = pin!(log.drive(hand_over));
    match select(scoped, drive).await {
        Either::Left((done, _)) => done,
        Either::Right((never, _)) => match never {},
    }
}

/// Makes a log the current one until dropped, a panic in the call included.
struct Current(Option<ChangeLog>);

impl Current {
    fn enter(log: &ChangeLog) -> Self {
        Self(CURRENT.replace(Some(log.clone())))
    }
}

impl Drop for Current {
    fn drop(&mut self) {
        CURRENT.set(self.0.take());
    }
}

#[cfg(test)]
#[path = "change_log_tests.rs"]
mod tests;
