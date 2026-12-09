//! iCalendar organiser and attendee content lines.

use engine_core::calendar::{Participant, ParticipantKind, ParticipantRole};
use engine_provider::{Invitee, InviteeRole, SchedulingIdentity};

use crate::{
    format::{strip_control, token},
    unfold::{split_once_unquoted, split_unquoted},
};

/// The `CUTYPE` value (RFC 5545 §3.2.3) that states `kind`: a location is a `ROOM`, and the
/// other kinds are written under their own name.
fn cutype(kind: &ParticipantKind) -> Option<String> {
    match kind {
        ParticipantKind::Location => Some("ROOM".to_owned()),
        other => token(other.as_str()),
    }
}

pub(crate) fn organiser_line(identity: &SchedulingIdentity) -> String {
    identity_line("ORGANIZER", identity, None, None)
}

pub(crate) fn attendee_line(invitee: &Invitee) -> String {
    identity_line(
        "ATTENDEE",
        invitee.identity(),
        Some(invitee.role()),
        invitee.kind(),
    )
}

/// An `ATTENDEE` with no parameters, as a `VFREEBUSY` request names each person.
pub(crate) fn bare_attendee_line(address: &str) -> String {
    party_line("ATTENDEE", address, &[])
}

pub(crate) fn attendee_address(line: &str) -> Option<&str> {
    let (_, value) = split_once_unquoted(line, ':')?;
    Some(
        value
            .trim()
            .strip_prefix("mailto:")
            .or_else(|| value.trim().strip_prefix("MAILTO:"))
            .unwrap_or(value.trim()),
    )
}

pub(crate) fn update_attendee_line(line: &str, invitee: &Invitee) -> String {
    let kind = invitee.kind().and_then(cutype);
    let (head, _) = split_once_unquoted(line, ':').unwrap_or(("ATTENDEE", ""));
    let mut parameters: Vec<String> = split_unquoted(head, ';')
        .into_iter()
        .skip(1)
        .filter(|parameter| {
            let name = parameter
                .split_once('=')
                .map_or(*parameter, |(name, _)| name);
            !(name.eq_ignore_ascii_case("ROLE")
                || invitee.identity().name().is_some() && name.eq_ignore_ascii_case("CN")
                || kind.is_some() && name.eq_ignore_ascii_case("CUTYPE"))
        })
        .map(str::to_owned)
        .collect();
    if let Some(name) = invitee.identity().name() {
        parameters.push(format!("CN={}", escape_parameter(name)));
    }
    if let Some(kind) = kind {
        parameters.push(format!("CUTYPE={kind}"));
    }
    parameters.push(format!("ROLE={}", role_value(invitee.role())));

    let mut updated = "ATTENDEE".to_owned();
    for parameter in parameters {
        updated.push(';');
        updated.push_str(&parameter);
    }
    updated.push_str(":mailto:");
    updated.push_str(&strip_control(invitee.identity().address().as_str()));
    updated
}

fn identity_line(
    property: &str,
    identity: &SchedulingIdentity,
    role: Option<InviteeRole>,
    kind: Option<&ParticipantKind>,
) -> String {
    let mut parameters = Vec::new();
    if let Some(name) = identity.name() {
        parameters.push(("CN", escape_parameter(name)));
    }
    if let Some(role) = role {
        parameters.extend([
            (
                "CUTYPE",
                kind.and_then(cutype)
                    .unwrap_or_else(|| "INDIVIDUAL".to_owned()),
            ),
            ("ROLE", role_value(role).to_owned()),
            ("PARTSTAT", "NEEDS-ACTION".to_owned()),
            ("RSVP", "TRUE".to_owned()),
        ]);
    }
    party_line(property, identity.address().as_str(), &parameters)
}

/// An `ORGANIZER` or `ATTENDEE` line for `address`, with `parameters` (already escaped) in
/// order.
///
/// The address is stripped of control characters here, once, so no caller can write a line break
/// into the document through it.
fn party_line(property: &str, address: &str, parameters: &[(&str, String)]) -> String {
    let address = strip_control(address);
    let mut line = property.to_owned();
    for (name, value) in parameters {
        line.push(';');
        line.push_str(name);
        line.push('=');
        line.push_str(value);
    }
    line.push_str(":mailto:");
    line.push_str(&address);
    line
}

/// The lines that state `participant` in a stored event: an `ORGANIZER` for the owner, an
/// `ATTENDEE` for every other role it holds (an organizer who also attends has both), or none
/// for a participant without an address, which iCalendar cannot name.
pub(crate) fn participant_lines(participant: &Participant) -> Vec<String> {
    let Some(address) = participant.email.as_deref() else {
        return Vec::new();
    };
    let address = strip_control(address);
    let mut common = Vec::new();
    if let Some(name) = &participant.name {
        common.push(("CN", escape_parameter(name)));
    }
    if let Some(sent_by) = &participant.sent_by {
        common.push((
            "SENT-BY",
            escape_parameter(&format!("mailto:{}", strip_control(sent_by))),
        ));
    }
    let mut lines = Vec::new();
    if participant.has_role(&ParticipantRole::Owner) {
        lines.push(party_line("ORGANIZER", &address, &common));
    }
    let Some(role) = attendee_role(participant) else {
        return lines;
    };
    let mut parameters = common;
    if let Some(kind) = participant.kind.as_ref().and_then(cutype) {
        parameters.push(("CUTYPE", kind));
    }
    parameters.push(("ROLE", role));
    if let Some(status) = token(participant.participation_status.as_str()) {
        parameters.push(("PARTSTAT", status));
    }
    if participant.expect_reply {
        parameters.push(("RSVP", "TRUE".to_owned()));
    }
    lines.push(party_line("ATTENDEE", &address, &parameters));
    lines
}

