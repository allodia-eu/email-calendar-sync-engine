//! What an import asks a calendar once, and keeps.

use engine_provider::import::CalendarImporter;

use super::tests::{EVENT, NONE_HELD, PROPS, account, event, target};
use crate::{
    test_support::{ok, wrote},
    transport::DavMethod,
};

fn propfinds(replay: &crate::test_support::Replay) -> usize {
    replay
        .seen()
        .iter()
        .filter(|(method, _)| *method == DavMethod::Propfind)
        .count()
}

#[tokio::test]
async fn single_event_calls_in_a_row_read_the_calendars_limits_once() {
    let (provider, replay) = target(vec![
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, None),
        ok(NONE_HELD),
        wrote(201, None),
    ])
    .await;
    let before = propfinds(&replay);
    let second = EVENT.replace("capture-1@", "capture-2@");

    for text in [EVENT, second.as_str()] {
        let answers = provider.import_events(&account(), &[event(text)]).await;
        assert!(answers[0].is_ok(), "{answers:?}");
    }

    assert_eq!(
        propfinds(&replay) - before,
        1,
        "limits are read once per calendar"
    );
}

#[tokio::test]
async fn limits_that_could_not_be_read_are_asked_for_again() {
    let (provider, replay) = target(vec![
        crate::test_support::status(500, ""),
        ok(NONE_HELD),
        wrote(201, None),
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, None),
    ])
    .await;
    let before = propfinds(&replay);
    let second = EVENT.replace("capture-1@", "capture-2@");

    for text in [EVENT, second.as_str()] {
        let answers = provider.import_events(&account(), &[event(text)]).await;
        assert!(answers[0].is_ok(), "{answers:?}");
    }

    assert_eq!(propfinds(&replay) - before, 2);
}

#[tokio::test(start_paused = true)]
async fn limits_are_read_again_once_they_are_old() {
    let (provider, replay) = target(vec![
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, None),
        ok(PROPS),
        ok(NONE_HELD),
        wrote(201, None),
    ])
    .await;
    let before = propfinds(&replay);
    let second = EVENT.replace("capture-1@", "capture-2@");

    provider.import_events(&account(), &[event(EVENT)]).await;
    tokio::time::advance(crate::import_limits::MAX_AGE + core::time::Duration::from_secs(1)).await;
    provider.import_events(&account(), &[event(&second)]).await;

    assert_eq!(propfinds(&replay) - before, 2);
}
