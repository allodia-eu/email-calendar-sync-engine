//! A mail write whose answer was lost after the server made it: sent once, never again, reported
//! as unknown and not as failed, whether a caller waits for it or a drain runs it.

use engine_core::mail::{
    Label, LabelAxis, LabelColour, LabelRename, LabelSupport, MessageMetadata, Rgb,
};
use engine_provider::{
    HandOver, LabelChange, LabelReceipt, MailLabels, MailboxEdit, MailboxEditReceipt, MailboxWrites,
};
use engine_store::Confirmation;

use super::*;
use crate::{
    DraftPut, MailboxChange, SyncError, delete_draft_mail, edit_label, edit_mailbox, put_draft_mail,
};

const TTL: Duration = Duration::from_mins(1);

/// A server that makes every change and whose answers never arrive, until `answers` is set.
#[derive(Default)]
pub(super) struct Silent {
    made: Mutex<Vec<String>>,
    pub(super) answers: AtomicBool,
    /// Whether nothing reaches the server at all.
    pub(super) offline: AtomicBool,
}

impl Silent {
    fn make(&self, what: impl Into<String>) -> ProviderResult<()> {
        if self.offline.load(Ordering::SeqCst) {
            return Err(ProviderError::retryable("no network"));
        }
        self.made.lock().unwrap().push(what.into());
        if self.answers.load(Ordering::SeqCst) {
            return Ok(());
        }
        Err(ProviderError::needs_confirmation("the reply never came"))
    }

    pub(super) fn made(&self) -> Vec<String> {
        self.made.lock().unwrap().clone()
    }

    /// The account's one folder.
    pub(super) fn folder() -> Mailbox {
        mailbox("f1", "Old", None)
    }
}

#[async_trait::async_trait]
impl Provider for Silent {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(Capabilities::none().with_mail().with_mailbox_writes())
    }

    async fn sync_mailboxes(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        Ok(ScopeSync::new(
            SyncUpdate::snapshot(vec![Self::folder()], BTreeSet::new()),
            SyncState::new("tree"),
        ))
    }

    async fn submit_email(
        &self,
        _account: &AccountId,
        draft: &Draft,
        hand_over: &HandOver<'_>,
    ) -> ProviderResult<SubmissionReceipt> {
        let handed_over = hand_over.commit().await?;
        self.make("send")?;
        Ok(SubmissionReceipt::filed(
            ProviderKey::new("sent-1").unwrap(),
            draft.message_id.clone(),
            &handed_over,
        ))
    }

    async fn edit_mail(
        &self,
        _account: &AccountId,
        edit: &MailEdit,
    ) -> ProviderResult<MailEditReceipt> {
        self.make(format!("edit {edit:?}"))?;
        Ok(MailEditReceipt::new(edit.target().clone()))
    }

    async fn report_message(
        &self,
        _account: &AccountId,
        report: &MessageReport,
    ) -> ProviderResult<ReportReceipt> {
        self.make("report")?;
        Ok(ReportReceipt::new(report.target.clone()))
    }

    async fn put_draft(
        &self,
        _account: &AccountId,
        draft: &Draft,
        _replacing: Option<&ProviderKey>,
        _metadata: &MessageMetadata,
    ) -> ProviderResult<DraftReceipt> {
        self.make(format!("draft {}", draft.subject))?;
        Ok(DraftReceipt::stored(ProviderKey::new("draft-1").unwrap()))
    }

    async fn delete_draft(&self, _account: &AccountId, _draft: &ProviderKey) -> ProviderResult<()> {
        self.make("draft removal")
    }

    fn mail_labels(&self) -> Option<&dyn MailLabels> {
        Some(self)
    }
}

impl CalendarSync for Silent {}

impl CalendarWrites for Silent {}

#[async_trait::async_trait]
impl MailboxWrites for Silent {
    async fn edit_mailbox(
        &self,
        _account: &AccountId,
        _edit: &MailboxEdit,
    ) -> ProviderResult<MailboxEditReceipt> {
        self.make("folder")?;
        Ok(MailboxEditReceipt::removed())
    }
}

#[async_trait::async_trait]
impl MailLabels for Silent {
    fn label_support(&self, _account: &AccountId) -> LabelSupport {
        LabelSupport::listed(LabelAxis::Category, LabelRename::Retag, vec![red()])
    }