/// The `ROLE` a participant attends in, or `None` for one who only organizes. Chair outranks
/// the others, then a required, optional and informational role, as iCalendar has one `ROLE`.
fn attendee_role(participant: &Participant) -> Option<String> {
    let roles = &participant.roles;
    let role = if roles.contains(&ParticipantRole::Chair) {
        "CHAIR"
    } else if roles.contains(&ParticipantRole::Attendee) {
        "REQ-PARTICIPANT"
    } else if roles.contains(&ParticipantRole::Optional) {
        "OPT-PARTICIPANT"
    } else if roles.contains(&ParticipantRole::Informational) {
        "NON-PARTICIPANT"
    } else {
        let other = roles
            .iter()
            .find(|role| !matches!(role, ParticipantRole::Owner | ParticipantRole::Contact))?;
        return token(other.as_str());
    };
    Some(role.to_owned())
}

const fn role_value(role: InviteeRole) -> &'static str {
    match role {
        InviteeRole::Required => "REQ-PARTICIPANT",
        InviteeRole::Optional => "OPT-PARTICIPANT",
    }
}

pub(crate) fn escape_parameter(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '^' => escaped.push_str("^^"),
            '\n' => escaped.push_str("^n"),
            '"' => escaped.push_str("^'"),
            '\r' => {}
            other if other.is_control() => {}
            other => escaped.push(other),
        }
    }
    if escaped.contains([':', ';', ',']) {
        format!("\"{escaped}\"")
    } else {
        escaped
    }
}

#[cfg(test)]
mod tests {
    use engine_provider::{CalendarAddress, Invitee, SchedulingIdentity};

    use super::*;

    #[test]
    fn an_invitee_kind_is_written_as_cutype() {
        let address = || CalendarAddress::parse("room@example.com").unwrap();
        let room = Invitee::required(SchedulingIdentity::new(address()))
            .with_kind(ParticipantKind::Resource);
        assert!(attendee_line(&room).starts_with("ATTENDEE;CUTYPE=RESOURCE;ROLE="));
        let hall = Invitee::optional(SchedulingIdentity::new(address()))
            .with_kind(ParticipantKind::Other("x-hall".into()));
        assert!(attendee_line(&hall).contains("CUTYPE=X-HALL;"));
        let blank = Invitee::required(SchedulingIdentity::new(address()))
            .with_kind(ParticipantKind::Other(";\"".into()));
        assert!(attendee_line(&blank).contains("CUTYPE=INDIVIDUAL;"));
    }

    #[test]
    fn a_room_is_written_and_patched_as_cutype_room() {
        let address = || CalendarAddress::parse("room@example.com").unwrap();
        let room = Invitee::required(SchedulingIdentity::new(address()))
            .with_kind(ParticipantKind::Location);
        assert!(attendee_line(&room).starts_with("ATTENDEE;CUTYPE=ROOM;ROLE="));
        // An attendee already on the event as a person becomes a room, keeping its other
        // parameters; one given no kind keeps the `CUTYPE` it has.
        let stored = "ATTENDEE;CUTYPE=INDIVIDUAL;PARTSTAT=ACCEPTED;ROLE=OPT-PARTICIPANT:mailto:room@example.com";
        let patched = update_attendee_line(stored, &room);
        assert!(patched.contains("CUTYPE=ROOM;"), "{patched}");
        assert!(!patched.contains("INDIVIDUAL"), "{patched}");
        assert!(patched.contains("PARTSTAT=ACCEPTED"), "{patched}");
        let plain = Invitee::required(SchedulingIdentity::new(address()));
        assert!(update_attendee_line(stored, &plain).contains("CUTYPE=INDIVIDUAL"));
        let participant = Participant {
            kind: Some(ParticipantKind::Location),
            ..Participant::attendee("room@example.com")
        };
        assert!(participant_lines(&participant)[0].contains("CUTYPE=ROOM;"));
    }

    #[test]
    fn rfc_6868_escapes_parameter_text() {
        let invitee = Invitee::required(SchedulingIdentity::named(
            CalendarAddress::parse("guest@example.com").unwrap(),
            "Caret ^, quote \" and\nline",
        ));
        assert!(
            attendee_line(&invitee)
                .contains("CN=\"Caret ^^, quote ^' and^nline\";CUTYPE=INDIVIDUAL")
        );
    }
}
