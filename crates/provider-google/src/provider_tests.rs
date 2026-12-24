//! Offline provider-orchestration tests: `sync_mailboxes`, the snapshot/history-delta
//! `sync_email` drain, the 404-restart, and message-source fetch — all against the
//! captured fixtures through the fixture-routing fake.

use engine_core::{
    error::FailureClass,
    ids::{MailboxId, MessageId},
    mail::{MailboxRole, Message},
    membership::Memberships,
    sync::SyncUpdate,
};
use engine_http::test_server::{answering, reply};
use futures_util::StreamExt;

use super::*;
use crate::test_support::{
    capturing_replay_server, fake_client, fake_client_fallible, json, retry, tls, user_agent,
};

const LABELS: &str = include_str!("../tests/fixtures/mail/labels.json");
const PROFILE: &str = include_str!("../tests/fixtures/mail/profile.json");
const LIST: &str = include_str!("../tests/fixtures/mail/messages_list.json");
const META: &str = include_str!("../tests/fixtures/mail/message_metadata.json");
const META_LABELED: &str = include_str!("../tests/fixtures/mail/message_metadata_labeled.json");
const RAW: &str = include_str!("../tests/fixtures/mail/message_raw.json");
const HISTORY: &str = include_str!("../tests/fixtures/mail/history_delta.json");
const HISTORY_GONE: &str = include_str!("../tests/fixtures/error/history_gone.json");
const QUOTA_EXCEEDED: &str = include_str!("../tests/fixtures/error/quota_exceeded_untimed.json");

fn account() -> AccountId {
    AccountId::try_from("acct-1").unwrap()
}

fn message_routes() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        ("/messages/message-2", json(META_LABELED)),
        ("/messages/message-1", json(META)),
        (
            "/messages/message-0",
            serde_json::json!({ "id": "message-0", "threadId": "message-0", "labelIds": ["INBOX"] }),
        ),
    ]
}

#[test]
fn scopes_are_account_global_for_mail_and_a_label_container() {
    let provider = GmailProvider::new(fake_client(vec![]));
    assert_eq!(
        provider.email_scope(&account()),
        SyncScope::GmailMessages { account: account() }
    );
    assert_eq!(
        provider.mailbox_scope(&account()),
        SyncScope::GmailLabelList { account: account() }
    );
    // Mail read + on-demand source + writes + submission.
    let caps = provider.connection_info().capabilities;
    assert!(caps.mail() && caps.message_source());
    assert!(caps.submission() && caps.mail_writes());
    // No keyword reaches the filed copy: Gmail keeps no custom keywords.
    assert!(!caps.sent_copy_keywords());
    // The fake transport reports HTTP/2, so connection_info surfaces it.
    assert!(provider.connection_info().http_version.is_some());
    // And the transport's fetch ceiling, so a caller draining single fetches (the body warm)
    // overlaps them the way the snapshot already does rather than paying a round trip each.
    assert_eq!(
        provider.connection_info().concurrent_fetches,
        crate::fetch::MAX_CONCURRENT_GETS
    );
}

#[tokio::test]
async fn sync_mailboxes_snapshots_labels_with_roles_and_all_mail() {
    let provider = GmailProvider::new(fake_client(vec![("/labels", json(LABELS))]));
    let sync = provider.sync_mailboxes(&account(), None).await.unwrap();
    assert!(sync.is_snapshot());
    let SyncUpdate::Snapshot { objects, present } = &sync.update else {
        panic!("expected a label snapshot");
    };
    let roles: std::collections::BTreeSet<MailboxRole> =
        objects.iter().filter_map(|m| m.role.clone()).collect();
    assert!(roles.contains(&MailboxRole::Inbox));
    assert!(roles.contains(&MailboxRole::Archive)); // the synthetic archive home
    // Present set covers every emitted label (full snapshot each pass).
    assert_eq!(present.len(), objects.len());
}

