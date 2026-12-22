//! Session discovery: fetching the session document through the redirects a server answers with.

use engine_provider::{ConnectObserver, ConnectStep};
use reqwest::Url;

use crate::{
    JmapError, SessionUrlPolicy,
    session_urls::resolve_against,
    transport::{self, Transport},
};

/// The maximum number of redirects followed while discovering the session
/// resource (the well-known endpoint 307-redirects to the session URL).
const MAX_SESSION_REDIRECTS: usize = 5;

/// Why a session redirect from `current` to `location` is not followed. Every one of these
/// requests carries the account's credentials, so a hop off TLS that `redirect_target` cannot
/// take over TLS is the credential refused where the server led it
/// (`CredentialFailureKind::LedToInsecure`); any other is a `Location` that does not resolve.
fn refused_redirect(current: &str, location: &str) -> JmapError {
    match engine_provider::redirect_off_tls(current, location) {
        Some(insecure) => JmapError::from(insecure),
        None => JmapError::session(engine_provider::redirect_refused(location)),
    }
}

/// Fetches the session document, following the well-known redirect chain itself.
/// Reports one [`ConnectStep::Redirected`] per hop and, once the server serves a
/// success, [`ConnectStep::Authenticated`].
///
/// Returns the document together with the URL that served it, which becomes the base
/// the session's advertised URLs resolve against. The two can name different origins:
/// RFC 8620 §2.2 discovery starts at the user's domain, and a hosted provider routinely
/// redirects that to the host actually running the server.
///
/// [`SessionUrlPolicy`] deliberately plays no part in a hop. It governs what a server
/// *advertises about itself* in a document it generated, where a public hostname it is
/// not reached at is a known misconfiguration worth correcting. A `Location` is not
/// that: it is the server saying where the resource is, resolved against the URL that
/// issued it per RFC 9110 §10.2.2. Rebasing one onto the connection origin discards the
/// move and re-requests the URL it came from, which reads as a redirect loop.
pub(crate) async fn fetch_session(
    transport: &Transport,
    base: &Url,
    session_path: &str,
    policy: SessionUrlPolicy,
    observer: &dyn ConnectObserver,
) -> Result<(serde_json::Value, Url), JmapError> {
    // The starting URL *is* policy-resolved: `session_path` is our own configuration,
    // not something a server said, and an override pointing at a public hostname needs
    // the same rebase every other configured URL gets.
    let mut url = resolve_against(base, session_path, policy)?;
    for _ in 0..MAX_SESSION_REDIRECTS {
        let resp = transport.get(&url).await?;
        let status = resp.status();
        if status.is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| JmapError::session("redirect without Location"))?;
            let next = engine_provider::redirect_target(&url, location)
                .ok_or_else(|| refused_redirect(&url, location))?;
            // Both sides resolved, so a host sees the hop it can actually replay,
            // not a bare `Location` path whose origin it would have to reconstruct.
            observer.step(&ConnectStep::redirected(&url, &next));
            url = next;
            continue;
        }
        // The request carried the account's credentials, so a non-redirect success is
        // the server accepting them. A 401/403 becomes a `JmapError` below instead.
        if status.is_success() {
            observer.step(&ConnectStep::Authenticated);
        }
        let served_by =
            Url::parse(&url).map_err(|e| JmapError::session(format!("bad session URL: {e}")))?;
        return Ok((transport::read_json(resp).await?, served_by));
    }
    Err(JmapError::session("too many session redirects"))
}

#[cfg(test)]
#[path = "redirect_tests.rs"]
mod tests;
