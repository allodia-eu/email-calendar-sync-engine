//! A create or rename the server refuses: only `[CANNOT]` where the parent is unchanged and can
//! hold a folder is about the name; every other answer keeps the class it had.

use super::*;

#[tokio::test]
async fn a_create_refused_with_cannot_is_a_refusal_of_the_name() {
    let create = MailboxEdit::create("Receipts", None);
    let (result, _) = run(TREE, &["a3 NO [CANNOT] Mailbox name too long\r\n"], &create).await;
    let err = result.unwrap_err();
    assert_eq!(
        err.target_refusal(),
        Some(engine_provider::TargetRefusal::NameRefused)
    );
    assert!(!err.detail().contains("long"), "{err}");
}

#[tokio::test]
async fn a_create_refused_for_anything_else_is_not_a_refusal_of_the_name() {
    // A bare `NO` and `[LIMIT]` may be a permission, a quota or a count of folders.
    for (reply, reason) in [
        ("a3 NO Mailbox name is too long.\r\n", None),
        ("a3 NO [LIMIT] Too many folders\r\n", None),
        ("a3 NO [CONTACTADMIN] Not allowed\r\n", None),
        (
            "a3 NO [OVERQUOTA] Full\r\n",
            Some(engine_provider::TargetRefusal::StorageFull),
        ),
        (
            "a3 NO [NOPERM] Read-only\r\n",
            Some(engine_provider::TargetRefusal::ReadOnlyContainer),
        ),
        ("a3 NO [UNAVAILABLE] Try later\r\n", None),
        ("a3 NO [INUSE] Busy\r\n", None),
    ] {
        let create = MailboxEdit::create("Receipts", None);
        let (result, _) = run(TREE, &[reply], &create).await;
        assert_eq!(result.unwrap_err().target_refusal(), reason, "{reply}");
    }
}

fn rename_to(name: &str, parent: Option<&str>) -> MailboxEdit {
    MailboxEdit::Update {
        target: id("Work/2024/Q1"),
        name: name.into(),
        parent: parent.map(id),
    }
}

#[tokio::test]
async fn a_rename_refused_with_cannot_in_place_is_a_refusal_of_the_name() {
    let rename = rename_to("Bills", Some("Work/2024"));
    let (result, _) = run(TREE, &["a3 NO [CANNOT] Mailbox name too long\r\n"], &rename).await;
    let err = result.unwrap_err();
    assert_eq!(
        err.target_refusal(),
        Some(engine_provider::TargetRefusal::NameRefused)
    );
    assert!(std::error::Error::source(&err).is_some(), "{err}");
}

#[tokio::test]
async fn a_rename_that_moves_the_folder_and_is_refused_cannot_is_not_about_the_name() {
    // `[CANNOT]` may as well say the new parent cannot hold folders.
    let (result, _) = run(
        TREE,
        &["a3 NO [CANNOT] Cannot rename\r\n"],
        &rename_to("Q1", Some("Work")),
    )
    .await;
    let err = result.unwrap_err();
    assert_eq!(err.target_refusal(), None);
    assert_eq!(err.class(), engine_core::error::FailureClass::InvalidState);
}

#[tokio::test]
async fn a_rename_refused_for_anything_else_is_not_a_refusal_of_the_name() {
    for reply in [
        "a3 NO Cannot rename that\r\n",
        "a3 NO [LIMIT] Too many folders\r\n",
        "a3 NO [CONTACTADMIN] Not allowed\r\n",
    ] {
        let (result, _) = run(TREE, &[reply], &rename_to("Bills", Some("Work/2024"))).await;
        assert_eq!(result.unwrap_err().target_refusal(), None, "{reply}");
    }
}

#[tokio::test]
async fn a_create_under_a_parent_that_holds_no_folders_refused_cannot_is_not_about_the_name() {
    let list = concat!(
        "* LIST (\\Noinferiors) \"/\" \"Flat\"\r\n",
        "* LIST (\\HasNoChildren) \"/\" \"Work\"\r\n",
        "a2 OK LIST done\r\n",
    );
    let create = MailboxEdit::create("Receipts", Some(id("Flat")));
    let (result, _) = run(list, &["a3 NO [CANNOT] Cannot create\r\n"], &create).await;
    assert_eq!(result.unwrap_err().target_refusal(), None);
    // The control: the same answer under a parent that can hold one is about the name.
    let create = MailboxEdit::create("Receipts", Some(id("Work")));
    let (result, _) = run(list, &["a3 NO [CANNOT] Cannot create\r\n"], &create).await;
    assert_eq!(
        result.unwrap_err().target_refusal(),
        Some(engine_provider::TargetRefusal::NameRefused)
    );
}
