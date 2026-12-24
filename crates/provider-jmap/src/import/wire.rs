//! One request of an import, `Blob/upload` then `Email/import` (RFC 9404 §4.1, RFC 8621 §4.8),
//! and what its answer says about each message.
//!
//! A message's creation ids are its position in the batch (`b<n>` for its blob, `m<n>` for its
//! email, `<n>` in ten digits), so an answer is matched to the message whatever order the server
//! lists it in, and the entries, which leave sorted by id as text, leave in the batch's order.
//!
//! What an answer means for a message:
//!
//! - `created` → stored, with the metadata asked for kept: RFC 8621 §4.8 stores the keywords and
//!   `receivedAt` given, and the engine's arrival time has whole seconds, which is what Stalwart
//!   keeps (measured; `.123Z` is stored as `Z`).
//! - `alreadyExists` with its `existingId` → already there, a link rather than a failure.
//! - a refusal of the message itself (`invalidEmail`, `tooLarge`, `tooManyMailboxes`,
//!   `tooManyKeywords`) → `item_unavailable`;
//! - the target's own state → its named reason (`TargetRefusal`): `overQuota` is the account's
//!   storage, `invalidProperties` naming only `mailboxIds` a mailbox that does not exist,
//!   `forbidden` a mailbox the credential may not write. Any other refusal keeps its `SetError`
//!   class.
//! - its blob refused → that refusal, which is the cause even where the server then fails the whole
//!   `Email/import` with `invalidResultReference` (observed on Stalwart). The other messages of
//!   that call were not stored either, and are answered retryable.
//! - named nowhere, or a `serverPartialFail` → `requires_confirmation`: it may be stored.

use engine_core::{
    ids::{BlobId, ProviderKey},
    sync::SyncState,
};
use engine_provider::{
    ProviderError, ProviderResult, TargetRefusal,
    import::{ImportedMessage, MessageImport, not_sent},
};
use serde_json::{Map, Value, json};

use crate::{
    error::{JmapError, set_error_type},
    request::{CallId, Request, capability},
    response::Response,
    session_accounts::JmapAccountId,
};

/// The media type an imported message is uploaded as.
pub(crate) const MESSAGE: &str = "message/rfc822";

/// Where one message's bytes come from.
#[derive(Debug, Clone)]
pub(crate) enum Blob {
    /// From this request's `Blob/upload`.
    Inline,
    /// From an upload to the `uploadUrl`, which stored them under this id.
    Uploaded(BlobId),
}

/// One message of a request.
#[derive(Debug, Clone)]
pub(crate) struct Entry<'a> {
    /// Its position in the batch.
    pub(crate) index: usize,
    pub(crate) message: &'a MessageImport,
    pub(crate) blob: Blob,
}

/// A request ready to send, and the calls whose answers it is read from.
#[derive(Debug)]
pub(crate) struct Built {
    pub(crate) request: Request,
    upload: Option<CallId>,
    pub(crate) import: CallId,
}

/// The digits of a position in a creation id: the most a 32-bit position takes, so every id of a
/// batch is as wide, and as many as [`plan`](super::plan) reserves for one.
///
/// A JSON object is written sorted by its keys as text, where `m10` comes before `m2`. In one
/// width the order is the batch's, so a server that works in the order it is sent stores the
/// batch from its first message on, and a request it carried out in part stored the messages the
/// batch begins with. RFC 8621 §4.8 promises no order, so a host still looks for what landed.
const POSITION_DIGITS: usize = 10;

pub(crate) fn blob_creation(index: usize) -> String {
    format!("b{index:0POSITION_DIGITS$}")
}

pub(crate) fn email_creation(index: usize) -> String {
    format!("m{index:0POSITION_DIGITS$}")
}

/// The `Email/import` entry of `message`, its bytes in the blob `blob_id`.
fn email_entry(message: &MessageImport, blob_id: &str) -> Value {
    let mailboxes: Map<String, Value> = message
        .mailboxes
        .iter()
        .map(|mailbox| (mailbox.as_str().to_owned(), Value::Bool(true)))
        .collect();
    let keywords: Map<String, Value> = message
        .metadata
        .keywords
        .iter()
        .map(|keyword| (keyword.as_str().to_owned(), Value::Bool(true)))
        .collect();
    let mut entry = json!({ "blobId": blob_id, "mailboxIds": mailboxes, "keywords": keywords });
    if let Some(at) = message.metadata.received_at {
        entry["receivedAt"] = json!(at);
    }
    entry
}

