//! What a token endpoint's answer means.

use std::time::{Duration, UNIX_EPOCH};

use engine_provider::Secret;
use reqwest::{StatusCode, header::RETRY_AFTER};
use serde::{
    Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::{Map, Value};

use crate::{IssuerError, OAuthError, Timestamp, http::Reply};

/// The life an access token is given when the issuer names none (RFC 6749 §5.1 only recommends
/// `expires_in`). One that turns out shorter is refused by its server, which refreshes it early.
const ASSUMED_LIFE: Duration = Duration::from_secs(3600);

/// The tokens of one answer, with the access token's expiry worked out from when it came.
#[derive(Clone)]
pub struct TokenSet {
    access_token: Secret,
    refresh_token: Option<Secret>,
    obtained_at: Timestamp,
    expires_at: Timestamp,
    scope: String,
    token_type: String,
    username: Option<String>,
    id_token: Option<Secret>,
}

impl TokenSet {
    /// The access token.
    pub fn access_token(&self) -> &Secret {
        &self.access_token
    }

    /// The refresh token, when the issuer sent one. A refresh that brings none leaves the one it
    /// presented in use.
    pub fn refresh_token(&self) -> Option<&Secret> {
        self.refresh_token.as_ref()
    }

    /// When the answer came.
    pub fn obtained_at(&self) -> Timestamp {
        self.obtained_at
    }

    /// When the access token expires, by the device's clock.
    pub fn expires_at(&self) -> Timestamp {
        self.expires_at
    }

    /// The scopes the issuer says it granted, as it wrote them. Empty when it named none, which
    /// means "as asked" ([`GrantedScopes`](crate::GrantedScopes)).
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// The token type, `Bearer` in practice.
    pub fn token_type(&self) -> &str {
        &self.token_type
    }

    /// The account the issuer names (`username`, `draft-ietf-mailmaint-oauth-public` §3.5).
    pub fn username(&self) -> Option<&str> {
        self.username.as_deref()
    }

    /// The ID token as it came, **not validated**: a host that signs people in by it passes it to
    /// an OpenID Connect verifier before it believes a word of it.
    pub fn unverified_id_token(&self) -> Option<&Secret> {
        self.id_token.as_ref()
    }

    /// Reads a success body, or `None` when it holds no access token.
    fn read(body: &Map<String, Value>, now: Timestamp) -> Option<Self> {
        let text = |name: &str| {
            body.get(name)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        Some(Self {
            access_token: Secret::new(text("access_token")?),
            refresh_token: text("refresh_token").map(Secret::new),
            obtained_at: now,
            expires_at: now.after(life(body.get("expires_in"))),
            scope: text("scope").unwrap_or_default().to_owned(),
            token_type: text("token_type").unwrap_or("Bearer").to_owned(),
            username: text("username").map(str::to_owned),
            id_token: text("id_token").map(Secret::new),
        })
    }
}

impl core::fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TokenSet")
            .field("refresh_token", &self.refresh_token)
            .field("obtained_at", &self.obtained_at)
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .field("token_type", &self.token_type)
            .field("username", &self.username.as_ref().map(|_| "<present>"))
            .finish_non_exhaustive()
    }
}

/// The life `expires_in` names: a number of seconds, which some issuers send as a string.
fn life(expires_in: Option<&Value>) -> Duration {
    let seconds = match expires_in {
        Some(Value::Number(seconds)) => seconds.as_u64(),
        Some(Value::String(seconds)) => seconds.trim().parse().ok(),
        _ => None,
    };
    seconds
        .filter(|seconds| *seconds > 0)
        .map_or(ASSUMED_LIFE, Duration::from_secs)
}

/// What an answer says, in the classes the refresh schedule tells apart.
#[derive(Debug, Clone)]
pub(crate) enum Answer {
    /// Tokens.
    Tokens(TokenSet),
    /// A success cut short or without an access token, in which the next refresh token still
    /// arrived whole. The one presented may be spent, so this one is what counts.
    RefreshTokenOnly(Secret),
    /// The issuer refused the grant.
    Refused(IssuerError),
    /// The issuer asked to be left alone, for as long as it said.
    Throttled(Option<Duration>),
    /// An error the issuer itself calls temporary.
    Temporary(IssuerError),
    /// Any other error: the request, the client or the scope, and never the grant.
    Declined(IssuerError),
    /// Nothing that says whether the request was processed.
    Unreadable(String),
}

