//! An account's labels over IMAP, as the neutral [`MailLabels`]: the keywords its messages carry.
//!
//! IMAP keeps no list of labels, so nothing is read and nothing is sent to create, rename or
//! recolour one: a label is the keyword minted from its name
//! ([`keyword_for_label`](engine_core::mail::keyword_for_label)), and names and colours stay on
//! the device. A delete takes the keyword off every message carrying it, folder by folder:
//! `UID SEARCH KEYWORD <kw>` and `UID STORE <set> -FLAGS.SILENT (<kw>)` in each selectable folder
//! of the store. A folder the server refuses (a `NO` to the `SELECT`, `SEARCH` or `STORE`, as a
//! read-only folder answers) is left as it is: its messages are not this account's to change. A
//! folder with no message carrying the keyword is searched and nothing more, so a retry after a
//! cut-short run finishes the job.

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

/// Takes `keyword` off every message of `folder`.
async fn strip_folder<S>(
    connection: &mut Connection<S>,
    folder: &str,
    keyword: &Keyword,
) -> ImapResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let flag = keyword.to_flag();
    connection.select(folder).await?;
    let mut uids = connection.uid_search(&format!("KEYWORD {flag}")).await?;
    uids.sort_unstable();
    for chunk in uids.chunks(STORE_BATCH) {
        connection
            .uid_store(&uid_set_spec(chunk), &format!("-FLAGS.SILENT ({flag})"))
            .await?;
    }
    Ok(())
}

/// Takes `keyword` off every message of every selectable folder in `folders`, leaving a folder
/// the server refuses.
pub(crate) async fn strip_everywhere<S>(
    connection: &mut Connection<S>,
    folders: &[String],
    keyword: &Keyword,
) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    for folder in folders {
        crate::target::reject_control_chars(folder)?;
        match strip_folder(connection, folder, keyword).await {
            Ok(()) | Err(ImapError::No(_)) => {}
            Err(other) => return Err(other.into()),
        }
    }
    Ok(())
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
