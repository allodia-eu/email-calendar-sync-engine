//! Opening a mailbox on a session, and remembering which one is open.
//!
//! IMAP has one selected mailbox per connection, and a read addressed by UID needs only two
//! facts about it: that it is the mailbox the key names, and that its `UIDVALIDITY` still
//! matches the key's. A session that already has that mailbox open knows both, so a body read
//! there can skip the `EXAMINE`, which halves the round trips of a warm that reads a folder's
//! bodies one after another. A message's UID must not change during a session (RFC 9051
//! §2.3.1.1), so what the selection read holds for as long as the selection does; a message
//! expunged meanwhile answers its `UID FETCH` with no data, which the read already treats as
//! stale.
//!
//! Split from [`crate::transport`], which owns the line protocol, because this is the only
//! state a command leaves behind on a connection.

use std::collections::BTreeSet;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    parse::{self, SelectData},
    transport::Connection,
};

/// The mailbox a session has open, as its last successful `SELECT` or `EXAMINE` left it.
///
/// Either verb serves a read: `EXAMINE` is only `SELECT` without write intent. A mutation
/// always selects again, so nothing here needs to remember which of the two it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    /// The mailbox name as the caller passed it, before any wire encoding.
    mailbox: String,
    uid_validity: u32,
    /// `UIDNEXT` as the open reported it, the extent of a search that has to stay under a
    /// message limit ([`crate::transport_search`]), or as
    /// [`open_uid_next`](Connection::open_uid_next) read it from the highest UID.
    pub(crate) uid_next: Option<u32>,
    /// Whether `uid_next` is the open's own.
    pub(crate) states_next: bool,
    /// `EXISTS` as the open reported it.
    pub(crate) exists: Option<u32>,
    /// Whether messages were asked for since. An answer without a row may then be of a mailbox
    /// made again under this name, which the session need not hear of.
    pub(crate) was_read: bool,
}

impl Selection {
    /// Whether `uids` are every message the mailbox held when it was opened: as many of them below
    /// `UIDNEXT` as `EXISTS` counted. Each of those had its UID by then, no UID is given twice, and
    /// none names a message that was not there, so the count leaves room for no other.
    ///
    /// `false` says only that it is not shown: one may have been expunged since. `uids` are read
    /// after the open. It decides what a command still has to ask, and no pass ends on it
    /// ([`crate::whole`]).
    fn is_all(&self, uids: &BTreeSet<u32>) -> bool {
        let (Some(uid_next), Some(exists)) = (self.uid_next, self.exists) else {
            return false;
        };
        let named = uids.range(..uid_next).count();
        usize::try_from(exists).is_ok_and(|exists| named >= exists)
    }
}

impl Selection {
    pub(crate) fn mailbox(&self) -> &str {
        &self.mailbox
    }
}

impl<S> Connection<S> {
    /// The `UIDVALIDITY` of `mailbox` if this session has it open, else `None`.
    pub(crate) fn open_validity(&self, mailbox: &str) -> Option<u32> {
        self.selected
            .as_ref()
            .filter(|selection| selection.mailbox == mailbox)
            .map(|selection| selection.uid_validity)
    }

    /// Whether `uids` are every message the open mailbox held when it was opened
    /// ([`Selection::is_all`]).
    pub(crate) fn holds_no_other_than(&self, uids: &BTreeSet<u32>) -> bool {
        self.selected.as_ref().is_some_and(|open| open.is_all(uids))
    }

