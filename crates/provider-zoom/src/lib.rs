//! `provider-zoom`: Zoom meetings made through the Zoom REST API, for an event whose calendar's
//! server makes none of its own (`calendar-semantics.md`, "Meeting services").
//!
//! A meeting is made for the user the access token signed in as (`/users/me`). Zoom keeps no
//! key of the caller's, so a repeated request makes a second meeting. A meeting is found again
//! by the meeting ID in its join link (`/j/<id>`), and Zoom answers 404 for one that is gone.
//! The answer's `start_url` starts the meeting as its host and is never read.

mod meeting;

use std::sync::Arc;

use async_trait::async_trait;
use engine_core::calendar::{Conference, ConferenceService};
use engine_http::{AuthenticatedClient, Exchange, RetryConfig, SendError};
use engine_provider::{
    Credential, CredentialFailure, CredentialSource, EndpointLimits, MeetingRequest,
    MeetingService, ProviderError, ProviderResult,
};
use engine_tls::TlsClientConfig;
use reqwest::{Method, RequestBuilder};
use serde_json::Value;

/// The Zoom REST API's global root, which serves every account whatever region serves it.
pub const ZOOM_API: &str = "https://api.zoom.us";

/// Zoom meetings made as the user a Zoom access token signed in as. The token needs the scopes
/// to create and delete a meeting and to read the user (`meeting:write:meeting`,
/// `meeting:delete:meeting`, `user:read:user`).
pub struct ZoomMeetings {
    /// The user's client, which asks its source for the token on every request.
    http: AuthenticatedClient,
    /// The API's root, without a trailing `/`.
    base: String,
}

impl core::fmt::Debug for ZoomMeetings {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ZoomMeetings")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

/// Why a request failed before Zoom answered it.
#[derive(Debug)]
enum Failure {
    Send(SendError),
    Credential(CredentialFailure),
}

impl From<SendError> for Failure {
    fn from(err: SendError) -> Self {
        Self::Send(err)
    }
}

impl From<CredentialFailure> for Failure {
    fn from(failure: CredentialFailure) -> Self {
        Self::Credential(failure)
    }
}

impl From<Failure> for ProviderError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Send(err) => unanswered(&err),
            Failure::Credential(failure) => failure.into(),
        }
    }
}

impl ZoomMeetings {
    /// Meetings made through the global Zoom API ([`ZOOM_API`]), asking `source` for the access
    /// token on every request (`docs/design/credential-source.md`). Requests follow no redirect,
    /// so the token goes to that origin and no other, and a `401` asks the source once for a
    /// replacement and sends the request once more.
    ///
    /// # Errors
    ///
    /// A transport error when the HTTP client cannot be built.
    pub fn from_credential_source(
        source: Arc<dyn CredentialSource>,
        tls: &TlsClientConfig,
        retry: &RetryConfig,
        user_agent: &engine_http::UserAgent,
    ) -> ProviderResult<Self> {
        Self::with_base(ZOOM_API, source, tls, retry, user_agent)
    }

    /// As [`from_credential_source`](Self::from_credential_source), with the API rooted at
    /// `base`: a replay server in a test.
    ///
    /// # Errors
    ///
    /// [`ProviderError::invalid_state`] when `base` is no `http` or `https` address; a transport
    /// error when the HTTP client cannot be built.
    pub fn with_base(
        base: &str,
        source: Arc<dyn CredentialSource>,
        tls: &TlsClientConfig,
        retry: &RetryConfig,
        user_agent: &engine_http::UserAgent,
    ) -> ProviderResult<Self> {
        let url = reqwest::Url::parse(base)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or_else(|| {
                ProviderError::invalid_state("the Zoom API is an http or https address")
            })?;
        let gate = retry.gate().clone();
        let http = engine_http::HttpEndpoint::new(
            tls,
            user_agent,
            url.clone(),
            retry.clone().labelled("zoom"),
            EndpointLimits::new().with_max_subjects(1),
        )
        .map_err(|err| unanswered(&err))?
        .bind_gated(source, gate);
        Ok(Self {
            http,
            base: url.as_str().trim_end_matches('/').to_owned(),
        })
    }

