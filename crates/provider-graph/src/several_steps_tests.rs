//! A write of several requests that stopped after one of them was carried out, and the answers that
//! say an item is not there.

use super::*;

/// What can end a write after its first step: a lost answer, a server error, a throttle, a refusal.
fn faults() -> [String; 4] {
    let denied = json!({ "error": { "code": "ErrorAccessDenied", "message": "m" } });
    [
        String::new(),
        json_reply("500 Internal Server Error", &""),
        json_reply("429 Too Many Requests\r\nRetry-After: 3600", &""),
        json_reply("403 Forbidden", &denied),
    ]
}

/// Neither as it was nor as asked, so it is not made again from its start, whatever stopped it, a
/// read between two of its requests included.
#[tokio::test]
async fn a_change_that_stopped_halfway_is_never_made_again() {
    let file = DraftAttachment::attachment("notes.txt", "text/plain", b"notes".to_vec());
    let save = draft_put(Some(target()), vec![file]);
    let trash = MailboxChange::Trash {
        target: mailbox("f1"),
        seen: seen_at_top(),
        trash: mailbox("f2"),
    };
    let relocate = MailboxChange::Update {
        target: mailbox("f1"),
        seen: seen_at_top(),
        name: "New".to_owned(),
        parent: Some(mailbox("f2")),
    };
    let rename = LabelChange::Rename {
        target: LabelId::Category(blue()),
        name: "Work".to_owned(),
    };
    let drop = LabelChange::Delete {
        target: LabelId::Category(blue()),
    };
    let label = PendingOpKind::MailLabelEdit;
    let mut wrong = Vec::new();
    for (verb, at, writes) in [
        (
            verb("draft with a file", PendingOpKind::MailDraftPut, &save),
            At::Write(2),
            2,
        ),
        (
            verb("rename and move", PendingOpKind::MailboxEdit, &relocate),
            At::Write(2),
            2,
        ),
        (
            verb("trash", PendingOpKind::MailboxEdit, &trash),
            At::Write(2),
            2,
        ),
        (verb("label rename", label, &rename), At::ReadAfter(1), 1),
        (verb("label rename", label, &rename), At::Write(2), 2),
        (verb("label rename", label, &rename), At::ReadAfter(2), 2),
        (verb("label rename", label, &rename), At::Write(3), 3),
        (verb("label delete", label, &drop), At::ReadAfter(1), 1),
        (verb("label delete", label, &drop), At::Write(2), 2),
    ] {
        for fault in faults() {
            let read = if verb.name == "trash" {
                read_with_a_taken_name
            } else {
                read
            };
            let got = became_in(read, &verb, at, fault.clone()).await;
            if got != unknown_after(verb.kind, writes) {
                wrong.push(format!("{} {at:?} on {fault:.30}: {got:?}", verb.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A mailbox whose second folder holds a `Projects` already, so trashing the first renames it too.
fn read_with_a_taken_name(path: &str) -> String {
    if !path.contains("/mailFolders?") {
        return read(path);
    }
    let folder = |id: &str, name: &str, parent: &str| json!({ "id": id, "displayName": name, "parentFolderId": parent, "childFolderCount": 0 });
    json_reply(
        "200 OK",
        &json!({ "value": [
            folder("f1", "Projects", "root"),
            folder("f2", "Bin", "root"),
            folder("f3", "Projects", "f2"),
        ] }),
    )
}

fn refusal(status: &str, code: &str) -> String {
    let body = json!({ "error": { "code": code, "message": "m" } });
    json_reply(status, &body)
}

/// Every verb that removes something, each a single request here but for the label's.
fn removals() -> Vec<(Verb, usize)> {
    let named = |name: &str| {
        let found = verbs().into_iter().find(|verb| verb.name == name);
        found.expect("a verb of that name")
    };
    vec![
        (named("delete"), 1),
        (named("draft removal"), 1),
        (named("folder delete"), 1),
        (named("label delete"), 2),
    ]
}

#[tokio::test]
async fn removing_what_is_not_there_is_done() {
    for (verb, at) in removals() {
        let gone = refusal("404 Not Found", "ErrorItemNotFound");
        let got = became_at(&verb, at, gone).await;
        assert_eq!(got.outcome, "made", "{}", verb.name);
    }
}

/// These say that the mailbox cannot be opened. The item may be there still.
#[tokio::test]
async fn a_mailbox_that_cannot_be_opened_does_not_say_the_item_is_gone() {
    let mut wrong = Vec::new();
    for (verb, at) in removals() {
        for code in ["MailboxNotEnabledForRESTAPI", "ErrorInvalidUser"] {
            let got = became_at(&verb, at, refusal("404 Not Found", code)).await;
            if got.outcome == "made" {
                wrong.push(format!("{} on {code}: {got:?}", verb.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `403 ErrorCannotDeleteObject` may mean that the message may not be deleted. Only a draft, whose
/// removal has been seen to answer so once it was gone, takes it for done.
#[tokio::test]
async fn a_message_that_cannot_be_deleted_is_not_reported_deleted() {
    for (verb, _) in removals().iter().take(2) {
        let cannot = refusal("403 Forbidden", "ErrorCannotDeleteObject");
        let got = became_at(verb, 1, cannot).await.outcome;
        let right = if verb.name == "delete" {
            "refused"
        } else {
            "made"
        };
        assert_eq!(got, right, "{}", verb.name);
        let denied = refusal("403 Forbidden", "ErrorAccessDenied");
        assert_eq!(became_at(verb, 1, denied).await.outcome, "refused");
    }
}
