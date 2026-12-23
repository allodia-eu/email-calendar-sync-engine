//! SMTP submission + IMAP `APPEND` filing of sent copies and drafts.
//!
//! The submission *conversation* lives in [`crate::smtp`] and the `APPEND` itself in
//! [`crate::place`]; this module is the `Provider`-side glue that runs the send and then
//! files the resulting copy into the account's real Sent/Drafts folder. It is the
//! [`ImapProvider`] half that `submit_email` delegates to, kept out of
//! [`crate::provider`] so that file stays under the size limit.
//!
//! **Delivering and filing are two operations, and the second one can fail on its own.**
//! SMTP dials a fresh connection per send, so a delivery succeeds over a session that has
//! been idle for an hour; the `APPEND` rides a connection from the account's pool, which may
//! have died since it was last proved alive. That asymmetry is not hypothetical: it delivers the
//! mail and loses the sender's copy, with nothing to reconcile against later. The response is
//! `file_sent_copy`: retry once on another connection, proved alive first, and when even that
//! cannot file it, say so in the receipt
//! ([`engine_provider::SentCopy::Unfiled`]) — this crate emits no logs of its own, so the
//! outcome travelling up *is* the diagnostic. What it must never do is fail the send: the
//! mail is already gone, and a caller that treated filing as delivery would re-send it.

use std::collections::HashSet;

use engine_core::{ids::ProviderKey, mail::MessageMetadata};
use engine_provider::{
    CredentialProtocol, Draft, HandOver, HandedOver, ProviderError, ProviderResult,
    SubmissionReceipt,
};
use engine_rfc5322::{assemble_filed_message, assemble_message};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream, rustls::pki_types::ServerName};

pub(crate) use crate::smtp_sender::{SmtpSender, resolve_smtp};
use crate::{
    credentials::{submit_as, with_credential},
    deadline,
    error::{ImapError, ImapResult},
    place::{Filing, Placed, append_to_role_folder, place_if_absent, placed_key},
    provider::ImapProvider,
    smtp::{self, Disposition, SmtpResult},
    smtp_auth::SmtpAuth,
    transport::Connection,
};

