//! A mailbox that answers each command by what it holds, for passes whose commands depend on the
//! answers before them. A test bends one answer with a [`Quirk`] and leaves the rest true.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{Arc, Mutex},
};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

use crate::{capability::Negotiated, transport::Connection, transport_command::imap_day};

/// Every command the mailbox was sent, tag and all.
pub(crate) type Sent = Arc<Mutex<String>>;

/// Answers a command, named without its tag, in place of the mailbox, or changes the mailbox and
/// leaves the answer to it (`None`). `%tag` starts a completion of its own; any other answer gets
/// an `OK`.
pub(crate) type Quirk = Box<dyn FnMut(&str, &mut Folder) -> Option<String> + Send>;

/// The mailbox. Mail of 2025 is outside the window the tests read.
#[derive(Debug, Clone)]
pub(crate) struct Folder {
    pub(crate) uid_validity: u32,
    pub(crate) modseq: u64,
    /// `None` is left out of the answer to the open.
    pub(crate) uid_next: Option<u32>,
    pub(crate) states_exists: bool,
    /// Each message's arrival date by UID.
    pub(crate) messages: BTreeMap<u32, &'static str>,
}

pub(crate) const INSIDE: &str = "18-Mar-2026";
pub(crate) const BEFORE: &str = "18-Mar-2025";

impl Folder {
    /// UIDs 1 to `count`, all inside the window.
    pub(crate) fn of(count: u32) -> Self {
        Self {
            uid_validity: 1000,
            modseq: 7,
            uid_next: Some(count + 1),
            states_exists: true,
            messages: (1..=count).map(|uid| (uid, INSIDE)).collect(),
        }
    }

    /// Whole rows, as a first sync asks for them.
    pub(crate) fn whole(&self, uids: &[u32]) -> String {
        uids.iter().fold(String::new(), |mut out, uid| {
            let date = self.messages.get(uid).copied().unwrap_or(INSIDE);
            write!(
                out,
                "* {uid} FETCH (UID {uid} FLAGS () INTERNALDATE \"{date} 10:00:00 +0000\" \
                 RFC822.SIZE 10 ENVELOPE (NIL \"s{uid}\" NIL NIL NIL NIL NIL NIL NIL \
                 \"<m{uid}@h>\") BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE \
                 CONTENT-DISPOSITION)] \"\")\r\n"
            )
            .unwrap();
            out
        })
    }

    fn open(&self) -> String {
        let mut out = format!(
            "* OK [UIDVALIDITY {}] v\r\n* OK [HIGHESTMODSEQ {}] m\r\n",
            self.uid_validity, self.modseq
        );
        if self.states_exists {
            write!(out, "* {} EXISTS\r\n", self.messages.len()).unwrap();
        }
        if let Some(uid_next) = self.uid_next {
            write!(out, "* OK [UIDNEXT {uid_next}] n\r\n").unwrap();
        }
        out
    }

    /// The UIDs held of a sequence set.
    pub(crate) fn in_set(&self, set: &str) -> Vec<u32> {
        let newest = self.messages.keys().next_back().copied().unwrap_or(0);
        let number = |end: &str| end.parse().unwrap_or(newest);
        let ranges: Vec<(u32, u32)> = set
            .split(',')
            .map(|part| {
                let (low, high) = part.split_once(':').unwrap_or((part, part));
                let (low, high) = (number(low), number(high));
                (low.min(high), low.max(high))
            })
            .collect();
        let held = self.messages.keys().copied();
        held.filter(|uid| ranges.iter().any(|(low, high)| (low..=high).contains(&uid)))
            .collect()
    }

    /// The UIDs `criteria` name.
    pub(crate) fn search(&self, criteria: &str) -> Vec<u32> {
        if let Some(inner) = criteria.strip_prefix("NOT (") {
            let inner = self.search(inner.trim_end_matches(')'));
            let held = self.messages.keys().copied();
            return held.filter(|uid| !inner.contains(uid)).collect();
        }
        let mut uids: Vec<u32> = self.messages.keys().copied().collect();
        let mut words = criteria.split(' ');
        while let Some(word) = words.next() {
            match word {
                "ALL" => {}
                "UID" => {
                    let set = self.in_set(words.next().unwrap());
                    uids.retain(|uid| set.contains(uid));
                }
                "SINCE" => {
                    let day = imap_day(words.next().unwrap()).unwrap();
                    uids.retain(|uid| imap_day(self.messages[uid]).unwrap() >= day);
                }
                "BEFORE" => {
                    let day = imap_day(words.next().unwrap()).unwrap();
                    uids.retain(|uid| imap_day(self.messages[uid]).unwrap() < day);
                }
                other => panic!("a criterion the mailbox does not know: {other}"),
            }
        }
        uids
    }

    pub(crate) fn fetch(&self, arguments: &str) -> String {
        let (set, items) = arguments.split_once(' ').unwrap();
        if items.contains("CHANGEDSINCE") {
            return String::new();
        }
        let mut uids = self.in_set(set);
        if let Some((_, page)) = items.split_once("(PARTIAL 1:") {
            uids.truncate(page.trim_end_matches(')').parse().unwrap());
        }
        if items.contains("ENVELOPE") {
            return self.whole(&uids);
        }
        uids.iter().fold(String::new(), |mut out, uid| {
            write!(
                out,
                "* {uid} FETCH (UID {uid} FLAGS () RFC822.SIZE 10 \
                 INTERNALDATE \"{} 10:00:00 +0000\")\r\n",
                self.messages[uid]
            )
            .unwrap();
            out
        })
    }

    fn answer(&self, command: &str) -> String {
        if let Some(criteria) = command.strip_prefix("UID SEARCH ") {
            let uids = self.search(criteria);
            return uids
                .iter()
                .fold("* SEARCH".to_owned(), |out, uid| format!("{out} {uid}"))
                + "\r\n";
        }
        if let Some(arguments) = command.strip_prefix("UID FETCH ") {
            return self.fetch(arguments);
        }
        if command.starts_with("SELECT ") || command.starts_with("EXAMINE ") {
            return self.open();
        }
        panic!("a command the mailbox does not know: {command}");
    }
}

/// A session that advertises `capabilities` over `folder`, its answers bent by `quirk`.
pub(crate) async fn serve(
    capabilities: &[&str],
    mut folder: Folder,
    mut quirk: Quirk,
) -> (Connection<DuplexStream>, Sent) {
    let (client, server) = duplex(64 * 1024);
    let sent = Sent::default();
    let record = Arc::clone(&sent);
    tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(server);
        let mut lines = BufReader::new(reader).lines();
        writer.write_all(b"* OK ready\r\n").await.unwrap();
        while let Ok(Some(line)) = lines.next_line().await {
            record.lock().unwrap().extend([&line, "\r\n"]);
            let (tag, command) = line.split_once(' ').unwrap();
            let body = quirk(command, &mut folder).unwrap_or_else(|| folder.answer(command));
            let answer = if body.contains("%tag ") {
                body.replace("%tag ", &format!("{tag} "))
            } else {
                format!("{body}{tag} OK done\r\n")
            };
            if writer.write_all(answer.as_bytes()).await.is_err() {
                return;
            }
        }
    });
    let mut conn = Connection::open(client).await.unwrap();
    let atoms: Vec<String> = capabilities.iter().map(|&c| c.to_owned()).collect();
    conn.negotiated = Negotiated::from_capabilities(&atoms);
    if capabilities.contains(&"QRESYNC") {
        conn.force_enabled("QRESYNC");
    }
    (conn, sent)
}
