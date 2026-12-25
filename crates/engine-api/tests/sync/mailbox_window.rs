//! A folder's list through the facade: the newest rows filed in a mailbox, not the account's.

use engine_api::Engine;

use super::*;

fn dated(id: &str, mailbox: &str, received: &str) -> Message {
    let mut message = message(id, mailbox, "subject");
    message.received_at = Some(received.parse().unwrap());
    message
}

fn key_of(rows: &[engine_api::MailListRow]) -> Vec<&str> {
    rows.iter().map(|row| row.mail.key.as_str()).collect()
}

#[tokio::test]
async fn a_quiet_folder_is_listed_though_the_accounts_newest_rows_are_elsewhere() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = FakeProvider {
        mailboxes: vec![
            mailbox("a", "Inbox", Some(MailboxRole::Inbox)),
            mailbox("q", "Quiet", None),
        ],
        messages: vec![
            dated("q-old", "q", "2020-01-01T00:00:00Z"),
            dated("q-older", "q", "2019-01-01T00:00:00Z"),
            dated("i1", "a", "2026-01-01T00:00:00Z"),
            dated("i2", "a", "2026-02-01T00:00:00Z"),
            dated("i3", "a", "2026-03-01T00:00:00Z"),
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
    let id = |name: &str| (account(), MailboxId::try_from(name).unwrap());

    // The account-wide window of three holds none of the quiet folder's mail ...
    let window = engine.mail_window(&[account()], 3).await.unwrap();
    assert!(!key_of(&window).iter().any(|key| key.starts_with("q-")));
    // ... and the folder's own read does, newest first, with the folder it is in on the row.
    let quiet_rows = engine.mailbox_window(&[id("q")], 3).await.unwrap();
    assert_eq!(key_of(&quiet_rows), vec!["q-old", "q-older"]);
    assert_eq!(
        quiet_rows[0].mailboxes,
        vec![MailboxId::try_from("q").unwrap()]
    );

    let both = engine.mailbox_window(&[id("a"), id("q")], 4).await.unwrap();
    assert_eq!(key_of(&both), vec!["i3", "i2", "i1", "q-old"]);

    let folders = [id("a"), id("q")];
    let place = both[1].place();
    let next = engine.mailbox_page(&folders, Some(&place), 10).await;
    assert_eq!(key_of(&next.unwrap()), vec!["i1", "q-old", "q-older"]);

    let nothing = engine.mailbox_window(&[], 10).await.unwrap();
    assert_eq!(key_of(&nothing), Vec::<&str>::new());
    let other = AccountId::try_from("acct-other").unwrap();
    let none = engine
        .mailbox_window(&[(other, MailboxId::try_from("q").unwrap())], 10)
        .await
        .unwrap();
    assert_eq!(
        key_of(&none),
        Vec::<&str>::new(),
        "the same mailbox id on another account"
    );
}
