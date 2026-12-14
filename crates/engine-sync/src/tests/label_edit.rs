//! Label list changes through the outbox: sent and read back into the store, parked while
//! offline, refused before queueing when the account cannot hold them, serialised per label.

use engine_core::mail::{
    Category, Label, LabelAxis, LabelColour, LabelId, LabelRename, LabelSupport, Rgb,
};
use engine_provider::{LabelChange, LabelReceipt, MailLabels, MailboxWrites};

use super::*;
use crate::edit_label;

/// A Microsoft-shaped account: a listed set of categories, renamed by re-tagging.
struct Categories {
    listed: Mutex<Vec<Label>>,
    /// Calls left to refuse as unreachable.
    offline: Mutex<u32>,
    /// Every change that reached the account, in order.
    sent: Mutex<Vec<LabelChange>>,
    /// Whether the list itself can be read.
    list_works: AtomicBool,
    keeps_a_list: bool,
}

fn category(name: &str) -> LabelId {
    LabelId::Category(Category::new(name).unwrap())
}

fn red() -> LabelColour {
    LabelColour::new(Rgb::new(0xe7, 0x48, 0x56))
}

impl Categories {
    fn new() -> Self {
        Self {
            listed: Mutex::new(vec![Label::new(category("Work"), "Work")]),
            offline: Mutex::new(0),
            sent: Mutex::new(Vec::new()),
            list_works: AtomicBool::new(true),
            keeps_a_list: true,
        }
    }

    fn offline_for(self, calls: u32) -> Self {
        *self.offline.lock().unwrap() = calls;
        self
    }

    fn sent(&self) -> Vec<LabelChange> {
        self.sent.lock().unwrap().clone()
    }

    fn names(&self) -> Vec<String> {
        self.listed
            .lock()
            .unwrap()
            .iter()
            .map(|label| label.name.clone())
            .collect()
    }
}

#[async_trait::async_trait]
impl Provider for Categories {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(Capabilities::none().with_mail())
    }

    async fn sync_mailboxes(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        Ok(ScopeSync::new(
            SyncUpdate::snapshot(Vec::new(), BTreeSet::new()),
            SyncState::new("tree"),
        ))
    }

    fn mail_labels(&self) -> Option<&dyn MailLabels> {
        Some(self)
    }
}

impl CalendarSync for Categories {}

impl CalendarWrites for Categories {}

impl MailboxWrites for Categories {}

#[async_trait::async_trait]
impl MailLabels for Categories {
    fn label_support(&self, _account: &AccountId) -> LabelSupport {
        if self.keeps_a_list {
            LabelSupport::listed(LabelAxis::Category, LabelRename::Retag, vec![red()])
        } else {
            LabelSupport::keywords()
        }
    }

    async fn list_labels(&self, _account: &AccountId) -> ProviderResult<Vec<Label>> {
        if !self.list_works.load(Ordering::SeqCst) {
            return Err(ProviderError::retryable("no network"));
        }
        Ok(self.listed.lock().unwrap().clone())
    }

    async fn change_label(
        &self,
        _account: &AccountId,
        change: &LabelChange,
    ) -> ProviderResult<LabelReceipt> {
        {
            let mut left = self.offline.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err(ProviderError::retryable("no network"));
            }
        }
        self.sent.lock().unwrap().push(change.clone());
        let mut listed = self.listed.lock().unwrap();
        Ok(match change {
            LabelChange::Create { name, colour } => {
                let id = category(name);
                listed.push(Label::new(id.clone(), name.clone()).with_colour(*colour));
                LabelReceipt::new(Some(id))
            }
            LabelChange::Rename { target, name } => {
                let id = category(name);
                let label = listed.iter_mut().find(|l| &l.id == target).unwrap();
                label.id = id.clone();
                label.name = name.clone();
                LabelReceipt::new(Some(id))
            }
            LabelChange::Recolour { target, colour } => {
                listed.iter_mut().find(|l| &l.id == target).unwrap().colour = *colour;
                LabelReceipt::new(Some(target.clone()))
            }
            LabelChange::Delete { target } => {
                listed.retain(|l| &l.id != target);
                LabelReceipt::new(None)
            }
            _ => unreachable!("the fake knows every change"),
        })
    }
}

async fn change<P: Provider>(
    provider: &P,
    store: &SqliteStore<ManualClock>,
    idempotency: &str,
    change: &LabelChange,
) -> Result<crate::LabelEditOutcome, crate::SyncError> {
    edit_label(
        provider,
        store,
        &account(),
        worker(),
        Duration::from_mins(1),
        idempotency,
        change,
    )
    .await
}

fn create(name: &str) -> LabelChange {
    LabelChange::Create {
        name: name.into(),
        colour: Some(red()),
    }
}

#[tokio::test]
async fn a_new_label_is_made_and_the_stored_list_shows_it_at_once() {
    let provider = Categories::new();
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    assert_eq!(store.account_labels(&account()).await.unwrap(), vec![]);

    let outcome = change(&provider, &store, "create-home", &create("Home"))
        .await
        .unwrap();

    assert_eq!(outcome.label, Some(category("Home")));
    assert_eq!(
        store.pending_op_state(outcome.op).await.unwrap(),
        Some(PendingOpState::Succeeded)
    );
    let stored = store.account_labels(&account()).await.unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1].name, "Home");
    assert_eq!(stored[1].colour, Some(red()));
}

