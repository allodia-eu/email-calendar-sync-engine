//! A live account of one test's own, what the server itself says it holds, and a reader's copy of
//! it kept from a feed's items.
//!
//! The server is asked through the harness's hand-written probe, which shares no code with the
//! adapter.

use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    ids::{MailboxId, ProviderKey},
    sync::{MailboxWindows, SyncState, SyncWindow},
};
use engine_provider::{
    Account, Checkpoint, Collected, FeedChanges, FeedItem, FeedScope, FeedTuning, Finished,
    PassFailure, PassOutcome,
};
use provider_jmap::{Credentials, JmapAccount, JmapConfig, JmapProvider};
use serde_json::{Value, json};
use stalwart_harness::{Harness, OwnAccount};

/// A message's keywords and the mailboxes that hold it.
type State = (BTreeSet<String>, BTreeSet<String>);
/// Every message of an account, by id.
pub(crate) type Mail = BTreeMap<String, State>;

/// Three changes a page, so a walk has several.
pub(crate) const PAGED: FeedTuning = FeedTuning {
    fetch_batch: 3,
    chunk_size: 0,
};

pub(crate) struct OwnMailbox {
    account: OwnAccount,
    /// `host:port` of the server.
    pub(crate) upstream: String,
    /// Mailbox ids by role, and by name for the one without: `Filed`.
    mailboxes: BTreeMap<String, String>,
}

impl OwnMailbox {
    /// A new account named for `test`, or `None` with no harness to make it on.
    pub(crate) fn new(test: &str) -> Option<Self> {
        let Some(harness) = Harness::from_env() else {
            eprintln!("skipping {test}: STALWART_HTTP_ADDR unset");
            return None;
        };
        harness
            .wait_until_ready(Duration::from_secs(30))
            .expect("harness ready");
        let run = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let account = harness.own_account(&format!("{test}{run}")).unwrap();
        let mut own = Self {
            account,
            upstream: harness.http_addr,
            mailboxes: BTreeMap::new(),
        };
        own.ok(
            "Mailbox/set",
            json!({ "create": { "f": { "name": "Filed" } } }),
        );
        let listed = own.ok("Mailbox/get", json!({ "ids": null }));
        for mailbox in listed["list"].as_array().unwrap() {
            let name = mailbox["role"].as_str().or(mailbox["name"].as_str());
            let id = mailbox["id"].as_str().unwrap();
            own.mailboxes
                .insert(name.unwrap().to_owned(), id.to_owned());
        }
        Some(own)
    }

    /// The adapter on this account, over a connection of its own.
    pub(crate) async fn jmap(&self) -> JmapAccount {
        self.jmap_at(&format!("http://{}", self.upstream)).await
    }

    /// The adapter on this account as `base` serves it.
    pub(crate) async fn jmap_at(&self, base: &str) -> JmapAccount {
        JmapAccount::new(self.provider_at(base).await, "live".try_into().unwrap())
    }

    pub(crate) async fn provider_at(&self, base: &str) -> JmapProvider {
        let (user, password) = self.account.auth();
        JmapProvider::connect(JmapConfig::new(
            base,
            Credentials::basic(user, password),
            engine_http::test_server::user_agent(),
        ))
        .await
        .expect("connect")
    }

    /// What signs in to this account.
    pub(crate) fn auth(&self) -> (&str, &str) {
        self.account.auth()
    }

    /// The server's answer to one call, a method error included.
    pub(crate) fn call(&self, method: &str, arguments: Value) -> (String, Value) {
        self.account.call(method, arguments).unwrap()
    }

    fn ok(&self, method: &str, arguments: Value) -> Value {
        let (name, answer) = self.call(method, arguments);
        assert_eq!(name, method, "{answer}");
        answer
    }

    pub(crate) fn mailbox(&self, name: &str) -> MailboxId {
        self.mailboxes[name].as_str().try_into().unwrap()
    }

    pub(crate) fn state(&self) -> String {
        let got = self.ok("Email/get", json!({ "ids": [] }));
        got["state"].as_str().unwrap().to_owned()
    }

    /// Files a message received at `received` in `mailbox`; nothing is sent.
    pub(crate) fn plant(&self, mailbox: &str, subject: &str, received: &str) -> ProviderKey {
        self.plant_reply(mailbox, subject, received, subject, None)
    }

    /// [`plant`](Self::plant), with the message ids that make a conversation.
    pub(crate) fn plant_reply(
        &self,
        mailbox: &str,
        subject: &str,
        received: &str,
        id: &str,
        parent: Option<&str>,
    ) -> ProviderKey {
        let header = |id: &str| format!("{}@test.local", id.replace(' ', "-"));
        let parent = parent.map(|parent| [header(parent)]);
        let set = self.ok(
            "Email/set",
            json!({ "create": { "m": {
                "mailboxIds": { &self.mailboxes[mailbox]: true },
                "subject": subject,
                "receivedAt": received,
                "messageId": [header(id)],
                "inReplyTo": parent,
                "references": parent,
                "from": [{ "email": "sender@test.local" }],
                "to": [{ "email": "reader@test.local" }],
                "bodyValues": { "b": { "value": subject } },
                "textBody": [{ "partId": "b", "type": "text/plain" }],
            } } }),
        );
        let id = set["created"]["m"]["id"].as_str();
        ProviderKey::new(id.unwrap_or_else(|| panic!("not created: {set}"))).unwrap()
    }

