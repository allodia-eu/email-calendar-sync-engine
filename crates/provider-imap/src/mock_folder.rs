//! A mailbox that answers each command by what it holds, for passes whose commands depend on the
//! answers before them. A test bends one answer with a [`Quirk`] and leaves the rest true.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    iter::Peekable,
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

/// What ends the answer of a server that closes the session on it.
pub(crate) const CLOSED: &str = "* BYE FETCH failed\r\n";

/// The mailbox. Mail of 2025 is outside the window the tests read.
#[derive(Debug, Clone)]
pub(crate) struct Folder {
    pub(crate) uid_validity: u32,
    pub(crate) modseq: u64,
    /// `None` is left out of the answer to the open.
    pub(crate) uid_next: Option<u32>,
    pub(crate) states_exists: bool,
    /// Whether every message says it has parts, so that its structure is asked for.
    pub(crate) multipart: bool,
    /// The messages another client flagged and those it expunged, each with the mod-sequence of
    /// it.
    pub(crate) flagged: BTreeMap<u32, u64>,
    pub(crate) vanished: BTreeMap<u32, u64>,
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
            multipart: false,
            flagged: BTreeMap::new(),
            vanished: BTreeMap::new(),
            messages: (1..=count).map(|uid| (uid, INSIDE)).collect(),
        }
    }

    fn flags(&self, uid: u32) -> &'static str {
        if self.flagged.contains_key(&uid) {
            "\\Flagged"
        } else {
            ""
        }
    }

    /// Whole rows, as a first sync asks for them.
    pub(crate) fn whole(&self, uids: &[u32]) -> String {
        uids.iter().fold(String::new(), |mut out, uid| {
            let date = self.messages.get(uid).copied().unwrap_or(INSIDE);
            let headers = if self.multipart {
                "Content-Type: multipart/mixed; boundary=b\r\n\r\n"
            } else {
                ""
            };
            let flags = self.flags(*uid);
            write!(
                out,
                "* {uid} FETCH (UID {uid} FLAGS ({flags}) INTERNALDATE \"{date} 10:00:00 +0000\" \
                 RFC822.SIZE 10 ENVELOPE (NIL \"s{uid}\" NIL NIL NIL NIL NIL NIL NIL \
                 \"<m{uid}@h>\") BODY[HEADER.FIELDS (REFERENCES CONTENT-TYPE \
                 CONTENT-DISPOSITION)] {{{}}}\r\n{headers})\r\n",
                headers.len()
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
        in_set(&self.messages, set).into_iter().collect()
    }

    /// The UIDs `criteria` name.
    pub(crate) fn search(&self, criteria: &str) -> Vec<u32> {
        named_by(&self.messages, criteria).into_iter().collect()
    }

    /// What another client did to `set` since `modseq`.
    fn changed(&self, set: &str, modseq: u64) -> String {
        let since = |changes: &BTreeMap<u32, u64>| {
            let mut changes = changes.clone();
            changes.retain(|_, at| *at > modseq);
            in_set(&changes, set)
        };
        let mut out = String::new();
        for uid in since(&self.vanished) {
            write!(out, "* VANISHED (EARLIER) {uid}\r\n").unwrap();
        }
        for uid in since(&self.flagged) {
            write!(out, "* {uid} FETCH (UID {uid} FLAGS (\\Flagged))\r\n").unwrap();
        }
        out
    }

    pub(crate) fn fetch(&self, arguments: &str) -> String {
        let (set, items) = arguments.split_once(' ').unwrap();
        if let Some((_, since)) = items.split_once("(CHANGEDSINCE ") {
            return self.changed(set, since.split_once(' ').unwrap().0.parse().unwrap());
        }
        let mut uids = self.in_set(set);
        if let Some((_, page)) = items.split_once("(PARTIAL 1:") {
            uids.truncate(page.trim_end_matches(')').parse().unwrap());
        }
        if items.contains("ENVELOPE") {
            return self.whole(&uids);
        }
        if items.contains("BODYSTRUCTURE") {
            return uids.iter().fold(String::new(), |mut out, uid| {
                write!(
                    out,
                    "* {uid} FETCH (UID {uid} BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" \
                     9 1) (\"APPLICATION\" \"PDF\" (\"NAME\" \"a.pdf\") NIL NIL \"BASE64\" 9) \"MIXED\"))\r\n"
                )
                .unwrap();
                out
            });
        }
        uids.iter().fold(String::new(), |mut out, uid| {
            write!(
                out,
                "* {uid} FETCH (UID {uid} FLAGS ({}) RFC822.SIZE 10 \
                 INTERNALDATE \"{} 10:00:00 +0000\")\r\n",
                self.flags(*uid),
                self.messages[uid]
            )
            .unwrap();
            out
        })
    }

    pub(crate) fn answer(&self, command: &str) -> String {
        if let Some(criteria) = command.strip_prefix("UID SEARCH RETURN (COUNT) ") {
            let count = self.search(criteria).len();
            return format!("* ESEARCH (TAG \"t\") UID COUNT {count}\r\n");
        }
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
        if command == "NOOP" {
            return String::new();
        }
        panic!("a command the mailbox does not know: {command}");
    }
}

fn in_set<D>(messages: &BTreeMap<u32, D>, set: &str) -> BTreeSet<u32> {
    let newest = messages.keys().next_back().copied().unwrap_or(0);
    let number = |end: &str| end.parse().unwrap_or(newest);
    let ranges: Vec<(u32, u32)> = set
        .split(',')
        .map(|part| {
            let (low, high) = part.split_once(':').unwrap_or((part, part));
            let (low, high) = (number(low), number(high));
            (low.min(high), low.max(high))
        })
        .collect();
    let held = messages.keys().copied();
    held.filter(|uid| ranges.iter().any(|(low, high)| (low..=high).contains(&uid)))
        .collect()
}

/// The UIDs `criteria` name among `messages`, each with its arrival date. One whose date is no date
/// is neither before a day nor since one.
pub(crate) fn named_by<D: AsRef<str>>(
    messages: &BTreeMap<u32, D>,
    criteria: &str,
) -> BTreeSet<u32> {
    let words = criteria.replace('(', "( ").replace(')', " )");
    let mut words = words.split_whitespace().peekable();
    let mut uids: BTreeSet<u32> = messages.keys().copied().collect();
    while words.peek().is_some() {
        uids = &uids & &key(messages, &mut words);
    }
    uids
}

/// The UIDs the next search key names.
fn key<'w, D: AsRef<str>>(
    messages: &BTreeMap<u32, D>,
    words: &mut Peekable<impl Iterator<Item = &'w str>>,
) -> BTreeSet<u32> {
    let all: BTreeSet<u32> = messages.keys().copied().collect();
    let dated = |bound: &str, named: fn(time::Date, time::Date) -> bool| {
        let bound = imap_day(bound).unwrap();
        let days = messages.iter();
        days.filter(|(_, day)| imap_day(day.as_ref()).is_some_and(|day| named(day, bound)))
            .map(|(&uid, _)| uid)
            .collect()
    };
    match words.next().unwrap() {
        "ALL" => all,
        "UID" => in_set(messages, words.next().unwrap()),
        "SINCE" => dated(words.next().unwrap(), |day, bound| day >= bound),
        "BEFORE" => dated(words.next().unwrap(), |day, bound| day < bound),
        "NOT" => &all - &key(messages, words),
        "OR" => &key(messages, words) | &key(messages, words),
        "(" => {
            let mut named = all;
            while words.next_if_eq(&")").is_none() {
                named = &named & &key(messages, words);
            }
            named
        }
        other => panic!("a criterion the mailbox does not know: {other}"),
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
            let closes = body.ends_with(CLOSED);
            let answer = if closes || body.contains("%tag ") {
                body.replace("%tag ", &format!("{tag} "))
            } else {
                format!("{body}{tag} OK done\r\n")
            };
            if writer.write_all(answer.as_bytes()).await.is_err() || closes {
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