#[tokio::test]
async fn sync_email_backfills_and_reconciles_on_the_pass_after() {
    let mut routes = vec![
        ("/profile", json(PROFILE)),
        (
            "/history?startHistoryId",
            serde_json::json!({ "historyId": "1988" }),
        ),
        ("/messages?maxResults", json(LIST)),
    ];
    routes.extend(message_routes());
    let provider = GmailProvider::new(fake_client(routes));

    // A first sync fetches the window additively and leaves the reconcile to the next pass.
    let backfill = provider.sync_email(&account(), None).await.unwrap();
    let SyncUpdate::Delta { changed, .. } = &backfill.update else {
        panic!("a backfill is additive");
    };
    assert_eq!(changed.len(), 3);
    assert_eq!(backfill.next_cursor.as_str(), "reconcile;h=1988");

    // The next pass lists the window's ids and ends on the historyId the backfill captured.
    let reconcile = provider
        .sync_email(&account(), Some(&backfill.next_cursor))
        .await
        .unwrap();
    let SyncUpdate::Snapshot { objects, present } = &reconcile.update else {
        panic!("a reconcile tombstones what is absent");
    };
    assert_eq!(objects.as_slice(), []);
    assert_eq!(present.len(), 3);
    assert_eq!(reconcile.next_cursor.as_str(), "1988");
}

#[tokio::test]
async fn sync_email_delta_is_additive_and_advances_the_cursor() {
    let mut routes = vec![("/history?startHistoryId", json(HISTORY))];
    routes.extend(message_routes());
    let provider = GmailProvider::new(fake_client(routes));
    let sync = provider
        .sync_email(&account(), Some(&SyncState::new("1532")))
        .await
        .unwrap();
    // A delta is additive: changed messages + explicit removals, no present set.
    assert!(!sync.is_snapshot());
    let SyncUpdate::Delta {
        changed,
        patched,
        removed,
    } = &sync.update
    else {
        panic!("expected a delta");
    };
    assert_eq!(
        changed.len(),
        1,
        "message-1 was added, so it is fetched whole"
    );
    assert_eq!(patched.len(), 1, "message-2 only changed labels");
    assert_eq!(removed.as_slice(), []);
    assert_eq!(sync.next_cursor.as_str(), "1681");
}

#[tokio::test]
async fn sync_email_backfills_again_when_the_history_cursor_expired() {
    // The stored historyId aged out (404 → HistoryExpired); the stream drops it and fetches the
    // window again from the profile cursor, leaving the reconcile to the next pass.
    let mut routes: Vec<(&str, crate::test_support::FakeRoute)> = vec![
        // The fresh cursor before the stale one, which is a prefix of it.
        (
            "/history?startHistoryId=1988",
            Ok(serde_json::json!({ "historyId": "1988" })),
        ),
        ("/history?startHistoryId=1", Err((404, json(HISTORY_GONE)))),
    ];
    routes.push(("/profile", Ok(json(PROFILE))));
    routes.push(("/messages?maxResults", Ok(json(LIST))));
    for (k, v) in message_routes() {
        routes.push((k, Ok(v)));
    }
    let provider = GmailProvider::new(fake_client_fallible(routes));
    let sync = provider
        .sync_email(&account(), Some(&SyncState::new("1")))
        .await
        .unwrap();
    // Recovery is a fresh backfill, not an error.
    assert!(!sync.is_snapshot());
    assert_eq!(sync.next_cursor.as_str(), "reconcile;h=1988;lost");
}

#[tokio::test]
async fn a_page_refused_partway_still_hands_on_what_it_fetched() {
    // Gmail refuses once a user's per-minute quota is spent, which a backfill can meet partway
    // through a page. The messages fetched before the refusal are passed on ahead of the error,
    // so the pass stores them now rather than only once the page is fetched again.
    let provider = GmailProvider::new(fake_client_fallible(vec![
        ("/profile", Ok(json(PROFILE))),
        (
            "/history?startHistoryId",
            Ok(serde_json::json!({ "historyId": "1988" })),
        ),
        ("/messages?maxResults", Ok(json(LIST))),
        ("/messages/message-2", Ok(json(META_LABELED))),
        ("/messages/message-1", Ok(json(META))),
        ("/messages/message-0", Err((403, json(QUOTA_EXCEEDED)))),
    ]));
    let account = account();
    let items: Vec<_> = provider
        .stream_email(&account, None, SyncWindow::full().into(), 0, 0)
        .collect()
        .await;

    let (last, chunks) = items.split_last().expect("the pass yields something");
    let fetched: Vec<&str> = chunks
        .iter()
        .flat_map(|chunk| &chunk.as_ref().expect("a chunk before the refusal").changed)
        .map(|message| message.id.key().as_str())
        .collect();
    assert_eq!(fetched, ["message-2", "message-1"]);
    let refusal = last.as_ref().expect_err("the pass still ends refused");
    assert_eq!(refusal.class(), FailureClass::RateLimited);
}

