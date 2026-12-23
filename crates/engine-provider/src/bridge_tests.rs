//! The bridge's honesty: identical streams get identical terminal results, and only what a stream
//! proves is claimed.

use std::sync::Mutex;

use async_trait::async_trait;
use engine_core::{
    ids::AccountId,
    mail::Mailbox,
    sync::{JmapDataType, MailboxWindows, StampedCursor, SyncScope, SyncState},
};

use super::*;
use crate::{
    CalendarSync, CalendarWrites, Collected, Coverage, EmailChunk, EmailStream, ProviderResult,
    ScopeSync, Stopped,
    feed_test_support::{account, at, flagged, folder, key, message, moved, read, scope},
};

/// A `Provider` that replays one scripted stream per pass, and one answer per edit, and notes the
/// cursor each pass was given.
struct Scripted {
    capabilities: crate::Capabilities,
    scope: SyncScope,
    given: Mutex<Vec<Option<SyncState>>>,
    streams: Mutex<Vec<Vec<ProviderResult<EmailChunk>>>>,
    edits: Mutex<Vec<ProviderResult<MailEditReceipt>>>,
}

impl Scripted {
    fn streaming(chunks: Vec<EmailChunk>) -> Self {
        Self {
            capabilities: crate::Capabilities::none().with_mail().with_mail_writes(),
            scope: scope().scope().clone(),
            given: Mutex::default(),
            streams: Mutex::new(vec![chunks.into_iter().map(Ok).collect()]),
            edits: Mutex::new(Vec::new()),
        }
    }

    fn editing(edits: Vec<ProviderResult<MailEditReceipt>>) -> Self {
        Self {
            capabilities: crate::Capabilities::none().with_mail().with_mail_writes(),
            scope: scope().scope().clone(),
            given: Mutex::default(),
            streams: Mutex::new(Vec::new()),
            edits: Mutex::new(edits),
        }
    }
}

#[async_trait]
impl Provider for Scripted {
    fn connection_info(&self) -> crate::ConnectionInfo {
        crate::ConnectionInfo::new(self.capabilities)
    }

    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::JmapType {
            account: account.clone(),
            data_type: JmapDataType::Mailbox,
        }
    }

    fn email_scope(&self, _: &AccountId) -> SyncScope {
        self.scope.clone()
    }

    async fn sync_mailboxes(
        &self,
        _: &AccountId,
        _: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        Err(ProviderError::permanent("not scripted"))
    }

    fn stream_email<'a>(
        &'a self,
        _: &'a AccountId,
        cursor: Option<&'a SyncState>,
        _: MailboxWindows,
        _: usize,
        _: usize,
    ) -> EmailStream<'a> {
        self.given.lock().unwrap().push(cursor.cloned());
        let script = self.streams.lock().unwrap().remove(0);
        Box::pin(futures_util::stream::iter(script))
    }

    async fn edit_mail(&self, _: &AccountId, _: &MailEdit) -> ProviderResult<MailEditReceipt> {
        self.edits.lock().unwrap().remove(0)
    }
}
impl CalendarSync for Scripted {}
impl CalendarWrites for Scripted {}
impl crate::MailboxWrites for Scripted {}

async fn outcome(chunks: Vec<EmailChunk>) -> Result<Collected, PassFailure> {
    let bridged = Bridged::new(Scripted::streaming(chunks), account());
    read(bridged.mail_feed().unwrap(), &scope(), Some(&at("s1"))).await
}

/// A valid delta of one page: an arrival, a flag, a move and a destroy, and its cursor.
fn one_page_delta() -> Vec<EmailChunk> {
    vec![
        EmailChunk::additive(
            vec![message("m1")],
            vec![key("m4")],
            None,
            SyncState::new("s2"),
        )
        .with_patched(vec![flagged("m2"), moved("m3", "archive")]),
    ]
}

/// A delta of two pages, between which `m1` was flagged, `m3` moved back and `m5` arrived.
fn two_page_delta() -> Vec<EmailChunk> {
    let mut pages = one_page_delta();
    pages.push(
        EmailChunk::additive(vec![message("m5")], Vec::new(), None, SyncState::new("s3"))
            .with_patched(vec![flagged("m1"), moved("m3", "inbox")]),
    );
    pages
}

