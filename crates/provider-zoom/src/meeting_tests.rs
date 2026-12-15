use engine_core::calendar::EntryKind;
use engine_provider::MeetingKey;

use super::*;

const CREATED: &str = include_str!("../tests/fixtures/zoom-meeting-created.json");
const USER: &str = include_str!("../tests/fixtures/zoom-user-me.json");

fn request(title: &str, start: &str, end: &str) -> MeetingRequest {
    MeetingRequest {
        key: MeetingKey::new("k5x2q7m4n9b3v8c1z6l0p2w4r7").unwrap(),
        title: title.into(),
        start: start.parse().unwrap(),
        end: end.parse().unwrap(),
    }
}

#[test]
fn a_meeting_is_scheduled_at_its_start_for_its_minutes() {
    let body = body(&request(
        "Review",
        "2026-09-14T09:00:00Z",
        "2026-09-14T09:30:00Z",
    ));
    assert_eq!(
        body,
        json!({
            "topic": "Review",
            "type": 2,
            "start_time": "2026-09-14T09:00:00Z",
            "duration": 30,
        })
    );
}

#[test]
fn a_part_of_a_minute_counts_as_one_and_no_meeting_lasts_none() {
    let second = body(&request(
        "x",
        "2026-09-14T09:00:00Z",
        "2026-09-14T09:00:01Z",
    ));
    assert_eq!(second["duration"], 1);
    let none = body(&request(
        "x",
        "2026-09-14T09:00:00Z",
        "2026-09-14T09:00:00Z",
    ));
    assert_eq!(none["duration"], 1);
    let fraction = body(&request(
        "x",
        "2026-09-14T09:00:00.5Z",
        "2026-09-14T10:00:00Z",
    ));
    assert_eq!(fraction["start_time"], "2026-09-14T09:00:00Z");
    assert_eq!(fraction["duration"], 60);
}

#[test]
fn a_meeting_longer_than_a_day_has_no_fixed_time() {
    let day = body(&request(
        "x",
        "2026-09-14T09:00:00Z",
        "2026-09-15T09:00:00Z",
    ));
    assert_eq!(day["type"], 2);
    assert_eq!(day["duration"], 1440);
    let series = body(&request(
        "x",
        "2026-09-14T09:00:00Z",
        "2027-03-01T09:30:00Z",
    ));
    assert_eq!(series, json!({ "topic": "x", "type": 3 }));
}

#[test]
fn a_topic_is_cut_to_what_zoom_accepts_at_a_character() {
    let long = "é".repeat(300);
    let cut = body(&request(
        &long,
        "2026-09-14T09:00:00Z",
        "2026-09-14T09:30:00Z",
    ));
    assert_eq!(cut["topic"].as_str().unwrap().chars().count(), TOPIC_LIMIT);
    let padded = body(&request(
        "  Review ",
        "2026-09-14T09:00:00Z",
        "2026-09-14T09:30:00Z",
    ));
    assert_eq!(padded["topic"], "Review");
}

#[test]
fn the_answer_is_the_join_link_with_its_passcode_the_id_and_each_number_once() {
    let meeting = conference(&serde_json::from_str(CREATED).unwrap()).unwrap();
    let join = "https://zoom.us/j/85746065432?pwd=Xk9mQ2RtYk1aR1VvZz09.1";
    assert_eq!(meeting.key.as_str(), join);
    assert_eq!(meeting.service, Some(ConferenceService::Zoom));
    assert_eq!(meeting.origin, ConferenceOrigin::Attached);
    assert_eq!(meeting.label.as_deref(), Some("Zoom"));
    assert_eq!(meeting.meeting_id.as_deref(), Some("85746065432"));
    assert_eq!(meeting.join().map(ConferenceUri::as_str), Some(join));
    assert_eq!(
        meeting.entry_points[0].access.passcode.as_deref(),
        Some("q7W3pz")
    );

    let phones: Vec<_> = meeting.entry_points[1..].iter().collect();
    assert_eq!(phones.len(), 17);
    let first = phones[0];
    assert_eq!(first.kind, EntryKind::Phone);
    assert_eq!(first.uri.as_str(), "tel:+17193594580");
    assert_eq!(first.label.as_deref(), Some("+1 719 359 4580"));
    assert_eq!(first.description.as_deref(), Some("US"));
    assert_eq!(first.access.access_code.as_deref(), Some("85746065432"));
    assert_eq!(first.access.passcode.as_deref(), Some("462419"));
    assert_eq!(phones[2].description.as_deref(), Some("Tacoma, US"));
}

