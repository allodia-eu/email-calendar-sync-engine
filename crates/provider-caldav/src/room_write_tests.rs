//! A room or other resource invited to a meeting is written with the `CUTYPE` that says so, on
//! create and on an invitee patch, and reads back as the kind it was written as.

use engine_core::calendar::ParticipantKind;

use super::*;

fn room(address: &str, kind: ParticipantKind) -> Invitee {
    Invitee::required(SchedulingIdentity::new(
        CalendarAddress::parse(address).unwrap(),
    ))
    .with_kind(kind)
}

fn owner() -> SchedulingIdentity {
    SchedulingIdentity::new(CalendarAddress::parse("owner@example.com").unwrap())
}

#[tokio::test]
async fn a_room_and_a_resource_are_created_with_their_cutype_and_read_back_as_such() {
    let exec = Replay::new(vec![wrote(201, Some("\"v1\""))]);
    let draft = draft().meeting(MeetingDraft::new(
        owner(),
        vec![
            room("boardroom@example.com", ParticipantKind::Location),
            room("projector@example.com", ParticipantKind::Resource),
        ],
    ));
    create_event(
        &exec,
        crate::dav_ids::DavEventId::from(crate::test_support::dav(CANONICAL)),
        &draft,
    )
    .await
    .unwrap();

    let body = exec.writes()[0].body.replace("\r\n ", "");
    assert!(body.contains("ATTENDEE;CUTYPE=ROOM;ROLE="), "{body}");
    assert!(body.contains("ATTENDEE;CUTYPE=RESOURCE;ROLE="), "{body}");

    let read = engine_ical::parse_calendar_object(&body, href(), calendar()).unwrap();
    let kind_of = |address: &str| {
        read.participants
            .iter()
            .find(|who| who.email.as_deref() == Some(address))
            .and_then(|who| who.kind.clone())
    };
    assert_eq!(
        kind_of("boardroom@example.com"),
        Some(ParticipantKind::Location)
    );
    assert_eq!(
        kind_of("projector@example.com"),
        Some(ParticipantKind::Resource)
    );
}

#[tokio::test]
async fn an_invitee_patch_states_the_kind_of_an_invitee_it_adds_or_updates() {
    let exec = Replay::new(vec![wrote(204, Some("\"v2\""))]);
    let mut base = stored(Some("\"v1\""));
    base.raw_ical = Some(RawIcal::new(BODY.replace(
        "SUMMARY:Old\r\n",
        "SUMMARY:Old\r\nORGANIZER:mailto:owner@example.com\r\n\
         ATTENDEE;CUTYPE=INDIVIDUAL;PARTSTAT=ACCEPTED:mailto:boardroom@example.com\r\n",
    )));
    let patch = EventPatch::new(stamp()).invitees(
        InviteePatch::new()
            .upsert(room("boardroom@example.com", ParticipantKind::Location))
            .upsert(room("annexe@example.com", ParticipantKind::Location)),
    );
    let edit = EventEdit::new(&base, PatchTarget::Series, patch);

    patch_event(&exec, &base, &edit).await.unwrap();

    let body = exec.writes()[0].body.replace("\r\n ", "");
    assert!(
        body.contains("PARTSTAT=ACCEPTED;CUTYPE=ROOM;ROLE=REQ-PARTICIPANT:mailto:boardroom"),
        "an updated invitee changes kind and keeps its reply: {body}"
    );
    assert!(!body.contains("CUTYPE=INDIVIDUAL"), "{body}");
    assert!(
        body.contains("ATTENDEE;CUTYPE=ROOM;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:annexe@example.com"),
        "{body}"
    );
}
