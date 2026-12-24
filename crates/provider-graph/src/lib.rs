//! `provider-graph` — the Microsoft Graph (v1.0) read/sync provider.
//!
//! Graph is the Microsoft mail/contact counterpart to `provider-jmap` (OAuth bearer + JSON over
//! HTTP), but its mail sync is shaped like IMAP/CalDAV, not JMAP: message `delta`
//! is rooted at a **folder** (`/me/mailFolders/{id}/messages/delta`) with a
//! per-folder `deltaLink` cursor — there is **no** account-wide message delta — so
//! a [`GraphProvider`] is **bound to one folder** for email
//! ([`SyncScope::GraphFolder`](engine_core::sync::SyncScope)) while the folder list
//! syncs under the per-account
//! [`SyncScope::GraphFolderList`](engine_core::sync::SyncScope). The cross-folder
//! fan-out is the orchestrator's job, exactly as for `provider-imap`.
//!
//! Two real-behavior facts (captured from a live account; see
//! `tests/fixtures/README.md`) shape the design:
//!
//! - **Incremental `delta` returns *partial* objects** for changed items (only the changed
//!   properties plus `id`/`parentFolderId`), so the adapter **re-fetches** the full message for
//!   each changed id before emitting it — the engine applies whole objects, not property merges.
//!   The initial snapshot, by contrast, enumerates full objects.
//! - **Personal mail folders carry no `wellKnownName`** and their `displayName` is localized, so a
//!   [`MailboxRole`](engine_core::mail::MailboxRole) is resolved by matching a folder's id against
//!   the well-known-alias endpoints, never by name.
//!
//! # Layers
//!
//! - `error` — [`GraphError`] and its classification into the engine's `FailureClass` taxonomy.
//! - `json`/`normalize` — pure `serde_json::Value` → `Mailbox`/`Message` conversion, unit-tested
//!   against captured fixtures.
//! - `transport` — bearer HTTP behind the `GraphTransport` seam ([`GraphClient`]).
//! - `fetch` — the folder-list resolution and the message snapshot/delta + re-fetch paging.
//! - `mail_pass`: one pass over a folder's mail and how it ended.
//! - `provider` — [`GraphProvider`], the [`Provider`](engine_provider::Provider) impl.
//! - `account`: [`GraphAccount`], the same mail as a feed that ends every pass explicitly.
//!
//! Tier-1 metadata only: like the other adapters, the raw MIME/body is fetched on
//! demand later, not materialized here.

mod account;
mod affiliation;
mod cal_conference;
mod cal_conference_write;
mod cal_cursor;
mod cal_fetch;
mod cal_invite;
mod cal_normalize;
mod cal_override;
mod cal_recur;
mod cal_recur_render;
mod cal_utc;
mod cal_write;
mod cal_zone;
mod calendar;
mod categories;
mod categories_set;
mod contact;
mod contact_details;
mod contact_normalize;
mod contact_photo;
mod contact_write;
mod delta_link;
mod directory;
mod drafts;
mod drafts_attachments;
mod drafts_patch;
mod endpoint;
mod error;
mod fetch;
mod free_busy;
mod free_busy_wire;
mod http_transport;
mod identity;
mod json;
mod labels;
mod labels_items;
mod labels_palette;
mod mail_cursor;
mod mail_pass;
mod mailbox_write;
mod mutate;
mod normalize;
mod normalize_state;
mod paging;
mod principal;
mod provider;
mod readable;
mod rebuild;
mod report;
mod rooms;
mod rules;
mod rules_apply;
mod rules_read;
mod rules_write;
mod shared;
mod submit;
mod teams_meetings;
mod transport;
mod vacation;
mod write_outcome;

#[cfg(test)]
mod cal_export_tests;
#[cfg(test)]
mod capped_folder_fake;
#[cfg(test)]
mod capped_folder_tests;
#[cfg(test)]
mod contact_fixture_tests;
#[cfg(test)]
mod contact_tests;
#[cfg(test)]
mod labels_fake;
#[cfg(test)]
mod mail_write_outcome_tests;
#[cfg(test)]
mod rules_fake;
#[cfg(test)]
mod send_outcome_tests;
#[cfg(test)]
mod stored_cursor_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod write_outcome_tests;

pub use account::GraphAccount;
pub use calendar::GraphCalendarProvider;
pub use contact::{GraphContactProvider, GraphContactSource};
pub use directory::{DirectoryMailbox, MailboxKind};
pub use endpoint::GraphEndpoint;
pub use error::GraphError;
pub use principal::{MailboxAddress, MailboxPrincipal};
pub use provider::GraphProvider;
pub use teams_meetings::TeamsMeetings;
pub use transport::GraphClient;
