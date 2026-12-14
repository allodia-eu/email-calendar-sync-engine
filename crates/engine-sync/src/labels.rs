//! Keeping the store's copy of an account's list of labels current.

use engine_core::ids::AccountId;
use engine_provider::Provider;
use engine_store::Store;

use crate::SyncError;

/// Reads the account's list of labels and replaces the stored one with it, where the account
/// keeps a list ([`LabelSupport::listed`](engine_core::mail::LabelSupport::listed)). Does nothing
/// for a provider without labels or whose labels are only the keywords on its messages.
///
/// # Errors
///
/// [`SyncError::Provider`] when the account cannot be asked, [`SyncError::Store`] when the list
/// cannot be stored. The stored list is then left as it was.
pub(crate) async fn refresh_labels<P, S>(
    provider: &P,
    store: &S,
    account: &AccountId,
) -> Result<(), SyncError>
where
    P: Provider,
    S: Store,
{
    let Some(labels) = provider.mail_labels() else {
        return Ok(());
    };
    if !labels.label_support(account).listed {
        return Ok(());
    }
    let listed = labels
        .list_labels(account)
        .await
        .map_err(SyncError::Provider)?;
    store.replace_account_labels(account, &listed).await?;
    Ok(())
}
