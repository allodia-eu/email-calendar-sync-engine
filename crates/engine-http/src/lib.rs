//! `engine-http` — one throttling answer for every HTTP provider.
//!
//! Gmail, Graph, JMAP and CalDAV each classify a rate limit correctly, and each then returns
//! it to the caller unchanged. Nothing waits. That is survivable while an adapter issues one
//! request at a time and simply cannot outrun a limit; it stops being survivable the moment a
//! pass fans out, because the first thing a wide pass meets is the ceiling it was widened
//! towards.
//!
//! So the wait belongs here rather than in an adapter: the four transports differ in how they
//! authenticate and what they parse, and in nothing that decides how long to wait for a `429`.
//! A host that wanted the behaviour uniform would otherwise be relying on four separate
//! implementations happening to agree.
//!
//! # What it does
//!
//! [`send_retrying`] wraps a prepared `reqwest` request. On a throttled reply it waits and
//! sends the request again, up to a bounded number of attempts and a bounded total wait:
//!
//! - **The server's own `Retry-After` wins** where one is supplied. Guessing shorter than a number
//!   the server named is what turns one throttle into several.
//! - **Jitter is added either way**, because the requests being throttled are concurrent — twenty
//!   of them backing off by an identical amount retry in lockstep and throttle again.
//! - **`429` is retried whatever the method.** The reply means the request was refused, not that it
//!   was applied, so replaying it cannot duplicate anything.
//! - **`503` is retried only for a request that changes nothing.** There the outcome is genuinely
//!   unknown: a replayed `POST` is a message sent twice, and a replayed `PUT` or `DELETE` undoes
//!   what another client did in between.
//!
//! # Reporting
//!
//! The engine has no logger — a host owns its own I/O — so a wait that a user would otherwise
//! experience as an unexplained stall is reported through [`ThrottleObserver`], which the host
//! implements and logs. A [`ThrottleEvent`] carries the provider label, the status, the attempt
//! and the delay, and deliberately carries no URL: a request path names the user's own mail.
//!
//! # A server that stops answering
//!
//! The funnel also bounds every wait on the server by the shared
//! [`Deadlines`](engine_provider::Deadlines), phase by phase, so a silent server fails a
//! request after the same time on every HTTP adapter as on IMAP and SMTP, and a large body
//! that keeps moving is never cut off. An adapter builds its client with [`client`] and says
//! which requests are submissions ([`Exchange`]); a failure tells it whether the request
//! [may have been received](SendError::may_have_been_received). See `deadline.rs`.
//!
//! # A request that carries a credential
//!
//! [`AuthenticatedClient`] is the client for those: it asks the account's
//! [`CredentialSource`](engine_provider::CredentialSource) for the credential on every request,
//! sends nothing over plaintext HTTP except to loopback from an account configured on loopback
//! (and builds that account a client no proxy sees), follows no redirect, sends nothing to an
//! origin the source does not permit, and on a `401` the adapter reads as a refusal asks for one
//! replacement and sends the request once more (`docs/design/credential-source.md`). See
//! `authenticated.rs`. How a password or a token goes on the request, and what a `401`'s
//! challenge says about it, is shared too ([`present_credential`], [`present_bearer`],
//! [`judge_by_scheme`]), so every adapter that takes the credential as it stands reads a refusal
//! the same way.

mod authenticated;
mod challenge;
mod classify;
mod deadline;
mod endpoint;
mod error;
mod gate;
mod hand_over;
mod observed;
mod observer;
mod pace;
mod policy;
mod presentation;
mod send;
#[cfg(any(test, feature = "test-server"))]
pub mod test_server;
mod user_agent;

pub use authenticated::{AuthenticatedClient, Unauthorized};
pub use challenge::{asks_for, challenge_schemes, credential_scheme, offered_schemes};
pub use classify::{StatusAlone, Throttle, ThrottleClassifier};
pub use deadline::{Exchange, chunk_within, client};
pub use endpoint::HttpEndpoint;
pub use error::{SendError, gateway_without_answer, may_follow_acceptance};
pub use gate::{GatePermit, RequestGate};
pub use observed::ObservedConnection;
pub use observer::{IgnoreThrottles, ThrottleEvent, ThrottleObserver};
pub use policy::RetryPolicy;
pub use presentation::{
    judge_by_scheme, present_basic, present_bearer, present_credential, present_token,
};
pub use send::{RetryConfig, Sent, send_retrying};
pub use user_agent::{InvalidUserAgent, UserAgent};

#[cfg(test)]
mod classify_send_tests;
#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod pace_tests;
#[cfg(test)]
mod refusal_tests;
#[cfg(test)]
mod send_test_support;
#[cfg(test)]
mod send_tests;
