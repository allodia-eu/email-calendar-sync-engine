//! A scripted server that answers the count at the end of a pass itself ([`crate::whole`]), so a
//! script holds only the answers its test is about.
//!
//! It restates its last open when the mailbox is opened again and the script has no open of its
//! own, and to a search for what is outside a listing it names as many messages as the open stated
//! besides those the last search named. A script whose rows do not number its `EXISTS` is therefore
//! counted short. Every completion gets the tag of the command it answers.

/// The script, an answer at a time.
#[derive(Debug)]
pub(crate) struct Recount {
    /// The answers not yet given, last first.
    left: Vec<String>,
    /// The client's bytes since its last whole line.
    line: String,
    opened: String,
    named: usize,
}

impl Recount {
    /// The greeting, and the rest.
    pub(crate) fn new(script: &str) -> (String, Self) {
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
        let recount = Self {
            left: answers,
            line: String::new(),
            opened: String::new(),
            named: 0,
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
        } else if command.starts_with("UID SEARCH NOT (") && !next.contains("SEARCH") {
            let others = number(&self.opened, "EXISTS").saturating_sub(self.named);
            let uids: Vec<String> = (0..others).map(|n| (4_000_000 + n).to_string()).collect();
            format!("* SEARCH {}\r\nx OK done\r\n", uids.join(" "))
        } else {
            self.left.pop().unwrap_or_default()
        };
        if answer.contains("[UIDVALIDITY") && !command.starts_with("UID ") {
            self.opened.clone_from(&answer);
        }
        if let Some(found) = answer.strip_prefix("* SEARCH") {
            let uids = found.split("\r\n").next().unwrap_or_default();
            self.named = uids.split_whitespace().count();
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

/// The number before `word` in an untagged line.
fn number(open: &str, word: &str) -> usize {
    open.lines()
        .find_map(|line| {
            line.strip_prefix("* ")?
                .strip_suffix(word)?
                .trim()
                .parse()
                .ok()
        })
        .unwrap_or(0)
}
