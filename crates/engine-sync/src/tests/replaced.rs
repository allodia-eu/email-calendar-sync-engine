//! A change that waited while a later one to the same thing was asked for: the drain makes only
//! what the later one left of it.

use engine_core::mail::{Keyword, LabelId, SystemKeyword};
use engine_provider::LabelChange;
use engine_store::Confirmation;

use super::{
    queued_edits::{inbox_with_one, shown, sync},
    unknown_edit::{Silent, red, store_and_clock, target},
    *,
};
use crate::{
    DrainReport, MailboxChange, MailboxPlace, edit_label, edit_mailbox, mail_edit_op,
    queue_mail_edit,
};

const TTL: Duration = Duration::from_mins(1);

async fn drained(
    provider: &Silent,
    store: &SqliteStore<ManualClock>,
    clock: &ManualClock,
) -> DrainReport {
    clock.advance(Duration::from_hours(1));
    let report = drain_outbox(provider, store, &account(), worker(), TTL)
        .await
        .unwrap();
    assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
    report
}

/// "Read and flagged" waits on a send nobody knows the outcome of, "not flagged" is sent and its
/// answer lost: once the send turns out delivered, the drain marks the message read and leaves the
/// flag alone.
#[tokio::test]
async fn a_drained_edit_makes_only_what_a_later_one_left_of_it() {
    let (provider, (store, clock)) = (Silent::default(), store_and_clock());
    let both = [SystemKeyword::Seen, SystemKeyword::Flagged].map(Keyword::system);
    let older = MailEdit::SetKeywords {
        target: target(),
        add: both.into_iter().collect(),
        remove: BTreeSet::new(),
    };
    submit_mail(
        &provider,
        &store,
        &account(),
        worker(),
        TTL,
        &draft("held@test.local"),
    )
    .await
    .unwrap_err();
    let send = store.list_pending_ops(account()).await.unwrap()[0].id;
    let mut older = mail_edit_op("older", &older).unwrap();
    older.depends_on.push(send);
    store.enqueue_pending_op(account(), older).await.unwrap();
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
    store
        .confirm_pending_op(account(), send, Confirmation::Delivered)
        .await
        .unwrap();
    drained(&provider, &store, &clock).await;
    let read = MailEdit::mark_seen(target(), true);
    let edits = [newer, read].map(|edit| format!("edit {edit:?}"));
    assert_eq!(provider.made()[1..], edits);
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
        [format!("label {other:?}"), format!("label {newer:?}")]
    );
}

/// Renamed twice while offline: made in turn, the second rename would find the folder changed since
/// its user saw it, so the last name is the one given, and once.
#[tokio::test]
async fn a_folder_renamed_twice_gets_its_last_name_alone() {
    let (provider, (store, clock)) = (Silent::default(), store_and_clock());
    let folder = Silent::folder();
    provider.offline.store(true, Ordering::SeqCst);
    for name in ["First", "Last"] {
        let rename = MailboxChange::Update {
            target: folder.id.clone(),
            seen: MailboxPlace::of(&folder),
            name: name.to_owned(),
            parent: None,
        };
        edit_mailbox(&provider, &store, &account(), worker(), TTL, name, &rename)
            .await
            .unwrap_err();
    }
    // The first waits until the server has the last: refused, that one would leave it to be made.
    let queue = store.list_pending_ops(account()).await.unwrap();
    let [first, last] = &queue[..] else {
        panic!("both wait: {queue:?}");
    };

    provider.offline.store(false, Ordering::SeqCst);
    provider.answers.store(true, Ordering::SeqCst);
    let report = drained(&provider, &store, &clock).await;
    assert_eq!(provider.made(), ["folder"]);
    assert_eq!(report.attempted.len(), 1);
    assert_eq!(report.attempted[0].id, last.id);
    assert_eq!(report.withdrawn.len(), 1);
    assert_eq!(report.withdrawn[0].id, first.id);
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
