//! Which of two waiting changes to one thing is made, and in what order.
//!
//! Ops on one resource are made in the order they were asked for, and the store takes off an older
//! one what a newer one that went out replaced (`engine_store::left_to_do`). The cases below are
//! left to the drivers, because only the requests tell them, and all are decided while both changes
//! wait. Pure: [`turns`](super::turns) reads the queue and acts on what this says.

use std::collections::BTreeSet;

use engine_core::{
    mail::SystemKeyword,
    write::{PendingOpId, PendingOpKind},
};
use engine_provider::{LabelChange, MailEdit, MessageReport};
use engine_store::PendingOpRow;
use serde::de::DeserializeOwned;

use super::{drain_report::WithdrawnOp, mailbox_plan::MailboxChange};

/// What a later change is to an older one while both wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Precedence {
    /// It is made after the older one.
    After,
    /// They are about two things and only share a resource (an account's folder tree, its labels).
    /// It is made after the older one, unless it takes the turn of one before that.
    Apart,
    /// It is made first. The older one ends what the later one names: a moved message has a new key
    /// on some servers, a renamed label a new id.
    Before,
    /// It is made in place of the older one, which is withdrawn once the server has accepted it.
    /// Only for changes that a server refuses where the later one was made and the older one runs
    /// all the same, as it does if the process ends in between.
    InPlaceOf,
    /// The older one is withdrawn as soon as the later one waits: made after it, it would undo it,
    /// or it is a removal, which cannot be taken back.
    Withdraws,
}

/// The request an op carries, of the kinds whose order is not simply that of the queue.
#[derive(Debug, Clone)]
enum Request {
    Edit(MailEdit),
    Report(MessageReport),
    Folder(MailboxChange),
    Label(LabelChange),
}

impl Request {
    fn read(row: &PendingOpRow) -> Option<Self> {
        fn request<R: DeserializeOwned>(row: &PendingOpRow) -> Option<R> {
            serde_json::from_value(row.payload.clone()).ok()
        }
        match row.kind? {
            PendingOpKind::MailEdit => request(row).map(Self::Edit),
            PendingOpKind::MailReport => request(row).map(Self::Report),
            PendingOpKind::MailboxEdit => request(row).map(Self::Folder),
            PendingOpKind::MailLabelEdit => request(row).map(Self::Label),
            _ => None,
        }
    }

    /// What this change is to `older`, one that was asked for before it on the same resource.
    fn precedence(&self, older: &Self) -> Precedence {
        match (self, older) {
            (Self::Folder(later), Self::Folder(older)) => of_folders(later, older),
            (Self::Label(later), Self::Label(older)) => of_labels(later, older),
            (Self::Edit(later), Self::Edit(older)) => of_edits(later, older),
            (
                Self::Report(_),
                Self::Edit(MailEdit::MoveTo { .. } | MailEdit::Delete { .. }) | Self::Report(_),
            ) => Precedence::Withdraws,
            (Self::Edit(later), Self::Report(older)) => of_an_edit_to_a_report(later, older),
            _ => Precedence::After,
        }
    }
}

fn of_edits(later: &MailEdit, older: &MailEdit) -> Precedence {
    match (later, older) {
        (
            MailEdit::SetKeywords { .. } | MailEdit::SetCategories { .. },
            MailEdit::MoveTo { .. },
        ) => Precedence::Before,
        // A move out of where the older one goes follows it, and one out of a mailbox the older one
        // does not name leaves what that one does alone.
        (
            MailEdit::MoveTo { source, .. },
            MailEdit::MoveTo {
                source: from,
                destination,
                ..
            },
        ) => {
            let apart = source.is_some() && from.is_some() && source != from;
            if apart || source.as_ref() == Some(destination) {
                Precedence::After
            } else {
                Precedence::Withdraws
            }
        }
        (MailEdit::MoveTo { .. }, MailEdit::Delete { .. }) => Precedence::Withdraws,
        (MailEdit::SetMailboxes { add, .. }, MailEdit::Delete { .. }) if !add.is_empty() => {
            Precedence::Withdraws
        }
        _ => Precedence::After,
    }
}

fn of_an_edit_to_a_report(edit: &MailEdit, report: &MessageReport) -> Precedence {
    match edit {
        MailEdit::MoveTo { source, .. } if source.as_ref() == Some(&report.destination) => {
            Precedence::After
        }
        MailEdit::MoveTo { .. } => Precedence::Withdraws,
        MailEdit::SetCategories { .. } => Precedence::Before,
        MailEdit::SetKeywords { add, remove, .. } => {
            // Those a report sets and clears itself.
            let verdicts = [
                SystemKeyword::Junk,
                SystemKeyword::NotJunk,
                SystemKeyword::Phishing,
            ];
            let mut keywords = add.iter().chain(remove);
            if keywords.any(|k| verdicts.iter().any(|v| k.as_str() == v.as_str())) {
                Precedence::After
            } else {
                Precedence::Before
            }
        }
        _ => Precedence::After,
    }
}