    /// Whether the open mailbox was empty when it was opened.
    pub(crate) fn opened_empty(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|open| open.exists == Some(0))
    }

    /// Whether the open mailbox may hold more messages than one command may read, so that a search
    /// may be cut off (RFC 9738 `MESSAGELIMIT`). One that held as many as that when it was opened
    /// may have had another since.
    pub(crate) fn exceeds_message_limit(&self) -> bool {
        let exists = self.selected.as_ref().and_then(|open| open.exists);
        let exists = exists.and_then(|exists| usize::try_from(exists).ok());
        self.negotiated
            .message_limit()
            .is_some_and(|limit| exists.is_none_or(|exists| exists >= limit))
    }

    /// Refuses an answer of the open mailbox that carries another `UIDVALIDITY` than it was
    /// opened with: the server renumbered it meanwhile, so no UID read before or after names what
    /// it seems to. The next read opens it again and sees the new one.
    ///
    /// And one with a `BYE`, even where an `OK` completes it: the server was closing the session,
    /// so what the answer lacks was not left out for being gone or unreadable.
    ///
    /// # Errors
    ///
    /// [`ImapError::Renumbered`] and [`ImapError::Bye`].
    pub(crate) fn check_numbering(&mut self, untagged: &[Vec<u8>]) -> ImapResult<()> {
        if let Some(bye) = bye_in(untagged) {
            return Err(bye);
        }
        let Some(opened) = self.selected.as_ref().map(|open| open.uid_validity) else {
            return Ok(());
        };
        let moved = untagged
            .iter()
            .filter_map(|line| stated_validity(line))
            .any(|stated| stated != opened);
        if moved {
            self.selected = None;
            return Err(ImapError::Renumbered);
        }
        Ok(())
    }
}

/// The first `BYE` among untagged lines, as the failure it is.
pub(crate) fn bye_in(untagged: &[Vec<u8>]) -> Option<ImapError> {
    let bye = untagged.iter().find(|line| says_bye(line))?;
    Some(ImapError::bye(String::from_utf8_lossy(&bye[3..]).trim()))
}

/// Whether an untagged line, without its `* `, is a `BYE`.
fn says_bye(line: &[u8]) -> bool {
    let word = line.split(|&byte| byte == b' ').next().unwrap_or_default();
    word.trim_ascii_end().eq_ignore_ascii_case(b"BYE")
}

