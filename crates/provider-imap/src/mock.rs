//! A scripted in-memory async stream for offline transport/sync/provider tests.
//!
//! It serves pre-canned server bytes to reads and records everything the client
//! writes, so the full IMAP (and SMTP) protocol can be driven with no socket and no
//! TLS — the same fidelity as `provider-jmap`'s fake executor, exercising the real
//! parsers and command sequencing against captured transcripts.

use std::{
    io::{self, Read},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::mock_recount::Recount;

/// A handle to the bytes the client wrote, for asserting the commands it issued.
pub(crate) type Recorded = Arc<Mutex<Vec<u8>>>;

/// An async stream backed by a fixed server script (read side) and a recording
/// buffer (write side).
#[derive(Debug)]
pub(crate) struct MockStream {
    to_client: io::Cursor<Vec<u8>>,
    from_client: Recorded,
    /// Whether a read past the end of the script waits forever rather than reading EOF.
    silent: bool,
    /// What the client's bytes end with when the connection breaks: the flush after it fails,
    /// though the server has the bytes.
    breaks_after: Option<&'static str>,
    /// How many times the client wrote, for a test of what goes out in one write.
    writes: Arc<AtomicUsize>,
    /// Answers each command as it comes, in place of a script sent at once.
    recount: Option<Recount>,
}

impl MockStream {
    /// Builds a stream that serves `server_script` and records writes. The returned
    /// [`Recorded`] handle exposes the client's bytes after the run.
    pub(crate) fn new(server_script: impl Into<Vec<u8>>) -> (Self, Recorded) {
        let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
        let stream = Self {
            to_client: io::Cursor::new(server_script.into()),
            from_client: Arc::clone(&recorded),
            silent: false,
            breaks_after: None,
            writes: Arc::default(),
            recount: None,
        };
        (stream, recorded)
    }

    /// [`new`](Self::new), for a pass: the script leaves out what the server answers to the count
    /// at its end ([`crate::mock_recount`]).
    pub(crate) fn recounting(server_script: impl Into<Vec<u8>>) -> (Self, Recorded) {
        Self::recounting_with(server_script, &[])
    }

    /// [`recounting`](Self::recounting), of a mailbox that holds `outside` as well.
    pub(crate) fn recounting_with(
        server_script: impl Into<Vec<u8>>,
        outside: &[(u32, &str)],
    ) -> (Self, Recorded) {
        let script = String::from_utf8(server_script.into()).expect("a script in UTF-8");
        let (greeting, recount) = Recount::new(&script, outside);
        let (mut stream, recorded) = Self::new(greeting);
        stream.recount = Some(recount);
        (stream, recorded)
    }

    /// [`new`](Self::new), with a count of the writes the client makes.
    pub(crate) fn counting(
        server_script: impl Into<Vec<u8>>,
    ) -> (Self, Recorded, Arc<AtomicUsize>) {
        let (stream, recorded) = Self::new(server_script);
        let writes = Arc::clone(&stream.writes);
        (stream, recorded, writes)
    }

    /// [`new`](Self::new), except that once the script is spent the server goes quiet
    /// rather than closing: a read waits forever, as it does on a connection whose server
    /// has stopped answering without closing anything.
    pub(crate) fn silent_after(server_script: impl Into<Vec<u8>>) -> (Self, Recorded) {
        let (mut stream, recorded) = Self::new(server_script);
        stream.silent = true;
        (stream, recorded)
    }

    /// [`new`](Self::new), except that the connection breaks as the client flushes bytes ending
    /// in `ending`.
    pub(crate) fn breaking_after(
        server_script: impl Into<Vec<u8>>,
        ending: &'static str,
    ) -> (Self, Recorded) {
        let (mut stream, recorded) = Self::new(server_script);
        stream.breaks_after = Some(ending);
        (stream, recorded)
    }
}

impl AsyncRead for MockStream {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        let spent = me.to_client.position() >= me.to_client.get_ref().len() as u64;
        if me.silent && spent {
            return Poll::Pending;
        }
        let mut scratch = vec![0u8; buf.remaining()];
        let read = me.to_client.read(&mut scratch).unwrap_or(0);
        buf.put_slice(&scratch[..read]);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for MockStream {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let me = self.get_mut();
        me.writes.fetch_add(1, Ordering::SeqCst);
        if let Some(recount) = &mut me.recount {
            let answers = recount.answers(buf);
            me.to_client.get_mut().extend(answers.into_bytes());
        }
        me.from_client
            .lock()
            .expect("mock write lock")
            .extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(ending) = self.breaks_after
            && written(&self.from_client).ends_with(ending)
        {
            return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Concatenates response fragments verbatim into one server script (each fragment
/// supplies its own CRLFs, so literal payloads pass through untouched).
pub(crate) fn script(parts: &[&str]) -> Vec<u8> {
    parts.concat().into_bytes()
}

/// Returns the recorded client bytes as a UTF-8 string for command assertions.
pub(crate) fn written(recorded: &Recorded) -> String {
    String::from_utf8_lossy(&recorded.lock().expect("mock read lock")).into_owned()
}
