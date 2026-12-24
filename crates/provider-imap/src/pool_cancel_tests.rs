//! What a borrow leaves on its connection when the future using it is dropped part way: the next
//! borrower must never read a reply that is not its own.

use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use engine_core::{
    ids::{AccountId, MailboxId},
    sync::{MailboxWindows, SyncState, SyncWindow, Widening},
    time::CalendarDate,
};
use engine_provider::{Capabilities, ConnectionInfo, Provider};
use futures_util::{FutureExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

use super::*;
use crate::{
    ImapProvider,
    mock::{MockStream, script},
};

const NEVER_CHECK: Duration = Duration::from_hours(1);
const OPENED: &str = "* 1 EXISTS\r\na1 OK [READ-ONLY] EXAMINE done\r\n";

/// A pool whose every dial hands its server's end to the test.
struct Dialled {
    pool: Arc<ImapPool<DuplexStream>>,
    dials: Arc<AtomicUsize>,
    servers: Arc<Mutex<Vec<DuplexStream>>>,
}

fn dialled() -> Dialled {
    let dials = Arc::new(AtomicUsize::new(0));
    let servers = Arc::new(Mutex::new(Vec::new()));
    let (counter, ends) = (Arc::clone(&dials), Arc::clone(&servers));
    let dial: Dial<DuplexStream> = Arc::new(move || {
        counter.fetch_add(1, AtomicOrdering::SeqCst);
        let ends = Arc::clone(&ends);
        Box::pin(async move {
            let (client, mut server) = duplex(4096);
            server.write_all(b"* OK ready\r\n").await?;
            ends.lock().unwrap().push(server);
            Connection::open(client).await
        })
    });
    Dialled {
        pool: ImapPool::new(dial, 5, NEVER_CHECK),
        dials,
        servers,
    }
}

impl Dialled {
    /// The server says `text` on the connection dialled `nth`; one that is closed hears nothing.
    async fn says(&self, nth: usize, text: &str) {
        let mut server = self.servers.lock().unwrap().remove(nth);
        let _ = server.write_all(text.as_bytes()).await;
        self.servers.lock().unwrap().insert(nth, server);
    }

    /// A `NOOP` on the next connection the pool lends, answered as its server would: by the tag
    /// it was sent under.
    async fn next_borrower(&self) -> Result<(), ImapError> {
        let mut borrowed = self.pool.acquire().await?;
        let nth = self.dials.load(AtomicOrdering::SeqCst) - 1;
        let mut noop = Box::pin(borrowed.command("NOOP"));
        assert!(noop.as_mut().now_or_never().is_none());
        let mut server = self.servers.lock().unwrap().remove(nth);
        let mut sent = vec![0; 4096];
        let read = server.read(&mut sent).await?;
        let sent = String::from_utf8_lossy(&sent[..read]).into_owned();
        let tag = sent
            .lines()
            .find_map(|line| line.strip_suffix(" NOOP"))
            .expect("the NOOP was sent");
        server
            .write_all(format!("{tag} OK NOOP done\r\n").as_bytes())
            .await?;
        self.servers.lock().unwrap().insert(nth, server);
        noop.await.map(drop)
    }

    fn dials(&self) -> usize {
        self.dials.load(AtomicOrdering::SeqCst)
    }
}

/// Dropped before the reply, before its first byte or half way through a line of it.
#[tokio::test]
async fn a_command_dropped_before_its_reply_closes_its_connection() {
    for (arrived, late) in [("", OPENED), OPENED.split_at(5), OPENED.split_at(20)] {
        let server = dialled();
        let mut borrowed = server.pool.acquire().await.unwrap();
        {
            let mut examine = Box::pin(borrowed.command("EXAMINE INBOX"));
            assert!(examine.as_mut().now_or_never().is_none());
            server.says(0, arrived).await;
            assert!(examine.as_mut().now_or_never().is_none());
        }
        drop(borrowed);
        server.says(0, late).await;
        server.next_borrower().await.expect("a clean connection");
        assert_eq!(server.dials(), 2, "{arrived:?}");
    }
}

/// A streamed fetch dropped in the middle of a row has lost what it read of the line, so what is
/// left cannot be read to its tag.
#[tokio::test]
async fn a_streamed_fetch_dropped_within_a_row_closes_its_connection() {
    let server = dialled();
    let mut borrowed = server.pool.acquire().await.unwrap();
    borrowed
        .uid_fetch_stream_start("1:2", "UID FLAGS")
        .await
        .unwrap();
    server.says(0, "* 1 FETCH (UID 1").await;
    assert!(borrowed.next_fetch_row().now_or_never().is_none());
    drop(borrowed);
    server.says(0, " FLAGS ())\r\na1 OK FETCH done\r\n").await;
    server.next_borrower().await.expect("a clean connection");
    assert_eq!(server.dials(), 2);
}

/// Between two rows nothing is lost: the next command reads the rest and goes on.
#[tokio::test]
async fn a_streamed_fetch_dropped_between_rows_is_read_to_its_end_and_reused() {
    let server = dialled();
    let mut borrowed = server.pool.acquire().await.unwrap();
    borrowed
        .uid_fetch_stream_start("1:2", "UID FLAGS")
        .await
        .unwrap();
    server
        .says(
            0,
            "* 1 FETCH (UID 1 FLAGS ())\r\n* 2 FETCH (UID 2 FLAGS ())\r\na1 OK done\r\n",
        )
        .await;
    assert!(borrowed.next_fetch_row().await.unwrap().is_some());
    drop(borrowed);
    server
        .next_borrower()
        .await
        .expect("the rest is read first");
    assert_eq!(server.dials(), 1);
}

/// A command the server refused was answered, so its connection is as good as before.
#[tokio::test]
async fn a_refused_command_leaves_its_connection_to_the_next() {
    let server = dialled();
    let mut borrowed = server.pool.acquire().await.unwrap();
    server.says(0, "a1 NO no such mailbox\r\n").await;
    assert!(borrowed.command("EXAMINE Gone").await.is_err());
    drop(borrowed);
    server.next_borrower().await.expect("the same connection");
    assert_eq!(server.dials(), 1);
}

/// A line that is neither a row nor this command's completion leaves nobody knowing where the
/// next reply starts, also for a caller that stops at the error.
#[tokio::test]
async fn a_streamed_fetch_that_met_a_line_of_no_command_closes_its_connection() {
    for bodies in [false, true] {
        let server = dialled();
        let mut borrowed = server.pool.acquire().await.unwrap();
        borrowed
            .uid_fetch_stream_start("1:2", "UID FLAGS")
            .await
            .unwrap();
        server.says(0, "stray\r\na1 OK done\r\n").await;
        let met = if bodies {
            borrowed.next_fetch_body().await.map(drop)
        } else {
            borrowed.next_fetch_row().await.map(drop)
        };
        assert!(matches!(met, Err(ImapError::Protocol(_))), "{met:?}");
        drop(borrowed);
        server.next_borrower().await.expect("a clean connection");
        assert_eq!(server.dials(), 2);
    }
}

/// What a pass over `reply`, the answer to its `SELECT`, leaves resting in the pool when its
/// consumer drops the stream at the error.
async fn left_by_a_pass(reply: &'static str, widens: bool) -> usize {
    let account = AccountId::try_from("acct-1").unwrap();
    let cursor = SyncState::new("v7;n3;g1");
    let widening = Widening::new(since(2026).into(), since(2025).into()).expect("wider");
    let (stream, _) = MockStream::new(script(&["* OK ready\r\n", reply]));
    let connection = Connection::open(stream).await.unwrap();
    let inbox = MailboxId::try_from("INBOX").unwrap();
    let provider = ImapProvider::with_connection(connection, inbox);
    let mut pass = if widens {
        provider.widen_email(&account, &cursor, &widening, 2, 0)
    } else {
        provider.stream_email(&account, None, MailboxWindows::default(), 2, 0)
    };
    assert!(pass.next().await.expect("the failure").is_err(), "{reply}");
    drop(pass);
    provider.pool.parked.lock().unwrap().len()
}

/// A refusal read to its end leaves a session as good as before, so the next pass needs no
/// login: a server that is refusing is not dialled once more for each folder it refuses.
#[tokio::test]
async fn a_pass_the_server_refused_leaves_its_connection_to_the_next() {
    for widens in [false, true] {
        for reply in [
            "a1 NO [INUSE] later\r\n",
            "a1 NO gone\r\n",
            "a1 BAD what\r\n",
        ] {
            assert_eq!(left_by_a_pass(reply, widens).await, 1, "{reply} {widens}");
        }
    }
}

/// A pass that failed any other way has given up its connection before it yields the error:
/// whoever reads the stream may drop it there. The second reply is whole and unreadable, the
/// third is cut off.
#[tokio::test]
async fn a_pass_that_lost_its_place_closes_its_connection() {
    for widens in [false, true] {
        for reply in [
            "stray\r\na1 OK done\r\n",
            "a1 OK no uidvalidity\r\n",
            "* 1 EXI",
        ] {
            assert_eq!(left_by_a_pass(reply, widens).await, 0, "{reply} {widens}");
        }
    }
}

/// Two folder passes over one pool, the first refused: one dial.
#[tokio::test]
async fn the_pass_after_a_refused_one_makes_no_second_dial() {
    let server = dialled();
    let account = AccountId::try_from("acct-1").unwrap();
    let provider = ImapProvider::new(
        Arc::clone(&server.pool),
        MailboxId::try_from("Gone").unwrap(),
        None,
        None,
        ConnectionInfo::new(Capabilities::none().with_mail()),
        None,
        Arc::default(),
    );
    let mut pass = provider.stream_email(&account, None, MailboxWindows::default(), 2, 0);
    assert!(pass.next().now_or_never().is_none(), "the SELECT is out");
    server.says(0, "a1 NO [NONEXISTENT] gone\r\n").await;
    assert!(pass.next().await.expect("the refusal").is_err());
    drop(pass);
    server.next_borrower().await.expect("the same connection");
    assert_eq!(server.dials(), 1);
}

fn since(year: i32) -> SyncWindow {
    SyncWindow::since(CalendarDate::new(year, 1, 1).unwrap())
}

#[path = "pool_reuse_tests.rs"]
mod reuse;
