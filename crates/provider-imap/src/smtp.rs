//! SMTP submission (RFC 5321): the conversation.
//!
//! The RFC 5322 / MIME **message assembly** lives in `engine-rfc5322`
//! ([`engine_rfc5322::assemble_message`]/[`assemble_filed_message`]), shared with the
//! Graph adapter's MIME send; this module is the SMTP-specific half — the wire
//! conversation. Like the IMAP transport, it is generic over the stream so it is
//! driven offline over a mock and live over a real socket. It captures the two
//! invariants `providers.md` calls out: **per-recipient acceptance/rejection**
//! before `DATA` (each `RCPT TO` reply), and the **post-`DATA` ambiguity** — when
//! the final acknowledgement is lost the send is [`Disposition::Ambiguous`], which
//! the caller turns into a `NeedsConfirmation` op rather than blind-retrying.
//!
//! [`assemble_filed_message`]: engine_rfc5322::assemble_filed_message
//!
//! Three transports, all through this one conversation core ([`converse`]):
//! - **plaintext** ([`send`], no auth) — the fixture's local MX (port 25);
//! - **implicit TLS** ([`send`] with `auth`) — the caller hands an already-secured stream (port
//!   465), and `AUTH` runs after `EHLO`;
//! - **STARTTLS** ([`negotiate_starttls`] then [`send_after_starttls`]) — this module negotiates
//!   the cleartext upgrade (port 587) and the caller TLS-wraps the socket between the two calls;
//!   `AUTH` then runs over the established TLS.
//!
//! Authentication ([`crate::smtp_auth`]) is only ever sent once the stream is secured
//! (implicit TLS, or after the STARTTLS upgrade) — never in the clear. Which mechanism
//! runs there follows from the credential: `AUTH PLAIN` for a password, `AUTH
//! OAUTHBEARER`/`AUTH XOAUTH2` for an OAuth 2.0 access token.

use engine_provider::HandOver;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    deadline::BOUNDS,
    error::{ImapError, ImapResult, ServerReply},
    smtp_auth::{self, SmtpAuth},
    smtp_stream::SmtpStream,
};

/// One recipient's disposition from its `RCPT TO` reply (before `DATA`). Neither the address nor
/// the reply text is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recipient {
    /// Whether the server accepted it (a 2xx reply).
    pub accepted: bool,
}

/// The final disposition of a submission after `DATA`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Disposition {
    /// The message was accepted (post-`DATA` 2xx).
    Delivered,
    /// Permanently rejected (a 5xx); do not retry.
    RejectedPermanent(ServerReply),
    /// Transiently declined (a 4xx); retry later. The message was *not* queued.
    RejectedTransient(ServerReply),
    /// The post-`DATA` acknowledgement was lost: it may or may not have delivered,
    /// so it must be confirmed, never blind-retried.
    Ambiguous(String),
    /// The hand-over could not be recorded, so the message was never ended: the server
    /// delivers nothing, and the send is retried.
    Withheld(String),
}

/// The outcome of an SMTP submission: per-recipient results plus the final
/// disposition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SmtpResult {
    /// Each recipient's accept/reject.
    pub recipients: Vec<Recipient>,
    /// What happened to the message itself.
    pub disposition: Disposition,
}

/// Runs the SMTP conversation over a **fresh** `stream`: reads the greeting, then
/// `EHLO → [AUTH] → MAIL → RCPT* → DATA`, identifying as `ehlo_domain`. When `auth` is
/// `Some`, authenticates after `EHLO` (only meaningful over TLS — the caller supplies an
/// already-secured stream). The plaintext / implicit-TLS entry.
pub(crate) async fn send<S>(
    stream: S,
    ehlo_domain: &str,
    from: &str,
    to: &[String],
    message: &[u8],
    auth: Option<SmtpAuth<'_>>,
    hand_over: &HandOver<'_>,
) -> ImapResult<SmtpResult>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut smtp = SmtpStream::new(stream);
    read_greeting(&mut smtp).await?;
    converse(&mut smtp, ehlo_domain, from, to, message, auth, hand_over).await
}

