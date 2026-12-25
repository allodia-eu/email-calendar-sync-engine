//! Which addresses are public, and which URLs lead back to this machine.

use super::*;

fn url(host: &str) -> url::Url {
    url::Url::parse(&format!("https://{host}/")).unwrap()
}

#[test]
fn a_policy_of_public_addresses_refuses_every_other_range() {
    for host in [
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "127.0.0.1",
        "0.0.0.0",
        "192.0.0.8",
        "198.18.0.1",
        "203.0.113.1",
        "224.0.0.1",
        "255.255.255.255",
        // The same, as a browser would also read them.
        "2130706433",
        "0x7f.1",
        "[::1]",
        "[::]",
        "[fe80::1]",
        "[fc00::1]",
        "[fd12:3456::1]",
        "[ff02::1]",
        "[2001:db8::1]",
        "[2001::1]",
        "[3fff::1]",
        // An IPv4 address inside an IPv6 one.
        "[::ffff:10.0.0.1]",
        "[::10.0.0.1]",
        "[64:ff9b::10.0.0.1]",
        "[2002:a00:1::1]",
        "localhost",
        "LOCALHOST.",
        "app.localhost",
    ] {
        assert!(!AddressPolicy::PublicOnly.admits(&url(host)), "{host}");
        assert!(AddressPolicy::Any.admits(&url(host)), "{host}");
    }
    for host in [
        "9.9.9.9",
        "100.128.0.1",
        "172.32.0.1",
        "[2620:fe::fe]",
        "[64:ff9b::9.9.9.9]",
        "[2002:909:909::1]",
        "mail.example.com",
    ] {
        assert!(AddressPolicy::PublicOnly.admits(&url(host)), "{host}");
    }
}

#[test]
fn a_url_leads_to_this_machine_in_more_ways_than_one() {
    for host in [
        "127.0.0.1",
        "127.9.9.9",
        "0.0.0.0",
        "[::1]",
        "[::]",
        "[::ffff:127.0.0.1]",
        "localhost",
        "localhost.",
        "app.localhost",
    ] {
        assert!(names_this_machine(&url(host)), "{host}");
    }
    for host in ["10.0.0.1", "localhost.example.com", "[2620:fe::fe]"] {
        assert!(!names_this_machine(&url(host)), "{host}");
    }
}

#[test]
fn of_a_names_addresses_only_the_public_ones_are_used() {
    let found = ["10.0.0.1:0", "9.9.9.9:0", "[fe80::1]:0"];
    let found = found.iter().map(|address| address.parse().unwrap());
    assert_eq!(public(found), ["9.9.9.9:0".parse().unwrap()]);
}

/// `localhost` is in every hosts file, so nothing is asked over the network.
#[tokio::test]
async fn a_name_without_a_public_address_does_not_resolve() {
    let name = "localhost".parse().unwrap();
    assert!(PublicNames.resolve(name).await.is_err());
}

/// The same through a client: the name is on nobody's list, and what it resolves to decides.
#[tokio::test]
async fn a_client_does_not_connect_to_what_a_name_resolves_to() {
    use crate::test_support::{json, server};
    let (base, seen) = server(|_, _| json("200 OK", "{}"));
    let base = base.replace("127.0.0.1", "localhost");
    for (policy, connects) in [
        (AddressPolicy::PublicOnly, false),
        (AddressPolicy::Any, true),
    ] {
        let tls = engine_tls::TlsClientConfig::bundled();
        let client = policy.applied(tls.reqwest_builder().no_proxy()).build();
        let answered = client.unwrap().get(&base).send().await;
        assert_eq!(answered.is_ok(), connects, "{policy:?}");
        assert_eq!(seen.lock().unwrap().is_empty(), !connects);
    }
}
