//! The read and search surface on `Engine`: per-account search, the mailbox and message lists, and
//! the windowed and thread-oriented message reads. The calendar lists are in `calendar_reads`.

use std::collections::{HashMap, HashSet, hash_map::Entry};

use engine_core::{
    ids::{AccountId, ProviderKey, ThreadId},
    mail::{Mailbox, Message, StoredContent, StoredState, ThreadRef},
    membership::Memberships,
    sync::{ObjectKind, SearchDomain, SyncScope},
};
use engine_search::{CalendarQuery, MailQuery, SearchResults};
use engine_store::{MailListRow, MailSelector, MessageBodyStore, SchemaStatus, StoreRead};
use serde_json::Value;

use super::decode_error;
use crate::{ApiError, Engine};

impl Engine {
    /// Searches one account's mail with the textual DSL (`from:a subject:"q report"
    /// before:2026-01-01`), returning ranked object keys and the answer's coverage.
    /// Runs over the account's mail scopes, enumerated from the store rather than
    /// hard-coded, so the facade stays provider-agnostic.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Query`] if `query` is malformed, or [`ApiError::Store`]
    /// on a backend failure.
    pub async fn search_mail(
        &self,
        account: &AccountId,
        query: &str,
        limit: usize,
    ) -> Result<SearchResults, ApiError> {
        let query = MailQuery::parse(query)?;
        let scopes = self.scopes_in(account, SearchDomain::Mail).await?;
        Ok(self.store.search_mail(&scopes, &query, limit).await?)
    }

