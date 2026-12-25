//! Gated live: an out-of-office reply with an HTML body over ManageSieve, through
//! [`ImapAccount::connect`] and the provider's `vacation()`, on both harness servers (Stalwart as
//! the scratch account `carol@`, Dovecot as `alice@`).
//!
//! On both, the reply is written as `vacation :mime` with a text and an HTML part, stored by the
//! server, and read back as written; HTML alone reads back with no text of its own. On Stalwart,
//! which delivers mail, a message from `bob@` to `carol@` is then answered, and Bob's copy is a
//! `multipart/alternative` of the text and the HTML as written. Dovecot's harness delivers
//! nothing. The test takes the module's lock (`ONE_AT_A_TIME`), starts and ends with the account
//! holding no script, and removes the mail it caused by its run marker.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::TcpStream,
    panic::AssertUnwindSafe,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use engine_core::{
    ids::{AccountId, MailboxId},
    vacation::{AutoReply, ReplyBodies, VacationResponse},
};
use engine_provider::{Credential, VacationPrecondition};
use futures_util::FutureExt as _;
use serde_json::{Value, json};
use stalwart_harness::{Harness, ScratchAccount};

use super::{
    dial,
    live_provider_tests::{SERVERS, connector},
    live_tests::{ONE_AT_A_TIME, address, clean, config},
};
use crate::{ImapAccount, ImapConfig};

const TEXT: &str = "I am away.\nBack on the ninth.";
const HTML: &str = "<p>I am away.</p>\n<p>Back on the <b>ninth</b>. Café</p>";

#[tokio::test]
async fn an_html_reply_round_trips_on_both_servers_and_stalwart_sends_both_parts() {
    let _alone = ONE_AT_A_TIME.lock().await;
    for (label, imap_var, sieve_var, user, password) in SERVERS {
        let (Some(imap), Some(sieve)) = (address(label, imap_var), address(label, sieve_var))
        else {
            continue;
        };
        let marker = format!(
            "zlive-html-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let admin_config = config(&sieve, user, password);
        let endpoint = admin_config.managesieve.clone().unwrap();
        let mut admin = dial::connect(&admin_config, &endpoint, &connector())
            .await
            .unwrap();
        clean(&mut admin).await;
        let account = ImapConfig::new(&imap, "localhost", Credential::password(user, password))
            .with_managesieve(&sieve, "localhost");
        let outcome = AssertUnwindSafe(Box::pin(run(label, &account, &marker)))
            .catch_unwind()
            .await;
        clean(&mut admin).await;
        admin.logout().await;
        if label == "stalwart"
            && let Some(harness) = Harness::from_env()
        {
            for who in &harness.scratch {
                let ids = harness.emails_with_subject_as(who.auth(), &marker).unwrap();
                harness.destroy_emails_as(who.auth(), &ids).unwrap();
            }
        }
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}

#[allow(
    clippy::cognitive_complexity,
    reason = "a live scenario: each step builds on the server state the one before it left, and \
              splitting would hide that order"
)]
async fn run(label: &str, config: &ImapConfig, marker: &str) {
    let account = ImapAccount::connect(config, connector()).await.unwrap();
    let provider = account.provider(MailboxId::try_from("INBOX").unwrap());
    let reply = engine_provider::Provider::vacation(&provider).expect("reply offered");
    let id = AccountId::try_from("live-managesieve").unwrap();
    let vocabulary = reply.vocabulary(&id).await.unwrap();
    assert_eq!(vocabulary.bodies(), ReplyBodies::TextAndHtml, "{label}");

    let off = reply.read_vacation(&id).await.unwrap();
    // Turning off a reply the account never had writes nothing and succeeds (#452): the host
    // reads the default reply, turns it off and writes it back, and the account still has no
    // script to show for it.
    let _ = reply
        .set_vacation(
            &id,
            VacationPrecondition::IfUnchanged(&off),
            &off.clone().turned_off(),
        )
        .await
        .unwrap_or_else(|err| panic!("{label}: {err}"));
    let still_off = reply.read_vacation(&id).await.unwrap();
    assert!(!still_off.enabled, "{label}");
    assert_eq!(
        still_off.version, off.version,
        "{label}: nothing was stored"
    );
    let away = VacationResponse::default()
        .with_reply(
            AutoReply::default()
                .with_subject(format!("Away {marker}"))
                .with_text(TEXT)
                .with_html(HTML),
        )
        .turned_on();
    let _ = reply
        .set_vacation(&id, VacationPrecondition::IfUnchanged(&off), &away)
        .await
        .unwrap_or_else(|err| panic!("{label}: {err}"));
    let on = reply.read_vacation(&id).await.unwrap();
    assert!(on.enabled, "{label}");
    assert_eq!(on.reply, away.reply, "{label}");

    if label == "stalwart" {
        let harness = Harness::from_env().expect("the gate is set where Stalwart runs");
        let [bob, carol] = &harness.scratch;
        deliver(&harness, bob, carol, &format!("{marker} ping"));
        let (shape, text, html) = answered(&harness, bob, &format!("Away {marker}"));
        assert_eq!(
            shape,
            ["multipart/alternative", "text/plain", "text/html"],
            "{label}"
        );
        assert_eq!((text.as_str(), html.as_str()), (TEXT, HTML), "{label}");
    }

    // HTML alone gets a text part derived from it, which reads back as no text of its own.
    let html_only = VacationResponse::default()
        .with_reply(
            AutoReply::default()
                .with_subject(format!("Away {marker}"))
                .with_html(HTML),
        )
        .turned_on();
    let _ = reply
        .set_vacation(&id, VacationPrecondition::IfUnchanged(&on), &html_only)
        .await
        .unwrap_or_else(|err| panic!("{label}: {err}"));
    assert_eq!(
        reply.read_vacation(&id).await.unwrap().reply,
        html_only.reply,
        "{label}"
    );

    // A reply with no body is refused where it is on, before the script is touched: the
    // vocabulary says a body is required, so the refusal is the check's and the stored reply
    // stays as it was. One that is off is never sent and needs none: it is switched off with the
    // words the rule has.
    let html_read = reply.read_vacation(&id).await.unwrap();
    let err = reply
        .set_vacation(
            &id,
            VacationPrecondition::IfUnchanged(&html_read),
            &html_only.clone().with_reply(AutoReply::default()),
        )
        .await
        .unwrap_err();
    assert!(err.is_item_unavailable(), "{label}: {err:?}");
    assert!(err.to_string().contains("body"), "{label}: {err}");
    assert_eq!(
        reply.read_vacation(&id).await.unwrap(),
        html_read,
        "{label}"
    );
    let bare_off = html_only
        .turned_off()
        .with_reply(AutoReply::default().with_subject(format!("Away {marker}")));
    let _ = reply
        .set_vacation(
            &id,
            VacationPrecondition::IfUnchanged(&html_read),
            &bare_off,
        )
        .await
        .unwrap_or_else(|err| panic!("{label}: {err}"));
    let kept = reply.read_vacation(&id).await.unwrap();
    assert!(!kept.enabled, "{label}");
    assert_eq!(kept.reply.html, html_read.reply.html, "{label}: words kept");
    assert!(
        reply.vocabulary(&id).await.unwrap().requires_body(),
        "{label}"
    );
    eprintln!("{label}: an HTML reply round-tripped");
}

