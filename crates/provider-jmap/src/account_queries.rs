//! A mailbox's list, one row per message or per conversation (RFC 8621 §4.4, §4.5 and §3).
//!
//! One page is one request: the query, the messages it names, the mailboxes and, for
//! conversations, their threads, joined by back-references. The other messages of those
//! conversations take further reads.

use std::collections::HashMap;

use async_trait::async_trait;
use engine_core::{
    ids::{MailboxId, ProviderKey, ThreadId},
    mail::{Mailbox, MailboxRole, Message},
    sync::SyncUpdate,
};
use engine_provider::{
    Account, ListFolder, ListFrom, ListPage, ListState, ListThread, MailList, MailQueries,
    Provider, ProviderResult,
};
use serde_json::{Map, Value, json};

use crate::{
    JmapAccount,
    error::JmapError,
    fetch::{MemberFetch, get_ids},
    json::{opt_str, req_str, wrap_id},
    readable::{read, readable_message},
    request::{CallId, Request, ResultRef, capability, with_back_reference},
    response::Response,
    sync_ops::{keys, objects},
};

/// The most messages one page reads beyond its rows, shared evenly among its conversations.
const MAX_MEMBERS: usize = 5_000;

/// What a row shows.
const ROW: &[&str] = &[
    "id",
    "threadId",
    "mailboxIds",
    "keywords",
    "from",
    "subject",
    "preview",
    "receivedAt",
    "hasAttachment",
];

/// What a row counts of the conversation behind it, and what that shows of each message.
const MEMBER: &[&str] = &[
    "id",
    "threadId",
    "mailboxIds",
    "keywords",
    "from",
    "preview",
    "receivedAt",
    "hasAttachment",
];

#[async_trait]
impl MailQueries for JmapAccount {
    async fn page(&self, list: &MailList, from: &ListFrom, limit: u32) -> ProviderResult<ListPage> {
        let account = self.provider.mail_account()?;
        let executor = self.provider.executor.as_ref();
        // The rows are read by back-reference in the same request, so a page is no longer than
        // one `Email/get`.
        let most = executor.session().limits().max_objects_in_get.max(1);
        let rows_asked = usize::try_from(limit).unwrap_or(most).min(most);

        let mut request = Request::new([capability::CORE, capability::MAIL]);
        let mut arguments = json!({
            "accountId": account,
            "filter": { "inMailbox": list.mailbox.as_str() },
            "sort": [{ "property": "receivedAt", "isAscending": false }],
            "collapseThreads": list.collapse_threads,
            "limit": rows_asked,
            "calculateTotal": true,
        });
        match from {
            ListFrom::Position(position) => arguments["position"] = json!(position),
            ListFrom::After(key) => {
                arguments["anchor"] = json!(key.as_str());
                arguments["anchorOffset"] = json!(1);
            }
        }
        let query = request.invoke("Email/query", arguments);
        let arguments = Map::from_iter([
            ("accountId".to_owned(), json!(account)),
            ("properties".to_owned(), json!(ROW)),
        ]);
        let ids = ResultRef::new(&query, "Email/query", "/ids");
        let rows = request.invoke("Email/get", with_back_reference(arguments, "ids", &ids));
        let folders = request.invoke(
            "Mailbox/get",
            json!({ "accountId": account, "ids": null, "properties": ["id", "role"] }),
        );
        let threads = list.collapse_threads.then(|| {
            let arguments = Map::from_iter([("accountId".to_owned(), json!(account))]);
            let ids = ResultRef::new(&rows, "Email/get", "/list/*/threadId");
            request.invoke("Thread/get", with_back_reference(arguments, "ids", &ids))
        });
        let response = executor.execute(&request).await?;

        let listed = match response.result(&query) {
            // The row to start after is not in the list (RFC 8620 §5.5).
            Err(JmapError::Method { error_type, .. })
                if error_type == "anchorNotFound" && matches!(from, ListFrom::After(_)) =>
            {
                let top = self.page(list, &ListFrom::Position(0), limit).await?;
                return Ok(ListPage {
                    from_top: true,
                    ..top
                });
            }
            listed => listed?,
        };
        let mut unreadable = Vec::new();
        let rows = objects(response.result(&rows)?, readable_message)?;
        let messages = in_order(&keys(listed, "ids")?, read(rows, &mut unreadable));
        let threads = match threads {
            Some(call) => {
                let found = objects(response.result(&call)?, thread_from_json)?;
                self.conversations(&account, &messages, found, &mut unreadable)
                    .await?
            }
            None => Vec::new(),
        };
        let number = |field: &str| {
            let number = listed.get(field).and_then(Value::as_u64)?;
            u32::try_from(number).ok()
        };
        Ok(ListPage {
            messages,
            position: number("position").unwrap_or_default(),
            from_top: false,
            total: number("total"),
            state: opt_str(listed, "queryState").map(ListState::new),
            threads,
            folders: self.folders(&response, &folders).await?,
            unreadable,
        })
    }
}