#[tokio::test]
async fn identical_inputs_get_identical_terminal_results() {
    let whole = outcome(one_page_delta()).await.unwrap();
    // The second page and the end are never delivered.
    let mut first_page = two_page_delta();
    first_page.truncate(1);
    let silent = outcome(first_page).await.unwrap();
    assert_eq!(whole, silent, "the bridge sees the same input");
    // And the result it gives both is the weaker one: progress, never exhausted.
    let Collected::Unfinished(partial) = whole else {
        panic!("a bridged delta never claims to be exhausted: {whole:?}");
    };
    assert_eq!(
        (
            partial.resume(),
            partial.why(),
            partial.seen().messages(),
            partial.seen().destroyed()
        ),
        (
            &at("s2"),
            Stopped::Unproven,
            &[message("m1")][..],
            &[key("m4")][..]
        )
    );
    assert_eq!(
        partial.seen().state_changes(),
        [flagged("m2"), moved("m3", "archive")]
    );
}

#[tokio::test]
async fn a_delta_of_two_pages_is_progress_through_the_second() {
    let Collected::Unfinished(partial) = outcome(two_page_delta()).await.unwrap() else {
        panic!("a bridged delta never claims to be exhausted");
    };
    assert_eq!(
        (partial.resume(), partial.why()),
        (&at("s3"), Stopped::Unproven)
    );
    assert_eq!(
        partial.seen().state_changes(),
        [flagged("m2"), flagged("m1"), moved("m3", "inbox")]
    );
}

#[tokio::test]
async fn an_explicit_early_end_is_reported_as_cut_short() {
    let mut chunks = one_page_delta();
    let last = chunks.pop().unwrap().with_cut_short();
    chunks.push(last);
    let Collected::Unfinished(partial) = outcome(chunks).await.unwrap() else {
        panic!("a cut-short delta is unfinished");
    };
    assert_eq!(
        (partial.resume(), partial.why()),
        (&at("s2"), Stopped::CutShort)
    );
}

#[tokio::test]
async fn a_reconcile_final_chunk_is_a_complete_snapshot_that_fell_back() {
    let chunks = vec![EmailChunk::reconcile_last(
        vec![message("m1")],
        vec![key("m1")],
        Some(1),
        SyncState::new("s9"),
    )];
    let collected = outcome(chunks).await.unwrap();
    let Collected::Finished(finished) = collected else {
        panic!("a final reconcile chunk finishes: {collected:?}");
    };
    assert!(matches!(
        finished.coverage(),
        Coverage::Everything {
            fell_back: true,
            ..
        }
    ));
    assert_eq!(finished.to(), &at("s9"));
}

#[tokio::test]
async fn a_stream_without_any_checkpoint_is_interrupted() {
    let chunks = vec![EmailChunk::additive_held(
        vec![message("m1")],
        Vec::new(),
        None,
    )];
    assert!(matches!(
        outcome(chunks).await,
        Err(PassFailure::Interrupted { last: None })
    ));
}

#[tokio::test]
async fn a_failure_mid_stream_keeps_its_class_and_yields_no_outcome() {
    let scripted = Scripted::streaming(one_page_delta());
    scripted.streams.lock().unwrap()[0].push(Err(ProviderError::authentication("expired")));
    let bridged = Bridged::new(scripted, account());
    let answer = read(bridged.mail_feed().unwrap(), &scope(), Some(&at("s1"))).await;
    assert!(
        matches!(&answer, Err(PassFailure::Failed(e))
            if e.class() == engine_core::error::FailureClass::Authentication),
        "{answer:?}"
    );
}

/// Neither a scope the feed does not offer nor a checkpoint of another scope or feed version
/// reaches the adapter: a pass that did would panic, since no stream is scripted.
#[tokio::test]
async fn a_scope_or_cursor_of_another_folder_is_refused_before_any_io() {
    let of = |mailbox: &str| {
        let folder = SyncScope::ImapMailbox {
            account: account(),
            mailbox: folder(mailbox),
        };
        FeedScope::new(folder, RAW_STATE_FEED)
    };
    let mut scripted = Scripted::editing(Vec::new());
    scripted.scope = of("INBOX").scope().clone();
    let bridged = Bridged::new(scripted, account());
    let feed = bridged.mail_feed().unwrap();
    assert_eq!(feed.scope_for(&folder("INBOX")), Some(of("INBOX")));
    assert_eq!(feed.scope_for(&folder("Archive")), None);

    let cursor = |scope: FeedScope| Checkpoint::new(scope, SyncState::new("v1;n5"));
    let other_version = FeedScope::new(of("INBOX").scope().clone(), RAW_STATE_FEED + 1);
    for (asked, from) in [
        (of("Archive"), None),
        (of("Archive"), Some(cursor(of("Archive")))),
        (of("INBOX"), Some(cursor(of("Archive")))),
        (of("INBOX"), Some(cursor(other_version))),
        (of("INBOX"), Some(at("s1"))),
    ] {
        let answer = read(feed, &asked, from.as_ref()).await;
        assert!(
            matches!(answer, Err(PassFailure::InvalidCursor)),
            "{answer:?}"
        );
    }
}

