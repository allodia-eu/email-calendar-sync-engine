//! The JSCalendar (RFC 8984) spelling of the participant and alert objects an override patch
//! carries: written by [`OverrideBuilder`](super::OverrideBuilder), read back by
//! [`Event::overridden`](super::Event::overridden), so the two are one another's inverse.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::{
    Alert, AlertAction, Location, Participant, ParticipantKind, ParticipantRole,
    ParticipationStatus, RelativeTo, Trigger,
};
use crate::time::SignedDuration;

/// A JSCalendar id map (`{"p1": …, "p2": …}`) holding `values` in order.
///
/// A JSON object here iterates by key, so the ids are zero-padded to the width of the largest
/// (`p01` … `p12`): `p10` would otherwise sort between `p1` and `p2`, and the list would read
/// back in another order.
pub(crate) fn id_map(prefix: &str, values: impl IntoIterator<Item = Value>) -> Value {
    let values: Vec<Value> = values.into_iter().collect();
    let width = values.len().to_string().len();
    let map: Map<String, Value> = values
        .into_iter()
        .enumerate()
        .map(|(index, value)| (format!("{prefix}{:0width$}", index + 1), value))
        .collect();
    Value::Object(map)
}

/// The values of a JSCalendar id map, or `None` when `value` is not one.
fn map_values(value: &Value) -> Option<impl Iterator<Item = &Value>> {
    value.as_object().map(Map::values)
}

/// A JSCalendar set (`{"a": true}`) of `values`.
pub(crate) fn set(values: &BTreeSet<String>) -> Value {
    Value::Object(values.iter().map(|v| (v.clone(), json!(true))).collect())
}

/// The members of a JSCalendar set, or `None` when `value` is not one.
pub(crate) fn read_set(value: &Value) -> Option<BTreeSet<String>> {
    let map = value.as_object()?;
    Some(
        map.iter()
            .filter(|(_, on)| on.as_bool() == Some(true))
            .map(|(key, _)| key.clone())
            .collect(),
    )
}

/// One participant as a JSCalendar `Participant`.
pub(crate) fn participant(participant: &Participant) -> Value {
    let mut out = Map::new();
    out.insert("@type".into(), json!("Participant"));
    if let Some(name) = &participant.name {
        out.insert("name".into(), json!(name));
    }
    if let Some(email) = &participant.email {
        out.insert("email".into(), json!(email));
        out.insert(
            "sendTo".into(),
            json!({ "imip": format!("mailto:{email}") }),
        );
    }
    if let Some(kind) = &participant.kind {
        out.insert("kind".into(), json!(kind.as_str()));
    }
    let roles: BTreeSet<String> = participant
        .roles
        .iter()
        .map(|role| role.as_str().to_owned())
        .collect();
    out.insert("roles".into(), set(&roles));
    out.insert(
        "participationStatus".into(),
        json!(participant.participation_status.as_str()),
    );
    out.insert("expectReply".into(), json!(participant.expect_reply));
    if let Some(comment) = &participant.comment {
        out.insert("participationComment".into(), json!(comment));
    }
    if let Some(sent_by) = &participant.sent_by {
        out.insert("sentBy".into(), json!(sent_by));
    }
    Value::Object(out)
}

/// The participants of a JSCalendar `participants` map, or `None` when `value` is not one.
///
/// The address is read from JSCalendar 2.0's `calendarAddress`, else RFC 8984's `sendTo.imip`,
/// else its `email`, so a patch a JMAP server handed over reads the same as one built here.
pub(crate) fn read_participants(value: &Value) -> Option<Vec<Participant>> {
    Some(map_values(value)?.map(read_participant).collect())
}

fn read_participant(value: &Value) -> Participant {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let address = text("calendarAddress")
        .or_else(|| value.get("sendTo").and_then(|to| to.get("imip")?.as_str()))
        .map(|uri| {
            uri.get(..7)
                .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
                .map_or(uri, |_| &uri[7..])
        })
        .or_else(|| text("email"));
    Participant {
        name: text("name").map(str::to_owned),
        email: address.map(str::to_owned),
        kind: text("kind").map(ParticipantKind::from_wire),
        roles: value
            .get("roles")
            .and_then(read_set)
            .unwrap_or_default()
            .iter()
            .map(|role| ParticipantRole::from_wire(role))
            .collect(),
        participation_status: text("participationStatus").map_or(
            ParticipationStatus::NeedsAction,
            ParticipationStatus::from_wire,
        ),
        expect_reply: value
            .get("expectReply")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        comment: text("participationComment").map(str::to_owned),
        sent_by: text("sentBy").map(str::to_owned),
    }
}

/// One alert as a JSCalendar `Alert`.
pub(crate) fn alert(alert: &Alert) -> Value {
    let trigger = match &alert.trigger {
        Trigger::Offset {
            offset,
            relative_to,
        } => json!({
            "@type": "OffsetTrigger",
            "offset": offset.to_string(),
            "relativeTo": match relative_to {
                RelativeTo::Start => "start",
                RelativeTo::End => "end",
            },
        }),
        Trigger::Absolute { when } => {
            json!({ "@type": "AbsoluteTrigger", "when": when.to_string() })
        }
        Trigger::Unknown(raw) => raw.clone(),
    };
    let mut out = Map::new();
    out.insert("@type".into(), json!("Alert"));
    out.insert("trigger".into(), trigger);
    out.insert("action".into(), json!(alert.action.as_str()));
    if let Some(acknowledged) = alert.acknowledged {
        out.insert("acknowledged".into(), json!(acknowledged.to_string()));
    }
    Value::Object(out)
}

