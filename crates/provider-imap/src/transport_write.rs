//! The commands that change mail or folders, and what a lost answer to one means.
//!
//! IMAP has no way to ask whether a command was carried out, and none of these may be sent again
//! to find out: between the two, another client may have cleared the flag, moved the message back
//! or undeleted it. So once one has gone out, only its tagged `NO` or `BAD` says it was not done.
//! Every changing command but `APPEND` ([`crate::transport_append`]) goes through
//! [`Connection::write_command`], which says so, and which records it in the write it is part of
//! before it goes out ([`before_change`]).

use engine_provider::before_change;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    transport::Connection,
};

/// Records that a change is about to go out ([`before_change`]). A failure is one of the
/// connection, which may be in the middle of a command and is not used again.
///
/// # Errors
///
/// [`ImapError::Io`]: the change must not go out.
pub(crate) async fn record() -> ImapResult<()> {
    before_change()
        .await
        .map_err(|why| ImapError::Io(std::io::Error::other(why.detail().to_owned())))
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// Sends one changing `command` and reads its completion.
    ///
    /// # Errors
    ///
    /// The server's [`ImapError::No`] or [`ImapError::Bad`]: it was not carried out.
    /// [`ImapError::Unanswered`] for any other failure once it was being sent: it may have been.
    /// A connection that failed before that sent nothing, and is the failure it was, and so is a
    /// change that could not be recorded.
    pub(crate) async fn write_command(&mut self, command: &str) -> ImapResult<()> {
        self.drain_pending().await?;
        record().await?;
        match self.command(command).await {
            Ok(_) => Ok(()),
            Err(refused @ (ImapError::No(_) | ImapError::Bad(_))) => Err(refused),
            Err(lost) => Err(ImapError::Unanswered(Box::new(lost))),
        }
    }

    /// `CREATE <mailbox>`, or `CREATE <mailbox> (USE (<attribute>))` to give it the
    /// special-use `attribute` too (RFC 6154 §3), which only a server advertising
    /// `CREATE-SPECIAL-USE` may be sent. An "already exists" rejection is the caller's to judge.
    pub(crate) async fn create(
        &mut self,
        mailbox: &str,
        special_use: Option<&str>,
    ) -> ImapResult<()> {
        let with_use = special_use
            .map(|attribute| format!(" (USE ({attribute}))"))
            .unwrap_or_default();
        let command = format!("CREATE {}{with_use}", self.quoted_name(mailbox));
        self.write_command(&command).await
    }

    /// `UID STORE <set> <item>` alters the flags of the named UIDs, where `item`
    /// is e.g. `+FLAGS.SILENT (\Seen)` or `-FLAGS.SILENT (\Flagged)` (RFC 9051
    /// §6.4.6). The `.SILENT` suffix suppresses the per-message `FETCH` echo, so no
    /// response parsing is needed: a tagged `OK` is success, a `NO`/`BAD` an error.
    pub(crate) async fn uid_store(&mut self, set: &str, item: &str) -> ImapResult<()> {
        self.write_command(&format!("UID STORE {set} {item}")).await
    }

    /// `UID MOVE <set> <mailbox>` moves the named UIDs to `dest` (RFC 6851), so
    /// the move is atomic server-side (copy + `\Deleted` + expunge in one command,
    /// where supported). The destination is a quoted string.
    pub(crate) async fn uid_move(&mut self, set: &str, dest: &str) -> ImapResult<()> {
        self.write_command(&format!("UID MOVE {set} {}", self.quoted_name(dest)))
            .await
    }

    /// `UID EXPUNGE <set>` permanently removes only the named `\Deleted` UIDs
    /// (UIDPLUS, RFC 4315), so a concurrent `\Deleted` mark elsewhere in the mailbox
    /// is not collaterally expunged.
    pub(crate) async fn uid_expunge(&mut self, set: &str) -> ImapResult<()> {
        self.write_command(&format!("UID EXPUNGE {set}")).await
    }
}
