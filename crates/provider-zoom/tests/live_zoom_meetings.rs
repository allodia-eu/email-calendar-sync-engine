//! Gated live check that `ZoomMeetings` makes a meeting a person can join, at a fixed time and
//! with none, and deletes it, against a real Zoom account. A user access token with
//! `meeting:write:meeting`, `meeting:delete:meeting` and `user:read:user`:
//!
//! ```sh
//! ZOOM_ACCESS_TOKEN=<token> \
//!   cargo test -p provider-zoom --test live_zoom_meetings -- --nocapture
//! ```

use std::sync::Arc;

use engine_core::calendar::{ConferenceOrigin, ConferenceService};
use engine_provider::{Credential, FixedCredential, MeetingKey, MeetingRequest, MeetingService};
use provider_zoom::ZoomMeetings;

fn zoom() -> Option<ZoomMeetings> {
    let token = std::env::var("ZOOM_ACCESS_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())?;
    let source = Arc::new(FixedCredential::unique(Credential::bearer(token)));
    Some(
        ZoomMeetings::from_credential_source(
            source,
            &engine_tls::TlsClientConfig::bundled(),
            &engine_http::RetryConfig::default(),
            &engine_http::test_server::user_agent(),
        )
        .expect("client"),
    )
}

fn request(end: &str) -> MeetingRequest {
    MeetingRequest {
        key: MeetingKey::new("pimlivezoom0000000000000000").unwrap(),
        title: "PIM live Zoom meeting".into(),
        start: "2026-12-14T09:00:00Z".parse().unwrap(),
        end: end.parse().unwrap(),
    }
}

#[tokio::test]
async fn live_a_meeting_is_made_and_deleted() {
    let Some(zoom) = zoom() else {
        eprintln!("skipping live_a_meeting_is_made_and_deleted: ZOOM_ACCESS_TOKEN unset");
        return;
    };
    for end in ["2026-12-14T09:30:00Z", "2027-06-14T09:30:00Z"] {
        let made = zoom.create_meeting(&request(end)).await.expect("create");
        let join = made.join().expect("a join link");
        assert!(join.as_str().starts_with("https://"), "{}", join.as_str());
        assert!(join.as_str().contains("zoom.us/j/"), "{}", join.as_str());
        assert_eq!(made.service, Some(ConferenceService::Zoom));
        assert_eq!(made.origin, ConferenceOrigin::Attached);
        assert!(made.meeting_id.is_some());
        zoom.delete_meeting(&made).await.expect("delete");
        zoom.delete_meeting(&made)
            .await
            .expect("a meeting already gone deletes");
    }
}

#[tokio::test]
async fn live_the_signed_in_user_is_named() {
    let Some(zoom) = zoom() else {
        eprintln!("skipping live_the_signed_in_user_is_named: ZOOM_ACCESS_TOKEN unset");
        return;
    };
    let address = zoom.signed_in_as().await.expect("the signed-in user");
    assert!(address.contains('@'));
}