/// The alerts of a JSCalendar `alerts` map, or `None` when `value` is not one.
pub(crate) fn read_alerts(value: &Value) -> Option<Vec<Alert>> {
    Some(map_values(value)?.map(read_alert).collect())
}

fn read_alert(value: &Value) -> Alert {
    let raw = value.get("trigger").cloned().unwrap_or(Value::Null);
    let text = |key: &str| raw.get(key).and_then(Value::as_str);
    let trigger = match text("@type") {
        Some("OffsetTrigger") => text("offset")
            .and_then(|offset| offset.parse::<SignedDuration>().ok())
            .map(|offset| Trigger::Offset {
                offset,
                relative_to: if text("relativeTo") == Some("end") {
                    RelativeTo::End
                } else {
                    RelativeTo::Start
                },
            }),
        Some("AbsoluteTrigger") => text("when")
            .and_then(|when| when.parse().ok())
            .map(|when| Trigger::Absolute { when }),
        _ => None,
    }
    .unwrap_or(Trigger::Unknown(raw.clone()));
    Alert {
        trigger,
        action: value
            .get("action")
            .and_then(Value::as_str)
            .map_or(AlertAction::Display, AlertAction::from_wire),
        acknowledged: value
            .get("acknowledged")
            .and_then(Value::as_str)
            .and_then(|when| when.parse().ok()),
    }
}

/// One location as a JSCalendar `Location`: the name and coordinates, which are what every
/// transport here can state about an occurrence.
pub(crate) fn location(location: &Location) -> Value {
    let mut entry = Map::new();
    entry.insert("@type".to_owned(), json!("Location"));
    if let Some(name) = &location.name {
        entry.insert("name".to_owned(), json!(name));
    }
    if let Some(coordinates) = &location.coordinates {
        entry.insert("coordinates".to_owned(), json!(coordinates));
    }
    Value::Object(entry)
}

/// The locations of a JSCalendar `locations` map, or `None` when `value` is not one.
pub(crate) fn read_locations(value: &Value) -> Option<Vec<Location>> {
    Some(
        map_values(value)?
            .map(|entry| {
                let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
                Location {
                    name: text("name"),
                    description: text("description"),
                    location_types: BTreeSet::new(),
                    relative_to: None,
                    coordinates: text("coordinates"),
                    time_zone: None,
                }
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::Duration;

    #[test]
    fn a_participant_reads_back_as_written() {
        let mut bob = Participant::attendee("bob@example.com");
        bob.name = Some("Bob".into());
        bob.kind = Some(ParticipantKind::Resource);
        bob.roles = [ParticipantRole::Optional].into_iter().collect();
        bob.participation_status = ParticipationStatus::Declined;
        bob.comment = Some("Away".into());
        bob.sent_by = Some("assistant@example.com".into());
        let written = id_map("p", [participant(&bob)]);
        assert_eq!(read_participants(&written).unwrap(), [bob]);
    }

    #[test]
    fn a_participant_address_is_read_from_either_jscalendar_version() {
        let two = json!({ "a": { "calendarAddress": "mailto:a@example.com" } });
        let one = json!({ "b": { "sendTo": { "imip": "MAILTO:b@example.com" } } });
        assert_eq!(
            read_participants(&two).unwrap()[0].email.as_deref(),
            Some("a@example.com")
        );
        assert_eq!(
            read_participants(&one).unwrap()[0].email.as_deref(),
            Some("b@example.com")
        );
    }

    #[test]
    fn an_alert_reads_back_as_written() {
        let fifteen: Duration = "PT15M".parse().unwrap();
        let mut ends = Alert::display(Trigger::Offset {
            offset: SignedDuration::after(fifteen),
            relative_to: RelativeTo::End,
        });
        ends.acknowledged = Some("2026-01-01T09:00:00Z".parse().unwrap());
        let alerts = vec![
            Alert::display(Trigger::before_start(fifteen)),
            ends,
            Alert {
                trigger: Trigger::Absolute {
                    when: "2026-01-01T08:00:00Z".parse().unwrap(),
                },
                action: AlertAction::Email,
                acknowledged: None,
            },
        ];
        let written = id_map("a", alerts.iter().map(alert));
        assert_eq!(read_alerts(&written).unwrap(), alerts);
    }

    #[test]
    fn a_trigger_of_another_kind_is_kept_and_never_read_as_one() {
        let raw = json!({ "@type": "LocationTrigger" });
        let read = read_alerts(&json!({ "a": { "trigger": raw.clone() } })).unwrap();
        assert_eq!(read[0].trigger, Trigger::Unknown(raw));
    }

    #[test]
    fn sets_and_locations_read_back_as_written() {
        let names: BTreeSet<String> = ["Red".to_owned(), "Work".to_owned()].into();
        assert_eq!(read_set(&set(&names)).unwrap(), names);
        let mut room = Location::named("Room 2");
        room.coordinates = Some("geo:52.1,4.3".into());
        assert_eq!(
            read_locations(&id_map("l", [location(&room)])).unwrap(),
            [room]
        );
        assert!(read_set(&json!("not a set")).is_none());
    }
}
