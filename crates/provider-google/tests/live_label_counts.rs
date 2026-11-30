//! Gated live proof that the label listing carries each folder's server-side message counts,
//! the two fields `users.labels.list` leaves out and `users.labels.get` answers.
//!
//! Read-only: nothing is created, changed or sent. Skips unless `GOOGLE_ACCESS_TOKEN` is set:
//!
//! ```sh
//! GOOGLE_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/google-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-google --test live_label_counts -- --nocapture
//! ```

use engine_core::{ids::AccountId, sync::SyncUpdate};
use engine_provider::Provider;
use provider_google::{GmailProvider, GoogleClient};

#[tokio::test]
async fn live_every_listed_label_carries_its_counts_but_the_archive_home() {
    let Some(token) = std::env::var("GOOGLE_ACCESS_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    else {
        eprintln!("skipping live_label_counts: GOOGLE_ACCESS_TOKEN unset");
        return;
    };
    let client = GoogleClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    let sync = GmailProvider::new(client)
        .sync_mailboxes(&AccountId::try_from("live").unwrap(), None)
        .await
        .expect("sync labels");
    let SyncUpdate::Snapshot { objects, .. } = &sync.update else {
        panic!("expected a label snapshot");
    };
    for mailbox in objects {
        eprintln!(
            "{:<24} total {:?} unread {:?}",
            mailbox.id.as_str(),
            mailbox.total_count,
            mailbox.unread_count
        );
        if mailbox.id.as_str() == "ALL_MAIL" {
            // Ours, not a label: nothing to ask.
            assert_eq!((mailbox.total_count, mailbox.unread_count), (None, None));
            continue;
        }
        let (total, unread) = (mailbox.total_count, mailbox.unread_count);
        assert!(
            total.is_some() && unread.is_some(),
            "{} has no counts",
            mailbox.id.as_str()
        );
        assert!(
            unread <= total,
            "{} unread exceeds total",
            mailbox.id.as_str()
        );
    }
    let inbox = objects.iter().find(|m| m.id.as_str() == "INBOX").unwrap();
    assert!(
        inbox.total_count.unwrap() > 0,
        "the test account's inbox is not empty"
    );
}
