//! Gated live integration: the CalDAV sync loop against the **SabreDAV** harness
//! (`docker/sabredav/`) — a second, independent CalDAV implementation beside
//! Stalwart.
//!
//! SabreDAV diverges from Stalwart in exactly the ways real servers do (the
//! two-step RFC 6764 discovery, the `http://sabre.io/ns/sync/N` sync-token form,
//! collection naming), so passing the **same** seed assertions here proves the
//! client is not over-fit to one server. Seeded with the same six calendar
//! fixtures, the invariants match `live_caldav.rs`: six events, the master +
//! override fold, twelve occurrences (the weekly series = 7), and an idempotent
//! empty re-sync. Skips unless `SABREDAV_HTTP_ADDR` is set, so the offline
//! `cargo test --workspace` stays green.

use core::time::Duration;

use engine_core::{
    calendar::Event,
    ids::{AccountId, ProviderKey},
    sync::{SyncScope, SyncUpdate},
    time::TimeZoneId,
};
use engine_provider::CalendarSync;
use engine_recurrence::Horizon;
use engine_store::{ManualClock, StoreRead, WorkerId};
use engine_sync::{IgnoreCommits, sync_calendar};
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};
use serde::de::DeserializeOwned;
use store_sqlite::SqliteStore;

mod common;
#[path = "common/invitation.rs"]
mod invitation;

/// Reads the SabreDAV harness coordinates, or `None` to skip (offline gate).
fn harness() -> Option<(String, String, String)> {
    let addr = std::env::var("SABREDAV_HTTP_ADDR").ok()?;
    let user = std::env::var("SABREDAV_USER").unwrap_or_else(|_| "alice@test.local".to_owned());
    let pass = std::env::var("SABREDAV_PASS").unwrap_or_else(|_| "sabredav-alice-pw".to_owned());
    Some((addr, user, pass))
}

