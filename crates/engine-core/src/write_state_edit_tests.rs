use super::*;
use crate::mail::SystemKeyword;

fn key() -> ProviderKey {
    ProviderKey::new("m1").unwrap()
}

fn set(keywords: &[SystemKeyword]) -> BTreeSet<Keyword> {
    keywords.iter().map(|&k| Keyword::system(k)).collect()
}

fn text(keywords: &[SystemKeyword]) -> BTreeSet<String> {
    keywords
        .iter()
        .map(|&k| Keyword::system(k).as_str().to_owned())
        .collect()
}

#[test]
fn queued_changes_apply_in_order_over_what_the_server_reported() {
    let none = BTreeSet::new();
    let flag = StateEdit::keywords(key(), &set(&[SystemKeyword::Flagged]), &none);
    let read = StateEdit::keywords(key(), &set(&[SystemKeyword::Seen]), &none);
    let unflag = StateEdit::keywords(key(), &none, &set(&[SystemKeyword::Flagged]));

    let server = text(&[SystemKeyword::Answered]);
    assert_eq!(
        StateEdit::shown(&server, [&flag, &read]),
        text(&[
            SystemKeyword::Answered,
            SystemKeyword::Flagged,
            SystemKeyword::Seen
        ]),
    );
    assert_eq!(
        StateEdit::shown(&server, [&flag, &unflag]),
        server,
        "the later change wins over the earlier one",
    );
}

#[test]
fn a_change_leaves_the_values_it_does_not_name_to_the_server() {
    let read = StateEdit::keywords(key(), &set(&[SystemKeyword::Seen]), &BTreeSet::new());
    let server = text(&[SystemKeyword::Flagged]);
    assert_eq!(
        StateEdit::shown(&server, [&read]),
        text(&[SystemKeyword::Flagged, SystemKeyword::Seen]),
    );
}

#[test]
fn each_axis_carries_its_values_in_their_stored_form() {
    let label = MailboxId::try_from("Label_17").unwrap();
    let filed = StateEdit::mailboxes(key(), &[label].into_iter().collect(), &BTreeSet::new());
    assert_eq!(filed.kind, MembershipKind::Mailbox);
    assert_eq!(filed.add, ["Label_17".to_owned()].into_iter().collect());

    let green = Category::new("Groen").unwrap();
    let untagged = StateEdit::categories(key(), &BTreeSet::new(), &[green].into_iter().collect());
    assert_eq!(untagged.kind, MembershipKind::Category);
    assert_eq!(untagged.remove, ["Groen".to_owned()].into_iter().collect());
}

#[test]
fn a_change_queued_before_axes_existed_reads_as_a_keyword_change() {
    let stored = serde_json::json!({ "key": "m1", "add": ["$seen"], "remove": [] });
    let edit: StateEdit = serde_json::from_value(stored).unwrap();
    assert_eq!(
        edit,
        StateEdit::keywords(key(), &set(&[SystemKeyword::Seen]), &BTreeSet::new())
    );
    let json = serde_json::to_string(&edit).unwrap();
    assert_eq!(serde_json::from_str::<StateEdit>(&json).unwrap(), edit);
}

#[test]
fn a_category_change_matches_names_ignoring_case() {
    let names = |list: &[&str]| -> BTreeSet<Category> {
        list.iter()
            .map(|name| Category::new(*name).unwrap())
            .collect()
    };
    let held: BTreeSet<String> = ["Red".to_owned(), "Green".to_owned()].into();
    let edit = StateEdit::categories(key(), &names(&["GREEN", "Blue"]), &names(&["red"]));
    assert_eq!(
        StateEdit::shown(&held, [&edit]),
        ["Blue".to_owned(), "Green".to_owned()].into(),
        "`red` takes off `Red`, and `GREEN` is already there as `Green`"
    );
}