/// Runs the conversation over a stream already **past** its greeting and a `STARTTLS`
/// upgrade: the client sends `EHLO` directly (a server sends no fresh greeting after
/// `STARTTLS`), so this is [`converse`] with `AUTH` over the now-established TLS.
/// Paired with [`negotiate_starttls`], which the caller runs (and TLS-wraps the socket)
/// before this.
pub(crate) async fn send_after_starttls<S>(
    stream: S,
    ehlo_domain: &str,
    from: &str,
    to: &[String],
    message: &[u8],
    auth: Option<SmtpAuth<'_>>,
    hand_over: &HandOver<'_>,
) -> ImapResult<SmtpResult>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut smtp = SmtpStream::new(stream);
    converse(&mut smtp, ehlo_domain, from, to, message, auth, hand_over).await
}

/// Reads what a submission server advertises and nothing else: the greeting, `EHLO`,
/// then `QUIT`. No envelope, no credential, no message.
///
/// The [`send`] of the probe path ([`crate::probe`]), and paired with
/// [`extensions_after_starttls`] exactly as `send` is with [`send_after_starttls`],
/// because the greeting is read on one and already consumed on the other.
///
/// # Errors
///
/// [`ImapError::Protocol`] if the greeting is not a `220` or `EHLO`/`HELO` is refused.
pub(crate) async fn extensions<S>(stream: S, ehlo_domain: &str) -> ImapResult<Vec<String>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut smtp = SmtpStream::new(stream);
    read_greeting(&mut smtp).await?;
    finish_probe(&mut smtp, ehlo_domain).await
}

/// [`extensions`] over a stream already past its greeting and a `STARTTLS` upgrade.
///
/// This is the reading that counts for a STARTTLS server: `AUTH` is commonly withheld
/// until the link is secured, so the cleartext `EHLO` that negotiated the upgrade lists
/// mechanisms the account cannot actually use.
///
/// # Errors
///
/// [`ImapError::Protocol`] if `EHLO`/`HELO` is refused.
pub(crate) async fn extensions_after_starttls<S>(
    stream: S,
    ehlo_domain: &str,
) -> ImapResult<Vec<String>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut smtp = SmtpStream::new(stream);
    finish_probe(&mut smtp, ehlo_domain).await
}

/// `EHLO`, then `QUIT`: the shared tail of both probe entries.
///
/// The `QUIT` is not politeness. A submission server logs an abandoned socket as a
/// dropped connection, and an account whose setup is being diagnosed should not have a
/// row of those in its provider's log before it has connected once. Its reply is
/// discarded: the answer is already in hand, and a server that closes without one has
/// still answered.
async fn finish_probe<S>(smtp: &mut SmtpStream<S>, ehlo_domain: &str) -> ImapResult<Vec<String>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (_esmtp, extensions) = ehlo(smtp, ehlo_domain).await?;
    let _ = smtp.write_line("QUIT").await;
    Ok(extensions)
}

/// The plaintext half of a `STARTTLS` submission (RFC 3207): reads the greeting,
/// `EHLO`s, confirms the server advertises `STARTTLS` (refusing otherwise — so
/// credentials never cross an un-upgradable link), issues `STARTTLS`, and on the `220`
/// returns the underlying stream for the caller to TLS-wrap. The conversation then
/// continues over TLS via [`send_after_starttls`].
///
/// # Errors
///
/// [`ImapError::Protocol`] if `STARTTLS` is not advertised or the `220` does not
/// arrive, or if any bytes are buffered past the `220` — a conformant server sends
/// nothing between it and the client-initiated TLS handshake, so buffered plaintext is
/// a command-injection attempt (CVE-2011-0411 class) that must not cross the boundary.
pub(crate) async fn negotiate_starttls<S>(stream: S, ehlo_domain: &str) -> ImapResult<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut smtp = SmtpStream::new(stream);
    read_greeting(&mut smtp).await?;
    let (_esmtp, extensions) = ehlo(&mut smtp, ehlo_domain).await?;
    if !extensions.iter().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|keyword| keyword.eq_ignore_ascii_case("STARTTLS"))
    }) {
        return Err(ImapError::protocol(
            "server does not advertise STARTTLS; refusing to authenticate in the clear",
        ));
    }
    smtp.write_line("STARTTLS").await?;
    let (code, _) = smtp.read_reply().await?;
    if code != 220 {
        return Err(ImapError::protocol(format!("STARTTLS refused: {code}")));
    }
    smtp.into_inner_stream()
}