#[test]
fn a_provider_offers_only_what_it_serves() {
    let mut calendars = Scripted::editing(Vec::new());
    calendars.capabilities = crate::Capabilities::none();
    let bridged = Bridged::new(calendars, account());
    assert!(bridged.mail_feed().is_none() && bridged.mail_writes().is_none());

    let mut read_only = Scripted::editing(Vec::new());
    read_only.capabilities = crate::Capabilities::none().with_mail();
    let bridged = Bridged::new(read_only, account());
    assert!(bridged.mail_feed().is_some() && bridged.mail_writes().is_none());
}

#[test]
fn a_scope_that_holds_no_mail_lists_no_folder() {
    let mut scripted = Scripted::editing(Vec::new());
    scripted.scope = SyncScope::JmapType {
        account: account(),
        data_type: JmapDataType::Mailbox,
    };
    let bridged = Bridged::new(scripted, account());
    let feed = bridged.mail_feed().unwrap();
    assert_eq!(feed.scope_for(&folder("inbox")), None);
}

/// `Provider` promises that every failure but `needs_confirmation` means the write was not made.
#[tokio::test]
async fn a_bridged_write_is_unknown_exactly_where_the_provider_says_so() {
    let answers = vec![
        Ok(MailEditReceipt::new(key("m1"))),
        Err(ProviderError::needs_confirmation("answer lost")),
        Err(ProviderError::conflict("stateMismatch")),
        Err(ProviderError::permanent("forbidden")),
        Err(ProviderError::retryable("no connection")),
        Err(ProviderError::rate_limited("429", None)),
    ];
    let bridged = Bridged::new(Scripted::editing(answers), account());
    // One edit more than answers: the throttle ends the batch, so the last is never sent.
    let edits = vec![MailEdit::mark_seen(key("m1"), true); 7];
    let WriteEvidence::Partial(items) = bridged.mail_writes().unwrap().edit(&edits, None).await
    else {
        panic!("seven edits settle one by one");
    };
    let why: Vec<Result<bool, NotApplied>> = items
        .iter()
        .map(|(target, evidence)| {
            assert_eq!(*target, key("m1"));
            match evidence {
                WriteEvidence::Applied(_) => Ok(true),
                WriteEvidence::Unknown(_) => Ok(false),
                WriteEvidence::Unapplied(why, _) => Err(*why),
                WriteEvidence::Partial(_) => panic!("one edit has one answer"),
            }
        })
        .collect();
    assert_eq!(
        why,
        [
            Ok(true),
            Ok(false),
            Err(NotApplied::Stale),
            Err(NotApplied::Refused),
            Err(NotApplied::Refused),
            Err(NotApplied::Throttled),
            Err(NotApplied::NeverSent),
        ]
    );
    assert!(items[..2].iter().all(|(_, e)| e.forbids_replay()));
    assert!(items[2..].iter().all(|(_, e)| !e.forbids_replay()));
    assert!(WriteEvidence::Partial(items).forbids_replay());
}

#[tokio::test]
async fn a_bridged_account_applies_nothing_under_a_guard_it_cannot_carry() {
    // No answer scripted: an edit that reached the adapter would panic.
    let bridged = Bridged::new(Scripted::editing(Vec::new()), account());
    let edits = [MailEdit::mark_seen(key("m1"), true)];
    let writes = bridged.mail_writes().unwrap();
    let evidence = writes.edit(&edits, Some(&at("s1"))).await;
    assert!(matches!(
        evidence,
        WriteEvidence::Unapplied(NotApplied::Unsupported, _)
    ));
}

