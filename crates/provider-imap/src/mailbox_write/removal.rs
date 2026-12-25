//! Taking a folder away with everything beneath it: for good, or with its mail emptied into a
//! Trash that cannot hold a folder.
//!
//! Both are one command per folder with no transaction around them. Once one was carried out,
//! every failure that follows leaves the change unconfirmed ([`Steps`]), one of the reads between
//! them included: starting again reads the tree as it is then, so it would delete a folder another
//! client has made in place of a deleted one, or move back into Trash what was taken out of it.

use engine_provider::{ProviderError, ProviderResult, Steps};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{Tree, carries_code, unsubscribe};
use crate::{error::ImapError, transport::Connection};

/// Moves every message of `target` and each folder beneath it into `trash`, then removes
/// the emptied folders: what trashing a folder comes to where Trash cannot hold one.
pub(super) async fn empty_into_trash<S>(
    connection: &mut Connection<S>,
    tree: &Tree,
    target: &str,
    trash: &str,
) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    if tree.get(target).is_none() {
        return Err(ProviderError::conflict("the folder is gone"));
    }
    let mut steps = Steps::default();
    let mut emptied = empty(connection, tree, target, trash, &mut steps).await;
    if emptied.is_ok() {
        emptied = remove(connection, tree, target, &mut steps).await;
    }
    steps.end(emptied)
}

/// `DELETE`s `target` and every folder beneath it, deepest first. A folder already gone
/// is not an error: gone is what was asked.
pub(super) async fn delete_subtree<S>(
    connection: &mut Connection<S>,
    tree: &Tree,
    target: &str,
) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut steps = Steps::default();
    let removed = remove(connection, tree, target, &mut steps).await;
    steps.end(removed)
}

async fn empty<S>(
    connection: &mut Connection<S>,
    tree: &Tree,
    target: &str,
    trash: &str,
    steps: &mut Steps,
) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let delimiter = tree.delimiter(Some(target));
    for folder in tree.subtree(target, delimiter.as_deref()) {
        if !folder.selectable() {
            continue;
        }
        let selected = connection.select(&folder.path).await?;
        if selected.exists == Some(0) {
            continue;
        }
        let moved = connection.uid_move("1:*", trash).await;
        // A `NO` to a `MOVE` of several messages can follow some of them moved (RFC 6851 §3.3).
        if matches!(moved, Ok(()) | Err(ImapError::No(_))) {
            steps.made();
        }
        moved?;
    }
    Ok(())
}

async fn remove<S>(
    connection: &mut Connection<S>,
    tree: &Tree,
    target: &str,
    steps: &mut Steps,
) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // Leave nothing selected that is about to go: not every server deletes the mailbox a
    // session has open.
    connection.examine("INBOX").await?;
    let delimiter = tree.delimiter(Some(target));
    for folder in tree.subtree(target, delimiter.as_deref()) {
        let command = format!("DELETE {}", connection.quoted_name(&folder.path));
        match connection.write_command(&command).await {
            Ok(()) => steps.made(),
            Err(err) if carries_code(&err, "NONEXISTENT") => {}
            Err(err) => return Err(err.into()),
        }
        unsubscribe(connection, &folder.path).await;
    }
    Ok(())
}
