//! Gated live integration: the JMAP `Account`'s feed ends where the server is.
//!
//! The offline suite walks a server written to behave as this one was seen to. Here each test has
//! an account of its own on the harness, so its state moves only when the test moves it, and a
//! reader's copy kept from the feed's items alone is compared with what the server holds.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-jmap --all-features --test live_account_feed -- --nocapture
//! ```

use engine_core::ids::ProviderKey;
use engine_provider::{Bridged, Checkpoint, FeedItem, NetChanges, PassOutcome};
use serde_json::json;

mod between_calls;
#[allow(dead_code, reason = "shared with the suites that lose an answer")]
mod lost_answer;
#[allow(
    dead_code,
    reason = "shared with the suites on lists and guarded writes"
)]
mod own_mailbox;
use own_mailbox::{Mail, OwnMailbox, at, changes, checkpoints, end, pass, read_into, walk};

fn plant(own: &OwnMailbox) -> Vec<ProviderKey> {
    (1..=5)
        .map(|day| {
            let received = format!("2026-01-0{day}T08:00:00Z");
            own.plant("inbox", &format!("base {day}"), &received)
        })
        .collect()
}

/// Every kind of change, over several pages of three.
fn change(own: &OwnMailbox, base: &[ProviderKey]) {
    let arrive = |n: u8| {
        let received = format!("2026-02-0{n}T08:00:00Z");
        own.plant("inbox", &format!("new {n}"), &received)
    };
    arrive(1);
    own.update(&base[0], &json!({ "keywords/$flagged": true }));
    arrive(2);
    let filed = own.mailbox("Filed");
    own.update(&base[1], &json!({ "mailboxIds": { filed.as_str(): true } }));
    arrive(3);
    own.destroy(&base[2]);
    let transient = arrive(4);
    own.destroy(&transient);
    let flagged = arrive(5);
    own.update(&flagged, &json!({ "keywords/$flagged": true }));
    arrive(6);
    own.update(&base[0], &json!({ "keywords/$seen": true }));
}

/// That `items` end exhausted, from `from` to the state the server is in now.
fn assert_exhausted(own: &OwnMailbox, items: &[FeedItem], from: &Checkpoint) {
    let PassOutcome::Exhausted { from: began, to } = end(items) else {
        panic!("not exhausted: {:?}", end(items));
    };
    assert_eq!(began, from);
    assert_eq!(to.state().as_str(), own.state(), "the server's state");
}

#[tokio::test]
async fn a_snapshot_and_a_delta_of_many_pages_hold_what_the_server_does() {
    let Some(own) = OwnMailbox::new("feedwhole") else {
        return;
    };
    let base = plant(&own);
    let jmap = own.jmap().await;
    let snapshot = pass(&jmap, None).await;
    let PassOutcome::Complete {
        to: start,
        fell_back: false,
        ..
    } = end(&snapshot)
    else {
        panic!("not complete: {:?}", end(&snapshot));
    };
    assert_eq!(start.state().as_str(), own.state());
    let mut copy = Mail::new();
    read_into(&mut copy, &snapshot);
    assert_eq!(copy, own.mail());

    change(&own, &base);
    let delta = pass(&jmap, Some(start)).await;
    assert!(checkpoints(&delta).len() > 2, "several pages: {delta:?}");
    assert_exhausted(&own, &delta, start);
    let net = |items: &[FeedItem]| {
        let mut net = NetChanges::default();
        changes(items).for_each(|page| net.absorb(page.clone()));
        net.into_changes()
    };
    // The bridge over the same adapter hands on the same changes, and claims no end.
    let old = own.provider_at(&format!("http://{}", own.upstream)).await;
    let bridged = Bridged::new(old, "live".try_into().unwrap());
    let old = pass(&bridged, Some(&at(&bridged, start.state().as_str()))).await;
    assert_eq!(net(&old), net(&delta));
    let PassOutcome::Progress { at } = end(&old) else {
        panic!("the bridge cannot prove an end: {:?}", end(&old));
    };
    assert_eq!(at.state().as_str(), own.state());

    read_into(&mut copy, &delta);
    assert_eq!(copy, own.mail());
}

