//! Reminders: an event's `VALARM`s (RFC 5545 §3.6.6) as [`Alert`]s, and back.

use engine_core::{
    calendar::{Alert, AlertAction, RelativeTo, Trigger},
    time::SignedDuration,
};

use crate::{
    component::Component,
    format::{escape_text, format_utc},
    value::parse_utc,
};

/// The alerts a component's `VALARM`s state. An alarm whose `TRIGGER` does not parse is left
/// out, as the read path is best-effort everywhere else.
pub(crate) fn parse_alarms(component: &Component) -> Vec<Alert> {
    component
        .children_named("VALARM")
        .filter_map(parse_alarm)
        .collect()
}

fn parse_alarm(alarm: &Component) -> Option<Alert> {
    let line = alarm.property("TRIGGER")?;
    let value = line.value.trim();
    let trigger = if line
        .param("VALUE")
        .is_some_and(|kind| kind.eq_ignore_ascii_case("DATE-TIME"))
    {
        Trigger::Absolute {
            when: parse_utc(value).ok()?,
        }
    } else {
        Trigger::Offset {
            offset: value.parse::<SignedDuration>().ok()?,
            relative_to: if line
                .param("RELATED")
                .is_some_and(|related| related.eq_ignore_ascii_case("END"))
            {
                RelativeTo::End
            } else {
                RelativeTo::Start
            },
        }
    };
    let action = match alarm.value("ACTION").map(str::trim) {
        Some(action) if action.eq_ignore_ascii_case("EMAIL") => AlertAction::Email,
        Some(action) if !action.is_empty() && !action.eq_ignore_ascii_case("DISPLAY") => {
            AlertAction::from_wire(&action.to_ascii_lowercase())
        }
        _ => AlertAction::Display,
    };
    Some(Alert {
        trigger,
        action,
        acknowledged: alarm
            .value("ACKNOWLEDGED")
            .and_then(|when| parse_utc(when).ok()),
    })
}

/// The lines of one `VALARM` for `alert`, its display text `text`, or `None` for an alert
/// iCalendar cannot state: an unknown trigger, or an e-mail alarm, which names its recipients
/// (RFC 5545 §3.6.6) and an [`Alert`] names none.
pub(crate) fn alarm_lines(alert: &Alert, text: &str) -> Option<Vec<String>> {
    let trigger = match &alert.trigger {
        Trigger::Offset {
            offset,
            relative_to: RelativeTo::Start,
        } => format!("TRIGGER:{offset}"),
        Trigger::Offset {
            offset,
            relative_to: RelativeTo::End,
        } => format!("TRIGGER;RELATED=END:{offset}"),
        Trigger::Absolute { when } => format!("TRIGGER;VALUE=DATE-TIME:{}", format_utc(*when)),
        Trigger::Unknown(_) => return None,
    };
    let mut lines = vec!["BEGIN:VALARM".to_owned()];
    match &alert.action {
        AlertAction::Display => {
            lines.push("ACTION:DISPLAY".to_owned());
            lines.push(format!("DESCRIPTION:{}", escape_text(text)));
        }
        AlertAction::Other(action) if action.eq_ignore_ascii_case("audio") => {
            lines.push("ACTION:AUDIO".to_owned());
        }
        _ => return None,
    }
    lines.push(trigger);
    if let Some(acknowledged) = alert.acknowledged {
        lines.push(format!("ACKNOWLEDGED:{}", format_utc(acknowledged)));
    }
    lines.push("END:VALARM".to_owned());
    Some(lines)
}

#[cfg(test)]
mod tests {
    use engine_core::time::Duration;

    use super::*;
    use crate::component::parse_components;

    fn read(lines: &[String]) -> Vec<Alert> {
        let text = format!("BEGIN:VEVENT\r\n{}\r\nEND:VEVENT\r\n", lines.join("\r\n"));
        parse_alarms(&parse_components(&text)[0])
    }

    fn minutes(text: &str) -> Duration {
        text.parse().unwrap()
    }

    #[test]
    fn each_trigger_form_reads_back_as_written() {
        let mut acknowledged = Alert::display(Trigger::Offset {
            offset: SignedDuration::after(minutes("PT5M")),
            relative_to: RelativeTo::End,
        });
        acknowledged.acknowledged = Some("2026-01-01T09:00:00Z".parse().unwrap());
        let alerts = [
            Alert::display(Trigger::before_start(minutes("PT15M"))),
            Alert::display(Trigger::before_start(Duration::ZERO)),
            acknowledged,
            Alert::display(Trigger::Absolute {
                when: "2026-01-01T08:00:00Z".parse().unwrap(),
            }),
            Alert {
                trigger: Trigger::before_start(minutes("P1D")),
                action: AlertAction::Other("audio".into()),
                acknowledged: None,
            },
        ];
        let lines: Vec<String> = alerts
            .iter()
            .flat_map(|alert| alarm_lines(alert, "Standup").unwrap())
            .collect();
        assert!(lines.contains(&"TRIGGER:-PT15M".to_owned()), "{lines:?}");
        assert!(lines.contains(&"TRIGGER:PT0S".to_owned()), "{lines:?}");
        assert!(lines.contains(&"TRIGGER;RELATED=END:PT5M".to_owned()));
        assert!(lines.contains(&"DESCRIPTION:Standup".to_owned()));
        assert_eq!(read(&lines), alerts);
    }

    #[test]
    fn an_alarm_icalendar_cannot_state_is_left_out() {
        let email = Alert {
            trigger: Trigger::before_start(minutes("PT15M")),
            action: AlertAction::Email,
            acknowledged: None,
        };
        assert_eq!(alarm_lines(&email, "x"), None);
        let unknown = Alert::display(Trigger::Unknown(serde_json::json!({})));
        assert_eq!(alarm_lines(&unknown, "x"), None);
    }

    #[test]
    fn an_alarm_without_a_usable_trigger_is_skipped_and_actions_are_read() {
        let read = read(&[
            "BEGIN:VALARM".into(),
            "ACTION:DISPLAY".into(),
            "TRIGGER:soon".into(),
            "END:VALARM".into(),
            "BEGIN:VALARM".into(),
            "ACTION:EMAIL".into(),
            "TRIGGER:-PT1H".into(),
            "END:VALARM".into(),
        ]);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].action, AlertAction::Email);
    }
}
