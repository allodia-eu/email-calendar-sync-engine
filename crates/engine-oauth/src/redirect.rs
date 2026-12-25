//! Reading the authorisation redirect: telling it apart from anything else a browser asks for, and
//! checking that it answers the request this sign-in sent (RFC 6749 §4.1.2, RFC 9207).

use std::collections::HashMap;

use crate::{IssuerError, OAuthError};

/// Whether the request target or URL `target` is an authorisation response: its query carries
/// `state` and either `code` or `error`. Only the parameters' names are read; [`parse_callback`]
/// still decides whether the response answers this sign-in.
///
/// For a sign-in that waits on a loopback port. The browser may ask that port for something else
/// first, such as `/favicon.ico`, and taking the first request as the redirect fails a sign-in the
/// person completed. A listener answers every other request and keeps waiting.
#[must_use]
pub fn is_callback(target: &str) -> bool {
    let Some((_, query)) = target.split_once('?') else {
        return false;
    };
    let query = query.split('#').next().unwrap_or_default();
    let named = |name: &str| {
        query
            .split('&')
            .any(|part| part.split('=').next() == Some(name))
    };
    named("state") && (named("code") || named("error"))
}

/// Reads the raw redirect `callback_url` and returns its authorisation `code`, once the echoed
/// `state` is `expected_state` and, when `expected_issuer` is given, `iss` names that issuer.
///
/// `state` is checked before anything else, an `error` included: until it matches, the URL answers
/// some other request, and what it says is nobody's answer.
///
/// `expected_issuer` is `Some` only for a server that **advertised** that it sends `iss`
/// (RFC 9207). A code without one is then refused, because a stripped `iss` is what a mix-up
/// attack produces: an attacker must not be able to switch the check off by deleting a parameter.
///
/// # Errors
///
/// [`OAuthError::StateMismatch`] if it answers another request, [`OAuthError::Endpoint`] if it
/// carries the issuer's `error` for this one, or [`OAuthError::Callback`] if it is unparseable,
/// names a parameter twice, names another issuer, or is missing the `state`, `iss` or `code`.
pub fn parse_callback(
    expected_state: &str,
    expected_issuer: Option<&str>,
    callback_url: &str,
) -> Result<String, OAuthError> {
    let malformed = |what: &str| OAuthError::Callback(what.to_owned());
    let url = url::Url::parse(callback_url)
        .map_err(|err| OAuthError::Callback(format!("unparseable redirect URL: {err}")))?;
    let mut parameters: HashMap<String, String> = HashMap::new();
    for (name, value) in url.query_pairs().into_owned() {
        // RFC 6749 §3.1: a parameter occurs once at most. Of two, no choice is the right one.
        if parameters.insert(name, value).is_some() {
            return Err(malformed("a parameter occurs twice"));
        }
    }

    match parameters.get("state") {
        Some(state) if state == expected_state => {}
        Some(_) => return Err(OAuthError::StateMismatch),
        None => return Err(malformed("callback missing state")),
    }
    let issuer = parameters.get("iss");
    if let (Some(expected), Some(received)) = (expected_issuer, issuer)
        && !same_issuer(expected, received)
    {
        return Err(OAuthError::Callback(format!(
            "iss names {received}, not the authorisation server this flow began with"
        )));
    }
    if let Some(error) = parameters.get("error") {
        let description = parameters.get("error_description").map(String::as_str);
        return Err(OAuthError::Endpoint(IssuerError::new(
            error,
            description,
            false,
        )));
    }
    if expected_issuer.is_some() && issuer.is_none() {
        return Err(malformed(
            "callback missing iss, which this server advertises it sends",
        ));
    }
    parameters
        .remove("code")
        .ok_or_else(|| malformed("callback missing code"))
}

/// Whether two issuer identifiers are one: a trailing slash is not significant in them.
pub(crate) fn same_issuer(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

#[cfg(test)]
#[path = "redirect_tests.rs"]
mod tests;