    async fn list_labels(&self, _account: &AccountId) -> ProviderResult<Vec<Label>> {
        Ok(Vec::new())
    }

    async fn change_label(
        &self,
        _account: &AccountId,
        change: &LabelChange,
    ) -> ProviderResult<LabelReceipt> {
        self.make(format!("label {change:?}"))?;
        Ok(LabelReceipt::new(None))
    }
}

pub(super) fn red() -> LabelColour {
    LabelColour::new(Rgb::new(0xe7, 0x48, 0x56))
}

pub(super) fn store_and_clock() -> (SqliteStore<ManualClock>, ManualClock) {
    let clock = clock();
    (SqliteStore::open_in_memory(clock.clone()).unwrap(), clock)
}

pub(super) fn target() -> ProviderKey {
    ProviderKey::new("m1").unwrap()
}

fn composing(subject: &str) -> Draft {
    Draft::new(
        MessageIdHeader::new("compose-1@test.local").unwrap(),
        EmailAddress::new("alice@test.local"),
        vec![EmailAddress::new("bob@test.local")],
        subject,
        "body",
    )
}

fn new_folder() -> MailboxChange {
    MailboxChange::Create {
        name: "Projects".to_owned(),
        parent: None,
    }
}

fn new_label() -> LabelChange {
    LabelChange::Create {
        name: "Work".to_owned(),
        colour: Some(red()),
    }
}

fn report() -> MessageReport {
    MessageReport::new(
        target(),
        ReportVerdict::Junk,
        MailboxId::try_from("Junk").unwrap(),
    )
}

fn json(value: &impl serde::Serialize) -> serde_json::Value {
    serde_json::to_value(value).unwrap()
}

/// Queues `payload` offline, loses the answer to its one attempt, and drains for two days more.
async fn a_drain_makes_it_once(kind: PendingOpKind, payload: serde_json::Value) {
    let (provider, (store, clock)) = (Silent::default(), store_and_clock());
    let op = store
        .enqueue_pending_op(
            account(),
            PendingOp::new(
                IdempotencyKey::new("queued-offline").unwrap(),
                kind,
                ResourceKey::new("resource").unwrap(),
                payload,
            ),
        )
        .await
        .unwrap();

    let report = drain_outbox(&provider, &store, &account(), worker(), TTL)
        .await
        .unwrap();
    assert_eq!(report.attempted.len(), 1);
    assert_eq!(report.attempted[0].kind, kind);
    assert_eq!(
        report.attempted[0].outcome,
        DrainOutcome::AwaitingConfirmation {
            detail: "the reply never came".to_owned()
        }
    );
    for _ in 0..4 {
        clock.advance(Duration::from_hours(12));
        let later = drain_outbox(&provider, &store, &account(), worker(), TTL)
            .await
            .unwrap();
        assert!(later.is_idle(), "{later:?}");
    }
    assert_eq!(provider.made().len(), 1, "{:?}", provider.made());

    // Words that may exist nowhere else are kept for the host; any other change is let go.
    let held = kind == PendingOpKind::MailDraftPut;
    assert_eq!(
        store.pending_op_state(op).await.unwrap(),
        Some(if held {
            PendingOpState::NeedsConfirmation
        } else {
            PendingOpState::Cancelled
        })
    );
    let listed = store.list_pending_ops(account()).await.unwrap();
    assert_eq!(listed.len(), usize::from(held));
}

#[tokio::test]
async fn a_queued_message_change_is_made_once() {
    let edit = MailEdit::set_flagged(target(), true);
    a_drain_makes_it_once(PendingOpKind::MailEdit, json(&edit)).await;
}

#[tokio::test]
async fn a_queued_report_is_made_once() {
    a_drain_makes_it_once(PendingOpKind::MailReport, json(&report())).await;
}

#[tokio::test]
async fn a_queued_draft_save_is_made_once() {
    let put = DraftPut {
        draft: composing("v1"),
        replacing: None,
        metadata: MessageMetadata::default(),
    };
    a_drain_makes_it_once(PendingOpKind::MailDraftPut, json(&put)).await;
}

#[tokio::test]
async fn a_queued_draft_removal_is_made_once() {
    a_drain_makes_it_once(PendingOpKind::MailDraftDelete, json(&target())).await;
}

#[tokio::test]
async fn a_queued_folder_change_is_made_once() {
    a_drain_makes_it_once(PendingOpKind::MailboxEdit, json(&new_folder())).await;
}

