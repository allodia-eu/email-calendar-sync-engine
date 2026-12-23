//! A cursor an earlier engine stored still reads: one this adapter cannot read makes its listing
//! start over (`store-sqlite/tests/fixtures/README.md`).

use engine_core::sync::{SyncScope, SyncState};
use engine_provider::MessageDetail;

use crate::{cal_cursor, delta_link::delta_link, mail_cursor};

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
fn the_recorded_calendar_cursor_gives_its_delta_link() {
    let cursors = recorded(|scope| matches!(scope, SyncScope::GraphCalendar { .. }));
    let links: Vec<_> = cursors.iter().map(cal_cursor::link).collect();
    assert_eq!(
        links,
        [Some(
            "https://graph.microsoft.com/v1.0/me/calendars/AAMkAGI2TGuLCAL=/calendarView/\
             delta?$deltatoken=Y2Fs"
        )]
    );
}

#[test]
fn the_recorded_mail_and_contact_cursors_are_followed_as_they_are() {
    let mail = recorded(|scope| matches!(scope, SyncScope::GraphFolder { .. }));
    assert_eq!(mail.len(), 1);
    for cursor in &mail {
        assert_eq!(
            mail_cursor::link(cursor, MessageDetail::Full),
            Some(cursor.as_str())
        );
    }
    let contacts = recorded(|scope| {
        matches!(
            scope,
            SyncScope::GraphContacts { .. }
                | SyncScope::GraphDirectoryUsers { .. }
                | SyncScope::GraphOrgContacts { .. }
        )
    });
    assert_eq!(contacts.len(), 4);
    for cursor in &contacts {
        assert_eq!(delta_link(cursor.as_str()), Some(cursor.as_str()));
    }
}
