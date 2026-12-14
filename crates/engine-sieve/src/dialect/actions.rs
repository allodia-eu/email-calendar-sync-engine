//! A rule's block, read into its actions and its stop.
//!
//! The commands the dialect writes, and reads back: `fileinto` (with `:copy`, `:specialuse`,
//! `:mailboxid`), `redirect` (with `:copy`), `discard`, `addflag` (a keyword that is a label reads
//! as `AddLabels`), `addheader "Importance"`, and a last `stop`. Consecutive `redirect`s with the
//! same `:copy` read as one action, and consecutive `addflag`s as one, as they are written. Any
//! other command (`keep`, `setflag`, `reject`, `vacation`, …) leaves the rule one the engine
//! carries whole.

use std::collections::BTreeSet;

use engine_core::{
    ids::MailboxId,
    mail::{Importance, Keyword, LabelId, MailboxRole, SystemKeyword},
    rules::{Action, MailboxPath, RuleAddress, RuleMailbox},
};

use super::cursor::Cursor;
use crate::lex::TokenKind;

/// Reads a `{ … }` block: its actions, and whether it ends in `stop`.
///
/// Only the order the writer writes reads typed: what marks the message (`addflag`,
/// `addheader`) before what delivers it (`fileinto`, `redirect`, `discard`). A flag set after a
/// `fileinto` does not reach the copy already filed (RFC 5232 §3), so a block in another order
/// means something the typed rule, whose action order the writer does not keep, cannot say.
pub(super) fn read(cursor: &mut Cursor<'_, '_>) -> Option<(Vec<Action>, bool)> {
    cursor.eat(TokenKind::LeftBrace)?;
    let mut actions: Vec<Action> = Vec::new();
    let mut stop = false;
    let mut delivered = false;
    while cursor.eat(TokenKind::RightBrace).is_none() {
        if stop {
            // Nothing the dialect writes follows a stop.
            return None;
        }
        let name = cursor.next()?;
        if name.kind() != TokenKind::Identifier {
            return None;
        }
        let name = name.text().to_ascii_lowercase();
        let marks = matches!(name.as_str(), "addflag" | "addheader");
        if marks && delivered {
            return None;
        }
        delivered |= matches!(name.as_str(), "fileinto" | "redirect" | "discard");
        match name.as_str() {
            "fileinto" => actions.push(fileinto(cursor)?),
            "redirect" => {
                let copy = flags(cursor, &["copy"])?.contains("copy");
                let to = RuleAddress::new(cursor.string()?).ok()?;
                match actions.last_mut() {
                    Some(Action::Redirect {
                        to: list,
                        copy: was,
                    }) if *was == copy => {
                        list.push(to);
                    }
                    _ => actions.push(Action::Redirect { to: vec![to], copy }),
                }
            }
            "discard" => actions.push(Action::Discard),
            "addflag" => {
                let keywords = cursor
                    .strings()?
                    .iter()
                    .map(|flag| keyword(flag))
                    .collect::<Option<BTreeSet<Keyword>>>()?;
                add_flags(&mut actions, keywords);
            }
            "addheader" => {
                let (name, value) = (cursor.string()?, cursor.string()?);
                if !name.eq_ignore_ascii_case("importance") {
                    return None;
                }
                let importance = [Importance::Low, Importance::Normal, Importance::High]
                    .into_iter()
                    .find(|level| level.as_str().eq_ignore_ascii_case(&value))?;
                actions.push(Action::MarkImportance(importance));
            }
            "stop" => stop = true,
            _ => return None,
        }
        cursor.eat(TokenKind::Semicolon)?;
    }
    Some((actions, stop))
}

/// Adds `flags` to the flags consecutive `addflag`s set already: the system and other keywords as
/// one `AddKeywords`, the keywords a person sets as a tag (`LabelId::is_label_keyword`) as one
/// `AddLabels`, in that order, however the commands were split.
fn add_flags(actions: &mut Vec<Action>, flags: BTreeSet<Keyword>) {
    let mut all = flags;
    while let Some(Action::AddKeywords(_) | Action::AddLabels(_)) = actions.last() {
        match actions.pop() {
            Some(Action::AddKeywords(set)) => all.extend(set),
            Some(Action::AddLabels(set)) => {
                all.extend(set.into_iter().filter_map(|label| match label {
                    LabelId::Keyword(keyword) => Some(keyword),
                    _ => None,
                }));
            }
            _ => {}
        }
    }
    let (labels, keywords): (BTreeSet<Keyword>, BTreeSet<Keyword>) = all
        .into_iter()
        .partition(|keyword| keyword.as_system().is_none() && LabelId::is_label_keyword(keyword));
    if !keywords.is_empty() {
        actions.push(Action::AddKeywords(keywords));
    }
    if !labels.is_empty() {
        actions.push(Action::AddLabels(
            labels.into_iter().map(LabelId::Keyword).collect(),
        ));
    }
}

/// The keyword a flag the writer writes stands for. A system keyword spelled with `$`
/// (`$seen`) is an IMAP keyword of that name, not the `\\Seen` flag the writer writes for it, so
/// it is no flag the dialect reads.
fn keyword(flag: &str) -> Option<Keyword> {
    let keyword = Keyword::from_flag(flag)?;
    let spelled_as_keyword = flag.starts_with('$')
        && matches!(
            keyword.as_system(),
            Some(
                SystemKeyword::Seen
                    | SystemKeyword::Flagged
                    | SystemKeyword::Answered
                    | SystemKeyword::Draft
            )
        );
    (!spelled_as_keyword).then_some(keyword)
}

/// The tags before a command's positional arguments, each one of `allowed`; `None` for any
/// other.
fn flags(cursor: &mut Cursor<'_, '_>, allowed: &[&str]) -> Option<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    while cursor.peek()?.kind() == TokenKind::Tag {
        let tag = cursor.tag()?;
        if !allowed.contains(&tag.as_str()) {
            return None;
        }
        found.insert(tag);
    }
    Some(found)
}

fn fileinto(cursor: &mut Cursor<'_, '_>) -> Option<Action> {
    let (mut copy, mut role, mut id) = (false, None, None);
    while let Some(tag) = cursor.tag() {
        match tag.as_str() {
            "copy" => copy = true,
            "specialuse" => role = Some(cursor.string()?),
            "mailboxid" => id = Some(cursor.string()?),
            _ => return None,
        }
    }
    let path = cursor.string()?;
    // A role or an id falls back to a named folder where no folder has it (RFC 8579, RFC 9042).
    // Only the fallback the writer writes reads typed (`super::render`), since a rewrite writes
    // that one, and another would change where such a message lands.
    let mailbox = match (role, id) {
        (Some(attribute), None) => {
            let role = MailboxRole::from_imap_special_use(&attribute);
            let exact = role.as_imap_special_use() == Some(attribute.as_str())
                && attribute.get(1..) == Some(path.as_str());
            if !exact {
                return None;
            }
            RuleMailbox::Role(role)
        }
        (None, Some(id)) if path == super::render::ID_FALLBACK => {
            RuleMailbox::Id(MailboxId::try_from(id.as_str()).ok()?)
        }
        // RFC 5228 §4.1: `INBOX` names the inbox, in any case.
        (None, None) if path.eq_ignore_ascii_case("inbox") => RuleMailbox::Role(MailboxRole::Inbox),
        (None, None) => RuleMailbox::Path(MailboxPath::new(path).ok()?),
        _ => return None,
    };
    Some(Action::FileInto { mailbox, copy })
}