#[test]
fn with_since_sets_the_default_sync_window_and_debug_hides_state() {
    use engine_core::time::CalendarDate;
    let since = CalendarDate::new(2026, 4, 1).unwrap();
    let provider = GmailProvider::new(fake_client(vec![])).with_since(since);
    assert_eq!(provider.default_sync_window().floor(), Some(since));
    // A plain provider syncs the whole account.
    assert_eq!(
        GmailProvider::new(fake_client(vec![]))
            .default_sync_window()
            .floor(),
        None
    );
    // Debug is finite and does not leak internals.
    assert!(format!("{provider:?}").contains("GmailProvider"));
}

#[tokio::test]
async fn edit_mail_and_submit_email_route_through_the_provider() {
    // The provider's write wrappers delegate to mutate/submit; drive both through it.
    let provider = GmailProvider::new(fake_client(vec![
        ("/messages/message-1/modify", json(r#"{"id":"message-1"}"#)),
        (
            "/messages/send",
            serde_json::json!({ "id": "19f7sent0000abcd", "threadId": "19f7sent0000abcd" }),
        ),
    ]));
    let receipt = provider
        .edit_mail(
            &account(),
            &engine_provider::MailEdit::mark_seen(
                engine_core::ids::ProviderKey::new("message-1").unwrap(),
                true,
            ),
        )
        .await
        .unwrap();
    assert_eq!(receipt.message_key.as_str(), "message-1");

    let draft = engine_provider::Draft::new(
        engine_core::ids::MessageIdHeader::new("send-via-provider@test.local").unwrap(),
        engine_core::mail::EmailAddress::new("testuser@example.test"),
        vec![engine_core::mail::EmailAddress::new(
            "testuser@example.test",
        )],
        "Subject",
        "Body",
    )
    .with_sent_copy_keyword(engine_core::mail::Keyword::new("project-x").unwrap());
    let sent = provider
        .submit_email(
            &account(),
            &draft,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .unwrap();
    assert_eq!(sent.email_key.as_str(), "19f7sent0000abcd");
    // Gmail keeps no custom keyword, so the send goes out and says none were kept.
    assert!(sent.sent_copy_kept.keywords.is_empty());
}

#[tokio::test]
async fn fetch_message_source_fetches_and_decodes_the_raw() {
    let provider = GmailProvider::new(fake_client(vec![("/messages/message-1", json(RAW))]));
    let message = Message::new(
        MessageId::try_from("message-1").unwrap(),
        Memberships::of_one(MailboxId::try_from("INBOX").unwrap()),
    );
    let raw = provider
        .fetch_message_source(&account(), &message)
        .await
        .unwrap();
    let text = String::from_utf8(raw.as_bytes().to_vec()).unwrap();
    assert!(text.contains("Fixture: first message"));
}

const SEND_AS: &str = include_str!("../tests/fixtures/mail/settings_send_as.json");

#[tokio::test]
async fn the_captured_send_as_list_reads_as_an_account_with_no_name_yet() {
    // The bytes a real account returned. `displayName` is **present and empty** on a mailbox
    // nobody has named, so a normalizer that only checked for the property's absence would
    // report a blank name where a host has to report "ask".
    let client = fake_client(vec![("/gmail/v1/users/me/settings/sendAs", json(SEND_AS))]);
    let provider = GmailProvider::new(client);

    let identities = provider.sender_identities(&account()).await.unwrap();

    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0].address.email, "testuser@example.test");
    assert_eq!(identities[0].address.name, None);
}

#[tokio::test]
async fn send_as_settings_are_read_as_the_account_identities() {
    // Routing on the settings path is the request assertion: reading the mail API's
    // profile instead would return the address with no name and read as "Gmail holds
    // none", which is indistinguishable from a correct empty answer.
    let client = fake_client(vec![(
        "/gmail/v1/users/me/settings/sendAs",
        json(
            r#"{"sendAs":[
                {"sendAsEmail":"alice@example.com","displayName":"Alice Smith","isPrimary":true},
                {"sendAsEmail":"sales@example.com","displayName":"Sales"}
            ]}"#,
        ),
    )]);
    let provider = GmailProvider::new(client);

    let identities = provider.sender_identities(&account()).await.unwrap();

    assert_eq!(identities.len(), 2, "every alias, not just the primary");
    assert_eq!(identities[0].address.name.as_deref(), Some("Alice Smith"));
}

