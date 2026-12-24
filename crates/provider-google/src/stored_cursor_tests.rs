//! A cursor an earlier engine stored still reads: one this adapter cannot read makes the scope
//! start over (`store-sqlite/tests/fixtures/README.md`). Its contact cursors are People's own
//! tokens, sent as they are.

use engine_core::{
    ids::CalendarId,
    sync::{SyncScope, SyncState},
};
use engine_provider::{PageToken, SyncKind};

use crate::{
    cal_fetch::events_page,
    cursor::GmailCursor,
    imap_cursor::{FolderMark, ImapCursor},
    test_support::{fake_client, json},
};

/// The cursors recorded for the scopes `reads` picks, as an earlier engine stored them.
fn recorded(reads: impl Fn(&SyncScope) -> bool) -> Vec<SyncState> {
    include_str!("../../store-sqlite/tests/fixtures/stored_scopes.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("a row"))
        .filter(|row| {
            let key = row["scope_key"].as_str().expect("a scope key");
            reads(&serde_json::from_str(key).expect("a scope"))
        })
        .map(|row| SyncState::new(row["cursor"].as_str().expect("a cursor")))
        .collect()
}

#[test]
fn the_recorded_mail_cursors_are_continued_each_by_its_own_mode() {
    let cursors = recorded(|scope| matches!(scope, SyncScope::GmailMessages { .. }));
    let api: Vec<_> = cursors.iter().map(GmailCursor::read).collect();
    let history = SyncState::new("987654");
    let backfill = GmailCursor::Backfill {
        history: history.clone(),
        lost: false,
        label: Some("INBOX".to_owned()),
        page: Some(PageToken::new("09876543210987654321")),
    };
    let restarted = |label: Option<&str>, page: Option<&str>| GmailCursor::Backfill {
        history: history.clone(),
        lost: true,
        label: label.map(str::to_owned),
        page: page.map(PageToken::new),
    };
    let listed = |lost| GmailCursor::Reconcile {
        history: history.clone(),
        lost,
    };
    let delta = GmailCursor::Delta {
        history: history.clone(),
    };
    assert_eq!(
        api,
        [
            Some(delta),
            Some(backfill),
            Some(listed(false)),
            None,
            Some(restarted(None, None)),
            Some(restarted(Some("INBOX"), Some("09876543210987654321"))),
            Some(listed(true)),
        ]
    );

    let imap: Vec<_> = cursors.iter().map(ImapCursor::read).collect();
    let mark = |uid_validity, uid_next, highest_modseq, exists| {
        Some(FolderMark {
            uid_validity,
            uid_next,
            highest_modseq,
            exists,
        })
    };
    let marks = [mark(1, 4392, 715_194, 4100), mark(2, 12, 715_001, 3), None];
    let over_imap = Some(ImapCursor(marks));
    assert_eq!(imap, [None, None, None, over_imap, None, None, None]);
}

/// A build from before a backfill could be marked read a historyId up to the label, the page token
/// or the end, and as digits alone. It must read a marked cursor as none, and start the backfill
/// over, and never as one that lost nothing.
#[test]
fn a_build_that_knows_no_mark_starts_a_marked_backfill_over() {
    let read_before_the_mark = |cursor: &str| {
        let history = match cursor.strip_prefix("backfill;h=") {
            Some(rest) => {
                let (head, _page) = rest.split_once(";p=")?;
                head.split_once(";l=").map_or(head, |(history, _)| history)
            }
            None => cursor.strip_prefix("reconcile;h=").unwrap_or(cursor),
        };
        let digits = !history.is_empty() && history.bytes().all(|b| b.is_ascii_digit());
        digits.then_some(())
    };
    let mut marked = 0;
    for cursor in recorded(|scope| matches!(scope, SyncScope::GmailMessages { .. })) {
        let Some(read) = GmailCursor::read(&cursor) else {
            continue;
        };
        let lost = matches!(
            read,
            GmailCursor::Backfill { lost: true, .. } | GmailCursor::Reconcile { lost: true, .. }
        );
        let before = read_before_the_mark(cursor.as_str());
        assert_eq!(before.is_none(), lost, "{cursor:?}");
        marked += usize::from(lost);
    }
    assert_eq!(marked, 3);
}

#[tokio::test]
async fn the_recorded_calendar_cursor_asks_for_a_delta() {
    let cursors = recorded(|scope| matches!(scope, SyncScope::GoogleCalendar { .. }));
    let [cursor] = &cursors[..] else {
        panic!("{cursors:?}");
    };
    let answer = json(r#"{"items": [], "nextSyncToken": "next"}"#);
    let client = fake_client(vec![("syncToken=CPDAlvWDx70CEPDAlvWDx70CGAU", answer)]);
    let calendar = CalendarId::try_from("team@example.com").unwrap();
    let page = events_page(&client, &calendar, Some(cursor), None, None)
        .await
        .unwrap()
        .page;
    assert_eq!(page.kind, SyncKind::Delta);
}
