//! What is left of a waiting op once a newer one of the same thing has gone out, or may have.
//!
//! An op that waits out a backoff is overtaken by a later one that does not: "mark read" fails
//! while offline, "mark unread" is sent. Run after it, the older op would undo the later choice.
//! Every backend asks [`left_to_do`] before it lets a waiting op be claimed or shown, so what a
//! newer op replaced never runs.

use engine_core::{
    mail::Category,
    search_index::MembershipKind,
    write::{PendingOpKind, StateEdit},
};

use crate::{outbox::PendingOpState, settle::was_let_go};

/// What an op may still do, a newer one having gone out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeftToDo {
    /// All of it: the newer op was about something else.
    All,
    /// This much of its state change; the newer op spoke for the rest.
    Part(StateEdit),
    /// Nothing: the newer op replaced it.
    Nothing,
}

/// Whether an op in `state` with `detail` may have reached the server, so that an older one of the
/// same thing must not run after it. One refused or withdrawn did not, and one still waiting runs
/// after the older one in its turn.
#[must_use]
pub fn may_have_gone_out(state: PendingOpState, detail: Option<&str>) -> bool {
    match state {
        PendingOpState::Succeeded | PendingOpState::NeedsConfirmation => true,
        PendingOpState::Cancelled => was_let_go(state, detail),
        PendingOpState::Pending | PendingOpState::InFlight | PendingOpState::Failed => false,
    }
}

/// Whether an op of `kind` can be replaced by a newer one on its resource.
///
/// A send never is: each is a message of its own. A folder's and a label's resource is the
/// account's whole tree or list, so sharing it does not make two changes about one folder; their
/// drivers compare the requests. Calendar and contact writes wait for the host and are not run
/// from the queue.
#[must_use]
pub fn is_replaceable(kind: Option<PendingOpKind>) -> bool {
    matches!(
        kind,
        Some(
            PendingOpKind::MailEdit
                | PendingOpKind::MailReport
                | PendingOpKind::MailDraftPut
                | PendingOpKind::MailDraftDelete
        )
    )
}

/// What `older` may still do once `newer`, an op queued after it on the same resource, may have
/// gone out ([`may_have_gone_out`]). Each is its kind and the state change it carries.
///
/// - Two state changes on one axis: the newer one speaks for the values it names.
/// - Two ops that say where a message goes (a move, a removal, a report): the newer one decides.
/// - A draft save: a later save of the draft, or its sending, has the newer words.
///
/// A move and a label change leave each other alone: where one provider files by label, the store
/// cannot tell whether they name the same one.
#[must_use]
pub fn left_to_do(
    (older, older_change): (PendingOpKind, Option<&StateEdit>),
    (newer, newer_change): (PendingOpKind, Option<&StateEdit>),
) -> LeftToDo {
    use PendingOpKind::{MailDraftDelete, MailDraftPut, MailEdit, MailReport, MailSubmit};
    match (older, newer) {
        (MailEdit | MailReport, MailEdit | MailReport) => match (older_change, newer_change) {
            (Some(older), Some(newer)) if older.kind == newer.kind && older.key == newer.key => {
                without(older, newer)
            }
            (None, None) => LeftToDo::Nothing,
            _ => LeftToDo::All,
        },
        (MailDraftPut, MailDraftPut | MailSubmit) | (MailDraftDelete, MailDraftDelete) => {
            LeftToDo::Nothing
        }
        _ => LeftToDo::All,
    }
}

/// `older` without the values `newer` adds or removes.
fn without(older: &StateEdit, newer: &StateEdit) -> LeftToDo {
    let spoken_for = |value: &String| {
        newer.add.iter().chain(&newer.remove).any(|other| {
            if older.kind == MembershipKind::Category {
                Category::names_match(other, value)
            } else {
                other == value
            }
        })
    };
    let mut left = older.clone();
    left.add.retain(|value| !spoken_for(value));
    left.remove.retain(|value| !spoken_for(value));
    if left == *older {
        LeftToDo::All
    } else if left.add.is_empty() && left.remove.is_empty() {
        LeftToDo::Nothing
    } else {
        LeftToDo::Part(left)
    }
}

/// What `newer`, the ops that may have gone out after an op of `kind` with `change`, leave of it.
#[must_use]
pub fn left_after<'a>(
    kind: PendingOpKind,
    change: Option<&StateEdit>,
    newer: impl IntoIterator<Item = (PendingOpKind, Option<&'a StateEdit>)>,
) -> LeftToDo {
    let mut left: Option<StateEdit> = None;
    for newer in newer {
        match left_to_do((kind, left.as_ref().or(change)), newer) {
            LeftToDo::All => {}
            LeftToDo::Part(part) => left = Some(part),
            LeftToDo::Nothing => return LeftToDo::Nothing,
        }
    }
    left.map_or(LeftToDo::All, LeftToDo::Part)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use engine_core::{ids::ProviderKey, mail::Category};

    use super::*;

    fn categories(add: &[&str], remove: &[&str]) -> StateEdit {
        let set = |names: &[&str]| -> BTreeSet<Category> {
            (names.iter()).map(|n| Category::new(*n).unwrap()).collect()
        };
        StateEdit::categories(ProviderKey::new("m1").unwrap(), &set(add), &set(remove))
    }

    #[test]
    fn categories_are_one_whatever_their_case() {
        let (older, newer) = (categories(&["Red", "Blue"], &[]), categories(&[], &["RED"]));
        let edit = PendingOpKind::MailEdit;
        assert_eq!(
            left_to_do((edit, Some(&older)), (edit, Some(&newer))),
            LeftToDo::Part(categories(&["Blue"], &[]))
        );
    }

    #[test]
    fn several_newer_changes_add_up() {
        let edit = PendingOpKind::MailEdit;
        let older = categories(&["Red", "Blue"], &["Green"]);
        let newer = [
            categories(&["Green"], &[]),
            categories(&[], &["Red"]),
            categories(&["Blue"], &[]),
        ];
        let left = |n: usize| {
            let newer = newer[..n].iter().map(|change| (edit, Some(change)));
            left_after(edit, Some(&older), newer)
        };
        assert_eq!(left(0), LeftToDo::All);
        assert_eq!(left(2), LeftToDo::Part(categories(&["Blue"], &[])));
        assert_eq!(left(3), LeftToDo::Nothing);
    }

    #[test]
    fn a_send_and_a_change_to_a_shared_list_are_never_replaced() {
        for kind in [
            PendingOpKind::MailSubmit,
            PendingOpKind::MailboxEdit,
            PendingOpKind::MailLabelEdit,
            PendingOpKind::CalendarPatch,
            PendingOpKind::ContactPatch,
        ] {
            assert!(!is_replaceable(Some(kind)), "{kind:?}");
            assert_eq!(left_to_do((kind, None), (kind, None)), LeftToDo::All);
        }
        assert!(!is_replaceable(None));
    }
}
