//! `provider-google` — the Google Gmail, Calendar, and People provider.
//!
//! Google is the cloud-API counterpart to `provider-graph` (OAuth bearer + JSON over
//! HTTP), housing mail (Gmail), calendar (Google Calendar), and contacts (People)
//! behind one shared HTTP transport. The
//! two halves differ in sync shape in ways that make Google *simpler* than Graph:
//!
//! - **Gmail mail sync is account-global.** Gmail's `historyId` is an account-wide incremental
//!   cursor (like JMAP's per-account `Email` state, unlike Graph's per-folder `delta` or IMAP's
//!   per-mailbox state), so all of an account's messages sync under one
//!   [`SyncScope::GmailMessages`](engine_core::sync::SyncScope) — there is **no** per-label
//!   fan-out. Labels are **multi-membership** on the message itself (`labelIds`), synced under
//!   [`SyncScope::GmailLabelList`](engine_core::sync::SyncScope).
//! - **Google Calendar is IANA-native** (event times carry an IANA `timeZone`, so no Windows-zone
//!   table is needed) and returns **recurring masters with an RFC 5545 `RRULE`** (the master + rule
//!   + local-expansion model the engine wants), unlike Graph's pre-expanded `calendarView`.
//!
//! # Layers
//!
//! - `error` — [`GoogleError`] and its classification into the engine's `FailureClass`.
//! - `base64url` — the URL-safe base64 codec Gmail's `raw` message field uses.
//! - `json` — pure `serde_json::Value` extraction helpers.
//! - `transport` — bearer HTTP behind the `GoogleTransport` seam ([`GoogleClient`]).
//! - `throttle` — which of Gmail's two refusals its status can recognise, and which one only its
//!   body can.
//!
//! Mail, calendar, and People read/sync and writes share this transport spine.

mod affiliation;
mod base64url;
mod cal_conference;
mod cal_conference_write;
mod cal_fetch;
mod cal_id;
mod cal_invite;
mod cal_normalize;
mod cal_override;
mod cal_write;
mod calendar;
mod contact;
mod contact_normalize;
mod contact_photo;
mod contact_source;
mod contact_write;
mod cursor;
mod drafts;
mod endpoint;
mod error;
mod fetch;
mod free_busy;
mod http_transport;
mod identity;
mod imap_cursor;
mod imap_labels;
mod imap_mail;
mod imap_pass;
mod imap_sources;
mod json;
mod keyword_guard;
mod label_counts;
mod labels_list;
mod labels_write;
mod meet_meetings;
mod message_fetch;
mod mutate;
mod named_labels;
mod normalize;
mod pass;
mod provider;
mod quota;
mod report;
mod rooms;
mod rules;
mod rules_apply;
mod rules_apply_support;
mod rules_query;
mod rules_read;
mod rules_write;
mod submit;
mod throttle;
mod transport;
mod vacation;
mod window_listing;
mod write_outcome;

#[cfg(test)]
mod contact_fixture_tests;
#[cfg(test)]
mod contact_shape_tests;
#[cfg(test)]
mod contact_tests;
#[cfg(test)]
mod mail_write_outcome_tests;
#[cfg(test)]
mod message_detail_tests;
#[cfg(test)]
mod rules_fake;
#[cfg(test)]
mod send_outcome_tests;
#[cfg(test)]
mod stored_cursor_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod waiting_moves_tests;
#[cfg(test)]
mod write_outcome_tests;

pub use calendar::GoogleCalendarProvider;
pub use contact::GoogleContactProvider;
pub use contact_source::GoogleContactSource;
pub use endpoint::GoogleEndpoint;
pub use error::GoogleError;
pub use meet_meetings::MeetMeetings;
pub use provider::GmailProvider;
pub use transport::GoogleClient;
