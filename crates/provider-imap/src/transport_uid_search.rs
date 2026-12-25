//! `UID SEARCH`, for callers that act on what it does not name.
//!
//! A message a search leaves out is one nobody touches: a draft counts as gone, a copy as not yet
//! filed, a held message as removed. So a result that is not whole ([`crate::parse_search`]) is a
//! failure here and never a short answer.
//!
//! **A result with no line at all** may be a server's way to say that nothing matches, or a line
//! that went missing. The opposite search tells them apart: when every message the mailbox was
//! opened with fails the criteria, none meets them. That is one more command, on such a server and
//! for such a search alone.

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    message_limit::{cut_off, says_cut_off},
    parse_search::{Found, parse_count, parse_search},
    transport::Connection,
};

/// What one `UID SEARCH` answered.
pub(crate) struct Answer {
    pub(crate) found: Found,
    /// Whether the server says it stopped at its message limit ([`crate::message_limit`]).
    pub(crate) cut: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    /// `UID SEARCH <criteria>` in the open mailbox, as answered, with nothing concluded from it.
    ///
    /// # Errors
    ///
    /// Those of the command, and [`ImapError::Renumbered`].
    pub(crate) async fn ask_search(&mut self, criteria: &str) -> ImapResult<Answer> {
        let response = self.command(&format!("UID SEARCH {criteria}")).await?;
        self.check_numbering(response.untagged())?;
        Ok(Answer {
            found: parse_search(response.untagged()),
            cut: says_cut_off(&response),
        })
    }

    /// How many messages of the open mailbox meet `criteria`, by `UID SEARCH RETURN (COUNT)` (RFC
    /// 4731 §3.1). `None` where the server refuses, or answers without the number.
    ///
    /// # Errors
    ///
    /// Those of the command, but for a refusal.
    pub(crate) async fn count_matches(&mut self, criteria: &str) -> ImapResult<Option<usize>> {
        let command = format!("UID SEARCH RETURN (COUNT) {criteria}");
        match self.command(&command).await {
            Ok(response) => {
                self.check_numbering(response.untagged())?;
                Ok(parse_count(response.untagged()).filter(|_| !says_cut_off(&response)))
            }
            Err(ImapError::No(_) | ImapError::Bad(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Every message of the open mailbox that meets `criteria`, already-formed search syntax: a
    /// caller composing in a non-literal value quotes it
    /// ([`quote`](crate::transport_command::quote)) first.
    ///
    /// # Errors
    ///
    /// Those of the command; [`ImapError::Protocol`] for a result that was cut off or has a part
    /// nobody can read; [`ImapError::Incomplete`] for one that did not come.
    pub(crate) async fn uid_search(&mut self, criteria: &str) -> ImapResult<Vec<u32>> {
        let answer = self.ask_search(criteria).await?;
        if answer.cut {
            return Err(cut_off());
        }
        self.matches(answer.found, criteria).await
    }

    /// [`uid_search`](Self::uid_search) for a caller that needs some of the matches, or to know
    /// that there are none: one the server cut off will do, if it names any.
    pub(crate) async fn uid_search_any(&mut self, criteria: &str) -> ImapResult<Vec<u32>> {
        let answer = self.ask_search(criteria).await?;
        if answer.cut && answer.found.uids.is_empty() {
            return Err(cut_off());
        }
        self.matches(answer.found, criteria).await
    }

    async fn matches(&mut self, found: Found, criteria: &str) -> ImapResult<Vec<u32>> {
        if !found.whole {
            return Err(ImapError::protocol("a search result with a part no UID"));
        }
        if !found.answered && !self.none_meets(criteria).await? {
            return Err(ImapError::Incomplete("a search had no result"));
        }
        Ok(found.uids)
    }

    /// Whether no message the open mailbox was opened with meets `criteria`, for a search that was
    /// answered without a result (module docs). `false` when the server does not say.
    ///
    /// # Errors
    ///
    /// Those of the command, but for its refusal.
    pub(crate) async fn none_meets(&mut self, criteria: &str) -> ImapResult<bool> {
        if self.opened_empty() {
            return Ok(true);
        }
        match self.ask_search(&format!("NOT ({criteria})")).await {
            Ok(others) => {
                let named = others.found.uids.into_iter().collect();
                Ok(others.found.whole && self.holds_no_other_than(&named))
            }
            Err(ImapError::No(_) | ImapError::Bad(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
#[path = "transport_uid_search_tests.rs"]
mod tests;