#[tokio::test]
async fn an_edit_without_a_credential_was_never_sent_and_ends_the_batch() {
    let refused = crate::CredentialFailure::not_permitted("not this origin").into_error();
    let bridged = Bridged::new(Scripted::editing(vec![Err(refused)]), account());
    let edits = vec![MailEdit::mark_seen(key("m1"), true); 2];
    let evidence = bridged.mail_writes().unwrap().edit(&edits, None).await;
    let WriteEvidence::Partial(items) = evidence else {
        panic!("two edits settle one by one");
    };
    assert_eq!(items.len(), 2);
    for (_, evidence) in items {
        assert!(
            matches!(&evidence, WriteEvidence::Unapplied(NotApplied::NeverSent, e)
                if e.is_credential_failure()),
            "{evidence:?}"
        );
    }
}

#[tokio::test]
async fn one_edit_is_answered_by_its_own_evidence() {
    let answer = Ok(MailEditReceipt::new(key("m1")));
    let bridged = Bridged::new(Scripted::editing(vec![answer]), account());
    assert_eq!(bridged.info().account, account());
    let edits = [MailEdit::mark_seen(key("m1"), true)];
    let evidence = bridged.mail_writes().unwrap().edit(&edits, None).await;
    assert!(
        matches!(evidence, WriteEvidence::Applied(_)),
        "{evidence:?}"
    );
}

/// The scope keys and cursors an earlier engine stored, one row for every shape of scope an adapter
/// constructs (`store-sqlite/tests/fixtures/README.md`).
fn stored() -> Vec<(String, SyncState)> {
    include_str!("../../store-sqlite/tests/fixtures/stored_scopes.jsonl")
        .lines()
        .map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let text = |field: &str| row[field].as_str().unwrap().to_owned();
            (text("scope_key"), SyncState::new(text("cursor")))
        })
        .collect()
}

fn bytes(scope: &FeedScope) -> String {
    serde_json::to_string(scope.scope()).unwrap()
}

/// The feed version stays beside the scope: one byte more in the stored key and the account is
/// fetched again from the start. Calendar, contact and DAV scopes are read by the same types,
/// though no feed offers them.
#[test]
fn every_stored_scope_and_cursor_comes_back_from_the_feed_types_unchanged() {
    let rows = stored();
    assert_ne!(rows.len(), 0);
    for (stored_key, cursor) in rows {
        let scope = FeedScope::new(serde_json::from_str(&stored_key).unwrap(), RAW_STATE_FEED);
        let checkpoint = Checkpoint::new(scope, cursor.clone());
        assert_eq!(bytes(checkpoint.scope()), stored_key);
        assert_eq!(checkpoint.state().as_str(), cursor.as_str());
        assert_eq!(checkpoint.scope().version(), RAW_STATE_FEED);
    }
}

/// A bridged adapter offers the scope its mail was stored under, and is handed its own cursor: the
/// stored one without the depth the sync layer stamps on it.
#[tokio::test]
async fn a_bridged_feed_continues_every_stored_mail_scope() {
    let mut continued = 0;
    for (stored_key, cursor) in stored() {
        let sync_scope: SyncScope = serde_json::from_str(&stored_key).unwrap();
        let holds_mail = matches!(
            &sync_scope,
            SyncScope::ImapMailbox { .. }
                | SyncScope::GraphFolder { .. }
                | SyncScope::GmailMessages { .. }
                | SyncScope::JmapType {
                    data_type: JmapDataType::Email,
                    ..
                }
        );
        if !holds_mail {
            continue;
        }
        let own = StampedCursor::parse(cursor).cursor().clone();
        let mut scripted = Scripted::streaming(one_page_delta());
        scripted.scope = sync_scope;
        let account = scripted.scope.account().clone();
        let bridged = Bridged::new(scripted, account);
        let feed = bridged.mail_feed().unwrap();
        let [offered] = &feed.scopes()[..] else {
            panic!("one scope each");
        };
        assert_eq!(bytes(offered), stored_key);
        let from = Checkpoint::new(offered.clone(), own.clone());
        let pass = read(feed, offered, Some(&from)).await;
        assert!(matches!(pass, Ok(Collected::Unfinished(_))), "{pass:?}");
        assert_eq!(*bridged.provider.given.lock().unwrap(), [Some(own)]);
        continued += 1;
    }
    assert_eq!(continued, 9);
}
