//! An account's labels over JMAP, as the neutral [`MailLabels`]: the keywords its messages carry.
//!
//! JMAP keeps no list of labels, so nothing is read and nothing is sent to create, rename or
//! recolour one: a label is the keyword minted from its name
//! ([`keyword_for_label`](engine_core::mail::keyword_for_label)), and names and colours stay on
//! the device. A delete takes the keyword off every message carrying it: `Email/query` under
//! `hasKeyword` (RFC 8621 §4.4.1), oldest first, lists them, and `Email/set` patches
//! `keywords/<kw>` to `null` in batches of the server's `maxObjectsInSet`. A message that has gone
//! meanwhile counts as done. A run that stopped once a message had lost the keyword is unconfirmed
//! ([`Steps`]) and is not started again by itself: it would take the keyword off messages somebody
//! has given it since. Asked for again, it finds what still carries the keyword.

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::{Keyword, Label, LabelId, LabelSupport, keyword_for_label},
};
use engine_provider::{
    LabelChange, LabelReceipt, MailLabels, ProviderError, ProviderResult, Steps,
};
use serde_json::{Value, json};

use crate::{
    JmapProvider,
    error::JmapError,
    executor::{Executor, write},
    mutate::{check_set_result_for, keyword_pointer},
    request::{Request, capability},
};

fn keyword_of(target: &LabelId) -> ProviderResult<&Keyword> {
    match target {
        LabelId::Keyword(keyword) => Ok(keyword),
        _ => Err(ProviderError::invalid_state(
            "this account keeps its labels on another axis",
        )),
    }
}

/// The ids of every message carrying `keyword`, across all pages of `Email/query`, oldest
/// first. A server may answer fewer ids than the `limit` asked, so paging goes on until a page
/// comes back empty.
async fn carrying(
    executor: &dyn Executor,
    account: &str,
    keyword: &Keyword,
) -> Result<Vec<String>, JmapError> {
    let page = executor.session().limits().max_objects_in_get.max(1);
    let mut ids: Vec<String> = Vec::new();
    loop {
        let mut request = Request::new([capability::CORE, capability::MAIL]);
        let call = request.invoke(
            "Email/query",
            json!({
                "accountId": account,
                "filter": { "hasKeyword": keyword.as_str() },
                "sort": [{ "property": "receivedAt", "isAscending": true }],
                "position": ids.len(),
                "limit": page,
            }),
        );
        let response = executor.execute(&request).await?;
        let found: Vec<&str> = response
            .result(&call)?
            .get("ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if found.is_empty() {
            return Ok(ids);
        }
        ids.extend(found.into_iter().map(str::to_owned));
    }
}

/// Takes `keyword` off every message in `ids`, `batch` at a time. A batch the server refused does
/// not stop the ones after it; one that may have been made without the server saying so does, since
/// the exchange itself failed. A message that is gone is done, and one the server will not let this
/// account change (`forbidden`, as in a read-only shared mailbox) is left as it is.
///
/// # Errors
///
/// What may have been made before what was refused, and the first refusal otherwise: unconfirmed
/// once any message has lost the keyword.
async fn strip(
    executor: &dyn Executor,
    account: &str,
    keyword: &Keyword,
    ids: &[String],
    batch: usize,
) -> ProviderResult<()> {
    let mut steps = Steps::default();
    let mut unknown = None;
    let mut refusal = None;
    for chunk in ids.chunks(batch.max(1)) {
        let mut update = serde_json::Map::new();
        for id in chunk {
            update.insert(
                id.clone(),
                json!({ keyword_pointer(keyword.as_str()): null }),
            );
        }
        let mut request = Request::new([capability::CORE, capability::MAIL]);
        let call = request.invoke(
            "Email/set",
            json!({ "accountId": account, "update": update }),
        );
        let result = match write(executor, &request, &call).await {
            Ok(result) => result,
            Err(refused @ JmapError::Method { .. }) => {
                refusal.get_or_insert(refused);
                continue;
            }
            Err(unknown_batch @ JmapError::Unconfirmed(_)) => {
                unknown.get_or_insert(unknown_batch);
                break;
            }
            Err(failed) => {
                refusal.get_or_insert(failed);
                break;
            }
        };
        for id in chunk {
            match check_set_result_for(&result, id, "updated", "notUpdated") {
                Ok(()) => steps.made(),
                Err(JmapError::Set { ref error_type, .. })
                    if matches!(error_type.as_str(), "notFound" | "forbidden") => {}
                Err(unnamed @ JmapError::Unconfirmed(_)) => {
                    unknown.get_or_insert(unnamed);
                }
                Err(refused) => {
                    refusal.get_or_insert(refused);
                }
            }
        }
    }
    steps.end(unknown.or(refusal).map_or(Ok(()), |err| Err(err.into())))
}

#[async_trait]
impl MailLabels for JmapProvider {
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
                let executor = self.executor.as_ref();
                let mail = self.mail_account()?;
                let ids = carrying(executor, &mail, keyword).await?;
                let batch = executor.session().limits().max_objects_in_set;
                strip(executor, &mail, keyword, &ids, batch).await?;
                Ok(LabelReceipt::new(None))
            }
            _ => Err(ProviderError::invalid_state("an unknown label change")),
        }
    }
}

#[cfg(test)]
#[path = "keyword_labels_tests.rs"]
mod tests;