/// Rejects an SMTP command value carrying CR, LF, or NUL — the bytes that would
/// inject an extra command or split the command stream (RFC 5321 §2.3.8). Returns the
/// value unchanged when clean. (Header-value screening during message assembly lives
/// in `engine-rfc5322`.)
fn reject_control<'a>(field: &str, value: &'a str) -> ImapResult<&'a str> {
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == b'\0')
    {
        return Err(ImapError::protocol(format!(
            "{field} contains a forbidden control character (CR, LF, or NUL)"
        )));
    }
    Ok(value)
}

/// The conversation core shared by every transport: validates the envelope addresses,
/// `EHLO`s, optionally authenticates, then `MAIL → RCPT* → DATA` and classifies the
/// outcome. Assumes the greeting has already been read (both entries do so, or — for
/// STARTTLS — the upgrade consumed it).
///
/// The point of no return is the `.` that ends the message, and `hand_over` is committed
/// immediately before it, after the whole message has been written: the dial, TLS, `EHLO`,
/// `AUTH`, the envelope and the message's text are all safe to repeat, because a server
/// delivers nothing it has not seen the end of.
async fn converse<S>(
    smtp: &mut SmtpStream<S>,
    ehlo_domain: &str,
    from: &str,
    to: &[String],
    message: &[u8],
    auth: Option<SmtpAuth<'_>>,
    hand_over: &HandOver<'_>,
) -> ImapResult<SmtpResult>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // The envelope addresses go verbatim into `MAIL FROM`/`RCPT TO` command lines,
    // so reject any CR/LF/NUL before they can inject a command (RFC 5321 §2.3.8).
    reject_control("MAIL FROM address", from)?;
    for address in to {
        reject_control("RCPT TO address", address)?;
    }

    let (esmtp, extensions) = ehlo(smtp, ehlo_domain).await?;

    if let Some(auth) = auth {
        if !esmtp {
            return Err(ImapError::protocol("SMTP AUTH requires ESMTP (EHLO)"));
        }
        smtp_auth::authenticate(smtp, &auth, &extensions).await?;
    }

    smtp.write_line(&format!("MAIL FROM:<{from}>")).await?;
    let (code, text) = smtp.read_reply().await?;
    if !is_success(code) {
        return Ok(SmtpResult {
            recipients: Vec::new(),
            disposition: classify(code, &text),
        });
    }

    let mut recipients = Vec::with_capacity(to.len());
    let mut first_refusal = None;
    for address in to {
        smtp.write_line(&format!("RCPT TO:<{address}>")).await?;
        let (code, text) = smtp.read_reply().await?;
        if !is_success(code) && first_refusal.is_none() {
            first_refusal = Some(ServerReply::smtp(code, &text));
        }
        recipients.push(Recipient {
            accepted: is_success(code),
        });
    }
    if !recipients.iter().any(|r| r.accepted) {
        let _ = smtp.write_line("QUIT").await;
        return Ok(SmtpResult {
            recipients,
            disposition: Disposition::RejectedPermanent(
                first_refusal
                    .unwrap_or_else(|| ServerReply::from("no recipient"))
                    .worded("all recipients rejected"),
            ),
        });
    }

    smtp.write_line("DATA").await?;
    let (code, text) = smtp.read_reply().await?;
    if code != 354 {
        return Ok(SmtpResult {
            recipients,
            disposition: classify(code, &text),
        });
    }
    smtp.write_body(message).await?;
    let recorded = match hand_over.commit().await {
        Ok(recorded) => recorded,
        // Dropped without the terminator, and without `QUIT`, which in DATA would be text:
        // a server discards a message whose connection closes before its end (RFC 5321
        // §4.1.1.4).
        Err(err) => {
            return Ok(SmtpResult {
                recipients,
                disposition: Disposition::Withheld(err.detail().to_owned()),
            });
        }
    };
    // From here the message may be delivered. A terminator that could not be written may
    // still have reached the server in part or whole, so it is as ambiguous as a lost reply.
    if smtp.write_terminator(&recorded).await.is_err() {
        return Ok(SmtpResult {
            recipients,
            disposition: Disposition::Ambiguous(
                "the end of the message may not have been sent".to_owned(),
            ),
        });
    }

    // The post-DATA reply decides delivery. ANY failure to read the acknowledgement — a
    // dropped connection, a reply that never came, OR a malformed reply — is the ambiguous
    // case: it may have delivered, so it must be confirmed, never blind-retried (never a
    // plain transport error here). A reply that came is an answer to the message only as 2xx, 4xx
    // or 5xx (RFC 5321 §4.2.1): any other, a stray second `354` say, tells nothing about it, and
    // neither does one whose lines are of two classes.
    let disposition = match smtp.read_reply_within(BOUNDS.submission()).await {
        Ok(reply) if !reply.one_class => Disposition::Ambiguous(
            "the lines of the answer to the end of the message contradict each other".to_owned(),
        ),
        Ok(reply) if is_success(reply.code) => Disposition::Delivered,
        Ok(reply) if (400..600).contains(&reply.code) => {
            classify(reply.code, &reply.lines.join(" "))
        }
        Ok(reply) => Disposition::Ambiguous(format!(
            "the end of the message was answered with {}, which neither accepts nor refuses it",
            reply.code
        )),
        Err(_) => Disposition::Ambiguous("post-DATA acknowledgement unreadable".to_owned()),
    };
    let _ = smtp.write_line("QUIT").await;
    Ok(SmtpResult {
        recipients,
        disposition,
    })
}