/// Sends a message from `from` to `to` over the harness's SMTP port, as another server would
/// deliver one, so the recipient's Sieve script runs on it.
fn deliver(harness: &Harness, from: &ScratchAccount, to: &ScratchAccount, subject: &str) {
    let stream = TcpStream::connect(&harness.smtp_addr).unwrap();
    // Stalwart takes about twelve seconds to answer `EHLO` on the harness (observed), where it
    // looks the client's name up.
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    let mut expect = |code: &str| {
        let mut line = String::new();
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with(code), "SMTP answered {line:?}, not {code}");
            if line.as_bytes().get(3) != Some(&b'-') {
                break;
            }
        }
    };
    expect("220");
    let message = format!(
        "From: <{}>\r\nTo: <{}>\r\nSubject: {subject}\r\nMessage-ID: <{}@test.local>\r\n\r\n\
         Hello.\r\n.\r\n",
        from.address,
        to.address,
        subject.replace(' ', "-"),
    );
    for (command, code) in [
        ("EHLO test.local\r\n".to_owned(), "250"),
        (format!("MAIL FROM:<{}>\r\n", from.address), "250"),
        (format!("RCPT TO:<{}>\r\n", to.address), "250"),
        ("DATA\r\n".to_owned(), "354"),
        (message, "250"),
        ("QUIT\r\n".to_owned(), "221"),
    ] {
        writer.write_all(command.as_bytes()).unwrap();
        expect(code);
    }
}

/// The reply `who` received with `subject`, waited for: its MIME types (the root's, then each
/// part's) and the values of its text and HTML bodies.
fn answered(
    harness: &Harness,
    who: &ScratchAccount,
    subject: &str,
) -> (Vec<String>, String, String) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let ids = loop {
        let ids = harness.emails_with_subject_as(who.auth(), subject).unwrap();
        if !ids.is_empty() {
            break ids;
        }
        assert!(
            Instant::now() < deadline,
            "no reply reached {}",
            who.address
        );
        std::thread::sleep(Duration::from_millis(250));
    };
    let session = harness.jmap_session_as(who.auth()).unwrap();
    let account = session["primaryAccounts"]["urn:ietf:params:jmap:mail"].clone();
    let body = json!({
        "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
        "methodCalls": [["Email/get", {
            "accountId": account,
            "ids": ids,
            "properties": ["bodyStructure", "textBody", "htmlBody", "bodyValues"],
            "fetchTextBodyValues": true,
            "fetchHTMLBodyValues": true,
        }, "g"]],
    });
    let response = harness
        .jmap_post_as(who.auth(), body.to_string().as_bytes())
        .unwrap();
    let parsed: Value = serde_json::from_slice(&response.body).unwrap();
    let email = &parsed["methodResponses"][0][1]["list"][0];
    let structure = &email["bodyStructure"];
    let mut shape = vec![structure["type"].as_str().unwrap_or_default().to_owned()];
    for part in structure["subParts"].as_array().into_iter().flatten() {
        shape.push(part["type"].as_str().unwrap_or_default().to_owned());
    }
    let value = |list: &str| {
        let part = email[list][0]["partId"].as_str().unwrap_or_default();
        email["bodyValues"][part]["value"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    (shape, value("textBody"), value("htmlBody"))
}