impl JmapAccount {
    /// The mailboxes `call` answered. An account with more than one `/get` carries refuses to
    /// list them so, and has them read by the pages of a sync: that many requests more for every
    /// page of the list, since nothing here says when a kept answer would be out of date.
    async fn folders(&self, response: &Response, call: &CallId) -> ProviderResult<Vec<ListFolder>> {
        match response.result(call) {
            Err(JmapError::Method { error_type, .. }) if error_type == "requestTooLarge" => {
                let account = &self.info().account;
                let sync = self.provider.sync_mailboxes(account, None).await?;
                let (SyncUpdate::Snapshot { objects, .. }
                | SyncUpdate::Delta {
                    changed: objects, ..
                }) = sync.update;
                let folder = |mailbox: Mailbox| ListFolder {
                    id: mailbox.id,
                    role: mailbox.role,
                };
                Ok(objects.into_iter().map(folder).collect())
            }
            result => Ok(objects(result?, folder_from_json)?),
        }
    }

    /// The conversation behind each of `rows`, in their order: the rows as read, the other
    /// messages read now, those that cannot be read named in `unreadable`. A conversation past its
    /// share of [`MAX_MEMBERS`] reads its newest.
    async fn conversations(
        &self,
        account: &str,
        rows: &[Message],
        threads: Vec<Thread>,
        unreadable: &mut Vec<ProviderKey>,
    ) -> ProviderResult<Vec<ListThread>> {
        let mut held: HashMap<ProviderKey, Message> = rows
            .iter()
            .map(|row| (row.id.key().clone(), row.clone()))
            .collect();
        let share = MAX_MEMBERS / threads.len().max(1);
        let wanted: Vec<ProviderKey> = threads
            .iter()
            .flat_map(|thread| &thread.messages[thread.messages.len().saturating_sub(share)..])
            .filter(|id| !held.contains_key(id) && !unreadable.contains(id))
            .cloned()
            .collect();
        let executor = self.provider.executor.as_ref();
        let fetch = MemberFetch {
            executor,
            account,
            using: &[capability::CORE, capability::MAIL],
            type_name: "Email",
            properties: Some(MEMBER),
        };
        let most = executor.session().limits().max_objects_in_get.max(1);
        for ids in wanted.chunks(most) {
            let members = get_ids(&fetch, ids, readable_message).await?;
            for member in read(members, unreadable) {
                held.insert(member.id.key().clone(), member);
            }
        }
        let mut threads: HashMap<ThreadId, Vec<ProviderKey>> = threads
            .into_iter()
            .map(|thread| (thread.id, thread.messages))
            .collect();
        let behind = |row: &Message| {
            let (id, messages) = threads.remove_entry(row.thread_id()?)?;
            Some(ListThread {
                id,
                size: messages.len(),
                members: messages.iter().filter_map(|id| held.remove(id)).collect(),
            })
        };
        Ok(rows.iter().filter_map(behind).collect())
    }
}

/// `messages` in the order `ids` lists them: a `/get` answers in any order.
fn in_order(ids: &[ProviderKey], messages: Vec<Message>) -> Vec<Message> {
    let mut read: HashMap<ProviderKey, Message> = messages
        .into_iter()
        .map(|message| (message.id.key().clone(), message))
        .collect();
    ids.iter().filter_map(|id| read.remove(id)).collect()
}

/// A `Thread`: its id and its messages, oldest first (RFC 8621 §3).
struct Thread {
    id: ThreadId,
    messages: Vec<ProviderKey>,
}

fn thread_from_json(value: &Value) -> Result<Thread, JmapError> {
    Ok(Thread {
        id: wrap_id(ThreadId::try_from(req_str(value, "id")?), "thread id")?,
        messages: keys(value, "emailIds")?,
    })
}

fn folder_from_json(value: &Value) -> Result<ListFolder, JmapError> {
    Ok(ListFolder {
        id: wrap_id(MailboxId::try_from(req_str(value, "id")?), "mailbox id")?,
        role: opt_str(value, "role").map(MailboxRole::from_jmap_role),
    })
}

#[cfg(test)]
#[path = "account_queries_tests.rs"]
mod tests;