    /// The address of the user the token signed in as, which a host shows the person beside the
    /// meetings made through it.
    ///
    /// # Errors
    ///
    /// Zoom's refusal or a transport failure; [`ProviderError::permanent`] for an answer that
    /// names no address.
    pub async fn signed_in_as(&self) -> ProviderResult<String> {
        let user = self
            .send(self.request(Method::GET, "/v2/users/me"))
            .await?
            .ok_or_else(|| ProviderError::permanent("Zoom does not know the signed-in user"))?;
        meeting::address(&user)
            .ok_or_else(|| ProviderError::permanent("Zoom answered a user without an address"))
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, &format!("{}{path}", self.base))
            .header(reqwest::header::ACCEPT, "application/json")
    }

    /// Sends `request` with the user's token, answering the reply's JSON (`Null` for an empty
    /// body), or `None` for 404.
    async fn send(&self, request: RequestBuilder) -> ProviderResult<Option<Value>> {
        self.ask(request, |err, _| err).await
    }

    /// [`send`](Self::send) for a request that changes something: one that gets no answer refusing
    /// it may have been carried out, and needs confirming.
    async fn change(&self, request: RequestBuilder) -> ProviderResult<Option<Value>> {
        let failed = |err: ProviderError, open| {
            if open {
                unconfirmed(err.detail()).with_source(err)
            } else {
                err
            }
        };
        self.ask(request, failed).await
    }

    /// Sends `request`; `failed` words a failure, told whether Zoom may have carried the request
    /// out all the same.
    async fn ask(
        &self,
        request: RequestBuilder,
        failed: impl Fn(ProviderError, bool) -> ProviderError + Send,
    ) -> ProviderResult<Option<Value>> {
        let sent = self
            .http
            .send(
                request,
                Exchange::Ordinary,
                present,
                engine_http::judge_by_scheme,
            )
            .await
            .map_err(|failure: Failure| {
                let open = matches!(&failure, Failure::Send(err) if err.may_have_been_received());
                failed(failure.into(), open)
            })?;
        let status = sent.status().as_u16();
        let wait = sent.stated_wait();
        let body = (sent.text().await)
            .map_err(|err| failed(unanswered(&err), err.may_have_been_received()))?;
        if status == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            let open = engine_http::may_follow_acceptance(status);
            return Err(failed(meeting::refused(status, &body, wait), open));
        }
        if body.trim().is_empty() {
            return Ok(Some(Value::Null));
        }
        serde_json::from_str(&body)
            .map(Some)
            .map_err(|_| failed(ProviderError::permanent("Zoom answered without JSON"), true))
    }
}

#[async_trait]
impl MeetingService for ZoomMeetings {
    fn service(&self) -> ConferenceService {
        ConferenceService::Zoom
    }

    async fn create_meeting(&self, request: &MeetingRequest) -> ProviderResult<Conference> {
        let answer = self
            .change(
                self.request(Method::POST, "/v2/users/me/meetings")
                    .json(&meeting::body(request)),
            )
            .await?
            .ok_or_else(|| ProviderError::permanent("Zoom does not know the signed-in user"))?;
        meeting::conference(&answer)
            .ok_or_else(|| unconfirmed("Zoom answered without a meeting link"))
    }

    async fn delete_meeting(&self, meeting: &Conference) -> ProviderResult<()> {
        let id = meeting
            .join()
            .and_then(|join| meeting::id_in(join.as_str()))
            .ok_or_else(|| ProviderError::invalid_state("the meeting is no Zoom meeting"))?;
        // A meeting already gone answers 404, which is the end the delete wants.
        self.change(self.request(Method::DELETE, &format!("/v2/meetings/{id}")))
            .await?;
        Ok(())
    }
}

/// `credential` on `builder` as a Bearer token: Zoom signs in with nothing else.
fn present(builder: RequestBuilder, credential: &Credential) -> Result<RequestBuilder, Failure> {
    Ok(engine_http::present_bearer(builder, credential)?)
}

/// A change Zoom may have made, though no answer says so.
fn unconfirmed(detail: &str) -> ProviderError {
    ProviderError::needs_confirmation(format!("{detail}; it may have been done"))
}

/// A request that never got Zoom's answer. The cause is not quoted: its URL may carry a meeting
/// ID, which with the passcode is a way in.
fn unanswered(err: &SendError) -> ProviderError {
    if err.is_decode() {
        ProviderError::permanent("Zoom: the answer could not be read")
    } else if err.is_timeout() {
        ProviderError::retryable("Zoom: the server did not answer in time")
    } else {
        ProviderError::retryable("Zoom: the exchange with the server failed")
    }
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod http_tests;
