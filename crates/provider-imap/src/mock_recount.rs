//! A scripted server that answers the count at the end of a pass itself ([`crate::whole`]), so a
//! script holds only the answers its test is about.
//!
//! It restates its last open when the mailbox is opened again and the script has no open of its
//! own: nothing moved. To a search for what is outside a listing it names the messages that are, by
//! their UIDs and dates in the script's own `FETCH` rows and in what [`Recount::new`] is given
//! besides. So a script is counted short unless the messages it lists and those it dates elsewhere
//! number its `EXISTS`. Every completion gets the tag of the command it answers.
//!
//! What a pass makes of a server that leaves something out is for [`crate::mock_folder`], which
//! holds a mailbox and answers any search.

use std::collections::BTreeMap;

use crate::mock_folder::named_by;

/// The script, an answer at a time.
#[derive(Debug)]
pub(crate) struct Recount {
    /// The answers not yet given, last first.
    left: Vec<String>,
    /// The client's bytes since its last whole line.
    line: String,
    opened: String,
    /// Every message the script knows the date of.
    dated: BTreeMap<u32, String>,
}

impl Recount {
    /// The greeting, and the rest. `outside` are the messages the mailbox holds that the script has
    /// no row for, by UID and date.
    pub(crate) fn new(script: &str, outside: &[(u32, &str)]) -> (String, Self) {
        let mut answers = Vec::new();
        let mut answer = String::new();
        for line in script.split_inclusive("\r\n") {
            answer.push_str(line);
            if answers.is_empty() || tagged(line).is_some() {
                answers.push(core::mem::take(&mut answer));
            }
        }
        // What the script ends with without a completion is sent as it is.
        answers.push(answer);
        answers.reverse();
        let greeting = answers.pop().unwrap_or_default();
        let outside = outside.iter().map(|&(uid, day)| (uid, day.to_owned()));
        let recount = Self {
            left: answers,
            line: String::new(),
            opened: String::new(),
            dated: script.lines().filter_map(dated).chain(outside).collect(),
        };
        (greeting, recount)
    }

    /// The answers to the commands `written` completes.
    pub(crate) fn answers(&mut self, written: &[u8]) -> String {
        self.line.push_str(&String::from_utf8_lossy(written));
        let mut out = String::new();
        while let Some((line, rest)) = self.line.split_once("\r\n") {
            let (line, rest) = (line.to_owned(), rest.to_owned());
            self.line = rest;
            out.push_str(&self.answer(&line));
        }
        out
    }

    fn answer(&mut self, line: &str) -> String {
        let (tag, command) = line.split_once(' ').unwrap_or((line, ""));
        let next = self.left.last().map_or("", String::as_str);
        let answer = if command.starts_with("EXAMINE") && !opens(next) {
            self.opened.clone()
        } else if let Some(criteria) = outside(command).filter(|_| !next.contains("SEARCH")) {
            let uids = named_by(&self.dated, criteria);
            let uids: Vec<String> = uids.iter().map(u32::to_string).collect();
            format!("* SEARCH {}\r\nx OK done\r\n", uids.join(" "))
        } else {
            self.left.pop().unwrap_or_default()
        };
        if answer.contains("[UIDVALIDITY") && !command.starts_with("UID ") {
            self.opened.clone_from(&answer);
        }
        answer
            .split_inclusive("\r\n")
            .map(|line| match tagged(line) {
                Some(rest) => format!("{tag} {rest}"),
                None => line.to_owned(),
            })
            .collect()
    }
}

/// Whether the script has its own answer to an open: one that names the numbering, or none given.
fn opens(answer: &str) -> bool {
    ["[UIDVALIDITY", "[NONEXISTENT]", "* BYE"]
        .iter()
        .any(|said| answer.contains(said))
}

/// What follows the tag of a completion.
fn tagged(line: &str) -> Option<&str> {
    let (tag, rest) = line.split_once(' ')?;
    let number = tag.strip_prefix('a').or_else(|| tag.strip_prefix('x'))?;
    let ends = ["OK", "NO", "BAD"].iter().any(|end| rest.starts_with(end));
    (ends && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(rest)
}

/// The criteria of a search for what is outside a listing.
fn outside(command: &str) -> Option<&str> {
    let criteria = command.strip_prefix("UID SEARCH ")?;
    let turned = ["BEFORE ", "NOT ", "OR NOT "];
    turned
        .iter()
        .any(|word| criteria.starts_with(word))
        .then_some(criteria)
}

/// The UID and date of a `FETCH` row that has both.
fn dated(line: &str) -> Option<(u32, String)> {
    let row = line.contains(" FETCH (").then_some(line)?;
    let after = |item: &str| Some(row.split_once(item)?.1);
    let uid = after("UID ")?.split([' ', ')']).next()?.parse().ok()?;
    let day = after("INTERNALDATE \"")?.split('"').next()?;
    Some((uid, day.to_owned()))
}
