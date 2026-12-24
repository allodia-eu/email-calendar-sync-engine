//! A command read to its end leaves its connection to the next borrower. Every way of sending one
//! has to say where it ended, and one that forgot would cost a dial each time it is used.

use std::fmt::Write as _;

use engine_provider::ProviderError;

use super::*;

/// Runs `work` on a borrowed connection whose server says `transcript`, and asserts that the next
/// borrower gets that connection.
async fn is_reused<T>(
    transcript: &str,
    work: impl AsyncFnOnce(&mut Connection<DuplexStream>) -> Result<T, ProviderError>,
) {
    let server = dialled();
    let mut borrowed = server.pool.acquire().await.unwrap();
    server.says(0, transcript).await;
    work(&mut borrowed).await.expect("the command completes");
    drop(borrowed);
    server.next_borrower().await.expect("the same connection");
    assert_eq!(server.dials(), 1);
}

#[tokio::test]
async fn a_plain_command() {
    is_reused(OPENED, async |on| Ok(on.command("EXAMINE INBOX").await?)).await;
}

#[tokio::test]
async fn a_login() {
    is_reused("a1 OK in\r\n", async |on| Ok(on.login("bob", "pw").await?)).await;
}

/// With the credential on the command line, and asked for by the server.
#[tokio::test]
async fn an_authenticate() {
    for (offered, prompt) in [("AUTH=PLAIN SASL-IR", ""), ("AUTH=PLAIN", "+ \r\n")] {
        let transcript =
            format!("* CAPABILITY IMAP4rev1 {offered}\r\na1 OK\r\n{prompt}a2 OK in\r\n");
        is_reused(&transcript, async |on| {
            Ok(on.authenticate_acting_as("admin", "pw", "bob").await?)
        })
        .await;
    }
}

#[tokio::test]
async fn an_append() {
    is_reused("+ go\r\na1 OK stored\r\n", async |on| {
        let stored = on.append("INBOX", "", None, b"Subject: x\r\n\r\n").await;
        stored.map_err(|failure| failure.into_error().into())
    })
    .await;
}

/// Its last command refused, which is that command's answer.
#[tokio::test]
async fn a_pipeline() {
    is_reused("a1 OK one\r\na2 NO two\r\n", async |on| {
        let commands = ["CHECK".to_owned(), "EXAMINE Gone".to_owned()];
        Ok(on.pipeline(&commands).await?)
    })
    .await;
}

/// More mailboxes than go in one write.
#[tokio::test]
async fn the_rights_on_a_listing_of_mailboxes() {
    let mailboxes: Vec<String> = (1..=70).map(|nth| format!("Folder {nth}")).collect();
    let mut transcript = String::new();
    for (nth, mailbox) in (1..).zip(&mailboxes) {
        let _ = write!(transcript, "* MYRIGHTS \"{mailbox}\" lr\r\na{nth} OK\r\n");
    }
    is_reused(&transcript, async |on| {
        let rights = on.myrights(&mailboxes).await?;
        assert!(rights.iter().all(Option::is_some));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_streamed_fetch_read_to_its_end() {
    let row = "* 1 FETCH (UID 1 FLAGS ())\r\na1 OK done\r\n";
    is_reused(row, async |on| {
        on.uid_fetch_stream_start("1", "UID FLAGS").await?;
        while on.next_fetch_row().await?.is_some() {}
        Ok(())
    })
    .await;
    let body = "* 1 FETCH (UID 1 BODY[] {2}\r\nhi)\r\na1 OK done\r\n";
    is_reused(body, async |on| {
        on.uid_fetch_stream_start("1", "BODY.PEEK[]").await?;
        while on.next_fetch_body().await?.is_some() {}
        Ok(())
    })
    .await;
}