/// The server fixes a paged walk's end when the walk begins, and says there that nothing more
/// has changed (STALWART-TBD-2 in `spec-deviations.md`). The feed walks on.
#[tokio::test]
async fn a_walk_interrupted_and_resumed_reaches_what_changed_in_between() {
    let Some(own) = OwnMailbox::new("feedresumed") else {
        return;
    };
    let base = plant(&own);
    let start = at(&own.jmap().await, &own.state());
    let mut copy = own.mail();
    change(&own, &base);

    let first = walk(&own.jmap().await, Some(&start), 1, |_| ())
        .await
        .unwrap();
    read_into(&mut copy, &first);
    let reached = checkpoints(&first)[0].clone();
    own.plant("inbox", "between", "2026-02-20T08:00:00Z");
    own.update(&base[3], &json!({ "keywords/$answered": true }));
    own.destroy(&base[4]);

    // What the server itself answers a client that stops at `hasMoreChanges: false`.
    let mut since = reached.state().as_str().to_owned();
    loop {
        let (_, page) = own.call(
            "Email/changes",
            json!({ "sinceState": since, "maxChanges": 3 }),
        );
        page["newState"].as_str().unwrap().clone_into(&mut since);
        if page["hasMoreChanges"] == false {
            break;
        }
    }
    assert_ne!(
        since,
        own.state(),
        "the server's walk now ends at its current state: STALWART-TBD-2 is resolved"
    );

    let rest = pass(&own.jmap().await, Some(&reached)).await;
    assert_exhausted(&own, &rest, &reached);
    read_into(&mut copy, &rest);
    assert_eq!(copy, own.mail());
}

#[tokio::test]
async fn a_pass_reaches_what_arrives_between_its_pages() {
    let Some(own) = OwnMailbox::new("feedarrival") else {
        return;
    };
    let base = plant(&own);
    let jmap = own.jmap().await;
    let start = at(&jmap, &own.state());
    let mut copy = own.mail();
    change(&own, &base);
    let arrive = |page| {
        if page == 1 {
            own.plant("inbox", "during", "2026-02-21T08:00:00Z");
            own.destroy(&base[3]);
        }
    };
    let delta = walk(&jmap, Some(&start), usize::MAX, arrive).await.unwrap();
    assert_exhausted(&own, &delta, &start);
    read_into(&mut copy, &delta);
    assert_eq!(copy, own.mail());
}

/// A state the server has not reached, as after it was restored from a backup, and one it could
/// not have written: it refuses each with an error of its own, and neither may stay in the way.
#[tokio::test]
async fn a_state_the_server_cannot_answer_from_starts_the_scope_over() {
    let Some(own) = OwnMailbox::new("feedunreadable") else {
        return;
    };
    plant(&own);
    let jmap = own.jmap().await;
    for (state, refusal) in [
        ("s333333yp", "cannotCalculateChanges"),
        ("zzzz", "invalidArguments"),
    ] {
        let (name, answer) = own.call("Email/changes", json!({ "sinceState": state }));
        assert_eq!((name.as_str(), &answer["type"]), ("error", &json!(refusal)));

        let items = pass(&jmap, Some(&at(&jmap, state))).await;
        let PassOutcome::Complete {
            to,
            fell_back: true,
            ..
        } = end(&items)
        else {
            panic!("{state}: {:?}", end(&items));
        };
        assert_eq!(to.state().as_str(), own.state());
        let mut copy = Mail::new();
        read_into(&mut copy, &items);
        assert_eq!(copy, own.mail(), "{state}");
    }
}

/// A snapshot's page is a query and then a `/get`, and a message stored between the two is not in
/// the query's answer. The next delta has it, because the cursor is from before the query.
#[tokio::test]
async fn a_message_stored_within_a_one_page_snapshot_is_in_the_next_delta() {
    let Some(own) = OwnMailbox::new("feedwithin") else {
        return;
    };
    own.plant("inbox", "before", "2026-01-01T08:00:00Z");
    let before = own.state();
    let arrival = json!({
        "create": { "m": {
            "mailboxIds": { own.mailbox("inbox").as_str(): true },
            "subject": "within",
            "receivedAt": "2026-01-02T08:00:00Z",
            "from": [{ "email": "sender@test.local" }],
        } }
    });
    let base =
        between_calls::proxy(own.upstream.clone(), "Email/query", ("Email/set", arrival)).await;
    let jmap = own.jmap_at(&base).await;

    let snapshot = pass(&jmap, None).await;
    let PassOutcome::Complete { to, .. } = end(&snapshot) else {
        panic!("not complete: {:?}", end(&snapshot));
    };
    let mut copy = Mail::new();
    read_into(&mut copy, &snapshot);
    assert_eq!((copy.len(), own.mail().len()), (1, 2), "stored within it");
    assert_eq!(to.state().as_str(), before);

    read_into(&mut copy, &pass(&jmap, Some(to)).await);
    assert_eq!(copy, own.mail());
}
