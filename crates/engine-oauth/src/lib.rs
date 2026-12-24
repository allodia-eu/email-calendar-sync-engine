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
//!
//! Nothing here waits for a person, and no call has to stay open while one signs in.
//!
//! # What stays with the host
//!
//! Client ids and secrets, which scopes to ask for, which redirect is registered on which
//! platform, where the record is kept, and every word shown to a person. An ID token is handed over
//! unread ([`TokenSet::unverified_id_token`]): validating one is a maintained verifier's job.

mod client;
mod clock;
mod discovery;
mod error;
mod http;
mod pkce;
mod redirect;
mod register;
mod request;
mod resource_probe;
mod resources;
mod scopes;
mod secure_url;
mod token;

pub use client::{PendingSignIn, SignIn};
pub use clock::{Clock, SystemClock, Timestamp};
pub use discovery::{AuthServerMetadata, Discovery, DiscoveryError, ProtectedResource};
pub use error::{IssuerError, OAuthError};
pub use http::TokenClient;
pub use pkce::{Pkce, random_state};
pub use redirect::{is_callback, parse_callback};
pub use register::{RegisteredClient, Software};
pub use request::{ClientConfig, TokenEndpoint};
pub use resources::{covering_entry, resource_covers, token_may_reach, token_may_reach_origin};
pub use scopes::{
    DavUse, GrantedScopes, MailProtocol, grants_dav_access, grants_mail_access, requests_dav_use,
    select_dav_scopes, select_scopes,
};
pub use token::TokenSet;

#[cfg(test)]
mod test_support;