    /// Another client's change of one message.
    pub(crate) fn update(&self, key: &ProviderKey, patch: &Value) {
        let set = self.ok("Email/set", json!({ "update": { key.as_str(): patch } }));
        assert!(
            set["updated"].get(key.as_str()).is_some(),
            "not updated: {set}"
        );
    }

    pub(crate) fn destroy(&self, key: &ProviderKey) {
        let set = self.ok("Email/set", json!({ "destroy": [key.as_str()] }));
        assert_eq!(set["destroyed"][0], key.as_str(), "not destroyed: {set}");
    }

    /// Everything the server holds.
    pub(crate) fn mail(&self) -> Mail {
        let got = self.ok(
            "Email/get",
            json!({ "ids": null, "properties": ["keywords", "mailboxIds"] }),
        );
        let keys = |value: &Value| value.as_object().unwrap().keys().cloned().collect();
        let list = got["list"].as_array().unwrap().iter();
        list.map(|email| {
            let id = email["id"].as_str().unwrap().to_owned();
            (id, (keys(&email["keywords"]), keys(&email["mailboxIds"])))
        })
        .collect()
    }
}

pub(crate) fn scope(account: &dyn Account) -> FeedScope {
    account.mail_feed().unwrap().scopes().remove(0)
}

pub(crate) fn at(account: &dyn Account, state: &str) -> Checkpoint {
    Checkpoint::new(scope(account), SyncState::new(state))
}

/// The items of a pass from `from`, to its end or to its `stop`th checkpoint. `between` runs
/// after each checkpoint, before the next page is asked for.
pub(crate) async fn walk(
    account: &dyn Account,
    from: Option<&Checkpoint>,
    stop: usize,
    mut between: impl FnMut(usize),
) -> Result<Vec<FeedItem>, PassFailure> {
    let scope = scope(account);
    let window = MailboxWindows::new(SyncWindow::full());
    let feed = account.mail_feed().unwrap();
    let mut pass = feed.pass(&scope, from, window, PAGED);
    let (mut items, mut checkpoints) = (Vec::new(), 0);
    loop {
        let item = pass.next().await?;
        checkpoints += usize::from(matches!(item, FeedItem::Checkpoint(_)));
        let ended = matches!(item, FeedItem::End(_));
        let stopped = matches!(item, FeedItem::Checkpoint(_)) && checkpoints == stop;
        if matches!(item, FeedItem::Checkpoint(_)) {
            between(checkpoints);
        }
        items.push(item);
        if ended || stopped {
            return Ok(items);
        }
    }
}

/// A pass from `from` to its end.
pub(crate) async fn pass(account: &dyn Account, from: Option<&Checkpoint>) -> Vec<FeedItem> {
    walk(account, from, usize::MAX, |_| ()).await.unwrap()
}

/// A pass from `from` that a host decides by.
pub(crate) async fn finished(account: &dyn Account, from: Option<&Checkpoint>) -> Finished {
    let window = MailboxWindows::new(SyncWindow::full());
    let feed = account.mail_feed().unwrap();
    let read = Collected::read(feed, &scope(account), from, window, PAGED).await;
    match read.unwrap() {
        Collected::Finished(finished) => finished,
        Collected::Unfinished(part) => panic!("unfinished: {:?}", part.why()),
    }
}

pub(crate) fn end(items: &[FeedItem]) -> &PassOutcome {
    match items.last() {
        Some(FeedItem::End(outcome)) => outcome,
        other => panic!("no outcome: {other:?}"),
    }
}

pub(crate) fn checkpoints(items: &[FeedItem]) -> Vec<&Checkpoint> {
    let checkpoints = items.iter().filter_map(|item| match item {
        FeedItem::Checkpoint(at) => Some(at),
        _ => None,
    });
    checkpoints.collect()
}

pub(crate) fn changes(items: &[FeedItem]) -> impl Iterator<Item = &FeedChanges> {
    items.iter().filter_map(|item| match item {
        FeedItem::Changes(_, changes) => Some(changes),
        _ => None,
    })
}

/// Writes a pass's changes into a reader's copy.
pub(crate) fn read_into(copy: &mut Mail, items: &[FeedItem]) {
    for changes in changes(items) {
        for message in &changes.changed {
            let keywords = message.keywords.iter().map(|k| k.as_str().to_owned());
            let filed = message.mailboxes.iter().map(|m| m.as_str().to_owned());
            let state = (keywords.collect(), filed.collect());
            copy.insert(message.id.key().as_str().to_owned(), state);
        }
        for patch in &changes.patched {
            let keywords = patch.state.keywords.iter().map(|k| k.as_str().to_owned());
            let filed = patch.state.mailboxes.as_ref().expect("JMAP files in place");
            let filed = filed.iter().map(|m| m.as_str().to_owned());
            let state = (keywords.collect(), filed.collect());
            copy.insert(patch.key.as_str().to_owned(), state);
        }
        for key in &changes.removed {
            copy.remove(key.as_str());
        }
    }
}
