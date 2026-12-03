//! Gated live: one `DavEndpoint` serves two accounts of the Stalwart harness. Each bind
//! discovers its own home with its own credential, and a subject's second connect starts no
//! discovery.
//!
//! The offline suite (`src/dav_endpoint_tests.rs`) asserts what each request carried against a
//! fake that answers by `Authorization`; only a server says that two real principals have two
//! homes. Each claim has its control: the homes differ and each names its own account, the
//! requests through a counting proxy (discovery's first request goes through it) are counted
//! for the first connect of each subject, and a second connect adds none.
//!
//! ```sh
//! STALWART_HTTP_ADDR=127.0.0.1:18080 \
//!   cargo test -p provider-caldav --test live_endpoint -- --nocapture
//! ```

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use engine_core::ids::AccountId;
use engine_provider::{
    CalendarSync, Credential, CredentialSource, CredentialSubject, FixedCredential,
};
use provider_caldav::{DavEndpoint, DavEndpointConfig};
use stalwart_harness::Harness;

/// A forwarding proxy in front of `target` that counts the HTTP requests sent through it: every
/// request line ends in `HTTP/1.1`, which a body never carries in these tests.
fn counting_proxy(target: String) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&requests);
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { break };
            let Ok(server) = TcpStream::connect(&target) else {
                continue;
            };
            let (mut from_client, mut to_server) =
                (client.try_clone().unwrap(), server.try_clone().unwrap());
            let (mut from_server, mut to_client) = (server, client);
            let counter = Arc::clone(&counter);
            std::thread::spawn(move || {
                let mut buffer = [0_u8; 16 * 1024];
                while let Ok(read) = from_client.read(&mut buffer) {
                    if read == 0 {
                        break;
                    }
                    let text = String::from_utf8_lossy(&buffer[..read]);
                    counter.fetch_add(text.matches("HTTP/1.1\r\n").count(), Ordering::SeqCst);
                    if to_server.write_all(&buffer[..read]).is_err() {
                        break;
                    }
                }
            });
            std::thread::spawn(move || {
                let mut buffer = [0_u8; 16 * 1024];
                while let Ok(read) = from_server.read(&mut buffer) {
                    if read == 0 || to_client.write_all(&buffer[..read]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    (format!("http://{addr}"), requests)
}

fn source(subject: &str, address: &str, password: &str) -> Arc<dyn CredentialSource> {
    Arc::new(FixedCredential::new(
        CredentialSubject::new(subject),
        Credential::password(address, password),
    ))
}

#[tokio::test]
async fn live_two_accounts_on_one_endpoint_discover_their_own_homes() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_endpoint: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(std::time::Duration::from_secs(30))
        .expect("harness ready");
    let (proxy, requests) = counting_proxy(harness.http_addr.clone());
    let endpoint = DavEndpoint::new(DavEndpointConfig::new(
        proxy,
        engine_http::test_server::user_agent(),
    ))
    .expect("an endpoint");
    let (bob, carol) = (&harness.scratch[0], &harness.scratch[1]);
    let bobs = source("live-dav-endpoint-bob", &bob.address, &bob.password);
    let carols = source("live-dav-endpoint-carol", &carol.address, &carol.password);

    let a = endpoint
        .bind(Arc::clone(&bobs))
        .connect_calendars("/.well-known/caldav", None)
        .await
        .expect("bob connects");
    let after_bob = requests.load(Ordering::SeqCst);
    assert!(after_bob > 0, "bob's discovery went through the proxy");
    let b = endpoint
        .bind(carols)
        .connect_calendars("/.well-known/caldav", None)
        .await
        .expect("carol connects");
    let after_carol = requests.load(Ordering::SeqCst);
    assert!(after_carol > after_bob, "carol discovered for herself");
    let again = endpoint
        .bind(bobs)
        .connect_calendars("/.well-known/caldav", None)
        .await
        .expect("bob connects again");
    assert_eq!(
        requests.load(Ordering::SeqCst),
        after_carol,
        "bob's second connect started no discovery"
    );

    let (bob_principal, carol_principal) = (
        a.principal_url().expect("bob's principal").to_owned(),
        b.principal_url().expect("carol's principal").to_owned(),
    );
    assert!(bob_principal != carol_principal, "two principals");
    assert!(
        again.principal_url() == Some(bob_principal.as_str()),
        "the cached discovery is not bob's"
    );
    // Each lists calendars with its own credential through the discovered home.
    let account = AccountId::try_from("live-dav-endpoint").unwrap();
    for provider in [&a, &b, &again] {
        provider
            .sync_calendars(&account, None)
            .await
            .expect("the calendars of the account that signed in");
    }
}

/// #474's shared address books go through the endpoint's per-subject state: one subject's
/// shared store is discovered once, kept apart from her own home, and kept for her alone.
#[tokio::test]
async fn live_a_shared_address_book_is_discovered_once_per_subject_through_the_endpoint() {
    use engine_provider::Provider;

    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_endpoint: STALWART_HTTP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(std::time::Duration::from_secs(30))
        .expect("harness ready");
    let (proxy, requests) = counting_proxy(harness.http_addr.clone());
    let endpoint = DavEndpoint::new(DavEndpointConfig::new(
        proxy,
        engine_http::test_server::user_agent(),
    ))
    .expect("an endpoint");
    let alice = source(
        "live-dav-endpoint-alice",
        &harness.account,
        &harness.password,
    );
    let carol = &harness.scratch[1];
    let carols = source("live-dav-endpoint-carol", &carol.address, &carol.password);
    let discovery = "/.well-known/carddav";

    let cost = |from: usize| requests.load(Ordering::SeqCst) - from;
    let start = requests.load(Ordering::SeqCst);
    let own = endpoint
        .bind(Arc::clone(&alice))
        .connect_contacts(discovery, "default", None)
        .await
        .expect("alice's own book");
    let own_first = cost(start);
    let stores = own.list_shared_accounts().await.expect("listing");
    let store = stores
        .first()
        .expect("the harness shares a store with alice");
    let start = requests.load(Ordering::SeqCst);
    let shared = endpoint
        .bind(Arc::clone(&alice))
        .connect_contacts(discovery, "default", Some(&store.handle))
        .await
        .expect("the shared store");
    let shared_first = cost(start);
    assert!(
        shared.principal_url() == own.principal_url(),
        "the credential's own principal is still the one that lists"
    );
    // A kept discovery still asks the home what it holds, but nothing is discovered again.
    let start = requests.load(Ordering::SeqCst);
    endpoint
        .bind(Arc::clone(&alice))
        .connect_contacts(discovery, "default", Some(&store.handle))
        .await
        .expect("the shared store again");
    let shared_again = cost(start);
    let start = requests.load(Ordering::SeqCst);
    endpoint
        .bind(alice)
        .connect_contacts(discovery, "default", None)
        .await
        .expect("her own again");
    let own_again = cost(start);
    assert!(
        shared_first > shared_again && own_first > own_again,
        "both discoveries were kept, apart: {own_first}/{own_again} and {shared_first}/{shared_again}"
    );
    let before = requests.load(Ordering::SeqCst);
    // Carol's own discovery is her own, and the store is not hers to open through alice's.
    endpoint
        .bind(carols)
        .connect_contacts(discovery, "default", None)
        .await
        .expect("carol's own book");
    assert!(
        requests.load(Ordering::SeqCst) > before,
        "carol discovered for herself"
    );
}
