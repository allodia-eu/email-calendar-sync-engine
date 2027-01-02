//! `provider-caldav` — the CalDAV (calendar) read/sync **and write** provider
//! adapter.
//!
//! This is the calendar half of build-order step 5 (`north-star.md`): a CalDAV
//! client that syncs an account's calendars and events into the engine's
//! normalized [`Calendar`](engine_core::calendar::Calendar) /
//! [`Event`](engine_core::calendar::Event) projections, and writes events back with
//! conditional `PUT`/`DELETE`, against the same Stalwart fixture the JMAP and IMAP
//! adapters use. It implements the [`Provider`](engine_provider::Provider) contract,
//! so the generic `engine_sync::sync_calendar` loop drives reads unchanged and the
//! `engine_sync::write_calendar_event` outbox driver drives writes — the only
//! differences from JMAP are the transport (WebDAV over HTTP) and that the calendar
//! payload is **iCalendar** (RFC 5545) which this crate parses (reads) and carries
//! verbatim (writes), where JMAP supplied JSCalendar directly. `caldav.md` is
//! authoritative for the design.
//!
//! Layers (mirroring `provider-jmap`'s `Executor` seam so the whole protocol is
//! offline-testable by replaying captured transcripts):
//! - The iCalendar layer is **not** in this crate — it is `engine_ical`, because iCalendar also
//!   arrives over *mail* (iMIP) on accounts with no CalDAV in the picture at all. It parses text →
//!   normalized [`Event`](engine_core::calendar::Event)s, folding a resource's master +
//!   `RECURRENCE-ID` override `VEVENT`s into one event, and carries the two writers —
//!   `build_event_ical` (how CalDAV serializes a neutral `EventDraft`) and `patch_event_ical`, the
//!   structural patcher that edits a stored resource *in place* so an edit cannot delete the
//!   properties the projection does not model. Both stay **internal to this crate's write path**: a
//!   host states intent through the neutral write verbs (`engine_provider::EventDraft`/`EventEdit`)
//!   and never assembles iCalendar itself.
//! - `dav` — the WebDAV `multistatus` XML parser.
//! - `transport` — the HTTP `DavExecutor` seam (read reports + writes) + its `reqwest`
//!   implementation.
//! - `discovery`/`calendar` — principal → calendar-home → collection listing.
//! - `sync` — the `sync-collection` REPORT (RFC 6578) snapshot/delta logic.
//! - `write` — conditional `PUT`/`DELETE` (`If-Match`/`If-None-Match`) of event resources.
//! - [`imip`] — iMIP (iTIP over email, RFC 6047): parsing an inbound `text/calendar` scheduling
//!   message into an [`engine_core::scheduling::SchedulingMessage`], and the RSVP write primitive
//!   that patches my `PARTSTAT` into a stored event's raw for a conditional `PUT` back
//!   (`calendar-semantics.md`). This is the one caller of the whole-document write verb
//!   ([`EventWrite`](engine_provider::EventWrite)), because an RSVP is naturally a finished
//!   document rather than a property patch.
//! - `provider` — the [`Provider`](engine_provider::Provider) implementation.
//! - `talk` — [`TalkMeetings`], the Nextcloud Talk meeting service: not a calendar adapter, but it
//!   speaks to the same server with the same [`Credentials`].

mod caldav_config;
mod calendar;
mod calendar_create;
#[cfg(feature = "import")]
mod calendar_import;
mod carddav;
mod carddav_config;
mod carddav_ops;
mod carddav_shared;
mod carddav_sync;
mod contact_create;
#[cfg(feature = "import")]
mod contact_import;
mod created;
mod credential_hosts;
mod credential_scope;
mod ctag_sync;
mod dav;
mod dav_client;
mod dav_endpoint;
#[cfg(test)]
mod dav_endpoint_tests;
mod dav_ids;
#[cfg(feature = "import")]
mod dav_import;
#[cfg(feature = "import")]
mod dav_replace;
mod default_calendar;
mod delete_guard;
mod discovery;
mod epoch;
mod error;
mod error_cause;
mod free_busy;
mod href;
pub mod imip;
#[cfg(feature = "import")]
mod import_limits;
mod keyed;
mod multiget;
mod owners;
#[cfg(feature = "import")]
mod precondition;
mod presentation;
mod provider;
mod provider_writes;
mod request;
mod response;
mod rooms;
mod schedule_response;
pub mod schedule_status;
mod shared;
mod spelling;
mod sync;
mod sync_pages;
mod talk;
mod target;
#[cfg(test)]
mod test_support;
mod throttle;
mod transport;
#[cfg(feature = "import")]
mod uid_listing;
mod write;
mod write_outcome;
mod write_refusal;

#[cfg(test)]
mod bound_tests;
#[cfg(test)]
mod canonical_edge_tests;
#[cfg(test)]
mod carddav_class_tests;
#[cfg(test)]
mod carddav_tests;
#[cfg(test)]
mod carddav_unit_tests;
#[cfg(test)]
mod carddav_write_tests;
#[cfg(test)]
mod contract_tests;
#[cfg(test)]
mod credential_failure_tests;
#[cfg(test)]
mod credential_source_tests;
#[cfg(test)]
mod ctag_sync_tests;
#[cfg(test)]
mod delete_guard_tests;
#[cfg(test)]
mod discovery_start_tests;
#[cfg(test)]
mod double_encoding_tests;
#[cfg(test)]
mod keyed_tests;
#[cfg(test)]
mod multiget_spelling_tests;
#[cfg(test)]
mod new_event_id_tests;
#[cfg(test)]
mod spelling_fixture_tests;
#[cfg(test)]
mod stored_cursor_tests;
#[cfg(test)]
mod truncated_tests;
#[cfg(test)]
mod unlocated_tests;
#[cfg(test)]
mod unreadable_tests;
#[cfg(test)]
mod write_outcome_tests;

pub use caldav_config::CalDavConfig;
pub use carddav::CardDavProvider;
pub use carddav_config::CardDavConfig;
#[allow(deprecated)]
pub use credential_hosts::CredentialHosts;
pub use dav_endpoint::{DavBinding, DavEndpoint, DavEndpointConfig};
/// The product a host names in every request's `User-Agent`, required by both configs.
pub use engine_http::UserAgent;
pub use error::CalDavError;
pub use provider::CalDavProvider;
pub use talk::TalkMeetings;
pub use transport::Credentials;

/// Parses arbitrary bytes as an iCalendar object resource through the full
/// normalize pipeline, discarding the result — the entry point for the `fuzz/`
/// cargo-fuzz target (mirrors `provider-jmap`'s `fuzz_parse`). The invariant is
/// panic-freedom on hostile input (`north-star.md` security). Hidden behind the
/// `fuzzing` feature.
#[cfg(feature = "fuzzing")]
pub fn fuzz_parse(data: &[u8]) {
    use engine_core::ids::{CalendarId, EventId};
    let (Ok(id), Ok(calendar)) = (
        EventId::try_from("/fuzz/r.ics"), // dav-id: exempt fixed fuzz name
        CalendarId::try_from("/fuzz/"),   // dav-id: exempt fixed fuzz name
    ) else {
        return;
    };
    let _ = engine_ical::parse_calendar_object(&String::from_utf8_lossy(data), id, calendar);
}
