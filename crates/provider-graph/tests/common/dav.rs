//! The CalDAV harness servers a gated live suite writes to (Stalwart, SabreDAV, Nextcloud), the
//! ones whose address variable is set.

use engine_core::{
    ids::{AccountId, CalendarId},
    sync::SyncUpdate,
};
use engine_provider::CalendarSync;
use provider_caldav::CalDavProvider;

pub(crate) const SCRATCH: &str = "Graph export (live suite)";

pub(crate) struct Server {
    pub(crate) name: &'static str,
    pub(crate) base: String,
    pub(crate) user: String,
    pub(crate) pass: String,
}

pub(crate) fn servers() -> Vec<Server> {
    let var =
        |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
    let mut servers = Vec::new();
    for (name, gate, user, pass, user_default, pass_default) in [
        (
            "stalwart",
            "STALWART_HTTP_ADDR",
            "STALWART_ACCOUNT",
            "STALWART_PASSWORD",
            "alice@test.local",
            "harness-alice-pw",
        ),
        (
            "sabredav",
            "SABREDAV_HTTP_ADDR",
            "SABREDAV_USER",
            "SABREDAV_PASS",
            "alice@test.local",
            "sabredav-alice-pw",
        ),
        (
            "nextcloud",
            "NEXTCLOUD_HTTP_ADDR",
            "NEXTCLOUD_USER",
            "NEXTCLOUD_PASS",
            "alice",
            "nextcloud-alice-pw",
        ),
    ] {
        if let Ok(addr) = std::env::var(gate) {
            servers.push(Server {
                name,
                base: format!("http://{addr}"),
                user: var(user, user_default),
                pass: var(pass, pass_default),
            });
        }
    }
    servers
}

pub(crate) async fn sweep(server: &Server, provider: &CalDavProvider, account: &AccountId) {
    let listing = provider.sync_calendars(account, None).await.unwrap().sync;
    let SyncUpdate::Snapshot { objects, .. } = listing.update else {
        return;
    };
    for calendar in objects.into_iter().filter(|c| c.name == SCRATCH) {
        remove(server, &calendar.id).await;
    }
}

/// `DELETE` of the scratch calendar collection, which no engine verb does.
pub(crate) async fn remove(server: &Server, calendar: &CalendarId) {
    let url = format!("{}{}", server.base, calendar.as_str());
    let answer = reqwest::Client::new()
        .delete(url)
        .basic_auth(&server.user, Some(&server.pass))
        .send()
        .await
        .expect("DELETE the scratch calendar");
    assert!(answer.status().is_success(), "{}", answer.status());
}
