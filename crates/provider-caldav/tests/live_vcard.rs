//! Gated live vCard round trip (`contacts/vcard.rs`) against every harness server with CardDAV:
//! Stalwart (`STALWART_HTTP_ADDR`, in the scratch account Bob's home), SabreDAV
//! (`SABREDAV_HTTP_ADDR`) and Nextcloud (`NEXTCLOUD_HTTP_ADDR`). Each skips when its address is
//! unset, so the offline `cargo test --workspace` stays green.

#![cfg(feature = "import")]

use std::time::Duration;

use engine_core::ids::AccountId;
use provider_caldav::{CardDavConfig, CardDavProvider, Credentials};
use stalwart_harness::Harness;

#[path = "contacts/import.rs"]
#[allow(dead_code)]
mod contact_import;
#[path = "contacts/vcard.rs"]
mod vcard;

use contact_import::DavServer;

/// Connects to `server`'s home, retrying briefly so a just-started container is tolerated.
async fn connect(server: &DavServer) -> CardDavProvider {
    let config = CardDavConfig::new(
        server.base.clone(),
        Credentials::Basic {
            username: server.user.clone(),
            password: server.pass.clone(),
        },
        engine_http::test_server::user_agent(),
    );
    let mut last = None;
    for _ in 0..15 {
        match CardDavProvider::connect(config.clone()).await {
            Ok(provider) => return provider,
            Err(err) => {
                last = Some(err);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    panic!("could not connect: {last:?}");
}

async fn run(server: DavServer, account: &str) {
    let provider = connect(&server).await;
    let account = AccountId::try_from(account).unwrap();
    vcard::vcard_round_trip(&provider, &account, &server).await;
}

#[tokio::test]
async fn stalwart_vcard_round_trip() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping stalwart_vcard_round_trip: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("harness ready");
    let [bob, _] = harness.scratch.clone();
    let server = DavServer {
        base: format!("http://{}", harness.http_addr),
        user: bob.address,
        pass: bob.password,
        refuses_second_uid: true,
    };
    run(server, "stalwart-vcard").await;
}

#[tokio::test]
async fn sabredav_vcard_round_trip() {
    let Ok(addr) = std::env::var("SABREDAV_HTTP_ADDR") else {
        eprintln!("skipping sabredav_vcard_round_trip: SABREDAV_HTTP_ADDR unset");
        return;
    };
    let server = DavServer {
        base: format!("http://{addr}"),
        user: std::env::var("SABREDAV_USER").unwrap_or_else(|_| "alice@test.local".to_owned()),
        pass: std::env::var("SABREDAV_PASS").unwrap_or_else(|_| "sabredav-alice-pw".to_owned()),
        refuses_second_uid: false,
    };
    run(server, "sabredav-vcard").await;
}

#[tokio::test]
async fn nextcloud_vcard_round_trip() {
    let Ok(addr) = std::env::var("NEXTCLOUD_HTTP_ADDR") else {
        eprintln!("skipping nextcloud_vcard_round_trip: NEXTCLOUD_HTTP_ADDR unset");
        return;
    };
    let server = DavServer {
        base: format!("http://{addr}"),
        user: std::env::var("NEXTCLOUD_USER").unwrap_or_else(|_| "alice".to_owned()),
        pass: std::env::var("NEXTCLOUD_PASS").unwrap_or_else(|_| "nextcloud-alice-pw".to_owned()),
        refuses_second_uid: true,
    };
    run(server, "nextcloud-vcard").await;
}
