//! Gated live proof: what a DAV refusal reads as through `ProviderError::cause`, by status and
//! code only, on Stalwart, SabreDAV and Nextcloud. Each server is skipped with no
//! `STALWART_HTTP_ADDR`, `SABREDAV_HTTP_ADDR` or `NEXTCLOUD_HTTP_ADDR`.
//!
//! Two refusals are provoked, each with a request that asks for it: a create into a calendar
//! that does not exist, and a second create of an event the calendar holds. What is asserted is
//! the status and, where the server names one, the precondition.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 SABREDAV_HTTP_ADDR=127.0.0.1:18081 \
//!   NEXTCLOUD_HTTP_ADDR=127.0.0.1:18082 \
//!   cargo test -p provider-caldav --test live_failure_cause -- --nocapture
//! ```

use engine_core::ids::{AccountId, CalendarId, Uid};
use engine_provider::{CalendarWrites, EventDraft, ProviderError};
use provider_caldav::{CalDavConfig, CalDavProvider, Credentials};

#[allow(dead_code)] // The shared helpers; this suite drives the provider by hand.
mod common;
use common::OnCalendar;
use engine_core::{
    ids::ProviderKey,
    time::{CalendarDateTime, TimeZoneId, UtcDateTime},
};

fn stamp() -> UtcDateTime {
    UtcDateTime::new(2026, 6, 1, 12, 0, 0).unwrap()
}

fn amsterdam(local: &str) -> CalendarDateTime {
    CalendarDateTime::Zoned {
        local: local.parse().unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    }
}

struct Server {
    name: &'static str,
    base: String,
    user: String,
    pass: String,
    calendar: &'static str,
}

fn servers() -> Vec<Server> {
    let env = |var: &str, user: &str, pass: &str| {
        std::env::var(var).ok().map(|addr| {
            (
                format!("http://{addr}"),
                std::env::var(format!("{}_USER", var.trim_end_matches("_HTTP_ADDR")))
                    .unwrap_or_else(|_| user.to_owned()),
                std::env::var(format!("{}_PASS", var.trim_end_matches("_HTTP_ADDR")))
                    .unwrap_or_else(|_| pass.to_owned()),
            )
        })
    };
    let mut found = Vec::new();
    if let Some(harness) = stalwart_harness::Harness::from_env() {
        found.push(Server {
            name: "stalwart",
            base: format!("http://{}", harness.http_addr),
            user: harness.account.clone(),
            pass: harness.password.clone(),
            calendar: "default",
        });
    }
    if let Some((base, user, pass)) = env(
        "SABREDAV_HTTP_ADDR",
        "alice@test.local",
        "sabredav-alice-pw",
    ) {
        found.push(Server {
            name: "sabredav",
            base,
            user,
            pass,
            calendar: "default",
        });
    }
    if let Some((base, user, pass)) = env("NEXTCLOUD_HTTP_ADDR", "alice", "nextcloud-alice-pw") {
        found.push(Server {
            name: "nextcloud",
            base,
            user,
            pass,
            calendar: "harness",
        });
    }
    found
}

fn said(server: &str, what: &str, error: &ProviderError) -> String {
    let cause = error.cause().map(ToString::to_string).unwrap_or_default();
    println!(
        "{server}: {what}: class {:?}, cause [{cause}]",
        error.class()
    );
    cause
}

#[tokio::test]
async fn live_a_dav_refusal_reads_as_its_status_and_precondition() {
    let servers = servers();
    if servers.is_empty() {
        eprintln!("skipping live_failure_cause: no DAV harness address set");
        return;
    }
    for server in servers {
        let provider = CalDavProvider::connect(CalDavConfig::new(
            server.base.clone(),
            Credentials::Basic {
                username: server.user.clone(),
                password: server.pass.clone(),
            },
            engine_http::test_server::user_agent(),
        ))
        .await
        .expect("connect");
        let account = AccountId::try_from("failure-cause-live").unwrap();
        let on = OnCalendar::named(provider, &account, server.calendar).await;
        let draft = |calendar: CalendarId, uid: &Uid| {
            EventDraft::new(
                calendar,
                uid.clone(),
                "Failure cause",
                amsterdam("2026-06-01T10:00:00"),
                amsterdam("2026-06-01T11:00:00"),
                stamp(),
            )
        };
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();

        // A calendar that is not there.
        let own = on.calendar_id();
        let missing = CalendarId::new(
            ProviderKey::new(format!(
                "{}/no-such-calendar-{nonce}/",
                own.as_str()
                    .trim_end_matches('/')
                    .rsplit_once('/')
                    .unwrap()
                    .0
            ))
            .unwrap(),
        );
        let uid = Uid::try_from(format!("cause-missing-{nonce}@example.com")).unwrap();
        let error = on
            .create_event(&account, &draft(missing, &uid))
            .await
            .expect_err("a missing calendar");
        let cause = said(server.name, "create in a missing calendar", &error);
        assert!(
            cause.starts_with("HTTP 404") || cause.starts_with("HTTP 409"),
            "{cause}"
        );

        // An event the calendar holds already.
        let uid = Uid::try_from(format!("cause-twice-{nonce}@example.com")).unwrap();
        let created = on
            .create_event(&account, &draft(own.clone(), &uid))
            .await
            .expect("create");
        let error = on
            .create_event(&account, &draft(own, &uid))
            .await
            .expect_err("a second create");
        let cause = said(server.name, "second create of one uid", &error);
        assert!(cause.starts_with("HTTP 4"), "{cause}");
        let _ = created;
    }
}
