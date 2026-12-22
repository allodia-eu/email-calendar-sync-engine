//! A change that waited offline while a later one to the same thing went out: the drain makes only
//! what the later one left of it.

use engine_core::mail::{Keyword, LabelId, SystemKeyword};
use engine_provider::LabelChange;

use super::{
    queued_edits::{inbox_with_one, shown, sync},
    unknown_edit::{Silent, red, store_and_clock, target},
    *,
};
use crate::{MailboxChange, MailboxPlace, edit_label, edit_mailbox, queue_mail_edit};

const TTL: Duration = Duration::from_mins(1);

async fn drained(provider: &Silent, store: &SqliteStore<ManualClock>, clock: &ManualClock) {
    clock.advance(Duration::from_hours(1));
    drain_outbox(provider, store, &account(), worker(), TTL)
        .await
        .unwrap();
    assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
}

/// "Read and flagged" waits, "not flagged" is sent and its answer lost: the drain marks the message
/// read and leaves the flag alone.
#[tokio::test]
async fn a_drained_edit_makes_only_what_a_later_one_left_of_it() {
    let (provider, (store, clock)) = (Silent::default(), store_and_clock());
    let both = [SystemKeyword::Seen, SystemKeyword::Flagged].map(Keyword::system);
    let older = MailEdit::SetKeywords {
        target: target(),
        add: both.into_iter().collect(),
        remove: BTreeSet::new(),
    };
    provider.offline.store(true, Ordering::SeqCst);
    edit_mail(
        &provider,
        &store,
        &account(),
        worker(),
        TTL,
        "older",
        &older,
    )
    .await
    .unwrap();
    provider.offline.store(false, Ordering::SeqCst);
    let newer = MailEdit::set_flagged(target(), false);
    edit_mail(
        &provider,
        &store,
        &account(),
        worker(),
        TTL,
        "newer",
        &newer,
    )
    .await
    .unwrap_err();

    provider.answers.store(true, Ordering::SeqCst);
    drained(&provider, &store, &clock).await;
    let read = MailEdit::mark_seen(target(), true);
    assert_eq!(
        provider.made(),
        [format!("edit {newer:?}"), format!("edit {read:?}")]
    );
}

/// The rows of the store file at `path` that still wait, and how many payloads it holds.
fn waiting(path: &std::path::Path) -> (Vec<i64>, i64) {
    let conn = rusqlite::Connection::open(path).unwrap();
    let ids = conn
        .prepare("SELECT id FROM pending_op WHERE state = 'Pending' ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let payloads = conn
        .query_row("SELECT count(*) FROM pending_op_payload", [], |row| {
            row.get(0)
        })
        .unwrap();
    (ids, payloads)
}

/// Flagged offline, then unflagged: the message shows unflagged from then on, a sync that brings
/// nothing new leaves it so, and once drained the file holds no op an earlier engine would run.
#[tokio::test]
async fn a_message_never_shows_the_flag_that_was_taken_off_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let clock = clock();
    let store = SqliteStore::open(&path, clock.clone()).unwrap();
    let server = inbox_with_one();
    sync(&server, &store).await;
    let provider = Silent::default();
    provider.answers.store(true, Ordering::SeqCst);
    for (id, on) in [("flag", true), ("unflag", false)] {
        provider.offline.store(on, Ordering::SeqCst);
        let edit = MailEdit::set_flagged(target(), on);
        edit_mail(&provider, &store, &account(), worker(), TTL, id, &edit)
            .await
            .unwrap();
        assert_eq!(shown(&store).await, (false, on), "{id}");
    }

    drained(&provider, &store, &clock).await;
    sync(&server, &store).await;
    assert_eq!(shown(&store).await, (false, false));
    assert_eq!(waiting(&path), (vec![], 0));
}

/// Both wait: each is made, in the order asked for.
#[tokio::test]
async fn two_waiting_edits_are_both_made_in_order() {
    let (provider, (store, clock)) = (Silent::default(), store_and_clock());
    provider.answers.store(true, Ordering::SeqCst);
    let edits = [true, false].map(|on| MailEdit::set_flagged(target(), on));
    for (n, edit) in edits.iter().enumerate() {
        queue_mail_edit(&store, &account(), &format!("edit-{n}"), edit)
            .await
            .unwrap();
    }
    drained(&provider, &store, &clock).await;
    assert_eq!(provider.made(), edits.map(|edit| format!("edit {edit:?}")));
}

/// Every label change of an account shares one resource, so the later change is compared by the
/// label it names: the same label's older colour never runs, another label's does.
#[tokio::test]
async fn a_label_recoloured_since_is_not_recoloured_back() {
    let (provider, (store, clock)) = (Silent::default(), store_and_clock());
    let recolour = |name: &str, colour| LabelChange::Recolour {
        target: format!("category:{name}").parse::<LabelId>().unwrap(),
        colour,
    };
    provider.offline.store(true, Ordering::SeqCst);
    for (id, name) in [("older", "Work"), ("other", "Home")] {
        let change = recolour(name, Some(red()));
        edit_label(&provider, &store, &account(), worker(), TTL, id, &change)
            .await
            .unwrap_err();
    }
    provider.offline.store(false, Ordering::SeqCst);
    let newer = recolour("Work", None);
    edit_label(
        &provider,
        &store,
        &account(),
        worker(),
        TTL,
        "newer",
        &newer,
    )
    .await
    .unwrap_err();

    provider.answers.store(true, Ordering::SeqCst);
    drained(&provider, &store, &clock).await;
    let other = recolour("Home", Some(red()));
    assert_eq!(
        provider.made(),
        [format!("label {newer:?}"), format!("label {other:?}")]
    );
}

/// A removal that waited does not take a folder its user has renamed since.
#[tokio::test]
async fn a_folder_renamed_since_is_not_removed() {
    let (provider, (store, clock)) = (Silent::default(), store_and_clock());
    let folder = Silent::folder();
    let remove = MailboxChange::Delete {
        target: folder.id.clone(),
    };
    provider.offline.store(true, Ordering::SeqCst);
    edit_mailbox(
        &provider,
        &store,
        &account(),
        worker(),
        TTL,
        "older",
        &remove,
    )
    .await
    .unwrap_err();
    provider.offline.store(false, Ordering::SeqCst);
    let rename = MailboxChange::Update {
        target: folder.id.clone(),
        seen: MailboxPlace::of(&folder),
        name: "Kept".to_owned(),
        parent: None,
    };
    edit_mailbox(
        &provider,
        &store,
        &account(),
        worker(),
        TTL,
        "newer",
        &rename,
    )
    .await
    .unwrap_err();

    provider.answers.store(true, Ordering::SeqCst);
    drained(&provider, &store, &clock).await;
    assert_eq!(provider.made(), ["folder"]);
}
