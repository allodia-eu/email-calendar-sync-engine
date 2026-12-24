//! The folder a live feed test works in: made for it on every configured server and for every kind
//! of session, changed by another client, and read back by that client to compare with.

#![allow(dead_code, unreachable_pub)]

use core::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, resume_unwind},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Keyword, SystemKeyword},
    sync::{MailboxWindows, SyncWindow},
};
use engine_provider::{Checkpoint, FeedItem, FeedTuning, MailFeed, PassOutcome};
use futures_util::FutureExt;

use super::{
    imap_live::{DOVECOT_REV1, DOVECOT_REV2, LiveProvider, STALWART, Server, connect_account_at},
    imap_proxy::{Hides, Proxy, Raw},
};

pub const SERVERS: [Server; 3] = [
    Server {
        account: "carol@test.local",
        password: "harness-carol-pw",
        ..STALWART
    },
    DOVECOT_REV1,
    DOVECOT_REV2,
];

pub const SESSIONS: [Hides; 3] = [Hides::Nothing, Hides::Qresync, Hides::ModSequences];

/// Two messages a group, so a folder of four is read in two parts.
pub const TUNING: FeedTuning = FeedTuning {
    fetch_batch: 2,
    chunk_size: 0,
};

/// A folder's messages by key: whether each is flagged.
pub type Mail = BTreeMap<String, bool>;

pub fn account() -> AccountId {
    AccountId::try_from("live-feed").unwrap()
}

/// A folder of the test's own on one server, and another client that works in it.
pub struct Site {
    /// The server, and the session under test, for a failure's message.
    pub label: String,
    pub folder: String,
    pub other: Raw,
    pub proxy: Proxy,
    pub provider: Arc<LiveProvider>,
    pub hides: Hides,
}

impl Site {
    pub async fn append(&mut self, subject: &str, day: &str) {
        let mail = format!(
            "From: Sender <sender@test.local>\r\nTo: Receiver <receiver@test.local>\r\n\
             Subject: {subject}\r\n\r\nPlanted.\r\n"
        );
        let folder = &self.folder;
        let command = format!(
            "APPEND \"{folder}\" \"{day} 10:00:00 +0000\" {{{}+}}\r\n{mail}",
            mail.len()
        );
        self.other.say(&command).await;
    }

    pub async fn plant(&mut self, count: usize) {
        for n in 1..=count {
            self.append(&format!("base {n}"), "02-Mar-2026").await;
        }
    }

    /// The folder as the other client reads it: each UID and whether it is flagged.
    pub async fn uids(&mut self) -> Vec<(u32, bool)> {
        self.other.say(&format!("SELECT \"{}\"", self.folder)).await;
        let rows = self.other.say("UID FETCH 1:* (FLAGS)").await;
        rows.lines()
            .filter(|line| line.contains("FETCH ("))
            .map(|line| {
                let uid = line.split("UID ").nth(1).expect("a UID");
                let digits = uid.split(|c: char| !c.is_ascii_digit()).next().unwrap();
                (digits.parse().unwrap(), line.contains("\\Flagged"))
            })
            .collect()
    }

    pub async fn uid(&mut self, nth: usize) -> u32 {
        self.uids().await[nth - 1].0
    }

    /// What the server holds, keyed as the adapter keys it.
    pub async fn held(&mut self) -> Mail {
        let opened = self.other.say(&format!("SELECT \"{}\"", self.folder)).await;
        let validity = opened.split("UIDVALIDITY ").nth(1).expect("a UIDVALIDITY");
        let validity = validity.split(']').next().unwrap().to_owned();
        let folder = self.folder.clone();
        self.uids()
            .await
            .into_iter()
            .map(|(uid, flagged)| (format!("imap:v{validity}:u{uid}@{folder}"), flagged))
            .collect()
    }

    pub async fn flag(&mut self, uid: u32) {
        let command = format!("UID STORE {uid} +FLAGS.SILENT (\\Flagged)");
        self.other.say(&command).await;
    }

    pub async fn move_away(&mut self, uid: u32) {
        let command = format!("UID MOVE {uid} \"{} aside\"", self.folder);
        self.other.say(&command).await;
    }

    pub async fn expunge(&mut self, uid: u32) {
        let mark = format!("UID STORE {uid} +FLAGS.SILENT (\\Deleted)");
        self.other.say(&mark).await;
        self.other.say(&format!("UID EXPUNGE {uid}")).await;
    }

    /// Deletes the folder and makes another of its name, with three messages.
    pub async fn replace(&mut self) {
        // Dovecot closes a session that has the folder open.
        self.other.say("UNSELECT").await;
        self.other.say(&format!("DELETE \"{}\"", self.folder)).await;
        // A UIDVALIDITY may be the second it was made in.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        self.other.say(&format!("CREATE \"{}\"", self.folder)).await;
        self.plant(3).await;
    }

