//! An account's labels over IMAP, as the neutral [`MailLabels`]: the keywords its messages carry.
//!
//! IMAP keeps no list of labels, so nothing is read and nothing is sent to create, rename or
//! recolour one: a label is the keyword minted from its name
//! ([`keyword_for_label`](engine_core::mail::keyword_for_label)), and names and colours stay on
//! the device. A delete takes the keyword off every message carrying it, folder by folder:
//! `UID SEARCH KEYWORD <kw>` and `UID STORE <set> -FLAGS.SILENT (<kw>)` in each selectable folder
//! of the store, in batches the server's message limit allows, until the search finds none. A
//! folder the server will not open, or refuses a store with `[READ-ONLY]`, `[NOPERM]` or
//! `[AUTHORIZATIONFAILED]`, is left as it is: its messages are not this account's to change. Any
//! other refusal, `NO [LIMIT]` included, fails the delete, and a retry finds only what still
//! carries the keyword.

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::{Keyword, Label, LabelId, LabelSupport, keyword_for_label},
};
use engine_provider::{LabelChange, LabelReceipt, MailLabels, ProviderError, ProviderResult};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    provider::ImapProvider,
    sync::uid_set_spec,
    transport::Connection,
};

/// The most UIDs one `UID STORE` names: a set of single UIDs this long stays well under the
/// 8192 octets RFC 7162 §4 asks a server to accept in a command.
const STORE_BATCH: usize = 500;

fn keyword_of(target: &LabelId) -> ProviderResult<&Keyword> {
    match target {
        LabelId::Keyword(keyword) => Ok(keyword),
        _ => Err(ProviderError::invalid_state(
            "this account keeps its labels on another axis",
        )),
    }
}

/// The codes of a `NO` to `STORE` that say the folder is not this account's to change.
const NOT_WRITABLE: [&str; 3] = ["READ-ONLY", "NOPERM", "AUTHORIZATIONFAILED"];

/// Takes `keyword` off every message of the open folder, a search and its stores at a time until
/// the search finds none: a server that cuts a search off at its message limit is asked again, and
/// a round that changed nothing is an error rather than a loop.
async fn strip_open_folder<S>(connection: &mut Connection<S>, keyword: &Keyword) -> ImapResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let flag = keyword.to_flag();
    let batch = connection.negotiated.within_message_limit(STORE_BATCH);
    let mut previous: Vec<u32> = Vec::new();
    loop {
        let mut uids = connection.uid_search(&format!("KEYWORD {flag}")).await?;
        uids.sort_unstable();
        if uids.is_empty() {
            return Ok(());
        }
        if uids == previous {
            return Err(ImapError::protocol(
                "the server still reports the keyword on messages it was taken off",
            ));
        }
        for chunk in uids.chunks(batch.max(1)) {
            connection
                .uid_store(&uid_set_spec(chunk), &format!("-FLAGS.SILENT ({flag})"))
                .await?;
        }
        previous = uids;
    }
}

/// Takes `keyword` off every message of every folder in `folders`. A folder the server will not
/// open (`NO` to `SELECT`), or answers `NO [READ-ONLY]`, `[NOPERM]` or `[AUTHORIZATIONFAILED]` to a
/// store, is left as it is, and so is one whose name cannot be sent. Any other failure, a `NO
/// [LIMIT]` included, fails the delete for a retry.
pub(crate) async fn strip_everywhere<S>(
    connection: &mut Connection<S>,
    folders: &[String],
    keyword: &Keyword,
) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    for folder in folders {
        if crate::target::reject_control_chars(folder).is_err() {
            continue;
        }
        match connection.select(folder).await {
            Ok(_) => {}
            Err(ImapError::No(_)) => continue,
            Err(other) => return Err(other.into()),
        }
        match strip_open_folder(connection, keyword).await {
            Ok(()) => {}
            Err(err) if not_writable(&err) => {}
            Err(other) => return Err(other.into()),
        }
    }
    Ok(())
}

fn not_writable(err: &ImapError) -> bool {
    NOT_WRITABLE
        .iter()
        .any(|code| crate::mailbox_write::carries_code(err, code))
}

#[async_trait]
impl<S> MailLabels for ImapProvider<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    fn label_support(&self, _account: &AccountId) -> LabelSupport {
        LabelSupport::keywords()
    }

    async fn list_labels(&self, _account: &AccountId) -> ProviderResult<Vec<Label>> {
        Ok(Vec::new())
    }

    async fn change_label(
        &self,
        account: &AccountId,
        change: &LabelChange,
    ) -> ProviderResult<LabelReceipt> {
        change.check(&self.label_support(account))?;
        match change {
            LabelChange::Create { name, .. } => {
                let keyword = keyword_for_label(name)
                    .map_err(|err| ProviderError::invalid_state(err.to_string()))?;
                Ok(LabelReceipt::new(Some(LabelId::Keyword(keyword))))
            }
            LabelChange::Rename { target, .. } | LabelChange::Recolour { target, .. } => {
                Ok(LabelReceipt::new(Some(target.clone())))
            }
            LabelChange::Delete { target } => {
                let keyword = keyword_of(target)?;
                let mut connection = self.session().await?;
                let result = async {
                    let store = self.store_on(&mut connection).await?;
                    let folders = crate::folders::list_store(&mut connection, &store).await?;
                    let names: Vec<String> = folders
                        .iter()
                        .filter(|folder| folder.selectable)
                        .map(|folder| folder.id.as_str().to_owned())
                        .collect();
                    strip_everywhere(&mut connection, &names, keyword).await
                }
                .await;
                connection.settle(result)?;
                Ok(LabelReceipt::new(None))
            }
            _ => Err(ProviderError::invalid_state("an unknown label change")),
        }
    }
}

#[cfg(test)]
#[path = "keyword_labels_tests.rs"]
mod tests;