/// Connects, retrying briefly so a just-started container is tolerated.
async fn connect(addr: &str, user: &str, pass: &str) -> CalDavProvider {
    let config = CalDavConfig::new(
        format!("http://{addr}"),
        Credentials::Basic {
            username: user.to_owned(),
            password: pass.to_owned(),
        },
        engine_http::test_server::user_agent(),
    );
    let mut last_err = None;
    for _ in 0..15 {
        match CalDavProvider::connect(config.clone()).await {
            Ok(provider) => return provider,
            Err(err) => {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    panic!("could not connect to SabreDAV harness: {last_err:?}");
}

/// SabreDAV reaches its home in two steps, so the principal's address set is read at connect.
/// It lists the principal's own path beside the `mailto:`, which is not an email address and
/// is left out.
#[tokio::test]
async fn sabredav_recognises_the_accounts_own_address() {
    let Some((addr, user, pass)) = harness() else {
        eprintln!(
            "skipping sabredav_recognises_the_accounts_own_address: SABREDAV_HTTP_ADDR unset"
        );
        return;
    };
    let provider = connect(&addr, &user, &pass).await;
    let addresses = engine_provider::CalendarWrites::calendar_user_addresses(
        &provider,
        &AccountId::try_from("sabredav-calendar-user-live").unwrap(),
    )
    .await
    .expect("address set");
    assert_eq!(
        addresses,
        engine_provider::CalendarUserAddresses::Known(vec![user])
    );
}

async fn load<T: DeserializeOwned>(
    store: &SqliteStore<ManualClock>,
    scope: &SyncScope,
    key: &ProviderKey,
) -> T {
    let payload = store
        .object_payload(scope, key)
        .await
        .unwrap()
        .expect("object present");
    serde_json::from_value(payload).expect("deserialize stored object")
}

#[tokio::test]
async fn sabredav_calendar_sync_loop() {
    let Some((addr, user, pass)) = harness() else {
        eprintln!("skipping sabredav_calendar_sync_loop: SABREDAV_HTTP_ADDR unset");
        return;
    };
    // Serialize with the write round-trip (shares the calendar; see `live_caldav`).
    let _serial = common::serial_guard().await;
    let provider = connect(&addr, &user, &pass).await;

    let store =
        SqliteStore::open_in_memory(ManualClock::new("2026-06-20T00:00:00Z".parse().unwrap()))
            .expect("store");
    let account = AccountId::try_from("sabredav-live").unwrap();
    let horizon = Horizon::new(
        "2026-01-01T00:00:00Z".parse().unwrap(),
        "2027-01-01T00:00:00Z".parse().unwrap(),
    )
    .unwrap();
    let host_zone = TimeZoneId::iana("Europe/Amsterdam").unwrap();

    let report = sync_calendar(
        &provider,
        &store,
        &account,
        WorkerId::new("live"),
        Duration::from_mins(5),
        horizon,
        &host_zone,
        &IgnoreCommits,
    )
    .await
    .expect("sync_calendar");
    assert!(
        report.calendars.upserted >= 1,
        "the default calendar synced"
    );

    common::many_calendars::the_second_calendar_syncs_under_its_own_scope(
        &provider, &store, &account, &report,
    )
    .await;
    let default = common::OnCalendar::named(provider, &account, "default").await;
    let event_scope = default.event_scope(&account);
    let event_keys = store.object_keys(&event_scope).await.unwrap();
    assert_eq!(event_keys.len(), 6, "six seed calendar resources stored");

    let mut events = Vec::new();
    for key in &event_keys {
        events.push(load::<Event>(&store, &event_scope, key).await);
    }
    let by_uid = |uid: &str| events.iter().find(|e| e.uid.as_str() == uid).unwrap();
    assert_eq!(by_uid("meeting-2003@test.local").participants.len(), 3);
    common::conferences::the_seeds_meetings_read_as_one_conference_each(&events);
    assert!(by_uid("allday-2005@test.local").is_all_day());
    assert!(by_uid("floating-2006@test.local").start.is_floating());

    let weekly = by_uid("weekly-2002@test.local");
    assert!(weekly.is_recurring());
    assert!(weekly.recurrence_id.is_none());

    let mut total = 0;
    for key in &event_keys {
        total += store
            .index_row_counts(&event_scope, key)
            .await
            .unwrap()
            .occurrences;
    }
    assert_eq!(
        store
            .index_row_counts(&event_scope, weekly.id.key())
            .await
            .unwrap()
            .occurrences,
        7
    );
    assert_eq!(total, 12);

    // A second sync with nothing changed: every calendar's listing tag is as recorded.
    let second = sync_calendar(
        &default.provider,
        &store,
        &account,
        WorkerId::new("live"),
        Duration::from_mins(5),
        horizon,
        &host_zone,
        &IgnoreCommits,
    )
    .await
    .expect("second sync_calendar");
    common::many_calendars::a_quiet_resync_asks_no_calendar(&second);
}

/// Connects to the SabreDAV harness, or `None` to skip (offline gate).
async fn write_provider(test: &str) -> Option<(common::OnCalendar, AccountId)> {
    let Some((addr, user, pass)) = harness() else {
        eprintln!("skipping {test}: SABREDAV_HTTP_ADDR unset");
        return None;
    };
    let account = AccountId::try_from("sabredav-write-live").unwrap();
    let provider = connect(&addr, &user, &pass).await;
    Some((
        common::OnCalendar::named(provider, &account, "default").await,
        account,
    ))
}

/// The same write lifecycle as `live_caldav.rs`, against the independent SabreDAV
/// server — proving conditional `PUT`/`DELETE` are not over-fit to Stalwart. Skips
/// with no `SABREDAV_HTTP_ADDR`.
#[tokio::test]
async fn sabredav_write_round_trip() {
    let Some((provider, account)) = write_provider("sabredav_write_round_trip").await else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::write::round_trip(&provider, &account).await;
}

/// The preservation claim, against the server that stores iCalendar **verbatim**.
/// Stalwart reserializes, so it can only show that no *content* was lost; SabreDAV keeps
/// the bytes, so here the patched document must come back exactly as the patcher wrote
/// it — the strictest form of the claim, and the one a byte-preserving server is
/// uniquely able to make.
#[tokio::test]
async fn sabredav_patched_update_preserves_the_document() {
    let Some((provider, account)) =
        write_provider("sabredav_patched_update_preserves_the_document").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::write::patched_update_preserves_the_document(&provider, &account).await;
}

/// SabreDAV's own `412`, and the same `Conflict` classification — the precondition is
/// not a Stalwart quirk.
#[tokio::test]
async fn sabredav_stale_if_match_is_a_conflict() {
    let Some((provider, account)) = write_provider("sabredav_stale_if_match_is_a_conflict").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::write::stale_if_match_is_a_conflict(&provider, &account).await;
}

/// SabreDAV likewise accepts a master + `RECURRENCE-ID` override in one resource.
#[tokio::test]
async fn sabredav_instance_override_split_is_accepted() {
    let Some((provider, account)) =
        write_provider("sabredav_instance_override_split_is_accepted").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::write::instance_override_split_is_accepted(&provider, &account).await;
}

/// The same recurring create, on a **second** CalDAV implementation.
///
/// Stalwart reserializes what it stores and SabreDAV keeps the bytes verbatim
/// (`common/mod.rs`), so running the scenario on both is what shows the rule survives as a
/// *rule* rather than as one server's formatting.
#[tokio::test]
async fn sabredav_create_carries_the_recurrence_rule() {
    let Some((provider, account)) =
        write_provider("sabredav_create_carries_the_recurrence_rule").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::recurrence::create_carries_the_rule(&provider, &account).await;
}

/// And the `UNTIL`-in-UTC rule, which is RFC 5545's rather than any one server's.
#[tokio::test]
async fn sabredav_recurrence_until_is_written_in_utc() {
    let Some((provider, account)) =
        write_provider("sabredav_recurrence_until_is_written_in_utc").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::recurrence::an_until_is_written_in_utc(&provider, &account).await;
}

/// **The negative half of the discovered-scheduling pair, and the only place we have it.**
///
/// This fixture loads `Sabre\CalDAV\Plugin` and deliberately not
/// `Sabre\CalDAV\Schedule\Plugin` (`docker/sabredav/server.php`), so it serves calendar
/// *access* only and its `OPTIONS` reports no `calendar-auto-schedule`. That is the exact
/// deployment issue #105 is about: an invitation from an external organizer arrives as
/// mail and nothing puts it on the calendar, and a `PARTSTAT` rewritten here reaches the
/// organizer only if the *caller* sends the iTIP `REPLY`.
///
/// It is also why the plugin must stay unloaded: this is the only server in the repo that
/// can show the capability answering `false`, and a capability that came out `true`
/// everywhere would be a constant wearing a discovery's clothes.
#[tokio::test]
async fn sabredav_reports_no_scheduling() {
    let Some((provider, _account)) = write_provider("sabredav_reports_no_scheduling").await else {
        return;
    };
    common::imip::scheduling_is_discovered_from_the_server(&provider, false);
}

/// The guarded create against the byte-verbatim server: `If-None-Match: *` is honoured
/// here too, so storing an inbound invitation is not a Stalwart-only capability (#105).
#[tokio::test]
async fn sabredav_storing_an_invitation_is_a_guarded_create() {
    let Some((provider, account)) =
        write_provider("sabredav_storing_an_invitation_is_a_guarded_create").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::imip::storing_an_invitation_is_a_guarded_create(&provider, &account).await;
    common::imip::a_long_uid_is_stored_under_the_id_minted_for_it(&provider, &account).await;
}

/// SabreDAV accepts meetings created and edited through the neutral API, but this
/// calendar-access-only deployment does not deliver their iTIP messages.
#[tokio::test]
async fn sabredav_meeting_storage_round_trip() {
    let Some((provider, account)) = write_provider("sabredav_meeting_storage_round_trip").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    invitation::storage_round_trip(&provider, &account).await;
}

/// The read-only half of the privilege pair (#61), which **only SabreDAV can prove**:
/// its seed gives Alice a calendar Bob owns and shares with her read-only, so one
/// `PROPFIND` of one calendar home returns two collections with two different answers to
/// "what may I do here". Stalwart's harness account owns everything it can see.
///
/// Before `DAV:current-user-privilege-set` was requested, *both* came back `may_write`,
/// and a host gating an edit button on that was told "yes, you may" about a collection
/// whose `PUT` is a `403`.
#[tokio::test]
async fn sabredav_reports_a_read_only_share_as_unwritable() {
    let Some((provider, account)) =
        write_provider("sabredav_reports_a_read_only_share_as_unwritable").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;

    let synced = provider
        .sync_calendars(&account, None)
        .await
        .expect("sync_calendars")
        .sync;
    let calendars = match synced.update {
        SyncUpdate::Snapshot { objects, .. } => objects,
        SyncUpdate::Delta { changed, .. } => changed,
    };
    let by_href = |suffix: &str| {
        calendars
            .iter()
            .find(|calendar| calendar.id.as_str().ends_with(suffix))
            .unwrap_or_else(|| panic!("a collection at {suffix} is listed"))
    };

    // Alice's own calendar: SabreDAV grants her DAV:write.
    assert!(by_href("/default/").access.may_write);

    // Bob's, shared read-only: she gets `read` and `write-properties` but no `write` —
    // so no event may be written into it, and the engine must not claim otherwise.
    let shared = by_href("/bob-readonly/");
    assert!(
        !shared.access.may_write,
        "a read-only share must not report may_write"
    );
    assert!(shared.access.may_read, "she can still read it");
}

/// Read-your-writes (#65): a write reconciles the **store** to the server's copy, so a
/// host can re-read what it wrote — and guard its next edit on the revision the server
/// actually reported, instead of a `412` on the superseded one it wrote over.
#[tokio::test]
async fn sabredav_write_reconciles_the_store() {
    let Some((provider, account)) = write_provider("sabredav_write_reconciles_the_store").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::reconcile::read_your_writes(&provider, &account).await;
}

/// Changing a rule keeps the per-occurrence work; removing one takes it with it.
#[tokio::test]
async fn sabredav_a_rule_can_be_changed_and_removed() {
    let Some((provider, account)) =
        write_provider("sabredav_a_rule_can_be_changed_and_removed").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::recurrence::a_rule_can_be_changed_and_removed(&provider, &account).await;
}

/// Removing one occurrence takes the user's edit to it along, and leaves the rest.
#[tokio::test]
async fn sabredav_an_occurrence_can_be_removed() {
    let Some((provider, account)) = write_provider("sabredav_an_occurrence_can_be_removed").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::recurrence::an_occurrence_can_be_removed(&provider, &account).await;
}

/// A series edit leaves the occurrences the user changed alone — the same claim the
/// Stalwart suite makes, against the second server, because one server agreeing is not the
/// same as CalDAV agreeing.
#[tokio::test]
async fn sabredav_override_survival_is_what_the_adapter_advertises() {
    let Some((provider, account)) =
        write_provider("sabredav_override_survival_is_what_the_adapter_advertises").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::survival::survival_is_what_the_adapter_advertises(&provider, &account).await;
}

/// A meeting goes on and comes off through the adapter (`common::conference_write`).
#[tokio::test]
async fn sabredav_a_meeting_goes_on_and_comes_off() {
    let Some((provider, account)) =
        write_provider("sabredav_a_meeting_goes_on_and_comes_off").await
    else {
        return;
    };
    let _serial = common::serial_guard().await;
    common::conference_write::a_meeting_goes_on_and_comes_off(&provider, &account).await;
}

/// Calendar import against SabreDAV (`common::import`), the server that stores a second object
/// with a `UID` it holds: the importer's lookup is all that keeps a duplicate out here.
#[cfg(feature = "import")]
#[tokio::test]
async fn sabredav_import_round_trip() {
    let Some((addr, user, pass)) = harness() else {
        eprintln!("skipping sabredav_import_round_trip: SABREDAV_HTTP_ADDR unset");
        return;
    };
    let _serial = common::serial_guard().await;
    let provider = connect(&addr, &user, &pass).await;
    let account = AccountId::try_from("sabredav-import-live").unwrap();
    let server = common::import::DavServer {
        base: format!("http://{addr}"),
        user,
        pass,
        refuses_second_uid: false,
    };
    common::import::import_round_trip(&provider, &account, &server).await;
}