#[tokio::test]
async fn a_queued_label_change_is_made_once() {
    a_drain_makes_it_once(PendingOpKind::MailLabelEdit, json(&new_label())).await;
}

/// Every driver a caller waits on answers with the provider's own word that the change may have
/// been made, and leaves nothing for a drain to run.
#[tokio::test]
async fn a_caller_is_told_that_the_change_may_have_been_made() {
    let (provider, (store, clock)) = (Silent::default(), store_and_clock());
    let (p, s, a) = (&provider, &store, &account());
    let edit = MailEdit::set_flagged(target(), true);
    let answers = [
        edit_mail(p, s, a, worker(), TTL, "edit", &edit).await.err(),
        crate::report_message(p, s, a, worker(), TTL, "report", &report())
            .await
            .err(),
        put_draft_mail(
            p,
            s,
            a,
            worker(),
            TTL,
            &composing("v1"),
            None,
            &MessageMetadata::default(),
        )
        .await
        .err(),
        delete_draft_mail(p, s, a, worker(), TTL, &target())
            .await
            .err(),
        edit_mailbox(p, s, a, worker(), TTL, "folder", &new_folder())
            .await
            .err(),
        edit_label(p, s, a, worker(), TTL, "label", &new_label())
            .await
            .err(),
    ];
    for (n, answer) in answers.into_iter().enumerate() {
        let Some(SyncError::Provider(err)) = answer else {
            panic!("write {n}: expected the provider's answer, got {answer:?}");
        };
        assert!(err.requires_confirmation(), "write {n}: {err}");
    }

    clock.advance(Duration::from_hours(48));
    let drained = drain_outbox(p, s, a, worker(), TTL).await.unwrap();
    assert!(drained.is_idle(), "{drained:?}");
    assert_eq!(provider.made().len(), 6);
}

/// Pressing Save again after an unknown save is the person's own repeat, so it is sent, the same
/// text included; the save it replaces no longer waits for an answer.
#[tokio::test]
async fn a_draft_saved_again_replaces_the_save_nobody_answered() {
    let (provider, (store, _clock)) = (Silent::default(), store_and_clock());
    let account = account();
    let save = async |subject: &str| {
        put_draft_mail(
            &provider,
            &store,
            &account,
            worker(),
            TTL,
            &composing(subject),
            None,
            &MessageMetadata::default(),
        )
        .await
    };
    save("v1").await.unwrap_err();
    save("v1").await.unwrap_err();
    assert_eq!(provider.made(), ["draft v1", "draft v1"]);
    assert_eq!(
        store.list_pending_ops(account.clone()).await.unwrap().len(),
        1
    );

    provider.answers.store(true, Ordering::SeqCst);
    save("v2").await.unwrap();
    assert_eq!(provider.made().len(), 3);
    assert_eq!(store.list_pending_ops(account.clone()).await.unwrap(), []);
}

/// A removal nobody answered can be asked for again.
#[tokio::test]
async fn a_draft_removal_can_be_asked_for_again() {
    let (provider, (store, _clock)) = (Silent::default(), store_and_clock());
    let remove =
        async || delete_draft_mail(&provider, &store, &account(), worker(), TTL, &target()).await;
    remove().await.unwrap_err();
    provider.answers.store(true, Ordering::SeqCst);
    remove().await.unwrap();
    assert_eq!(provider.made().len(), 2);
}

/// The host's answer for a held save: it was not stored, so the drain stores the words it kept.
#[tokio::test]
async fn a_held_draft_save_goes_out_again_when_the_host_says_it_was_not_stored() {
    let (provider, (store, _clock)) = (Silent::default(), store_and_clock());
    put_draft_mail(
        &provider,
        &store,
        &account(),
        worker(),
        TTL,
        &composing("v1"),
        None,
        &MessageMetadata::default(),
    )
    .await
    .unwrap_err();
    let held = store.list_pending_ops(account()).await.unwrap()[0].id;
    store
        .confirm_pending_op(account(), held, Confirmation::NotDelivered)
        .await
        .unwrap();
    provider.answers.store(true, Ordering::SeqCst);
    let report = drain_outbox(&provider, &store, &account(), worker(), TTL)
        .await
        .unwrap();
    assert_eq!(report.attempted[0].outcome, DrainOutcome::Succeeded);
    assert_eq!(provider.made(), ["draft v1", "draft v1"]);
}
