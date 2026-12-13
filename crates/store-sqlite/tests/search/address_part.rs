//! `from:`/`to:`/`cc:` with less than a whole address: a value that is not `local@domain`
//! matches any address or display name containing it, ignoring case; a whole address still
//! matches only itself.

use engine_core::mail::EmailAddress;

use super::*;

const NONE: [&str; 0] = [];

/// A message from `from`, filed in the inbox.
fn from(id: &str, from: EmailAddress) -> Message {
    let mut m = message(id, "Hello", "placeholder@example.com", "inbox");
    m.envelope.from = vec![from];
    m
}

async fn keys(store: &SqliteStore<ManualClock>, query: &str) -> Vec<String> {
    let mut keys: Vec<String> = store
        .search_mail(std::slice::from_ref(&mail_scope()), &parse_mail(query), 10)
        .await
        .unwrap()
        .keys()
        .iter()
        .map(|key| key.as_str().to_owned())
        .collect();
    keys.sort();
    keys
}

async fn senders() -> SqliteStore<ManualClock> {
    let store = store();
    ingest_mail(
        &store,
        &mail_scope(),
        vec![
            from("by-address", EmailAddress::new("dennis@example.com")),
            from(
                "by-name",
                EmailAddress::named("Dennis Smith", "ds@example.org"),
            ),
            from("other", EmailAddress::named("Bob", "bob@example.net")),
            from("longer", EmailAddress::new("xdennis@example.com")),
        ],
    )
    .await;
    store
}

#[tokio::test]
async fn part_of_a_name_or_address_matches_every_sender_containing_it() {
    let store = senders().await;
    assert_eq!(
        keys(&store, "from:dennis").await,
        ["by-address", "by-name", "longer"]
    );
    assert_eq!(
        keys(&store, "from:DENNIS").await,
        ["by-address", "by-name", "longer"],
        "case is ignored"
    );
}

#[tokio::test]
async fn a_domain_matches_its_senders() {
    let store = senders().await;
    assert_eq!(keys(&store, "from:example.org").await, ["by-name"]);
    assert_eq!(keys(&store, "from:@example.net").await, ["other"]);
}

#[tokio::test]
async fn a_whole_address_matches_only_itself() {
    let store = senders().await;
    // `xdennis@example.com` contains it, and is another person.
    assert_eq!(
        keys(&store, "from:Dennis@Example.com").await,
        ["by-address"]
    );
}

#[tokio::test]
async fn a_quoted_name_matches_across_its_space() {
    let store = senders().await;
    assert_eq!(keys(&store, r#"from:"dennis smith""#).await, ["by-name"]);
}

#[tokio::test]
async fn repeated_values_are_alternatives() {
    let store = senders().await;
    assert_eq!(
        keys(&store, "from:bob from:Dennis@example.com").await,
        ["by-address", "other"]
    );
}

#[tokio::test]
async fn like_wildcards_in_a_value_are_literal() {
    let store = senders().await;
    assert_eq!(keys(&store, "from:%").await, NONE);
    assert_eq!(keys(&store, "from:d_nnis").await, NONE);
    assert_eq!(keys(&store, r"from:\").await, NONE);
}

#[tokio::test]
async fn to_and_cc_match_part_of_an_address_too() {
    let store = store();
    let mut message = message("m", "Hello", "a@example.com", "inbox");
    message.envelope.to = vec![EmailAddress::named("Eva Jansen", "eva@example.com")];
    message.envelope.cc = vec![EmailAddress::new("team@example.org")];
    ingest_mail(&store, &mail_scope(), vec![message]).await;

    assert_eq!(keys(&store, "to:jansen").await, ["m"]);
    assert_eq!(keys(&store, "cc:team").await, ["m"]);
    assert_eq!(keys(&store, "cc:jansen").await, NONE, "fields stay apart");
}
