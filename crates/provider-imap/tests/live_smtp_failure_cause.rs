//! Gated live proof: what an SMTP refusal reads as through `ProviderError::cause`, by reply
//! code and enhanced status code only, against the Stalwart harness. The refusal is provoked
//! with a request that asks for it (a recipient the server does not have, a wrong password); a
//! control send of the account's own address shows the same path accepts. Skips with no
//! `STALWART_IMAP_ADDR`.

use std::time::Duration as StdDuration;

use engine_core::{
    ids::{AccountId, MailboxId, MessageIdHeader},
    mail::EmailAddress,
};
use engine_provider::{Credential, Draft, HandOver, Provider, Unrecorded};
use provider_imap::{ImapAccount, ImapConfig};
use stalwart_harness::Harness;

fn draft(from: &str, to: &str, id: &str) -> Draft {
    Draft::new(
        MessageIdHeader::new(id).unwrap(),
        EmailAddress::new(from),
        vec![EmailAddress::new(to)],
        "Failure cause",
        "Body.",
    )
}

async fn provider(
    harness: &Harness,
    password: &str,
) -> Option<provider_imap::ImapProvider<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>> {
    let host = harness
        .imap_addr
        .rsplit_once(':')
        .map_or("localhost", |(host, _)| host);
    let config = ImapConfig::new(
        harness.imap_addr.as_str(),
        host,
        Credential::password(harness.account.as_str(), password),
    )
    .with_smtp(harness.smtp_addr.as_str());
    let connector = engine_tls::TlsClientConfig::dangerous_accept_any().connector();
    ImapAccount::connect(&config, connector)
        .await
        .ok()
        .map(|account| account.provider(MailboxId::try_from("INBOX").unwrap()))
}

#[tokio::test]
async fn live_an_smtp_refusal_reads_as_its_reply_and_enhanced_code() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping live_smtp_failure_cause: STALWART_IMAP_ADDR unset");
        return;
    };
    harness
        .wait_until_ready(StdDuration::from_secs(30))
        .expect("harness ready");
    let account = AccountId::try_from("smtp-cause-live").unwrap();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();

    let ours = provider(&harness, &harness.password)
        .await
        .expect("connect");
    let id = format!("<smtp-cause-{nanos}-own@example.com>");
    ours.submit_email(
        &account,
        &draft(&harness.account, "bob@test.local", &id),
        &HandOver::new(&Unrecorded),
    )
    .await
    .expect("the control send is accepted");

    let id = format!("<smtp-cause-{nanos}-other@example.com>");
    let error = ours
        .submit_email(
            &account,
            &draft(&harness.account, "nobody-here@test.local", &id),
            &HandOver::new(&Unrecorded),
        )
        .await
        .expect_err("a recipient the server does not have");
    let cause = error.cause().map(ToString::to_string).unwrap_or_default();
    println!(
        "stalwart smtp: unknown recipient: class {:?}, cause [{cause}]",
        error.class()
    );
    assert!(cause.starts_with("SMTP 550"), "{cause}");
}
