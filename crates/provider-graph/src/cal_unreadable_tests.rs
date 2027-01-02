//! An event Graph lists and this adapter cannot read is named beside the others, which are read.

use serde_json::{Value, json};

use super::*;
use crate::test_support::fake_client;

const LUNCH: &str = "after lunch";

/// `{ start, end }`: an hour from `start`, or as given when it is no time.
fn times(start: &str) -> Value {
    json!({
        "start": { "dateTime": start, "timeZone": "Europe/Amsterdam" },
        "end": { "dateTime": "2027-03-10T15:00:00.0000000", "timeZone": "Europe/Amsterdam" },
    })
}

const TWO: &str = "2027-03-10T14:00:00.0000000";

fn entry(id: &str, kind: &str, start: &str) -> Value {
    let mut entry = times(start);
    entry["id"] = id.into();
    entry["uid"] = format!("uid-{id}").into();
    entry["type"] = kind.into();
    entry["originalStartTimeZone"] = "Europe/Amsterdam".into();
    if kind == "seriesMaster" {
        entry["recurrence"] = json!({
            "pattern": { "type": "daily", "interval": 1 },
            "range": { "type": "numbered", "startDate": "2027-03-10", "numberOfOccurrences": 3 },
        });
    }
    if kind == "exception" {
        entry["seriesMasterId"] = "moved".into();
        entry["occurrenceId"] = "OID.moved.2027-03-11".into();
    }
    entry
}

/// One pass over `entries`, whose series are re-read as `times`, except `reread`.
async fn pass(entries: Vec<Value>, cursor: Option<&SyncState>) -> ProviderResult<ScopeSync<Event>> {
    let page = json!({
        "@odata.deltaLink": "https://graph.test/me/calendarView/delta?$deltatoken=x",
        "value": entries,
    });
    let client = fake_client(vec![
        ("calendarView/delta", page),
        ("/events/series?", times(TWO)),
        ("/events/moved?", times(TWO)),
        ("/events/reread?", times(LUNCH)),
    ]);
    let window = Horizon::new(
        "2027-03-01T00:00:00Z".parse().unwrap(),
        "2027-04-01T00:00:00Z".parse().unwrap(),
    );
    GraphCalendarProvider::new(client, TimeZoneId::iana("Europe/Amsterdam").unwrap())
        .sync_events(
            &AccountId::try_from("acct-1").unwrap(),
            &CalendarId::try_from("cal-1").unwrap(),
            cursor,
            window.unwrap(),
        )
        .await
}

/// A series is one entry, whichever part of it could not be read: what the re-read gave, or an
/// edited occurrence.
#[tokio::test]
async fn an_event_that_cannot_be_read_is_named_and_the_others_are_read() {
    let delta = cal_cursor::taken("https://graph.test/me/calendarView/delta?$deltatoken=w");
    for cursor in [None, Some(&delta)] {
        let entries = vec![
            entry("single", "singleInstance", TWO),
            entry("bad", "singleInstance", LUNCH),
            entry("series", "seriesMaster", TWO),
            entry("reread", "seriesMaster", TWO),
            entry("moved", "seriesMaster", TWO),
            entry("moved-1", "exception", LUNCH),
        ];
        let sync = pass(entries, cursor).await.unwrap();

        let read: Vec<&str> = sync
            .update
            .changed()
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(read, ["single", "series"]);
        let named: Vec<&str> = sync.unreadable().iter().map(|i| i.key().as_str()).collect();
        assert_eq!(named, ["bad", "moved", "reread"]);
        for item in sync.unreadable() {
            assert!(item.reason().contains("start dateTime"), "{item:?}");
            assert!(!item.reason().contains("lunch"), "{item:?}");
        }
        assert_eq!(sync.update.removed(), []);
        if let SyncUpdate::Snapshot { present, .. } = &sync.update {
            assert_eq!(present.len(), 5);
        }
        assert!(cal_cursor::link(&sync.next_cursor).is_some(), "it moves on");
    }
}

#[tokio::test]
async fn an_entry_without_a_usable_id_fails_the_pass() {
    for (kind, id) in [("singleInstance", "id"), ("exception", "seriesMasterId")] {
        let mut nameless = entry("bad", kind, LUNCH);
        nameless[id] = Value::Null;
        let pass = pass(vec![entry("single", "singleInstance", TWO), nameless], None).await;
        assert!(pass.is_err(), "{kind}");
    }
}