/// Everything derived from a draft once, shared by the wire send and the filed copy —
/// so a STARTTLS send (which negotiates before transmitting) and a plaintext/implicit
/// one run identical preparation and filing around the differing transmit step.
struct Submission {
    /// The over-the-wire message, **without** the `Bcc` header.
    message: Vec<u8>,
    /// The sender's copy, where it differs from `message`: **with** the `Bcc` header. Assembled
    /// before the send, so a header value it cannot carry refuses a message that has not left
    /// rather than failing one that was delivered.
    filed: Option<Vec<u8>>,
    /// Envelope `MAIL FROM` address.
    from: String,
    /// De-duplicated envelope `RCPT TO` list (To + Cc + Bcc).
    to: Vec<String>,
    /// The `EHLO` identity (the sender's domain).
    ehlo: String,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static> ImapProvider<S> {
    /// Submits `draft` over the provider's configured SMTP transport, opening a fresh
    /// connection per send. Plaintext and implicit TLS transmit directly; STARTTLS
    /// negotiates the cleartext upgrade, TLS-wraps the socket, then transmits over TLS.
    /// `AUTH PLAIN` runs only over an established TLS stream (implicit or post-upgrade).
    ///
    /// # Errors
    ///
    /// [`ProviderError::invalid_state`] when no SMTP transport is configured, or a
    /// classified failure on a rejected/ambiguous send or a transport error.
    pub(crate) async fn submit(
        &self,
        draft: &Draft,
        hand_over: &HandOver<'_>,
    ) -> ProviderResult<SubmissionReceipt> {
        let sender = self
            .smtp
            .as_deref()
            .ok_or_else(|| ProviderError::invalid_state("no SMTP transport configured"))?;
        match sender {
            SmtpSender::Plaintext { addr } => {
                let tcp = deadline::connect(addr).await?;
                self.submit_over(tcp, draft, None, hand_over).await
            }
            // An `AUTH` refusal comes before `MAIL FROM`, so nothing was sent when a
            // replacement re-dials: a send is never repeated (`with_credential`).
            SmtpSender::ImplicitTls {
                addr,
                server_name,
                connector,
                credentials,
                origin,
            } => {
                let sub = Self::prepare(draft)?;
                let prepared = &sub;
                let (source, smtp) = (credentials.as_ref(), CredentialProtocol::Smtp);
                let result = with_credential(source, smtp, origin, |credentials| async move {
                    submit_as(&credentials)?;
                    let tcp = deadline::connect(addr).await?;
                    let tls = tls_connect(connector, server_name, tcp).await?;
                    let (ehlo, from, to) = (&prepared.ehlo, &prepared.from, &prepared.to);
                    let auth = sender.auth(&credentials);
                    smtp::send(tls, ehlo, from, to, &prepared.message, auth, hand_over).await
                })
                .await?;
                self.file_result(result, &sub, draft, hand_over).await
            }
            SmtpSender::StartTls {
                addr,
                server_name,
                connector,
                credentials,
                origin,
            } => {
                let sub = Self::prepare(draft)?;
                let prepared = &sub;
                let (source, smtp) = (credentials.as_ref(), CredentialProtocol::Smtp);
                let result = with_credential(source, smtp, origin, |credentials| async move {
                    submit_as(&credentials)?;
                    let tcp = deadline::connect(addr).await?;
                    // Cleartext STARTTLS handshake, then upgrade the socket and transmit
                    // (authenticating) over the now-established TLS.
                    let tcp = smtp::negotiate_starttls(tcp, &prepared.ehlo).await?;
                    let tls = tls_connect(connector, server_name, tcp).await?;
                    let (ehlo, from, to) = (&prepared.ehlo, &prepared.from, &prepared.to);
                    let auth = sender.auth(&credentials);
                    let message = &prepared.message;
                    smtp::send_after_starttls(tls, ehlo, from, to, message, auth, hand_over).await
                })
                .await?;
                self.file_result(result, &sub, draft, hand_over).await
            }
        }
    }

    /// The submission core over an arbitrary SMTP stream — the seam the offline tests
    /// drive with a mock. Reads the greeting itself, so it is the plaintext / implicit-
    /// TLS path (STARTTLS reads the greeting during its negotiation and uses
    /// [`smtp::send_after_starttls`] via [`submit`](Self::submit)).
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`] on a rejected/ambiguous send or assembly error.
    pub(crate) async fn submit_over<W>(
        &self,
        smtp: W,
        draft: &Draft,
        auth: Option<SmtpAuth<'_>>,
        hand_over: &HandOver<'_>,
    ) -> ProviderResult<SubmissionReceipt>
    where
        W: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let sub = Self::prepare(draft)?;
        let (ehlo, from, to) = (&sub.ehlo, &sub.from, &sub.to);
        let result = smtp::send(smtp, ehlo, from, to, &sub.message, auth, hand_over).await?;
        self.file_result(result, &sub, draft, hand_over).await
    }

    /// Derives the [`Submission`] (wire message, envelope, EHLO identity) from `draft`.
    fn prepare(draft: &Draft) -> ProviderResult<Submission> {
        // One timestamp for both the transmitted and the filed copy, so they differ ONLY in
        // the Bcc header.
        let now = OffsetDateTime::now_utc();
        // The over-the-wire message OMITS the Bcc header — Bcc recipients are reached via the
        // envelope only, so no recipient can see them.
        let message = assemble_message(draft, now)?;
        // The filed Sent copy INCLUDES the Bcc header (it is APPENDed locally, never
        // transmitted), so the sender's Sent folder records whom they Bcc'd, as Outlook and
        // Thunderbird do. Identical to the wire message when there's no Bcc.
        let filed = if draft.bcc.is_empty() {
            None
        } else {
            Some(assemble_filed_message(draft, now)?)
        };
        let from = draft.from.email.as_str();
        // Every envelope recipient gets a `RCPT TO`: To + Cc + Bcc, de-duplicated
        // case-insensitively (the same address can appear in more than one field — e.g. To and
        // Cc) so a strict server never rejects a repeated `RCPT`. Bcc is delivered here but not
        // in the wire message's headers, so it stays hidden from the other recipients.
        let mut seen: HashSet<String> = HashSet::new();
        let to: Vec<String> = draft
            .to
            .iter()
            .chain(&draft.cc)
            .chain(&draft.bcc)
            .filter(|address| seen.insert(address.email.to_ascii_lowercase()))
            .map(|address| address.email.clone())
            .collect();
        let ehlo = from
            .rsplit_once('@')
            .map_or("localhost", |(_, domain)| domain)
            .to_owned();
        Ok(Submission {
            message,
            filed,
            from: from.to_owned(),
            to,
            ehlo,
        })
    }

    /// Classifies the send's disposition, then (on delivery) files the Sent copy and
    /// returns its receipt.
    async fn file_result(
        &self,
        result: SmtpResult,
        sub: &Submission,
        draft: &Draft,
        hand_over: &HandOver<'_>,
    ) -> ProviderResult<SubmissionReceipt> {
        // The hand-over is recorded right before the end of the message, so a reply read after it
        // answers the message, and one read before it the envelope or the session.
        let of_the_message = |error: ProviderError| {
            if hand_over.is_committed() {
                error.of_refused_message()
            } else {
                error
            }
        };
        match result.disposition {
            Disposition::Delivered => {}
            Disposition::Withheld(detail) => return Err(ProviderError::retryable(detail)),
            Disposition::RejectedPermanent(reply) => {
                let rejected = ProviderError::permanent(format!("SMTP rejected: {reply}"));
                return Err(of_the_message(rejected).with_cause(reply.cause().cloned()));
            }
            Disposition::RejectedTransient(reply) => {
                let deferred = ProviderError::retryable(format!("SMTP deferred: {reply}"));
                return Err(of_the_message(deferred).with_cause(reply.cause().cloned()));
            }
            Disposition::Ambiguous(text) => {
                return Err(ProviderError::needs_confirmation(format!(
                    "SMTP outcome ambiguous: {text}"
                )));
            }
        }

        // Delivered, so the hand-over was recorded before the terminator; this only fetches
        // the proof.
        let handed_over: HandedOver = hand_over.commit().await?;

        // The Sent folder is resolved by its `\Sent` SPECIAL-USE role (falling back to
        // the conventional "Sent"), so the copy lands in the account's real Sent
        // folder — not a stray one on servers that name it differently.
        let filed = sub.filed.as_deref().unwrap_or(&sub.message);
        match self.file_sent_copy(filed, draft).await {
            Ok(placed) => Ok(SubmissionReceipt::filed(
                placed_key(
                    &placed.folder,
                    Filing::Sent.key_prefix(),
                    placed.append_uid,
                    &draft.message_id,
                ),
                draft.message_id.clone(),
                &handed_over,
            )
            .with_sent_copy_kept(placed.kept)),
            // Delivered, but the copy is not in Sent and no later sync can find it — there
            // is nothing on the server to reconcile against. Never an `Err`: the message
            // has reached its recipients, and a caller that saw a failure here would
            // re-send it.
            Err(detail) => Ok(SubmissionReceipt::unfiled(
                placed_key(
                    Filing::Sent.default_folder(),
                    Filing::Sent.key_prefix(),
                    None,
                    &draft.message_id,
                ),
                draft.message_id.clone(),
                detail,
                &handed_over,
            )),
        }
    }

    /// Files the delivered message's Sent copy: on a pooled connection, else on another one
    /// proved alive first.
    ///
    /// A pooled connection can be stale — handed out unchecked because it rested only briefly,
    /// while SMTP dialed fresh — so its failure is an *expected* path, not an exceptional one.
    /// The retry does not trust a young connection a second time and, before appending, asks
    /// whether the copy is already there: the first attempt may have committed server-side and
    /// lost only its response, and two copies in Sent is its own bug.
    ///
    /// # Errors
    ///
    /// The detail to record on the receipt when neither attempt filed it.
    async fn file_sent_copy(&self, filed: &[u8], draft: &Draft) -> Result<Placed, String> {
        let first = match self.session().await {
            Ok(mut connection) => {
                let result = async {
                    let store = self.store_on(&mut connection).await?;
                    append_to_role_folder(
                        &mut connection,
                        &store,
                        Filing::Sent,
                        filed,
                        &draft.sent_copy_metadata,
                    )
                    .await
                }
                .await;
                connection.settle(result)
            }
            Err(err) => Err(err),
        };
        let first = match first {
            Ok(placed) => return Ok(placed),
            Err(err) => err,
        };
        self.refile_on_a_checked_session(filed, draft)
            .await
            .map_err(|retry| format!("{first}; retry on a fresh session: {retry}"))
    }

    /// The retry: file the copy on a connection proved alive — a parked one that answers
    /// `NOOP`, else a new dial — unless it is already filed.
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`] on a dial, `SEARCH` or `APPEND` failure.
    async fn refile_on_a_checked_session(
        &self,
        filed: &[u8],
        draft: &Draft,
    ) -> ProviderResult<Placed> {
        let mut connection = self.pool.acquire_checked().await?;
        let result = self
            .place_sent_if_absent(&mut connection, filed, draft)
            .await;
        connection.settle(result)
    }