/// A name and a colour are apart. A removal outlasts neither, nor they it: whichever was asked for
/// last stands.
fn of_labels(later: &LabelChange, older: &LabelChange) -> Precedence {
    if later.target().is_none() || later.target() != older.target() {
        return Precedence::Apart;
    }
    match (later, older) {
        (LabelChange::Recolour { .. }, LabelChange::Rename { .. }) => Precedence::Before,
        (LabelChange::Rename { .. }, LabelChange::Recolour { .. }) => Precedence::After,
        _ => Precedence::Withdraws,
    }
}

fn of_folders(later: &MailboxChange, older: &MailboxChange) -> Precedence {
    use MailboxChange::{Delete, Trash, Update};
    if later.target().is_none() || later.target() != older.target() {
        return Precedence::Apart;
    }
    match (later, older) {
        // Its user saw the folder as the older one leaves it.
        (Update { seen, .. } | Trash { seen, .. }, Update { seen: before, .. })
            if seen != before =>
        {
            Precedence::After
        }
        (_, Update { .. }) | (Delete { .. }, Trash { .. }) => Precedence::InPlaceOf,
        _ => Precedence::Withdraws,
    }
}

/// A waiting op, as far as its order goes.
#[derive(Debug, Clone)]
struct Waiting {
    id: PendingOpId,
    kind: Option<PendingOpKind>,
    request: Option<Request>,
}

impl Waiting {
    fn precedence(&self, older: &Self) -> Precedence {
        match (&self.request, &older.request) {
            (Some(later), Some(older)) => later.precedence(older),
            _ => Precedence::After,
        }
    }
}

/// The ops waiting on one resource, in the order they were asked for.
#[derive(Debug, Clone, Default)]
pub(super) struct Queue(Vec<Waiting>);

/// The older ops that a later one goes before, or takes the place of.
#[derive(Debug, Default)]
struct Passed {
    before: Vec<PendingOpId>,
    in_place_of: Vec<PendingOpId>,
}

impl Queue {
    /// The queue `rows` make, without the ops in `stuck`: they can no more be made than hold
    /// another back.
    pub(super) fn of(rows: &[PendingOpRow], stuck: &BTreeSet<PendingOpId>) -> Self {
        let waiting = |row: &PendingOpRow| Waiting {
            id: row.id,
            kind: row.kind,
            request: Request::read(row),
        };
        Self(
            rows.iter()
                .filter(|row| !stuck.contains(&row.id))
                .map(waiting)
                .collect(),
        )
    }

    /// Takes out, and returns, the ops that one asked for after them withdraws at once.
    pub(super) fn withdraw(&mut self) -> Vec<WithdrawnOp> {
        let mut withdrawn = Vec::new();
        for (n, older) in self.0.iter().enumerate() {
            let by = self.0[n + 1..]
                .iter()
                .find(|later| later.precedence(older) == Precedence::Withdraws);
            if let (Some(by), Some(kind)) = (by, older.kind) {
                withdrawn.push(WithdrawnOp {
                    id: older.id,
                    kind,
                    by: by.id,
                });
            }
        }
        self.0
            .retain(|op| withdrawn.iter().all(|gone| gone.id != op.id));
        withdrawn
    }

    /// What `later` passes: it is stopped by the first op, from the newest back, that it follows.
    fn passed(&self, later: &Waiting) -> Passed {
        let mut passed = Passed::default();
        for older in self.0.iter().rev().filter(|older| older.id < later.id) {
            match later.precedence(older) {
                Precedence::After => break,
                Precedence::Apart | Precedence::Withdraws => {}
                Precedence::Before => passed.before.push(older.id),
                Precedence::InPlaceOf => passed.in_place_of.push(older.id),
            }
        }
        passed
    }

    /// The op whose turn `id` takes, if not its own.
    pub(super) fn turn_of(&self, id: PendingOpId) -> Option<PendingOpId> {
        let op = self.0.iter().find(|op| op.id == id)?;
        let passed = self.passed(op);
        passed.before.into_iter().chain(passed.in_place_of).min()
    }

    /// The op to make in the turn of `id`, of those not in `done`, and its kind: the first that
    /// goes before it, else the last that takes its place. `None` where it is `id` itself.
    pub(super) fn taking_the_turn_of(
        &self,
        id: PendingOpId,
        done: &BTreeSet<PendingOpId>,
    ) -> Option<(PendingOpId, PendingOpKind)> {
        let later = || {
            self.0
                .iter()
                .filter(|op| op.id > id && !done.contains(&op.id))
        };
        let found = later()
            .find(|op| self.passed(op).before.contains(&id))
            .or_else(|| {
                later()
                    .rev()
                    .find(|op| self.passed(op).in_place_of.contains(&id))
            })?;
        Some((found.id, found.kind?))
    }

    /// The waiting folder changes that `change`, asked for as op `id`, takes the place of, oldest
    /// first.
    pub(super) fn folder_changes_replaced_by(
        &self,
        id: PendingOpId,
        change: &MailboxChange,
    ) -> Vec<(PendingOpId, MailboxChange)> {
        let op = Waiting {
            id,
            kind: Some(PendingOpKind::MailboxEdit),
            request: Some(Request::Folder(change.clone())),
        };
        let replaced = self.passed(&op).in_place_of;
        let older = self.0.iter().filter(|op| replaced.contains(&op.id));
        older
            .filter_map(|op| match &op.request {
                Some(Request::Folder(change)) => Some((op.id, change.clone())),
                _ => None,
            })
            .collect()
    }
}
