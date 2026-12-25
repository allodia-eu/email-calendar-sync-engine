//! The token client: the one request that must be made exactly once.
//!
//! A refresh token may be good for a single use, so a second copy of a request can cost the grant.
//! Every request therefore has a client and a connection of its own: no pool to hand it a
//! connection the server has already closed, no retry, and no redirect (a `307` would send the
//! token again, elsewhere). It ends after [`LIMIT`].
//!
//! [`TokenClient::post`] also runs a **commit** once the connection is up (the name looked up, the
//! peer connected, any proxy's tunnel open, TLS agreed) and before a byte of the request is
//! written. That is where a refresh stores that it is about to present its token: late enough that
//! a device without a network stores nothing, and early enough that nothing is presented
//! unrecorded. If the commit fails, the connection is dropped and nothing is sent.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use engine_http::UserAgent;
use engine_tls::TlsClientConfig;
use reqwest::{StatusCode, header::HeaderMap};
use tower_layer::Layer;
use tower_service::Service;

use crate::{AddressPolicy, OAuthError, secure_url::is_loopback};

/// How long one token request may take, connecting included.
const LIMIT: Duration = Duration::from_secs(60);

/// The most of an answer that is read. A token response is a few kilobytes; anything past this is
/// not one.
const BODY: usize = 1024 * 1024;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// What runs between the connection being up and the request being written. `false` sends nothing.
pub(crate) type Commit = Pin<Box<dyn Future<Output = bool> + Send>>;

/// The host's way to a token endpoint: its trust policy, its name and where it lets a request go.
#[derive(Debug, Clone)]
pub struct TokenClient {
    tls: TlsClientConfig,
    user_agent: UserAgent,
    addresses: AddressPolicy,
}

/// What became of one request.
#[derive(Debug)]
pub(crate) enum Posted {
    /// The connection did not come up, so nothing was sent.
    Unreachable(String),
    /// The commit declined, so nothing was sent.
    Withheld,
    /// The request may have reached the issuer, and no answer came back.
    NoAnswer(String),
    /// The issuer answered.
    Reply(Reply),
}

/// An answer as it arrived.
pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    /// All of the body, or as much of it as came.
    pub(crate) body: Vec<u8>,
}

impl core::fmt::Debug for Reply {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // The body holds tokens.
        f.debug_struct("Reply")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl TokenClient {
    /// A client that trusts what `tls` trusts, names itself `user_agent` and connects to
    /// `addresses`: a token endpoint that was discovered is one a stranger named.
    pub fn new(tls: TlsClientConfig, user_agent: UserAgent, addresses: AddressPolicy) -> Self {
        Self {
            tls,
            user_agent,
            addresses,
        }
    }

    /// Posts `form` to `url`, running `commit` before its first byte.
    pub(crate) async fn post(&self, url: &url::Url, form: String, commit: Commit) -> Posted {
        if !self.addresses.admits(url) {
            return Posted::Unreachable("its address is not a public one".to_owned());
        }
        let gate = Gate::new(commit);
        let client = match self.client_for(url, &gate) {
            Ok(client) => client,
            Err(error) => return Posted::Unreachable(detail(error)),
        };
        let sent = client
            .post(url.clone())
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(reqwest::header::ACCEPT, "application/json")
            .body(form)
            .send()
            .await;
        match sent {
            Ok(response) => Posted::Reply(read(response).await),
            Err(error) => match gate.passed() {
                Passed::No => Posted::Unreachable(detail(error)),
                Passed::Refused => Posted::Withheld,
                Passed::Yes => Posted::NoAnswer(detail(error)),
            },
        }
    }

    fn client_for(&self, url: &url::Url, gate: &Gate) -> Result<reqwest::Client, reqwest::Error> {
        let builder = engine_http::client(&self.tls, &self.user_agent)
            .connector_layer(gate.clone())
            .pool_max_idle_per_host(0)
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(LIMIT);
        let builder = self.addresses.applied(builder);
        // A proxy from the environment would see a plaintext request to this machine, which is the
        // only plaintext one there is.
        if is_loopback(url) {
            builder.no_proxy().build()
        } else {
            builder.build()
        }
    }
}

/// The answer to `response`, with as much of its body as arrives.
async fn read(mut response: reqwest::Response) -> Reply {
    let (status, headers) = (response.status(), response.headers().clone());
    let mut body = Vec::new();
    while body.len() < BODY {
        let Ok(Some(piece)) = response.chunk().await else {
            break;
        };
        body.extend_from_slice(&piece);
    }
    Reply {
        status,
        headers,
        body,
    }
}

/// The whole body of `response`, or `None` for one that is larger than any answer here.
pub(crate) async fn whole(
    mut response: reqwest::Response,
) -> Result<Option<Vec<u8>>, reqwest::Error> {
    let mut body = Vec::new();
    while let Some(piece) = response.chunk().await? {
        if body.len() + piece.len() > BODY {
            return Ok(None);
        }
        body.extend_from_slice(&piece);
    }
    Ok(Some(body))
}

/// Why a request failed, down to the cause, without the URL it was for.
pub(crate) fn detail(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut said = error.to_string();
    let mut cause = std::error::Error::source(&error);
    while let Some(inner) = cause {
        said = format!("{said}: {inner}");
        cause = inner.source();
    }
    said
}

/// A client for `tls`, `user_agent` and `addresses` that follows no redirect, for the requests that
/// carry no token.
pub(crate) fn plain_client(
    tls: &TlsClientConfig,
    user_agent: &UserAgent,
    addresses: AddressPolicy,
) -> Result<reqwest::Client, OAuthError> {
    let builder = engine_http::client(tls, user_agent)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LIMIT);
    addresses
        .applied(builder)
        .build()
        .map_err(|error| OAuthError::Configuration(detail(error)))
}

/// How far a request's commit got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Passed {
    /// The connection never came up.
    No,
    /// The commit said no, or never finished.
    Refused,
    /// The request was let through.
    Yes,
}

/// The connector layer that holds a new connection back until the commit has run.
#[derive(Clone)]
struct Gate(Arc<Mutex<(Option<Commit>, Passed)>>);

impl Gate {
    fn new(commit: Commit) -> Self {
        Self(Arc::new(Mutex::new((Some(commit), Passed::No))))
    }

    fn passed(&self) -> Passed {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).1
    }

    /// Runs the commit. A second connection finds it spent and is refused, so one request can
    /// never be sent on two.
    async fn pass(self) -> bool {
        let commit = {
            let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let commit = state.0.take();
            if commit.is_some() {
                state.1 = Passed::Refused;
            }
            commit
        };
        let Some(commit) = commit else { return false };
        let agreed = commit.await;
        if agreed {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).1 = Passed::Yes;
        }
        agreed
    }
}

impl<S> Layer<S> for Gate {
    type Service = Gated<S>;

    fn layer(&self, inner: S) -> Gated<S> {
        Gated {
            inner,
            gate: self.clone(),
        }
    }
}

/// A connector whose connections are handed over only once the [`Gate`] lets them through.
#[derive(Clone)]
struct Gated<S> {
    inner: S,
    gate: Gate,
}

impl<S, R> Service<R> for Gated<S>
where
    S: Service<R, Error = BoxError>,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
{
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;
    type Response = S::Response;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: R) -> Self::Future {
        let connecting = self.inner.call(request);
        let gate = self.gate.clone();
        Box::pin(async move {
            let connection = connecting.await?;
            if gate.pass().await {
                Ok(connection)
            } else {
                Err("the request was withheld".into())
            }
        })
    }
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
