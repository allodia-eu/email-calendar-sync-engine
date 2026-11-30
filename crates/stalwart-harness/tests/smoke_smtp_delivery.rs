//! Mail submitted over the harness's plaintext SMTP port reaches the recipient's INBOX (#108).
//!
//! The `250` after `DATA` means *queued*. Before the harness switched off sender authentication
//! and the spam filter for inbound mail, an unauthenticated message to a local account was scored
//! as spam on DNS failures and filed in Junk Mail, and every SPF/DKIM/DMARC lookup waited out a
//! 12 s DNS timeout. A test that looked in INBOX saw nothing. Gated like the rest of the smoke
//! suite (`STALWART_HTTP_ADDR`).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use stalwart_harness::{GATE_VAR, Harness};

#[test]
fn smtp_submitted_mail_lands_in_the_recipients_inbox_promptly() {
    let Some(harness) = Harness::from_env() else {
        eprintln!("skipping: set {GATE_VAR} (and run docker compose) to exercise it");
        return;
    };
    harness
        .wait_until_ready(Duration::from_secs(30))
        .expect("Stalwart should become ready");
    let [bob, carol] = &harness.scratch;
    let subject = format!(
        "zsmtp-delivery-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let started = Instant::now();
    harness
        .deliver_over_smtp(&carol.address, &bob.address, &subject)
        .expect("the server queues the message");
    let deadline = Instant::now() + Duration::from_secs(20);
    let landed = loop {
        let ids = harness
            .inbox_emails_with_subject_as(bob.auth(), &subject)
            .unwrap();
        if !ids.is_empty() || Instant::now() > deadline {
            break ids;
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    let anywhere = harness
        .emails_with_subject_as(bob.auth(), &subject)
        .unwrap();
    harness.destroy_emails_as(bob.auth(), &anywhere).unwrap();
    assert_eq!(
        landed.len(),
        1,
        "the message must reach Bob's INBOX (found {} in any mailbox)",
        anywhere.len()
    );
    // Without sender authentication the submission is quick; with it, each of three DNS lookups
    // waited out 12 s.
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "SMTP submission took {:?}",
        started.elapsed()
    );
}
