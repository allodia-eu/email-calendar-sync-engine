//! `engine-oauth`: the OAuth 2.0 protocol core for hosts of this engine.
//!
//! An adapter presents a token and never asks where it came from
//! ([`CredentialSource`](engine_provider::CredentialSource)). This crate is what a host puts behind
//! that: it signs a person in with the authorisation-code flow and PKCE, and keeps the grant
//! working afterwards.
//!
//! 1. For a server the host has no registration with, [`Discovery`] finds the endpoints and
//!    registers a client from the standards alone (RFC 9728, 8414, 7591).
//! 2. [`SignIn::begin`] builds the URL to open. The **host** opens it and receives the redirect: a
//!    custom scheme, an app link, a loopback port or a web route.
//! 3. [`SignIn::complete`] takes the raw callback URL, checks its `state` and `iss`, and exchanges
//!    the code for a [`TokenSet`].
//! 4. [`Grant::sign_in`] stores them, and from then on [`Grant::access_token`] has a token that
//!    works: it refreshes in time, by one presenter at a time, and says what a host should show
//!    when it cannot ([`Standing`]).
//!
//! Nothing here waits for a person, and no call has to stay open while one signs in.
//!
//! # Why refreshing is the hard half
//!
//! A refresh token may be good for one use. Between presenting it and storing its successor, a
//! process can be killed, a connection can drop, and a second process can present the same token.
//! Each can end the grant, and then a person has to sign in again for no reason they can see. So
//! the record says that a token is about to go out before it does, an attempt that got no answer is
//! repeated soon, and nobody is asked to sign in as a precaution. The host provides what this
//! rests on ([`GrantStore`], [`RefreshGuard`], [`SuspensionHold`]).
//!
//! # What stays with the host
//!
//! Client ids and secrets, which scopes to ask for, which redirect is registered on which
//! platform, where the record is kept, and every word shown to a person. An ID token is handed over
//! unread ([`TokenSet::unverified_id_token`]): validating one is a maintained verifier's job.

mod addresses;
mod attempt;
mod client;
mod clock;
mod discovery;
mod error;
mod grant;
mod hops;
mod http;
mod pkce;
mod ports;
mod record;
mod redirect;
mod register;
mod request;
mod resource_probe;
mod resources;
mod schedule;
mod scopes;
mod secure_url;
mod settle;
mod standing;
mod strict_json;
mod token;

pub use addresses::AddressPolicy;
pub use client::{PendingSignIn, SignIn};
pub use clock::{Clock, SystemClock, Timestamp};
pub use discovery::{AuthServerMetadata, Discovery, DiscoveryError, ProtectedResource};
pub use error::{IssuerError, OAuthError};
pub use grant::Grant;
pub use http::TokenClient;
pub use pkce::{Pkce, random_state};
pub use ports::{
    AttemptResult, Awake, Change, Decide, GrantId, GrantStore, Held, LONGEST_HOLD, NeverSuspended,
    PortError, Ports, RefreshEvent, RefreshGuard, RefreshObserver, SuspensionHold,
};
pub use record::{GrantRecord, RecordError};
pub use redirect::{is_callback, parse_callback};
pub use register::{RegisteredClient, Software};
pub use request::{ClientConfig, TokenEndpoint};
pub use resources::{covering_entry, resource_covers, token_may_reach, token_may_reach_origin};
pub use scopes::{
    DavUse, GrantedScopes, MailProtocol, grants_dav_access, grants_mail_access, requests_dav_use,
    select_dav_scopes, select_scopes,
};
pub use standing::{AccessToken, GrantError, SignInReason, Standing};
pub use token::TokenSet;

#[cfg(test)]
mod test_support;
