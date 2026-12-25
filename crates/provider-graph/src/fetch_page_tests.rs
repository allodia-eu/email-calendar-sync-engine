//! One page of a listing on its own, for the tests.

use super::*;

/// The page of a pass that removed nothing before it.
pub(crate) async fn one_page(
    client: &GraphClient,
    folder: &MailboxId,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    floor: Option<CalendarDate>,
    reading: Reading<'_>,
    fetch_batch: usize,
) -> Result<ListedPage, GraphError> {
    let asked = Asked {
        folder,
        cursor,
        floor,
        fetch_batch,
        unreadable: reading.unreadable,
    };
    listed_page(client, asked, page, reading, &mut HashSet::new()).await
}

/// Its messages alone.
pub(crate) async fn messages_page(
    client: &GraphClient,
    folder: &MailboxId,
    cursor: Option<&SyncState>,
    page: Option<&PageToken>,
    floor: Option<CalendarDate>,
    reading: Reading<'_>,
    fetch_batch: usize,
) -> Result<SyncPage<Message>, GraphError> {
    let listed = one_page(client, folder, cursor, page, floor, reading, fetch_batch).await?;
    Ok(listed.page)
}