impl Answer {
    /// Reads `reply`, which came at `now`.
    pub(crate) fn read(reply: &Reply, now: Timestamp) -> Self {
        let status = reply.status;
        let body = members(&reply.body);
        if status.is_success() {
            return Self::success(&body, now);
        }
        // An overloaded server refuses nothing, whatever its body says.
        if matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        ) {
            let wait = reply.headers.get(RETRY_AFTER);
            return Self::Throttled(wait.and_then(|wait| retry_after(wait.to_str().ok()?, now)));
        }
        if !status.is_client_error() {
            return Self::Unreadable(format!("http {}", status.as_u16()));
        }
        let error = issuer_error(&body)
            .unwrap_or_else(|| IssuerError::new(&format!("http {}", status.as_u16()), None, false));
        if error.is_temporary() {
            Self::Temporary(error)
        } else if error.refuses_the_grant() {
            Self::Refused(error)
        } else {
            Self::Declined(error)
        }
    }

    fn success(body: &Members, now: Timestamp) -> Self {
        let tokens = TokenSet::read(&body.found, now);
        match tokens {
            Some(tokens) if body.whole => Self::Tokens(tokens),
            // Cut short, with both tokens in the part that came: nothing after them is needed.
            Some(tokens) if tokens.refresh_token.is_some() => Self::Tokens(tokens),
            _ => match body.found.get("refresh_token").and_then(Value::as_str) {
                Some(token) if !token.is_empty() => Self::RefreshTokenOnly(Secret::new(token)),
                _ => Self::Unreadable("a success without tokens".to_owned()),
            },
        }
    }

    /// The answer to a code exchange, which is made once and leaves nothing to schedule.
    pub(crate) fn into_tokens(self) -> Result<TokenSet, OAuthError> {
        match self {
            Self::Tokens(tokens) => Ok(tokens),
            Self::RefreshTokenOnly(_) => Err(OAuthError::NoAnswer(
                "a success without an access token".to_owned(),
            )),
            Self::Refused(error) | Self::Temporary(error) | Self::Declined(error) => {
                Err(OAuthError::Endpoint(error))
            }
            Self::Throttled(_) => Err(OAuthError::Endpoint(IssuerError::new(
                "the issuer takes no requests for now",
                None,
                true,
            ))),
            Self::Unreadable(why) => Err(OAuthError::NoAnswer(why)),
        }
    }
}

/// The issuer's error in `body` (RFC 6749 §5.2).
fn issuer_error(body: &Members) -> Option<IssuerError> {
    let code = body.found.get("error")?.as_str()?;
    let description = body.found.get("error_description").and_then(Value::as_str);
    // A `temporary` of any type but a plain no counts: taking a passing refusal for a lasting one
    // is the mistake that costs a sign-in.
    let temporary = !matches!(
        body.found.get("temporary"),
        None | Some(Value::Null | Value::Bool(false))
    );
    Some(IssuerError::new(code, description, temporary))
}

/// How long `Retry-After` asks for: seconds, or an HTTP-date read against the device's clock.
fn retry_after(value: &str, now: Timestamp) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let until = httpdate::parse_http_date(value).ok()?;
    let until = until.duration_since(UNIX_EPOCH).ok()?;
    Timestamp::from_unix(until.as_secs()).since(now)
}

/// The members of a JSON object, or those that arrived before it was cut off.
struct Members {
    found: Map<String, Value>,
    /// Whether the object came complete, with nothing after it.
    whole: bool,
}

/// Reads the members of the object in `body` one at a time, so that a body cut short still gives
/// every member that arrived whole. A string is whole only with its closing quote.
fn members(body: &[u8]) -> Members {
    let mut found = Map::new();
    let mut json = serde_json::Deserializer::from_slice(body);
    let read = json.deserialize_map(Collect(&mut found));
    let whole = read.is_ok() && json.end().is_ok();
    Members { found, whole }
}

struct Collect<'a>(&'a mut Map<String, Value>);

impl<'de> Visitor<'de> for Collect<'_> {
    type Value = ();

    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut members: A) -> Result<(), A::Error> {
        while let Some(name) = members.next_key::<String>()? {
            let value = members.next_value()?;
            self.0.insert(name, value);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "token_tests.rs"]
mod tests;
