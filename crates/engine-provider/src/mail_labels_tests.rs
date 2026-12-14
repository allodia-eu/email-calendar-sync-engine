//! A label change as the outbox stores it, and the checks every adapter makes before sending.

use engine_core::{
    error::FailureClass,
    mail::{Category, LabelAxis, LabelColour, LabelId, LabelRename, LabelSupport, Rgb},
};

use super::LabelChange;

fn red() -> LabelColour {
    LabelColour::new(Rgb::new(0xe7, 0x48, 0x56))
}

fn category(name: &str) -> LabelId {
    LabelId::Category(Category::new(name).unwrap())
}

fn microsoft() -> LabelSupport {
    LabelSupport::listed(LabelAxis::Category, LabelRename::Retag, vec![red()])
        .with_max_name_len(255)
}

fn refusal(change: &LabelChange, support: &LabelSupport) -> FailureClass {
    change.check(support).unwrap_err().class()
}

#[test]
fn a_change_round_trips_as_the_outbox_stores_it() {
    let changes = [
        LabelChange::Create {
            name: "Klanten".into(),
            colour: Some(red()),
        },
        LabelChange::Rename {
            target: category("Klanten"),
            name: "Clients".into(),
        },
        LabelChange::Recolour {
            target: category("Clients"),
            colour: None,
        },
        LabelChange::Delete {
            target: category("Clients"),
        },
    ];
    for change in changes {
        let json = serde_json::to_string(&change).unwrap();
        assert_eq!(serde_json::from_str::<LabelChange>(&json).unwrap(), change);
    }
}

#[test]
fn a_change_the_account_cannot_hold_is_refused_before_sending() {
    let support = microsoft();
    let keyword = LabelId::Keyword(engine_core::mail::Keyword::new("work").unwrap());
    let refused = [
        LabelChange::Delete { target: keyword },
        LabelChange::Create {
            name: " Klanten".into(),
            colour: None,
        },
        LabelChange::Rename {
            target: category("Klanten"),
            name: "   ".into(),
        },
        LabelChange::Create {
            name: "x".repeat(256),
            colour: None,
        },
        LabelChange::Recolour {
            target: category("Klanten"),
            colour: Some(LabelColour::new(Rgb::new(1, 2, 3))),
        },
    ];
    for change in &refused {
        assert_eq!(
            refusal(change, &support),
            FailureClass::InvalidState,
            "{change:?}"
        );
    }
    LabelChange::Create {
        name: "Klanten".into(),
        colour: Some(red()),
    }
    .check(&support)
    .unwrap();
}

#[test]
fn an_account_that_keeps_colours_on_the_device_takes_any() {
    LabelChange::Create {
        name: "Klanten".into(),
        colour: Some(LabelColour::new(Rgb::new(1, 2, 3))),
    }
    .check(&LabelSupport::keywords())
    .unwrap();
}