/// The value of an untagged `OK [UIDVALIDITY <n>]`.
fn stated_validity(line: &[u8]) -> Option<u32> {
    const CODE: &[u8] = b"OK [UIDVALIDITY ";
    let head = line.get(..CODE.len())?;
    if !head.eq_ignore_ascii_case(CODE) {
        return None;
    }
    let value = line[CODE.len()..].split(|&byte| byte == b']').next()?;
    core::str::from_utf8(value).ok()?.trim().parse().ok()
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// `SELECT mailbox`, returning its UID space and message count. Response codes
    /// in either an untagged `* OK [..]` or the tagged completion are honored.
    pub(crate) async fn select(&mut self, mailbox: &str) -> ImapResult<SelectData> {
        let command = format!("SELECT {}", self.quoted_name(mailbox));
        self.open_mailbox(&command, mailbox).await
    }

    /// `SELECT mailbox (CONDSTORE)` — opens the mailbox CONDSTORE-aware (RFC 7162
    /// §3.1.8) so the response carries `[HIGHESTMODSEQ n]`, the baseline a QRESYNC
    /// delta records in its cursor. Used in place of [`Connection::select`] for the
    /// sync path on a QRESYNC session.
    pub(crate) async fn select_condstore(&mut self, mailbox: &str) -> ImapResult<SelectData> {
        let command = format!("SELECT {} (CONDSTORE)", self.quoted_name(mailbox));
        self.open_mailbox(&command, mailbox).await
    }

    /// `EXAMINE mailbox` — the read-only `SELECT` (RFC 9051 §6.3.2): same response
    /// shape, but opens the mailbox without write intent and does not reset
    /// `\Recent`, so a body peek needs no write access to the folder.
    pub(crate) async fn examine(&mut self, mailbox: &str) -> ImapResult<SelectData> {
        let command = format!("EXAMINE {}", self.quoted_name(mailbox));
        self.open_mailbox(&command, mailbox).await
    }

    /// Notes that a pipelined `EXAMINE` left `mailbox` open ([`crate::transport_pipeline`]),
    /// as [`examine`](Self::examine) would have.
    pub(crate) fn note_examined(&mut self, mailbox: &str, data: &SelectData) {
        self.selected = Some(Selection {
            mailbox: mailbox.to_owned(),
            uid_validity: data.uid_validity,
            uid_next: data.uid_next,
            states_next: data.uid_next.is_some(),
            exists: data.exists,
            was_read: false,
        });
    }

    async fn open_mailbox(&mut self, command: &str, mailbox: &str) -> ImapResult<SelectData> {
        // Forgotten before the command is sent, not after it fails: a `SELECT` deselects
        // whatever was open before it tries (RFC 9051 §6.3.1), so a refused one leaves nothing
        // open, and one that never completed leaves the session in a state nobody can name.
        self.selected = None;
        let response = self.command(command).await?;
        let data = parse::parse_select(&response.into_all_lines())?;
        self.selected = Some(Selection {
            mailbox: mailbox.to_owned(),
            uid_validity: data.uid_validity,
            uid_next: data.uid_next,
            states_next: data.uid_next.is_some(),
            exists: data.exists,
            was_read: false,
        });
        Ok(data)
    }

    /// Opens the open mailbox once more, for its `EXISTS` and `UIDNEXT` as they are now. What was
    /// read before may name messages gone since ([`count`](Self::count)).
    ///
    /// # Errors
    ///
    /// Those of [`examine`](Self::examine), and [`ImapError::Renumbered`].
    pub(crate) async fn reopen(&mut self) -> ImapResult<()> {
        let Some((mailbox, opened)) = self
            .selected
            .as_ref()
            .map(|open| (open.mailbox.clone(), open.uid_validity))
        else {
            return Ok(());
        };
        if self.examine(&mailbox).await?.uid_validity != opened {
            self.selected = None;
            return Err(ImapError::Renumbered);
        }
        Ok(())
    }

    /// Notes that messages of the open mailbox are asked for.
    pub(crate) fn note_read(&mut self) {
        if let Some(open) = &mut self.selected {
            open.was_read = true;
        }
    }

    /// [`known_uid_next`](Self::known_uid_next), for a caller that needs one.
    ///
    /// # Errors
    ///
    /// Those of the commands, and [`ImapError::Incomplete`] where it is not known.
    #[cfg(feature = "import")]
    pub(crate) async fn open_uid_next(&mut self) -> ImapResult<u32> {
        self.known_uid_next().await?.ok_or(ImapError::Incomplete(
            "the mailbox states no UIDNEXT and names no message",
        ))
    }

    /// The open mailbox's `UIDNEXT`: as advertised, or where the server omits it one past the
    /// highest existing UID (`1` for an empty mailbox), which is asked for once. `None` where the
    /// mailbox does not say that it is empty and names no message either: any extent would be made
    /// up.
    ///
    /// A highest message that gives no row was expunged just then, or cannot be read. A search
    /// then names the highest: what one that was cut leaves out above it is the next delta's.
    ///
    /// # Errors
    ///
    /// Those of the commands, but for a refusal.
    pub(crate) async fn known_uid_next(&mut self) -> ImapResult<Option<u32>> {
        if let Some(uid_next) = self.selected.as_ref().and_then(|open| open.uid_next) {
            return Ok(Some(uid_next));
        }
        if self.opened_empty() {
            return Ok(Some(1));
        }
        let response = match self.command("UID FETCH * (UID RFC822.SIZE)").await {
            Ok(response) => response,
            Err(ImapError::No(_) | ImapError::Bad(_)) => return self.highest_named(None).await,
            Err(err) => return Err(err),
        };
        self.check_numbering(response.untagged())?;
        // The answer has the size. A row without one is of a message another client changed, which
        // may be any.
        let highest = parse::parse_fetch(response.untagged())?
            .iter()
            .filter(|row| row.size.is_some())
            .map(|row| row.uid)
            .max();
        // `*` is the last message the server has told of (RFC 9051 §9, `seq-number`), so a count
        // that came with it is the one that includes it.
        let now = response
            .untagged()
            .iter()
            .filter_map(|line| parse::exists_count(line))
            .next_back();
        if let Some(open) = &mut self.selected {
            open.exists = now.or(open.exists);
        }
        self.highest_named(highest).await
    }

    /// Notes `highest`, or the highest UID a search names, as what the open mailbox ends with.
    async fn highest_named(&mut self, highest: Option<u32>) -> ImapResult<Option<u32>> {
        let highest = match highest {
            Some(highest) => Some(highest),
            None => match self.ask_search("ALL").await {
                Ok(answer) => answer.found.uids.into_iter().max(),
                Err(ImapError::No(_) | ImapError::Bad(_)) => None,
                Err(err) => return Err(err),
            },
        };
        let uid_next = highest.map(|highest| highest.saturating_add(1));
        if let Some(open) = &mut self.selected {
            open.uid_next = uid_next;
        }
        Ok(uid_next)
    }
}
