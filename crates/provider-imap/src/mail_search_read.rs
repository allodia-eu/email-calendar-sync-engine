//! The commands behind [`crate::MailSearch`], each over one connection so the offline suite can
//! replay them on a scripted stream.
//!
//! The folder is opened with `EXAMINE`: a search writes nothing, and a read-only open leaves
//! `\Recent` and the folder's flags alone. (The Gmail reader opens with `EXAMINE (CONDSTORE)`
//! because its pass wants the folder's mod-sequence; a search wants no counter.) Every read
//! names the `UIDVALIDITY` it was planned against and checks it first, as the Gmail reader does.

use engine_core::{ids::MailboxId, mail::Message, time::UtcDateTime};
use engine_provider::{MessageDetail, ProviderError, ProviderResult};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    error::{ImapError, ImapResult},
    mail::{message_from_fetch, parse_internaldate},
    mail_search::FoundMail,
    parse::{FetchRow, SelectData, parse_select},
    parse_sort::parse_sorted,
    sync::uid_set_spec,
    transport::{Connection, Response},
};

/// UIDs per `FETCH` of metadata, lowered to a server's `MESSAGELIMIT` where it states one.
const FETCH_BATCH: usize = 500;

/// UIDs per `FETCH` of dates alone: at worst about 7 KB of set, under RFC 7162 §4's 8192 octets.
const DATE_BATCH: usize = 1000;

/// Opens `name` read-only unless this session already has it open, and refuses when the folder
/// is no longer at `expected`: a UID means nothing under another validity.
pub(crate) async fn ensure_open<S>(
    connection: &mut Connection<S>,
    name: &str,
    expected: u32,
) -> ProviderResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let now = match connection.open_validity(name) {
        Some(validity) => validity,
        None => connection.examine(name).await?.uid_validity,
    };
    if now == expected {
        Ok(())
    } else {
        Err(ProviderError::needs_resync(format!(
            "the folder was renumbered (UIDVALIDITY {expected} is now {now}): search it afresh"
        )))
    }
}

/// Each of `folders` opened read-only and searched, newest arrival first, all in flight on
/// `connection` at once: an `EXAMINE` and a `UID SORT` per folder, written as one and read back
/// in order (RFC 9051 §5.5; [`Connection::pipeline`]). `criteria` comes from
/// [`crate::search_criteria`]. One entry per folder, in order: a folder that cannot be opened
/// or searched is its own entry, and the others are still answered.
///
/// The connection ends with the last folder open, as its own `EXAMINE` left it.
pub(crate) async fn sort_each<S>(
    connection: &mut Connection<S>,
    folders: &[MailboxId],
    criteria: &str,
) -> ImapResult<Vec<ProviderResult<FoundMail>>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut commands = Vec::with_capacity(folders.len() * 2);
    for folder in folders {
        commands.push(format!(
            "EXAMINE {}",
            connection.quoted_name(folder.as_str())
        ));
        commands.push(format!(
            "UID SORT RETURN (ALL) (REVERSE ARRIVAL) UTF-8 {criteria}"
        ));
    }
    // The first `EXAMINE` deselects whatever was open (RFC 9051 §6.3.2), and a refused one
    // leaves nothing open.
    connection.selected = None;
    let mut answers = connection.pipeline(&commands).await?.into_iter();
    let mut found = Vec::with_capacity(folders.len());
    // What the server has open is what its last `EXAMINE` left: each one deselects first
    // (RFC 9051 §6.3.2), so a refused or unreadable last one leaves nothing open.
    let mut open = None;
    for folder in folders {
        let (Some(opened), Some(sorted)) = (answers.next(), answers.next()) else {
            return Err(ImapError::protocol("a pipelined command went unanswered"));
        };
        let (entry, data) = read_one(opened, sorted);
        found.push(entry);
        open = data.map(|data| (folder, data));
    }
    if let Some((folder, data)) = open {
        connection.note_examined(folder.as_str(), &data);
    }
    Ok(found)
}

/// One folder's `EXAMINE` and `UID SORT` answers as its entry, and what its `EXAMINE` opened.
fn read_one(
    opened: ImapResult<Response>,
    sorted: ImapResult<Response>,
) -> (ProviderResult<FoundMail>, Option<SelectData>) {
    // A `UID SORT` after a refused `EXAMINE` is refused too, for there is no folder: the
    // `EXAMINE`'s answer is the one that says why.
    let data = match opened.and_then(|response| parse_select(&response.into_all_lines())) {
        Ok(data) => data,
        Err(err) => return (Err(err.into()), None),
    };
    let entry = sorted.map_err(ProviderError::from).map(|sorted| FoundMail {
        validity: data.uid_validity,
        uids: parse_sorted(sorted.untagged()),
    });
    (entry, Some(data))
}

/// The `INTERNALDATE` of each of `uids` the folder still holds.
pub(crate) async fn arrivals<S>(
    connection: &mut Connection<S>,
    uids: &[u32],
) -> ImapResult<Vec<(u32, UtcDateTime)>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut out = Vec::with_capacity(uids.len());
    let size = connection.negotiated.within_message_limit(DATE_BATCH);
    for set in batches(uids, size) {
        for row in connection.uid_fetch(&set, "UID INTERNALDATE").await? {
            if let Some(at) = row.internal_date.as_deref().and_then(parse_internaldate) {
                out.push((row.uid, at));
            }
        }
    }
    Ok(out)
}

/// The metadata of `uids` at `detail`, attachment flags settled, in the order `uids` lists them.
pub(crate) async fn messages<S>(
    connection: &mut Connection<S>,
    folder: &MailboxId,
    validity: u32,
    uids: &[u32],
    detail: MessageDetail,
) -> ImapResult<Vec<Message>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let size = connection.negotiated.within_message_limit(FETCH_BATCH);
    let mut rows = Vec::with_capacity(uids.len());
    for set in batches(uids, size) {
        rows.extend(connection.uid_fetch_metadata(&set, detail).await?);
    }
    // A flag change from another session comes as a row of its own, for any message.
    rows.retain(FetchRow::is_message);
    let place = |uid: u32| uids.iter().position(|known| *known == uid);
    rows.sort_by_key(|row| place(row.uid));
    Ok(rows
        .iter()
        .map(|row| message_from_fetch(row, folder, validity))
        .collect())
}

/// `uids` as `UID` sets of at most `size` UIDs each (`0` for one set), in the order given.
fn batches(uids: &[u32], size: usize) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let unique: Vec<u32> = uids
        .iter()
        .copied()
        .filter(|uid| seen.insert(*uid))
        .collect();
    let size = if size == 0 { unique.len().max(1) } else { size };
    unique
        .chunks(size)
        .map(|chunk| {
            let mut chunk = chunk.to_vec();
            chunk.sort_unstable();
            uid_set_spec(&chunk)
        })
        .collect()
}