    /// Places the Sent copy over `connection` unless it is already there. The store is the
    /// provider's, not the session's: whichever connection places the copy, it goes in the Sent
    /// folder of the mail this provider covers. `APPEND` is not idempotent, so the probe inside
    /// asks before placing: a first attempt that committed and lost its response must not
    /// become two copies.
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`] on a `LIST`, `SEARCH` or `APPEND` failure.
    async fn place_sent_if_absent(
        &self,
        connection: &mut Connection<S>,
        filed: &[u8],
        draft: &Draft,
    ) -> ProviderResult<Placed> {
        let store = self.store_on(connection).await?;
        let asked = &draft.sent_copy_metadata;
        place_if_absent(
            connection,
            &store,
            Filing::Sent,
            &draft.message_id,
            filed,
            asked,
        )
        .await
    }

    /// Files the Sent copy of a message that **has already been delivered** — the repair a
    /// host runs when a submission came back
    /// [`SentCopy::Unfiled`](engine_provider::SentCopy::Unfiled) and the user asked to try
    /// again.
    ///
    /// Sends nothing, and is idempotent at every step: **both** attempts probe for the copy
    /// before placing it, so running this ten times leaves exactly one copy in Sent. That
    /// matters more here than on the send path — a repair the user can press repeatedly is
    /// one they *will* press repeatedly.
    ///
    /// # Errors
    ///
    /// A classified [`ProviderError`] if neither a pooled connection nor one proved alive for
    /// the retry could file it. The caller may offer the retry again.
    pub(crate) async fn refile(&self, draft: &Draft) -> ProviderResult<ProviderKey> {
        // The filed copy keeps the Bcc header, exactly as the original filing would have.
        let filed = assemble_filed_message(draft, OffsetDateTime::now_utc())?;
        let first = match self.session().await {
            Ok(mut connection) => {
                let result = self
                    .place_sent_if_absent(&mut connection, &filed, draft)
                    .await;
                connection.settle(result)
            }
            Err(err) => Err(err),
        };
        let placed = match first {
            Ok(placed) => placed,
            Err(_pooled) => self.refile_on_a_checked_session(&filed, draft).await?,
        };
        Ok(placed_key(
            &placed.folder,
            Filing::Sent.key_prefix(),
            placed.append_uid,
            &draft.message_id,
        ))
    }

    /// Saves `draft` as a new message in the Drafts folder.
    ///
    /// The whole operation is the `drafts` module's, which
    /// [`Provider::put_draft`](engine_provider::Provider::put_draft) calls too, so there
    /// is one implementation of what a draft costs on IMAP rather than one per caller.
    ///
    /// # Errors
    ///
    /// Returns a classified [`ProviderError`] on a transport or `APPEND` failure. Unlike
    /// a Sent copy this fails loudly: saving the draft is the whole operation.
    pub async fn save_draft(&self, draft: &Draft) -> ProviderResult<ProviderKey> {
        let mut connection = self.session().await?;
        let result = async {
            let store = self.store_on(&mut connection).await?;
            let saved = crate::drafts::put_draft(
                &mut connection,
                &store,
                draft,
                None,
                &MessageMetadata::default(),
            )
            .await?;
            Ok(saved.key)
        }
        .await;
        connection.settle(result)
    }
}

/// TLS-wraps `tcp` with `connector`, presenting `server_name` (SNI/cert name; may
/// differ from a loopback address). Shared by the implicit-TLS and post-STARTTLS
/// submission paths.
async fn tls_connect(
    connector: &TlsConnector,
    server_name: &str,
    tcp: TcpStream,
) -> ImapResult<TlsStream<TcpStream>> {
    let name = ServerName::try_from(server_name.to_owned()).map_err(|e| {
        ImapError::Bad(crate::ServerReply::from(format!(
            "invalid SMTP TLS server name: {e}"
        )))
    })?;
    deadline::handshake(connector, name, tcp).await
}

#[cfg(test)]
#[path = "filing_tests.rs"]
mod tests;

// The submission-dispatch tests drive a real in-process SMTP server (their own cert +
// TLS harness), so they live in a sibling file to keep `filing_tests.rs` small.
#[cfg(test)]
#[path = "filing_smtp_server_tests.rs"]
pub(crate) mod smtp_server_tests;

#[cfg(test)]
#[path = "filing_credential_tests.rs"]
mod credential_tests;

// The Sent-copy retry needs a real dial (a mock stream cannot express "this session is dead,
// open another"), so its in-process IMAP + SMTP servers live in their own file.
#[cfg(test)]
#[path = "filing_retry_tests.rs"]
mod retry_tests;

// A send interrupted at each point of the SMTP conversation, through the outbox: the
// recipient gets it exactly once, or it awaits confirmation.
#[cfg(test)]
#[path = "durable_submit_tests.rs"]
mod durable_tests;