/// Reads and checks the `220` greeting.
async fn read_greeting<S>(smtp: &mut SmtpStream<S>) -> ImapResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (code, _) = smtp.read_reply().await?;
    if code != 220 {
        return Err(ImapError::protocol(format!(
            "unexpected SMTP greeting code {code}"
        )));
    }
    Ok(())
}

/// Sends `EHLO`, falling back to `HELO` for a non-ESMTP server. Returns whether ESMTP
/// was accepted and the reply's lines — one advertised extension each (RFC 5321
/// §4.1.1.1), the first being the greeting text.
///
/// Line by line rather than joined, because an extension keyword only means anything at
/// the **start** of its own line. Reading `AUTH` or `STARTTLS` out of a flattened reply
/// lets a server's greeting prose ("… ready, no STARTTLS here") answer a question it was
/// never asked — the same trap `Response::untagged` exists for on the IMAP side.
async fn ehlo<S>(smtp: &mut SmtpStream<S>, ehlo_domain: &str) -> ImapResult<(bool, Vec<String>)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // The domain goes verbatim into the `EHLO`/`HELO` command line, so screen it here
    // rather than in each caller: `converse` guards the envelope addresses it owns, and
    // the probe entries ([`extensions`]/[`extensions_after_starttls`]) take the domain
    // straight from a host that has not yet authenticated anything. One CR would append
    // a second command to the line (RFC 5321 §2.3.8).
    let ehlo_domain = reject_control("EHLO domain", ehlo_domain)?;
    smtp.write_line(&format!("EHLO {ehlo_domain}")).await?;
    let (code, lines) = smtp.read_reply_lines().await?;
    if code == 250 {
        return Ok((true, lines));
    }
    // Fall back to HELO for a server without ESMTP.
    smtp.write_line(&format!("HELO {ehlo_domain}")).await?;
    let (code, lines) = smtp.read_reply_lines().await?;
    if code != 250 {
        return Err(ImapError::protocol(format!("EHLO/HELO refused: {code}")));
    }
    Ok((false, lines))
}

fn is_success(code: u16) -> bool {
    (200..300).contains(&code)
}

/// Classifies a non-success reply: 4xx is transient (retryable; not queued), any
/// other non-2xx is permanent.
pub(crate) fn classify(code: u16, text: &str) -> Disposition {
    let reply = ServerReply::smtp(code, text);
    if (400..500).contains(&code) {
        Disposition::RejectedTransient(reply)
    } else {
        Disposition::RejectedPermanent(reply)
    }
}

#[cfg(test)]
#[path = "smtp_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "smtp_reply_tests.rs"]
mod reply_tests;

#[cfg(test)]
#[path = "smtp_starttls_tests.rs"]
mod starttls_tests;

#[cfg(test)]
#[path = "smtp_probe_tests.rs"]
mod probe_tests;

#[cfg(test)]
#[path = "smtp_password_auth_tests.rs"]
mod password_auth_tests;