#[tokio::test]
async fn a_change_the_account_cannot_hold_is_refused_before_anything_is_queued() {
    let provider = Categories::new();
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let blank = create(" ");
    let other_axis = LabelChange::Delete {
        target: LabelId::Keyword(Keyword::new("tag").unwrap()),
    };

    for refused in [&blank, &other_axis] {
        let err = change(&provider, &store, "refused", refused)
            .await
            .expect_err("refused");
        assert!(
            matches!(err, crate::SyncError::Provider(ref e) if e.class() == FailureClass::InvalidState)
        );
    }
    assert_eq!(provider.sent(), []);
    assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
}

#[tokio::test]
async fn an_account_with_no_labels_refuses_a_change() {
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let err = change(&Bare, &store, "create", &create("Home"))
        .await
        .expect_err("no labels");
    assert!(
        matches!(err, crate::SyncError::Provider(ref e) if e.class() == FailureClass::InvalidState)
    );
    assert_eq!(store.list_pending_ops(account()).await.unwrap(), []);
}

/// A provider with no labels at all.
struct Bare;

#[async_trait::async_trait]
impl Provider for Bare {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(Capabilities::none().with_mail())
    }
}

impl CalendarSync for Bare {}

impl CalendarWrites for Bare {}

impl MailboxWrites for Bare {}

#[tokio::test]
async fn a_change_made_offline_goes_out_when_the_drain_finds_the_account() {
    let provider = Categories::new().offline_for(1);
    let (store, clock) = drain::store_and_clock();

    let err = change(&provider, &store, "create-home", &create("Home"))
        .await
        .expect_err("offline");
    assert!(matches!(err, crate::SyncError::Provider(ref e) if e.is_retryable()));
    assert_eq!(provider.sent(), []);
    assert_eq!(store.list_pending_ops(account()).await.unwrap().len(), 1);

    clock.advance(Duration::from_hours(1));
    let report = drain_outbox(
        &provider,
        &store,
        &account(),
        worker(),
        Duration::from_mins(1),
    )
    .await
    .unwrap();

    assert_eq!(report.attempted.len(), 1);
    assert_eq!(report.attempted[0].kind, PendingOpKind::LabelEdit);
    assert_eq!(report.attempted[0].outcome, DrainOutcome::Succeeded);
    assert_eq!(provider.names(), ["Work", "Home"]);
    assert_eq!(
        store.account_labels(&account()).await.unwrap().len(),
        2,
        "the drained change refreshed the stored list"
    );
}

#[tokio::test]
async fn a_retried_change_is_not_sent_twice() {
    let provider = Categories::new();
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let rename = LabelChange::Rename {
        target: category("Work"),
        name: "Clients".into(),
    };
    change(&provider, &store, "rename", &rename).await.unwrap();
    // The same user action again: same key, so the settled op answers.
    let _ = change(&provider, &store, "rename", &rename).await;
    assert_eq!(provider.sent().len(), 1);
}

#[tokio::test]
async fn a_list_that_cannot_be_read_after_a_change_does_not_undo_the_change() {
    let provider = Categories::new();
    provider.list_works.store(false, Ordering::SeqCst);
    let store = SqliteStore::open_in_memory(clock()).unwrap();

    let outcome = change(&provider, &store, "create-home", &create("Home"))
        .await
        .unwrap();

    assert_eq!(
        store.pending_op_state(outcome.op).await.unwrap(),
        Some(PendingOpState::Succeeded)
    );
    assert_eq!(store.account_labels(&account()).await.unwrap(), vec![]);
}

#[tokio::test]
async fn every_mail_pass_refreshes_the_stored_list() {
    let provider = Categories::new();
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let who = account();
    let pass = || {
        sync_mail(
            core::slice::from_ref(&provider),
            &store,
            &who,
            worker(),
            Duration::from_mins(1),
            StreamTuning::new(0, 0),
            &IgnoreCommits,
        )
    };

    assert!(pass().await.account_steps.is_ok());
    assert_eq!(store.account_labels(&account()).await.unwrap().len(), 1);

    provider
        .listed
        .lock()
        .unwrap()
        .push(Label::new(category("Home"), "Home"));
    assert!(pass().await.account_steps.is_ok());
    assert_eq!(store.account_labels(&account()).await.unwrap().len(), 2);

    // A list that cannot be read leaves the stored one and the pass alike.
    provider.list_works.store(false, Ordering::SeqCst);
    provider.listed.lock().unwrap().clear();
    assert!(
        pass().await.account_steps.is_ok(),
        "the pass does not fail on the list"
    );
    assert_eq!(store.account_labels(&account()).await.unwrap().len(), 2);
}

#[tokio::test]
async fn an_account_that_keeps_no_list_stores_none() {
    let mut provider = Categories::new();
    provider.keeps_a_list = false;
    let store = SqliteStore::open_in_memory(clock()).unwrap();
    let report = sync_mail(
        core::slice::from_ref(&provider),
        &store,
        &account(),
        worker(),
        Duration::from_mins(1),
        StreamTuning::new(0, 0),
        &IgnoreCommits,
    )
    .await;
    assert!(report.account_steps.is_ok(), "{report:?}");
    assert_eq!(store.account_labels(&account()).await.unwrap(), vec![]);
}

#[test]
fn a_change_to_one_label_serialises_on_that_label() {
    // Two changes to "Work" share a resource and so run one after the other; a create does not
    // collide with them.
    let key = |change: &LabelChange| super::super::outbox::label_resource(change);
    let rename = LabelChange::Rename {
        target: category("Work"),
        name: "Clients".into(),
    };
    let delete = LabelChange::Delete {
        target: category("Work"),
    };
    assert_eq!(key(&rename), key(&delete));
    assert_ne!(key(&rename), key(&create("Home")));
}