    /// Searches one account's calendar events with the textual DSL (`calendar:work
    /// attendee:a@x after:2026-06-01`); `before:`/`after:` match the materialized
    /// occurrences, not just the master event (`calendar-semantics.md`).
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Query`] if `query` is malformed, or [`ApiError::Store`]
    /// on a backend failure.
    pub async fn search_calendar(
        &self,
        account: &AccountId,
        query: &str,
        limit: usize,
    ) -> Result<SearchResults, ApiError> {
        let query = CalendarQuery::parse(query)?;
        let scopes = self.scopes_in(account, SearchDomain::Calendar).await?;
        Ok(self.store.search_calendar(&scopes, &query, limit).await?)
    }

    /// Where the store's schema stands: the version its data is at, the version this build
    /// expects, and what opening it upgraded from, if anything.
    ///
    /// For a host's startup log and its diagnostic report. "Which schema is this user on, and did
    /// this launch upgrade it" is the first question a store-shaped support request turns into,
    /// and the version it migrated *from* exists only in the moment it opened — so a host that
    /// wants it has to read it, not reconstruct it later.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn schema_status(&self) -> Result<SchemaStatus, ApiError> {
        Ok(self.store.schema_status().await?)
    }

    /// Lists one account's mailboxes (folders/labels) — the synced mail collections
    /// across the account's mailbox scopes — for the host's folder sidebar.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mailboxes(&self, account: &AccountId) -> Result<Vec<Mailbox>, ApiError> {
        let mut mailboxes = Vec::new();
        for payload in self.objects_of(account, ObjectKind::Mailbox).await? {
            mailboxes.push(serde_json::from_value(payload).map_err(|err| decode_error(&err))?);
        }
        Ok(mailboxes)
    }

    /// Lists one account's messages — the synced mail objects (envelope metadata;
    /// bodies are fetched on demand) across the account's mail scopes. For the message
    /// list; pair with [`Engine::search_mail`] for filtered or ranked views.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn messages(&self, account: &AccountId) -> Result<Vec<Message>, ApiError> {
        let mut content = Vec::new();
        for payload in self.objects_of(account, ObjectKind::Message).await? {
            content.push(serde_json::from_value(payload).map_err(|err| decode_error(&err))?);
        }
        self.compose(account, content).await
    }

    /// Joins stored payloads with their rows into whole messages.
    ///
    /// The stored payload is the message's **immutable half**
    /// ([`MailContent`](engine_core::mail::MailContent)) and carries none of its
    /// [`MailState`](engine_core::mail::MailState): not its keywords, not its filing, not a
    /// derived thread, not the revision tokens that bump when that state moves. All of those
    /// change without the message's bytes changing, so their home is the `message` row and the
    /// membership junction.
    ///
    /// **Every path that turns stored mail back into a `Message` goes through here**, and it is
    /// the type system that says so: a payload decodes into
    /// [`StoredContent`](engine_core::mail::StoredContent), and the only way to get a `Message`
    /// out of one is [`Message::from_parts`], which demands the state alongside it.
    ///
    /// A payload with **no row is dropped**. The `message` row is the store's record of what it
    /// holds; a payload without one is mid-tombstone, and the alternative — returning content
    /// with empty filing and no keywords — is a message that claims to be in no folder and
    /// unread, which is worse than not returning it.
    ///
    /// One key is composed **once**, even when two of the account's mail scopes hold it. That is
    /// a real state, not a corrupt one: a Microsoft Graph move keeps the message's immutable id
    /// (live-verified), and the adapter is folder-bound, so between the destination folder's sync
    /// and the source folder's the same key is stored under both scopes. It is one message, so
    /// returning it twice would put one message in the list twice. The row kept is the one with
    /// the later `last_modified` — the move bumped it, so that is the folder the message is
    /// actually in now, rather than whichever scope the read happened to visit last.
    async fn compose(
        &self,
        account: &AccountId,
        content: Vec<StoredContent>,
    ) -> Result<Vec<Message>, ApiError> {
        if content.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<ProviderKey> = content.iter().map(|c| c.id.key().clone()).collect();
        let mut rows: HashMap<ProviderKey, MailListRow> = HashMap::with_capacity(keys.len());
        for row in self
            .store
            .list_mail(
                core::slice::from_ref(account),
                MailSelector::Keys(&keys),
                usize::MAX,
            )
            .await?
        {
            match rows.entry(row.mail.key.clone()) {
                Entry::Occupied(mut held) => {
                    if row.mail.last_modified > held.get().mail.last_modified {
                        held.insert(row);
                    }
                }
                Entry::Vacant(slot) => {
                    slot.insert(row);
                }
            }
        }
        let mut messages = Vec::with_capacity(content.len());
        for content in content {
            // `remove`, not `get`: a later payload for the key is that message in another scope.
            let Some(row) = rows.remove(content.id.key()) else {
                continue;
            };
            let Ok(mailboxes) = Memberships::new(row.mailboxes) else {
                // Every write path files a message in at least one mailbox, so no rows at all
                // is a store inconsistency rather than a message in no folder.
                continue;
            };
            let mut message = Message::from_parts(
                content,
                StoredState {
                    mailboxes,
                    keywords: row.keywords.into_iter().collect(),
                    categories: row.categories.into_iter().collect(),
                    // The row's thread id can only be the engine's own — a provider-assigned one
                    // rides the payload, and `from_parts` prefers it.
                    thread: row.mail.thread_id.map(ThreadRef::derived),
                    revisions: row.mail.revisions,
                    last_modified: row.mail.last_modified,
                    arrived: row.mail.date_utc,
                },
            );
            // The payload carries the provider's guess; the row carries the answer a read of the
            // source settled (`MessageSourceCache::set_mail_has_attachment`), so an opened
            // message and its list row cannot disagree about the paperclip.
            message.has_attachment = row.mail.has_attachment;
            messages.push(message);
        }
        Ok(messages)
    }

    /// The newest `limit` mail rows across `accounts`, newest first — **the read a mailbox list
    /// is built from**.
    ///
    /// It returns the projected [`MailListRow`], not the normalized object: sender, subject, date,
    /// flags, preview and folder membership, straight out of an ordered index. So a list costs the
    /// rows it shows rather than the mail it is drawn from, whether the account holds seven
    /// thousand messages or four hundred thousand. Reading a body or an attachment list still goes
    /// to the object, on demand, for the one message being opened.
    ///
    /// Several accounts in one call is the point: a unified inbox is one ordered answer, not one
    /// answer per account merged by the host. Messages with no known date sort last, entering the
    /// window only if dated ones do not fill it. Pair with [`Engine::mail_on_threads`] to pull a
    /// shown conversation's older members and [`Engine::mail_by_keys`] to resolve a specific
    /// message the window omits. **Not a folder's list** (a quiet folder can be absent from it):
    /// read one folder, or a unified inbox, with [`Engine::mailbox_window`].
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mail_window(
        &self,
        accounts: &[AccountId],
        limit: usize,
    ) -> Result<Vec<MailListRow>, ApiError> {
        Ok(self
            .store
            .list_mail(accounts, MailSelector::Newest, limit)
            .await?)
    }

    /// The newest `limit` messages across `accounts` **missing either half of their cached
    /// content** — the extracted body text, or the raw source its attachments and inline images
    /// are sliced from. This is the work list a host's background body-warming pass feeds through
    /// [`Engine::message_body`] so the synced window becomes readable (and searchable) offline.
    /// Ordered exactly like [`Engine::mail_window`].
    ///
    /// Both halves are tested because
    /// [`drop_message_sources_over`](Engine::drop_message_sources_over) deliberately leaves one
    /// without the other: a message whose source a lowered size cap dropped still has its text,
    /// and on a text-only test would look warm for ever — so raising the cap again would fetch
    /// nothing back.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mail_missing_body(
        &self,
        accounts: &[AccountId],
        limit: usize,
    ) -> Result<Vec<MailListRow>, ApiError> {
        Ok(self.store.mail_missing_body(accounts, limit).await?)
    }

    /// Every mail row on any of `threads` across `accounts` — **all** of each conversation's
    /// members regardless of any date window, so a windowed list can expand one into its full
    /// history (a years-old reply included).
    ///
    /// Resolved through the store's thread index, so the cost is the size of the conversations
    /// asked for and not the size of the mailbox they sit in. A malformed thread id is dropped
    /// rather than raised: it names no conversation, so it can only ever contribute nothing, and
    /// failing the whole read would turn one bad id into an empty list. Empty `threads` returns
    /// nothing without touching the store.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mail_on_threads<'a>(
        &self,
        accounts: &[AccountId],
        threads: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<MailListRow>, ApiError> {
        let threads = thread_ids(threads.into_iter());
        Ok(self
            .store
            .list_mail(accounts, MailSelector::Threads(&threads), usize::MAX)
            .await?)
    }

    /// The mail rows named by provider `keys` within an account — a targeted resolve for actions
    /// and search hits that reference messages a date window may not hold. Keys not found (moved,
    /// tombstoned) are simply absent.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn mail_by_keys(
        &self,
        account: &AccountId,
        keys: &[ProviderKey],
    ) -> Result<Vec<MailListRow>, ApiError> {
        Ok(self
            .store
            .list_mail(
                core::slice::from_ref(account),
                MailSelector::Keys(keys),
                usize::MAX,
            )
            .await?)
    }

    /// The messages named by provider `keys` within an account — a targeted resolve for
    /// actions and search hits that reference specific messages a date window may not hold,
    /// without loading the whole mailbox. Keys not found (moved, tombstoned) are simply absent;
    /// order is unspecified.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Store`] on a backend failure.
    pub async fn messages_by_keys(
        &self,
        account: &AccountId,
        keys: &[ProviderKey],
    ) -> Result<Vec<Message>, ApiError> {
        let mut wanted: HashSet<ProviderKey> = keys.iter().cloned().collect();
        let mut content = Vec::new();
        for scope in self.mail_scopes(account).await? {
            if wanted.is_empty() {
                break;
            }
            // One batched read per scope (not a probe per key and scope). A key is resolved once
            // and then dropped from `wanted`, so a later scope is never asked for it. A key can
            // genuinely be in two scopes — a Graph move keeps the immutable id, so the source
            // and destination folders both hold it until the source's delta reports the removal
            // — but the payload is the message's immutable half and is the same bytes in
            // either, and `compose` picks the live row.
            let asked: Vec<ProviderKey> = wanted.iter().cloned().collect();
            for (key, payload) in self.store.object_payloads(&scope, &asked).await? {
                content.push(serde_json::from_value(payload).map_err(|err| decode_error(&err))?);
                wanted.remove(&key);
            }
        }
        self.compose(account, content).await
    }

    /// The account's `Message`-kind sync scopes (its mail folders/labels), for the windowed and
    /// thread reads — mirrors [`Engine::objects_of`]'s scope filter without materializing any
    /// payloads.
    async fn mail_scopes(&self, account: &AccountId) -> Result<Vec<SyncScope>, ApiError> {
        Ok(self
            .store
            .account_scopes(account.clone())
            .await?
            .into_iter()
            .filter(|scope| scope.object_kind() == Some(ObjectKind::Message))
            .collect())
    }

    /// The normalized payload of every object of `kind` across the account's scopes,
    /// enumerated and filtered by [`SyncScope::object_kind`] — so the facade never
    /// hard-codes or branches on which scopes a provider uses. One batch read per scope
    /// (no per-key round trip).
    pub(super) async fn objects_of(
        &self,
        account: &AccountId,
        kind: ObjectKind,
    ) -> Result<Vec<Value>, ApiError> {
        let mut payloads = Vec::new();
        for scope in self.scopes_of(account, kind).await? {
            payloads.extend(
                self.store
                    .scope_objects(&scope)
                    .await?
                    .into_iter()
                    .map(|(_key, payload)| payload),
            );
        }
        Ok(payloads)
    }

    /// The account's scopes holding objects of `kind`, enumerated and filtered by
    /// [`SyncScope::object_kind`] — so the facade never hard-codes or branches on which
    /// scopes a provider uses (a calendar is one `DavCollection` per CalDAV collection,
    /// but a single JMAP `CalendarEvent` type).
    pub(super) async fn scopes_of(
        &self,
        account: &AccountId,
        kind: ObjectKind,
    ) -> Result<Vec<SyncScope>, ApiError> {
        Ok(self
            .store
            .account_scopes(account.clone())
            .await?
            .into_iter()
            .filter(|scope| scope.object_kind() == Some(kind))
            .collect())
    }
}

/// Parses caller-supplied thread ids, dropping any that are not well-formed.
///
/// Hosts hold these as plain strings — they came out of a list row and go straight back in — so
/// validation belongs here rather than in every caller.
fn thread_ids<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<ThreadId> {
    let mut parsed: Vec<ThreadId> = ids.filter_map(|id| ThreadId::try_from(id).ok()).collect();
    parsed.sort();
    parsed.dedup();
    parsed
}
