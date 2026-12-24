//! What a borrow leaves on its connection when the future using it is dropped part way: the next
//! borrower must never read a reply that is not its own.

use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use futures_util::FutureExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

use super::*;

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
