//! A change of filing reaches the store's watcher, so a list kept by changed message follows it.

use engine_core::mail::MailState;
use engine_store::{ChangedMessages, MailChanged, MailListGrouping};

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
/// sent again, only where it is filed: the watcher names both, and the store says what became of
/// their conversations.
#[tokio::test]
async fn a_message_filed_elsewhere_is_told_to_the_watcher() {
    let provider = FakeMail::new(
        vec![
            mailbox("a", "Inbox", Some(MailboxRole::Inbox)),
            mailbox("z", "Archive", Some(MailboxRole::Archive)),
        ],
        vec![message("out", "a", "Leaves"), message("in", "z", "Returns")],
    )
    .then_changing_state(vec![filed("out", "z"), filed("in", "a")]);
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let told = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&told);
    store.watch_mail(Arc::new(move |change: &MailChanged| {
        heard.lock().unwrap().push(change.clone());
    }));
    for _ in 0..2 {
        told.lock().unwrap().clear();
        sync_mail(
            core::slice::from_ref(&provider),
            &store,
            &account(),
            worker(),
            Duration::from_mins(1),
            StreamTuning::new(0, 0),
            &IgnoreCommits,
        )
        .await;
    }

    let both = vec![key("in"), key("out")];
    let named = MailChanged {
        account: account(),
        messages: ChangedMessages::Keys(both.clone()),
    };
    assert_eq!(*told.lock().unwrap(), [named]);
    let inbox = [(account(), id("a"))];
    let changes = store
        .list_mail_changes(&inbox, MailListGrouping::Conversations, &account(), &both)
        .await;
    let changes = changes.unwrap();
    assert_eq!(changes.gone, [key("out")]);
    assert_eq!(changes.current[0].place.key, key("in"));
}
