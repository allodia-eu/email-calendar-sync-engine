use engine_core::{
    calendar::{BusyKind, UtcRange},
    time::UtcDateTime,
};
use engine_provider::{BusyUnknown, CalendarAddress};
use serde_json::{Value, json};

use super::{answer, pieces, read, why};

fn at(text: &str) -> UtcDateTime {
    UtcDateTime::parse_rfc3339(text).unwrap()
}

fn item(status: &str, zone: &str) -> Value {
    json!({
        "status": status,
        "start": { "dateTime": "2026-12-14T09:00:00.0000000", "timeZone": zone },
        "end": { "dateTime": "2026-12-14T10:00:00.0000000", "timeZone": zone },
    })
}

fn kinds(items: &[Value]) -> Result<Vec<BusyKind>, BusyUnknown> {
    answer(&json!({ "scheduleItems": items }))
        .map(|periods| periods.into_iter().map(|p| p.kind).collect())
        .map_err(|(reason, _)| reason)
}

#[test]
fn a_status_is_a_kind_and_an_unknown_one_is_busy() {
    assert_eq!(
        kinds(&[
            item("busy", "UTC"),
            item("Tentative", "UTC"),
            item("oof", "UTC"),
            item("workingElsewhere", "UTC"),
            item("unknown", "UTC"),
            item("somethingNew", "UTC"),
            item("free", "UTC"),
        ]),
        Ok(vec![
            BusyKind::Busy,
            BusyKind::Tentative,
            BusyKind::OutOfOffice,
            BusyKind::WorkingElsewhere,
            BusyKind::Busy,
            BusyKind::Busy,
        ])
    );
}

#[test]
fn an_item_that_cannot_be_read_leaves_the_person_unknown() {
    let mut inverted = item("busy", "UTC");
    inverted["end"]["dateTime"] = json!("2026-12-14T08:00:00.0000000");
    let mut no_status = item("busy", "UTC");
    no_status.as_object_mut().unwrap().remove("status");
    for bad in [
        item("busy", "Pacific Standard Time"),
        inverted,
        no_status,
        json!({ "status": "busy" }),
    ] {
        assert_eq!(
            kinds(&[item("busy", "UTC"), bad]),
            Err(BusyUnknown::NotAnswered)
        );
    }
    assert_eq!(answer(&json!({})), Err((BusyUnknown::NotAnswered, None)));
}

#[test]
fn an_empty_list_is_an_answer_and_a_zero_length_item_is_dropped() {
    assert_eq!(kinds(&[]), Ok(vec![]));
    let mut empty = item("busy", "UTC");
    empty["end"] = empty["start"].clone();
    assert_eq!(kinds(&[empty]), Ok(vec![]));
}

#[test]
fn a_code_is_kept_only_when_it_is_code_shaped() {
    assert_eq!(
        why(Some("5006")),
        (BusyUnknown::RangeTooLarge, Some("5006".to_owned()))
    );
    assert_eq!(why(None), (BusyUnknown::NotAnswered, None));
    // Free text is never kept, even in the code's place.
    assert_eq!(
        why(Some("No mailbox for bob@example.com")),
        (BusyUnknown::NotAnswered, None)
    );
}

#[test]
fn a_reply_is_read_per_asked_address_and_never_by_position() {
    let asked = [
        CalendarAddress::parse("a@example.com").unwrap(),
        CalendarAddress::parse("b@example.com").unwrap(),
    ];
    let reply = json!({ "value": [
        { "scheduleId": "B@example.com", "scheduleItems": [item("busy", "UTC")] },
        { "scheduleId": "stranger@example.com", "scheduleItems": [item("busy", "UTC")] },
        { "scheduleItems": [] },
    ]});
    let answers = read(&reply, &asked);
    assert_eq!(answers[0], Err((BusyUnknown::NotAnswered, None)));
    assert_eq!(answers[1].as_ref().unwrap().len(), 1);
    assert_eq!(read(&json!({}), &asked).len(), 2);
}

#[test]
fn a_range_is_cut_at_sixty_one_days_and_refused_past_eight_pieces() {
    let range = |from, to| UtcRange::new(at(from), at(to)).unwrap();
    assert_eq!(
        pieces(&range("2026-12-01T00:00:00Z", "2026-12-31T00:00:00Z"))
            .unwrap()
            .len(),
        1
    );
    let cut = pieces(&range("2026-12-01T00:00:00Z", "2027-02-02T00:00:00Z")).unwrap();
    assert_eq!(cut.len(), 2);
    assert_eq!(cut[0].end(), cut[1].start());
    assert!(pieces(&range("2026-01-01T00:00:00Z", "2028-01-01T00:00:00Z")).is_none());
}
