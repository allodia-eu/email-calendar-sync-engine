//! A folder's list sorted and narrowed through the facade: the whole folder is ranked before the
//! window is cut, and a count agrees with the rows.

use engine_api::{Engine, MailFilter, MailListScope, MailOrder, MailSortKey, SortDirection};
use engine_core::mail::EmailAddress;

use super::*;

fn from(id: &str, sender: &str, received: &str) -> Message {
    let mut message = message(id, "a", "subject");
    message.received_at = Some(received.parse().unwrap());
    message.envelope.from = vec![EmailAddress {
        name: Some(sender.to_owned()),
        email: format!("{id}@example.com"),
    }];
    message
}

fn key_of(rows: &[engine_api::MailListRow]) -> Vec<&str> {
    rows.iter().map(|row| row.mail.key.as_str()).collect()
}

#[tokio::test]
async fn a_folder_sorted_by_sender_starts_at_a_however_old_that_mail_is() {
    let engine = Engine::open_in_memory().unwrap();
    let mut to_me = from("old", "Anna", "2019-01-01T00:00:00Z");
    to_me.envelope.to = vec![EmailAddress::new("Me@Example.com")];
    let provider = FakeProvider {
        mailboxes: vec![mailbox("a", "Inbox", Some(MailboxRole::Inbox))],
        messages: vec![
            to_me,
            from("new", "Zed", "2026-03-01T00:00:00Z"),
            from("mid", "Émile", "2025-01-01T00:00:00Z"),
        ],
        ..FakeProvider::new()
    };
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            plain(),
            &quiet(),
        )
        .await;
    let inbox = [(account(), MailboxId::try_from("a").unwrap())];
    let scope = MailListScope::FiledIn(&inbox);
    let by_sender = MailOrder {
        key: MailSortKey::Sender,
        direction: SortDirection::Ascending,
    };

    let first = engine
        .mail_list_ordered(scope, None, by_sender, 2)
        .await
        .unwrap();
    assert_eq!(key_of(&first), vec!["old", "mid"]);

    // The default order is the newest-first read.
    let newest = engine
        .mail_list_ordered(scope, None, MailOrder::newest_first(), 10)
        .await
        .unwrap();
    assert_eq!(newest, engine.mailbox_window(&inbox, 10).await.unwrap());
    let whole = engine
        .mail_list_ordered(
            MailListScope::Accounts(&[account()]),
            None,
            MailOrder::newest_first(),
            10,
        )
        .await
        .unwrap();
    assert_eq!(whole, engine.mail_window(&[account()], 10).await.unwrap());

    let me = vec!["me@example.com".to_owned()];
    let addressed = engine
        .mail_list_ordered(
            scope,
            Some(MailFilter::AddressedTo(&me)),
            MailOrder::newest_first(),
            10,
        )
        .await
        .unwrap();
    assert_eq!(key_of(&addressed), vec!["old"]);
    assert_eq!(
        engine
            .mail_count(scope, Some(MailFilter::AddressedTo(&me)))
            .await
            .unwrap(),
        1
    );
    assert_eq!(engine.mail_count(scope, None).await.unwrap(), 3);
}