#[tokio::test]
async fn setting_a_name_patches_the_send_as_resource_and_nothing_else() {
    let (base, rx) = capturing_replay_server(vec![(
        "/settings/sendAs/",
        json(r#"{"sendAsEmail":"alice@example.com","displayName":"Alice Smith"}"#),
    )]);
    let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
    let provider = GmailProvider::new(client);

    provider
        .set_sender_name(
            &account(),
            &SenderIdentityId::new("alice@example.com"),
            "Alice Smith",
        )
        .await
        .unwrap();

    let request = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    // The address is a path segment, and an address may legally carry characters that
    // would otherwise reshape the path, so it goes on the wire percent-encoded.
    assert!(
        request.starts_with("PATCH /gmail/v1/users/me/settings/sendAs/alice%40example.com "),
        "{request}"
    );
    let body: serde_json::Value =
        serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["displayName"], "Alice Smith");
    // Naming `sendAsEmail` would ask Gmail to change which address the alias is.
    assert_eq!(body.as_object().unwrap().len(), 1, "{body}");
}

#[tokio::test]
async fn a_name_set_with_no_answer_to_say_so_needs_confirming() {
    for (answer, unknown) in [
        (reply("500 Internal Server Error", "text/plain", ""), true),
        (reply("200 OK", "application/json", "{"), false),
    ] {
        let (base, _requests) = answering(move |_| answer.clone());
        let client = GoogleClient::with_base("tok", base, tls(), &retry(), &user_agent()).unwrap();
        let alice = SenderIdentityId::new("alice@example.com");
        let set = GmailProvider::new(client)
            .set_sender_name(&account(), &alice, "Alice Smith")
            .await;
        match set {
            Ok(()) => assert!(!unknown),
            Err(err) => assert!(unknown && err.requires_confirmation(), "{err:?}"),
        }
    }
}

#[test]
fn gmail_keeps_a_sent_copy_keyword_only_once_it_has_a_label_name() {
    let provider = GmailProvider::new(fake_client(vec![]));
    assert!(!provider.connection_info().capabilities.sent_copy_keywords());
    let named = engine_provider::KeywordName::new(
        engine_core::mail::Keyword::new("project-x").unwrap(),
        "Project X",
    )
    .unwrap();
    let provider = GmailProvider::new(fake_client(vec![])).with_keyword_names(vec![named]);
    assert!(provider.connection_info().capabilities.sent_copy_keywords());
}

#[test]
fn gmail_advertises_a_writable_sender_name() {
    let provider = GmailProvider::new(fake_client(vec![]));
    assert_eq!(
        provider.connection_info().capabilities.sender_identities(),
        Some(IdentityControls::Writable)
    );
}

#[tokio::test]
async fn gmail_offers_no_shared_mailbox_mechanism() {
    use engine_core::error::FailureClass;
    use engine_provider::SharedAccounts;

    // A deliberate "no": reaching another user's mailbox over the Gmail API needs a service
    // account with domain-wide delegation, not the user token this adapter holds. Anything
    // else would offer a host an onboarding flow that could only fail.
    let provider = GmailProvider::new(fake_client(vec![]));
    assert_eq!(
        provider.connection_info().capabilities.shared_accounts(),
        SharedAccounts::Unsupported
    );
    for err in [
        provider.list_shared_accounts().await.unwrap_err(),
        provider
            .resolve_shared_account("shared@example.test")
            .await
            .unwrap_err(),
    ] {
        assert_eq!(err.class(), FailureClass::InvalidState, "{err}");
    }
}
