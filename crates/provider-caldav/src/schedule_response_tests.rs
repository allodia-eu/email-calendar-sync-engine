use super::*;

const STALWART: &str = include_str!("../tests/fixtures/free-busy-stalwart.xml");
const NEXTCLOUD: &str = include_str!("../tests/fixtures/free-busy-nextcloud-unknown.xml");

#[test]
fn a_stalwart_answer_is_read_per_recipient_in_the_order_the_server_wrote_it() {
    let replies = parse_schedule_response(STALWART).unwrap();
    let recipients: Vec<&str> = replies.iter().map(|r| r.recipient.as_str()).collect();
    assert_eq!(
        recipients,
        [
            "mailto:nobody@test.local",
            "mailto:alice@test.local",
            "mailto:bob@test.local",
            "mailto:carol@test.local"
        ]
    );
    assert_eq!(replies[0].code(), Some("3.7"));
    assert!(replies[0].calendar_data.is_none());
    assert_eq!(replies[1].code(), Some("2.0"));
    let data = replies[1].calendar_data.as_deref().unwrap();
    assert!(data.starts_with("BEGIN:VCALENDAR"), "{data}");
    assert!(data.contains("FREEBUSY;FBTYPE=BUSY:20260318T090000Z/20260318T100000Z"));
}

#[test]
fn a_prefixed_answer_with_plain_text_calendar_data_is_read_the_same() {
    let replies = parse_schedule_response(NEXTCLOUD).unwrap();
    assert_eq!(replies[1].recipient, "mailto:nobody@test.local");
    assert_eq!(replies[1].code(), Some("3.7"));
    assert!(
        replies[0]
            .calendar_data
            .as_deref()
            .unwrap()
            .contains("METHOD:REPLY")
    );
}

#[test]
fn only_the_code_of_a_status_is_kept() {
    let status = |text: &str| ScheduleReply {
        status: text.to_owned(),
        ..ScheduleReply::default()
    };
    assert_eq!(status("3.7;Invalid calendar user").code(), Some("3.7"));
    assert_eq!(status("2.0").code(), Some("2.0"));
    assert_eq!(status("5.1;mailto:someone@test.local").code(), Some("5.1"));
    // Text that does not open with a code is no code, so it is never kept for a log.
    assert_eq!(status("bob@test.local refused").code(), None);
    assert_eq!(status("").code(), None);
    assert_eq!(status("3.x;broken").code(), None);
}

#[test]
fn a_document_cut_short_is_an_error_not_a_shorter_answer() {
    let cut = &STALWART[..STALWART.len() / 2];
    assert!(parse_schedule_response(cut).is_err());
    assert!(parse_schedule_response("<not-xml").is_err());
}