/// The bytes `message`'s `Email/import` entry takes on the wire without its blob id, which
/// depends on how the bytes travel (`plan`): its creation id and separators included.
pub(crate) fn entry_bytes(index: usize, message: &MessageImport) -> u64 {
    let entry = serde_json::to_vec(&email_entry(message, "")).map_or(0, |bytes| bytes.len());
    entry as u64 + email_creation(index).len() as u64 + 4
}

/// The `Blob/upload` creations of the entries whose bytes travel inline.
fn inline_blobs(entries: &[Entry<'_>]) -> Map<String, Value> {
    entries
        .iter()
        .filter(|entry| matches!(entry.blob, Blob::Inline))
        .map(|entry| {
            let data = engine_rfc5322::base64_encode(entry.message.raw.as_bytes());
            let blob = json!({ "data": [{ "data:asBase64": data }], "type": MESSAGE });
            (blob_creation(entry.index), blob)
        })
        .collect()
}

/// The request that imports `entries` into `account`; with a `guard`, only while its mail is in
/// that state (`ifInState`, RFC 8621 §4.8).
pub(crate) fn build(
    account: &JmapAccountId,
    entries: &[Entry<'_>],
    guard: Option<&SyncState>,
) -> Built {
    let inline = inline_blobs(entries);
    let mut request = if inline.is_empty() {
        Request::new([capability::CORE, capability::MAIL])
    } else {
        Request::new([capability::CORE, capability::MAIL, capability::BLOB])
    };
    let upload = (!inline.is_empty()).then(|| {
        request.invoke(
            "Blob/upload",
            json!({ "accountId": account, "create": inline }),
        )
    });
    let emails: Map<String, Value> = entries
        .iter()
        .map(|entry| {
            let blob_id = match &entry.blob {
                Blob::Inline => format!("#{}", blob_creation(entry.index)),
                Blob::Uploaded(id) => id.as_str().to_owned(),
            };
            (
                email_creation(entry.index),
                email_entry(entry.message, &blob_id),
            )
        })
        .collect();
    let mut arguments = json!({ "accountId": account, "emails": emails });
    if let Some(guard) = guard {
        arguments["ifInState"] = json!(guard.as_str());
    }
    let import = request.invoke("Email/import", arguments);
    Built {
        request,
        upload,
        import,
    }
}

/// The request that uploads the bytes of `entries` that travel inline, and imports nothing.
pub(crate) fn build_upload(account: &JmapAccountId, entries: &[Entry<'_>]) -> (Request, CallId) {
    let mut request = Request::new([capability::CORE, capability::BLOB]);
    let create = inline_blobs(entries);
    let call = request.invoke(
        "Blob/upload",
        json!({ "accountId": account, "create": create }),
    );
    (request, call)
}

/// The blob the message at `index` was uploaded as, in `upload`, the answer to a
/// [`build_upload`]. Nothing was imported, so a blob the answer says nothing of was not stored as
/// a message.
pub(crate) fn uploaded_blob(
    index: usize,
    upload: &Result<&Value, JmapError>,
) -> ProviderResult<BlobId> {
    let creation = blob_creation(index);
    if let BlobRead::Refused(why) = read_blob(&creation, upload) {
        return Err(why);
    }
    let named = upload.as_ref().ok().and_then(|result| {
        let id = result.pointer(&format!("/created/{creation}/id"))?;
        BlobId::try_from(id.as_str()?).ok()
    });
    named.ok_or_else(|| {
        ProviderError::retryable("not stored: the upload answered nothing for the message")
    })
}

/// What an answer says: each message's answer, and the failure that ends the batch, if the
/// answer carries one.
#[derive(Debug)]
pub(crate) struct Read {
    /// The answer of each entry, in order.
    pub(crate) answers: Vec<ProviderResult<ImportedMessage>>,
    /// A failure the answer met that reaches every message after this request too
    /// ([`ProviderError::ends_batch`]): a throttle of the import, of the upload quota or of one
    /// message.
    pub(crate) ending: Option<ProviderError>,
}

/// What `response` says about each of `entries`, in order.
pub(crate) fn read(built: &Built, response: &Response, entries: &[Entry<'_>]) -> Read {
    let uploads = built.upload.as_ref().map(|call| response.result(call));
    let blobs = entries
        .iter()
        .map(|entry| match (&entry.blob, &uploads) {
            (Blob::Inline, Some(upload)) => read_blob(&blob_creation(entry.index), upload),
            _ => BlobRead::Stored,
        })
        .collect::<Vec<_>>();
    let any_blob_failed = blobs.iter().any(|blob| !matches!(blob, BlobRead::Stored));
    // The upload quota is a throttle on the whole account: it ends the batch.
    let ending = blobs
        .iter()
        .find_map(|blob| match blob {
            BlobRead::Refused(why) if why.ends_batch() => Some(why),
            _ => None,
        })
        .map(super::copy);
    let import = response.result(&built.import);
    // Only a failure of the references themselves says the import stored nothing for them.
    let references_failed = matches!(
        &import,
        Err(JmapError::Method { error_type, .. }) if error_type == "invalidResultReference"
    );
    let answers: Vec<_> = entries
        .iter()
        .zip(blobs)
        .map(|(entry, blob)| {
            let creation = email_creation(entry.index);
            match &import {
                Ok(result) => {
                    if let Some(id) = result
                        .pointer(&format!("/created/{creation}/id"))
                        .and_then(Value::as_str)
                    {
                        return stored(id, entry.message);
                    }
                    if let BlobRead::Refused(why) = blob {
                        return Err(why);
                    }
                    match result.pointer(&format!("/notCreated/{creation}")) {
                        Some(refusal) => import_refusal(&creation, refusal),
                        None => Err(ProviderError::needs_confirmation(
                            "the import answered nothing for the message: it may be stored",
                        )),
                    }
                }
                Err(err) => Err(match (blob, &ending) {
                    (BlobRead::Refused(why), _) => why,
                    (BlobRead::Unsaid, _) if references_failed => ProviderError::retryable(
                        "not stored: the upload answered nothing for the message",
                    ),
                    (_, Some(ending)) if references_failed => not_sent(ending),
                    (_, None) if references_failed && any_blob_failed => ProviderError::retryable(
                        "not stored: another message's upload in the same request was refused",
                    ),
                    _ => method_failure(err, Call::Import),
                }),
            }
        })
        .collect();
    let mut refusals = answers.iter().filter_map(|answer| answer.as_ref().err());
    let ending = ending.or_else(|| refusals.find(|why| why.ends_batch()).map(super::copy));
    Read { answers, ending }
}

/// What the `Blob/upload` answer says of one inline blob.
enum BlobRead {
    /// It is there.
    Stored,
    /// It is not, so neither is its message.
    Refused(ProviderError),
    /// Nothing either way: named in neither map, in a call the answer left out or reported partly
    /// done. The import's own answer decides.
    Unsaid,
}

fn read_blob(creation: &str, upload: &Result<&Value, JmapError>) -> BlobRead {
    match upload {
        Ok(result) if result.pointer(&format!("/created/{creation}")).is_some() => BlobRead::Stored,
        Ok(result) => result
            .pointer(&format!("/notCreated/{creation}"))
            .map_or(BlobRead::Unsaid, |refusal| {
                BlobRead::Refused(blob_refusal(creation, refusal))
            }),
        Err(err) => {
            let failed = method_failure(err, Call::Upload);
            if failed.requires_confirmation() {
                BlobRead::Unsaid
            } else {
                BlobRead::Refused(failed)
            }
        }
    }
}

/// The answer for a message stored under `id`, keeping what it asked for.
fn stored(id: &str, message: &MessageImport) -> ProviderResult<ImportedMessage> {
    let key = ProviderKey::new(id)
        .map_err(|_| ProviderError::needs_confirmation("the import named an unusable id"))?;
    Ok(ImportedMessage::created(Some(key)).with_kept(message.metadata.clone()))
}

/// What a refused `Email/import` entry means.
fn import_refusal(creation: &str, refusal: &Value) -> ProviderResult<ImportedMessage> {
    let cause = crate::error_cause::set_error_cause(refusal);
    refused_import(creation, refusal).map_err(|error| error.with_cause(cause))
}

fn refused_import(creation: &str, refusal: &Value) -> ProviderResult<ImportedMessage> {
    match set_error_type(refusal) {
        // The server says the message is there; without its id the answer is to find it, not
        // to send it again (RFC 8621 §4.8 requires the id).
        "alreadyExists" => refusal
            .get("existingId")
            .and_then(Value::as_str)
            .and_then(|id| ProviderKey::new(id).ok())
            .map(ImportedMessage::existing)
            .ok_or_else(|| {
                ProviderError::needs_confirmation(
                    "the target holds the message and named no id for it",
                )
            }),
        kind @ ("invalidEmail" | "tooLarge" | "tooManyMailboxes" | "tooManyKeywords") => Err(
            ProviderError::item_unavailable(format!("the target refused the message ({kind})")),
        ),
        "blobNotFound" => Err(blob_gone()),
        // How RFC 8621 §4.8 has a blob id refused that names no blob the user can read.
        "invalidProperties" if names_only(refusal, "blobId") => Err(blob_gone()),
        // The target's own state (`providers.md`, "Import"), which waiting does not change.
        "overQuota" => Err(ProviderError::refused_by_target(TargetRefusal::StorageFull)),
        "invalidProperties" if names_only(refusal, "mailboxIds") => Err(
            ProviderError::refused_by_target(TargetRefusal::NoSuchContainer),
        ),
        "forbidden" => Err(ProviderError::refused_by_target(
            TargetRefusal::ReadOnlyContainer,
        )),
        _ => Err(JmapError::refused_create(creation, refusal).into()),
    }
}

/// The upload is no longer to be had, which a new one cures.
fn blob_gone() -> ProviderError {
    ProviderError::retryable("not stored: the target no longer holds the uploaded message")
}

/// What a refused inline blob means for its message.
fn blob_refusal(creation: &str, refusal: &Value) -> ProviderError {
    let cause = crate::error_cause::set_error_cause(refusal);
    refused_blob(creation, refusal).with_cause(cause)
}

fn refused_blob(creation: &str, refusal: &Value) -> ProviderError {
    match set_error_type(refusal) {
        "tooLarge" => ProviderError::item_unavailable("the target refused the message (tooLarge)"),
        // The upload quota: the same wall as a `429` from the upload URL, measured on Stalwart.
        "overQuota" => {
            ProviderError::rate_limited("not stored: the target's upload quota is spent", None)
        }
        _ => JmapError::refused_create(creation, refusal).into(),
    }
}

/// Which call of the request a method error answered.
#[derive(Clone, Copy)]
enum Call {
    Upload,
    Import,
}

/// Whether a `SetError` names `property` and nothing else.
fn names_only(refusal: &Value, property: &str) -> bool {
    refusal
        .get("properties")
        .and_then(Value::as_array)
        .is_some_and(|names| {
            !names.is_empty() && names.iter().all(|name| name.as_str() == Some(property))
        })
}

/// A method error answering a whole call, as the failure of one of its messages: never stored,
/// except a `serverPartialFail`, after which it may be (RFC 8620 §3.6.2). An `overQuota` from
/// `Email/import` is the account's storage, its state; from `Blob/upload` it is the upload
/// quota, a throttle.
fn method_failure(err: &JmapError, call: Call) -> ProviderError {
    match err {
        JmapError::Method { error_type, .. } if error_type == "overQuota" => match call {
            Call::Upload => ProviderError::rate_limited(
                "not stored: the target's upload quota is spent (overQuota)",
                None,
            )
            .with_cause(err.cause()),
            Call::Import => {
                ProviderError::refused_by_target(TargetRefusal::StorageFull).with_cause(err.cause())
            }
        },
        JmapError::Method {
            call_id,
            error_type,
        } => JmapError::Method {
            call_id: call_id.clone(),
            error_type: error_type.clone(),
        }
        .after_import()
        .into(),
        // A call the answer left out: it may have run.
        _ => ProviderError::needs_confirmation(
            "the answer left the import out: the message may be stored",
        ),
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