#[test]
fn the_host_s_start_link_is_never_kept() {
    let meeting = conference(&serde_json::from_str(CREATED).unwrap()).unwrap();
    let kept = format!("{meeting:?}");
    assert!(!kept.contains("zak="), "{kept}");
}

#[test]
fn a_meeting_without_a_passcode_or_numbers_is_its_link_alone() {
    let meeting = conference(&json!({
        "id": 85_746_065_432_u64,
        "join_url": "https://zoom.us/j/85746065432",
        "password": "",
    }))
    .unwrap();
    assert_eq!(meeting.entry_points.len(), 1);
    assert_eq!(meeting.entry_points[0].access.passcode, None);
    assert_eq!(conference(&json!({ "id": 1 })), None);
    assert_eq!(conference(&json!({ "join_url": "not a link" })), None);
}

#[test]
fn a_number_written_twice_is_one_way_in() {
    let number = json!({ "country_name": "Germany", "number": "+49 69 7104 9922" });
    let meeting = conference(&json!({
        "id": 85_746_065_432_u64,
        "join_url": "https://zoom.us/j/85746065432",
        "settings": { "global_dial_in_numbers": [number.clone(), number, { "number": "n/a" }] },
    }))
    .unwrap();
    assert_eq!(meeting.entry_points.len(), 2);
}

#[test]
fn an_id_is_read_from_a_zoom_link_only() {
    assert_eq!(
        id_in("https://us05web.zoom.us/j/85746065432?pwd=x").as_deref(),
        Some("85746065432")
    );
    assert_eq!(
        id_in("https://zoom.us/j/85746065432").as_deref(),
        Some("85746065432")
    );
    assert_eq!(id_in("https://zoom.us.example.com/j/85746065432"), None);
    assert_eq!(id_in("https://notzoom.us/j/85746065432"), None);
    assert_eq!(id_in("http://zoom.us/j/85746065432"), None);
    assert_eq!(id_in("https://zoom.us/my/someone"), None);
    assert_eq!(id_in("https://zoom.us/j/../users"), None);
    assert_eq!(id_in("https://zoom.us/j/"), None);
}

#[test]
fn the_signed_in_user_is_named_by_their_address() {
    assert_eq!(
        address(&serde_json::from_str(USER).unwrap()).as_deref(),
        Some("host@example.com")
    );
    assert_eq!(address(&json!({ "email": " " })), None);
}

#[test]
fn a_refusal_is_classified_by_its_status_and_names_only_the_code() {
    let invalid = refused(
        401,
        r#"{"code":124,"message":"Invalid access token."}"#,
        None,
    );
    assert_eq!(invalid.class(), FailureClass::Authentication);
    assert_eq!(invalid.detail(), "Zoom HTTP 401 (code 124)");
    let wait = core::time::Duration::from_secs(30);
    let limited = refused(429, "", Some(wait));
    assert_eq!(limited.class(), FailureClass::RateLimited);
    assert_eq!(limited.retry_after(), Some(wait.into()));
    assert_eq!(refused(503, "", None).class(), FailureClass::Retryable);
    let scope = refused(
        400,
        r#"{"code":4711,"message":"Review: does not contain scopes"}"#,
        None,
    );
    assert_eq!(scope.class(), FailureClass::Permanent);
    assert!(!scope.detail().contains("Review"), "{}", scope.detail());
}

#[test]
fn an_id_written_as_text_is_kept_only_with_a_meeting_id_s_shape() {
    let join = "https://zoom.us/j/85746065432";
    let read = |id: Value| {
        conference(&json!({ "id": id, "join_url": join }))
            .unwrap()
            .meeting_id
    };
    assert_eq!(read(json!("85746065432")).as_deref(), Some("85746065432"));
    assert_eq!(read(json!("../x")), None);
    assert_eq!(read(json!(true)), None);
}