    pub async fn pass(&self, from: Option<&Checkpoint>, window: SyncWindow) -> Vec<FeedItem> {
        let feed = self.provider.folder_feed(&account());
        let scope = feed.scopes().remove(0);
        let mut pass = feed.pass(&scope, from, MailboxWindows::new(window), TUNING);
        let mut items = Vec::new();
        loop {
            let item = pass
                .next()
                .await
                .unwrap_or_else(|failure| panic!("{}: {failure:?}", self.label));
            items.push(item);
            if matches!(items.last(), Some(FeedItem::End(_))) {
                return items;
            }
        }
    }

    /// That the session is the kind it is meant to be: what it asked a delta or a listing with.
    pub fn assert_kind(&self, from_cursor: bool) {
        let sent = self.proxy.take_sent();
        let asked = |what: &str| sent.iter().any(|command| command.contains(what));
        let label = &self.label;
        assert!(
            asked("EXAMINE "),
            "{label}: the numbering is checked: {sent:?}"
        );
        let qresync = self.hides == Hides::Nothing;
        assert_eq!(
            asked("CHANGEDSINCE"),
            qresync && from_cursor,
            "{label}: {sent:?}"
        );
        assert_eq!(asked("(CONDSTORE)"), qresync, "{label}: {sent:?}");
    }
}

/// Runs `body` with a folder of its own on every configured server, for every kind of session,
/// and deletes the folder however it ends.
pub async fn on_every_server(test: &str, body: impl AsyncFn(&mut Site)) {
    for server in &SERVERS {
        let Ok(addr) = std::env::var(server.addr_var) else {
            eprintln!(
                "skipping {test} on {}: {} unset",
                server.label, server.addr_var
            );
            continue;
        };
        for hides in SESSIONS {
            let run = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let folder = format!("Feed {}", run.as_nanos());
            let mut other = Raw::sign_in(server, &addr).await;
            let aside = format!("{folder} aside");
            other.say(&format!("CREATE \"{folder}\"")).await;
            other.say(&format!("CREATE \"{aside}\"")).await;
            let proxy = Proxy::before(addr.clone(), hides).await;
            let provider = connect_account_at(server, &proxy.addr)
                .await
                .provider(MailboxId::try_from(folder.as_str()).unwrap());
            let mut site = Site {
                label: format!("{} hiding {hides:?}", server.label),
                folder: folder.clone(),
                other,
                proxy,
                provider: Arc::new(provider),
                hides,
            };
            let ran = AssertUnwindSafe(body(&mut site)).catch_unwind().await;
            let mut other = Raw::sign_in(server, &addr).await;
            let deleted = [
                other.ask(&format!("DELETE \"{folder}\"")).await,
                other.ask(&format!("DELETE \"{aside}\"")).await,
            ];
            if let Err(failed) = ran {
                eprintln!("{test} failed on {}", site.label);
                resume_unwind(failed);
            }
            for refused in deleted {
                refused.unwrap_or_else(|refused| panic!("{}: {refused}", site.label));
            }
            eprintln!("{test}: {} ok", site.label);
        }
    }
}

/// Writes one item into a reader's copy. A present set speaks when its pass is complete.
pub fn read_into(copy: &mut Mail, present: &mut BTreeSet<String>, item: &FeedItem) {
    let flagged = Keyword::system(SystemKeyword::Flagged);
    match item {
        FeedItem::Changes(_, changes) => {
            for message in &changes.changed {
                let key = message.id.as_str().to_owned();
                copy.insert(key, message.keywords.contains(&flagged));
            }
            for patch in &changes.patched {
                if let Some(held) = copy.get_mut(patch.key.as_str()) {
                    *held = patch.state.keywords.contains(&flagged);
                }
            }
            for key in &changes.removed {
                copy.remove(key.as_str());
            }
            present.extend(changes.present.iter().map(|key| key.as_str().to_owned()));
        }
        FeedItem::End(PassOutcome::Complete { .. }) => copy.retain(|key, _| present.contains(key)),
        FeedItem::Checkpoint(_) | FeedItem::End(_) => {}
    }
}

pub fn read_all(copy: &mut Mail, items: &[FeedItem]) {
    let mut present = BTreeSet::new();
    for item in items {
        read_into(copy, &mut present, item);
    }
}

pub fn end(items: &[FeedItem]) -> &PassOutcome {
    let Some(FeedItem::End(outcome)) = items.last() else {
        panic!("no end: {items:?}");
    };
    outcome
}
