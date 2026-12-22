//! A write of several requests that stopped after one of them was carried out, and the answers that
//! say an object is not there.

use super::*;

/// A mailbox whose label `Projects` has another beneath it.
fn nested(path: &str) -> String {
    let label = |id: &str, name: &str, kind: &str| json!({ "id": id, "name": name, "type": kind });
    if !path.ends_with("/users/me/labels") {
        return read(path);
    }
    json_reply(
        "200 OK",
        &json!({ "labels": [
            label("TRASH", "TRASH", "system"),
            label("L1", "Projects", "user"),
            label("L2", "Projects/2026", "user"),
        ] }),
    )
}

fn named(name: &str) -> Verb {
    let found = verbs().into_iter().find(|verb| verb.name == name);
    found.expect("a verb of that name")
}

/// Neither as it was nor as asked, so it is not made again from its start, whatever stopped it. No
/// verb reads between two of its writes.
#[tokio::test]
async fn a_change_that_stopped_halfway_is_never_made_again() {
    let denied = json!({ "error": { "code": 403, "errors": [{ "reason": "forbidden" }] } });
    let faults = [
        String::new(),
        json_reply("500 Internal Server Error", &""),
        json_reply("429 Too Many Requests\r\nRetry-After: 3600", &""),
        json_reply("403 Forbidden", &denied),
    ];
    let mut wrong = Vec::new();
    for (name, steps) in [
        ("folder rename", 2),
        ("folder to trash", 3),
        ("folder delete", 2),
        ("label rename", 2),
    ] {
        let verb = named(name);
        for (at, fault) in (2..=steps).flat_map(|at| faults.iter().map(move |fault| (at, fault))) {
            let got = became_in(nested, &verb, at, fault.clone()).await;
            if got != unknown_after(verb.kind, at) {
                wrong.push(format!("{name} at {at} on {fault:.30}: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Google says that the object is not there. A `404` that is not Google's says nothing about it.
#[tokio::test]
async fn removing_is_done_only_where_google_says_the_object_is_not_there() {
    let mut wrong = Vec::new();
    for name in ["delete", "draft removal", "folder delete", "label delete"] {
        let gone = json!({ "error": { "code": 404, "errors": [{ "reason": "notFound" }] } });
        let got = became(&named(name), json_reply("404 Not Found", &gone)).await;
        if got.outcome != "made" {
            wrong.push(format!("{name}, gone: {got:?}"));
        }
        let page = reply("404 Not Found", "text/html", "<p>no such host</p>");
        let got = became_in(without_drafts, &named(name), 1, page).await;
        if got.outcome == "made" {
            wrong.push(format!("{name}, a page: {got:?}"));
        }
        let denied = json_reply("403 Forbidden", &json!({ "error": { "code": 403 } }));
        let got = became(&named(name), denied).await;
        if got.outcome != "refused" {
            wrong.push(format!("{name}, denied: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A proxy that knows none of Google's paths answers the look-up of a draft as it does its delete.
fn without_drafts(path: &str) -> String {
    if path.contains("/drafts") {
        return reply("404 Not Found", "text/html", "<p>no such host</p>");
    }
    read(path)
}
