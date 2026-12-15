use super::replaced;

fn held(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn a_name_is_replaced_where_it_stood_ignoring_case() {
    assert_eq!(
        replaced(&held(&["a", "WORK", "b"]), "work", Some("Office")),
        Some(held(&["a", "Office", "b"]))
    );
}

#[test]
fn the_new_name_is_not_repeated_and_a_removal_drops_the_name() {
    assert_eq!(
        replaced(&held(&["Office", "Work"]), "Work", Some("office")),
        Some(held(&["Office"]))
    );
    assert_eq!(
        replaced(&held(&["Work", "b"]), "Work", None),
        Some(held(&["b"]))
    );
}

#[test]
fn an_item_without_the_name_is_left_alone() {
    assert_eq!(replaced(&held(&["a"]), "Work", Some("Office")), None);
    assert_eq!(replaced(&held(&["Work"]), "Work", Some("Work")), None);
}
