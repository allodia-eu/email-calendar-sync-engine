//! Several commands in flight on one connection (RFC 9051 §5.5).
//!
//! A client may send commands without waiting for each completion, and the server answers them
//! in order unless the commands are ones it may reorder; every command here is one it may not
//! (`EXAMINE` and a search that depends on what it opened). So the lines are written as one,
//! and the completions read back one tag at a time, each with the untagged lines before it.
//!
//! A command the server refuses (`NO`, `BAD`) is that command's answer, and its neighbours are
//! still read. Anything else (the socket, a line that is no reply) leaves the stream in a state
//! nobody can name, so it fails the whole read and the connection is dropped by the caller.
//!
//! Until the last tag is read, it is the connection's `pending_tag`, so a read abandoned half
//! way is finished off by the next command ([`Connection::drain_pending`]) as a streamed
//! `FETCH` is: every earlier completion comes before it, and is skipped on the way.

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    deadline::BOUNDS,
    error::{ImapError, ImapResult},
    transport::{Connection, Response},
};

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// Sends `commands` in one write and reads each completion in order. Command `i`'s answer
    /// is entry `i`: its response, or the `NO` or `BAD` the server completed it with.
    ///
    /// Every command must be one that is safe to send before the one before it completes, and
    /// carry any literal as a non-synchronizing one: no continuation request is read.
    ///
    /// # Errors
    ///
    /// [`ImapError::Io`] or [`ImapError::Protocol`] when the stream fails or a line is no reply
    /// to any command; the connection cannot be reused.
    pub(crate) async fn pipeline(
        &mut self,
        commands: &[String],
    ) -> ImapResult<Vec<ImapResult<Response>>> {
        self.drain_pending().await?;
        let mut tags = Vec::with_capacity(commands.len());
        let mut wire = Vec::new();
        for command in commands {
            let tag = self.next_tag();
            wire.extend_from_slice(format!("{tag} {command}\r\n").as_bytes());
            tags.push(tag);
        }
        let Some(last) = tags.last() else {
            return Ok(Vec::new());
        };
        self.pending_tag = Some(last.clone());
        self.send_raw(&wire).await?;
        let mut answers = Vec::with_capacity(tags.len());
        for tag in &tags {
            match self.read_response_within(tag, BOUNDS.reply()).await {
                Ok(response) => answers.push(Ok(response)),
                Err(err @ (ImapError::No(_) | ImapError::Bad(_))) => answers.push(Err(err)),
                Err(err) => return Err(err),
            }
        }
        self.pending_tag = None;
        Ok(answers)
    }
}

#[cfg(test)]
#[path = "transport_pipeline_tests.rs"]
mod tests;
