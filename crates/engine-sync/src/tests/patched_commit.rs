//! A change of filing reaches the observer, so a list kept by changed message follows it.

use engine_core::mail::MailState;

use super::*;

fn id(name: &str) -> MailboxId {
    MailboxId::try_from(name).unwrap()
}

fn filed(message: &str, mailbox: &str) -> MailStateChange {
    let state = MailState::with_keywords(BTreeSet::new());
    let state = state.filed_in(Memberships::of_one(id(mailbox)));
    MailStateChange::new(key(message), state)
}

/// Another client archives one conversation and puts another back in the Inbox. Neither message is
/// sent again, only where it is filed: the commit names both, and the store says what became of
/// their conversations.
#[tokio::test]
async fn a_message_filed_elsewhere_is_named_by_its_commit() {
    let provider = FakeMail::new(
        vec![
            mailbox("a", "Inbox", Some(MailboxRole::Inbox)),
            mailbox("z", "Archive", Some(MailboxRole::Archive)),
        ],
        vec![message("out", "a", "Leaves"), message("in", "z", "Returns")],
    )
    .then_changing_state(vec![filed("out", "z"), filed("in", "a")]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let commits = Mutex::new(Vec::new());
    let observer = |commit: &SyncCommit<'_>| {
        let keys: Vec<_> = commit.changed_keys().cloned().collect();
        let told = (commit.upserted.len(), commit.is_empty(), keys);
        commits.lock().unwrap().push(told);
    };
    for _ in 0..2 {
        commits.lock().unwrap().clear();
        sync_mail(
            core::slice::from_ref(&provider),
            &store,
            &account(),
            worker(),
            Duration::from_mins(1),
            StreamTuning::new(0, 0),
            &observer,
        )
        .await;
    }

    let told = commits.into_inner().unwrap();
    let named: Vec<_> = told.iter().filter(|(_, empty, _)| !empty).collect();
    let both = vec![key("out"), key("in")];
    assert_eq!(named, [&(0, false, both.clone())]);
    let inbox = [(account(), id("a"))];
    let changes = store.conversations_of(&inbox, &account(), &both).await;
    let changes = changes.unwrap();
    assert_eq!(changes.gone, [key("out")]);
    assert_eq!(changes.current[0].place.key, key("in"));
}
