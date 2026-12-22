//! A calendar cursor an earlier engine stored still reads: one this adapter cannot read makes the
//! calendar start over (`store-sqlite/tests/fixtures/README.md`). Its mail and contact cursors
//! are Graph's own links, followed as they are.

use engine_core::sync::{SyncScope, SyncState};

use crate::cal_cursor;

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
