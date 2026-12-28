//! A record and a guard in files, which two real processes share, and the process that is stopped
//! at a chosen step of using them.
//!
//! The other process is this test binary run again with [`CHILD`] set. It reports the step on its
//! standard output and waits there for a line on its standard input, so what it had done when it
//! was killed is exact, and it ends when the test does. Unix only: the kill is a `SIGKILL`.

use std::{
    fs::{self, File, TryLockError},
    io::{BufRead, BufReader, ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use engine_http::test_server::user_agent;
use engine_oauth::{
    AddressPolicy, Change, Clock, Decide, Grant, GrantError, GrantId, GrantStore, Held, PortError,
    Ports, RefreshGuard, TokenClient, TokenEndpoint,
};
use engine_tls::TlsClientConfig;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc};

use crate::support::{T0, TestClock};

/// Set in a child's environment to the [`Job`] it does.
const CHILD: &str = "ENGINE_TEST_GRANT_CHILD";
/// The test the child runs.
const ENTRY: &str = "files::a_child_process_uses_the_grant_when_asked";
const REACHED: &str = "reached the step";
const ENDED: &str = "ended with ";

/// Where a process stops. Writes are counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Step {
    /// It has the guard, and has read nothing under it.
    Guarded,
    /// It is about to make this write: nothing is locked or read for it.
    Before(usize),
    /// The new record is on the disk beside the old one.
    Beside(usize),
    /// The new record is in place, and the caller does not know yet.
    Stored(usize),
    /// It is about to erase the record.
    BeforeErasing,
    /// The record is gone, and the caller does not know yet.
    Erased,
}

/// What a child does.
#[derive(Debug, Serialize, Deserialize)]
struct Job {
    directory: PathBuf,
    issuer: String,
    signs_out: bool,
    stops_at: Option<Step>,
}

/// The step a process stops at, if it is to.
#[derive(Debug, Clone, Copy)]
struct Stop(Option<Step>);

impl Stop {
    fn at(self, step: Step) {
        if self.0 != Some(step) {
            return;
        }
        say(REACHED);
        // The end of the input is the end of the test.
        if !matches!(std::io::stdin().read_line(&mut String::new()), Ok(1..)) {
            std::process::exit(1);
        }
    }
}

/// On a line of its own: the test harness leaves one unfinished.
fn say(what: &str) {
    let mut out = std::io::stdout();
    write!(out, "\n{what}\n").expect("write to the test");
    out.flush().expect("write to the test");
}

/// The files of one sign-in.
#[derive(Debug, Clone)]
pub(crate) struct Files(PathBuf);

impl Files {
    pub(crate) fn new(directory: &Path) -> Self {
        Self(directory.to_owned())
    }

    fn record(&self) -> PathBuf {
        self.0.join("record")
    }

    fn beside(&self) -> PathBuf {
        self.0.join("record.new")
    }

    /// The stored bytes.
    pub(crate) fn read(&self) -> std::io::Result<Option<Vec<u8>>> {
        match fs::read(self.record()) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Whether no file holds a token.
    pub(crate) fn hold_nothing(&self) -> bool {
        !self.record().exists() && !self.beside().exists()
    }

    pub(crate) fn put(&self, bytes: &[u8]) {
        fs::write(self.record(), bytes).expect("a first record");
    }

    fn open_lock(&self, name: &str) -> std::io::Result<File> {
        File::options()
            .create(true)
            .append(true)
            .open(self.0.join(name))
    }

    fn sync(&self) -> std::io::Result<()> {
        File::open(&self.0)?.sync_all()
    }
}

#[derive(Debug)]
struct FileStore {
    files: Files,
    stop: Stop,
    writes: AtomicUsize,
}

impl FileStore {
    fn write(&self, decide: &Decide<'_>) -> std::io::Result<()> {
        let number = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
        self.stop.at(Step::Before(number));
        let lock = self.files.open_lock("store.lock")?;
        lock.lock()?;
        let Change::Write(bytes) = decide(self.files.read()?.as_deref()) else {
            return Ok(());
        };
        let mut beside = File::create(self.files.beside())?;
        beside.write_all(&bytes)?;
        beside.sync_all()?;
        self.stop.at(Step::Beside(number));
        fs::rename(self.files.beside(), self.files.record())?;
        self.files.sync()?;
        self.stop.at(Step::Stored(number));
        Ok(())
    }

    fn remove(&self) -> std::io::Result<()> {
        self.stop.at(Step::BeforeErasing);
        let lock = self.files.open_lock("store.lock")?;
        lock.lock()?;
        for file in [self.files.record(), self.files.beside()] {
            match fs::remove_file(file) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        self.files.sync()?;
        self.stop.at(Step::Erased);
        Ok(())
    }
}

#[async_trait]
impl GrantStore for FileStore {
    async fn read(&self, _: &GrantId) -> Result<Option<Vec<u8>>, PortError> {
        self.files.read().map_err(PortError::new)
    }

    async fn replace(&self, _: &GrantId, decide: &Decide<'_>) -> Result<(), PortError> {
        self.write(decide).map_err(PortError::new)
    }

    async fn erase(&self, _: &GrantId) -> Result<(), PortError> {
        self.remove().map_err(PortError::new)
    }
}

/// A file lock, which the kernel lets go of when its process dies.
#[derive(Debug)]
struct FileGuard {
    files: Files,
    stop: Stop,
    /// Told when another process has the guard and this one begins to wait.
    waits: Arc<Notify>,
}

#[async_trait]
impl RefreshGuard for FileGuard {
    async fn acquire(&self, _: &GrantId) -> Result<Held, PortError> {
        let file = self
            .files
            .open_lock("refresh.lock")
            .map_err(PortError::new)?;
        let file = match file.try_lock() {
            Ok(()) => file,
            Err(TryLockError::Error(error)) => return Err(PortError::new(error)),
            Err(TryLockError::WouldBlock) => {
                self.waits.notify_one();
                tokio::task::spawn_blocking(move || file.lock().map(|()| file))
                    .await
                    .map_err(PortError::new)?
                    .map_err(PortError::new)?
            }
        };
        self.stop.at(Step::Guarded);
        Ok(Held::new(file))
    }
}

/// The grant in `files`, as this process uses it. `waits` is told when it waits for the guard.
pub(crate) fn grant(
    files: &Files,
    endpoint: TokenEndpoint,
    clock: &Arc<TestClock>,
    waits: &Arc<Notify>,
) -> Grant {
    stopping_grant(files, endpoint, clock, waits, Stop(None))
}

fn stopping_grant(
    files: &Files,
    endpoint: TokenEndpoint,
    clock: &Arc<TestClock>,
    waits: &Arc<Notify>,
    stop: Stop,
) -> Grant {
    let store = FileStore {
        files: files.clone(),
        stop,
        writes: AtomicUsize::new(0),
    };
    let guard = FileGuard {
        files: files.clone(),
        stop,
        waits: Arc::clone(waits),
    };
    let ports = Ports::new(Arc::new(store), Arc::new(guard))
        .with_clock(Arc::clone(clock) as Arc<dyn Clock>);
    let client = TokenClient::new(TlsClientConfig::bundled(), user_agent(), AddressPolicy::Any);
    Grant::new(GrantId::new("alice@test.local"), endpoint, client, ports)
}

/// Which token of the issuer's `token` is: what a test may print of one.
pub(crate) fn number(token: &str) -> u32 {
    let (_, number) = token.split_once('-').expect("a token of the issuer's");
    number.parse().expect("a token of the issuer's")
}

/// Not a test of its own: the body of a child process, and a no-op in an ordinary run.
#[tokio::test]
async fn a_child_process_uses_the_grant_when_asked() {
    let Ok(job) = std::env::var(CHILD) else {
        return;
    };
    let job: Job = serde_json::from_str(&job).unwrap();
    let endpoint = TokenEndpoint::new(&job.issuer, "client-1").unwrap();
    let files = Files::new(&job.directory);
    let clock = TestClock::at(T0);
    let grant = stopping_grant(
        &files,
        endpoint,
        &clock,
        &Arc::default(),
        Stop(job.stops_at),
    );
    let ended = if job.signs_out {
        grant.sign_out().await.map(|()| "a sign-out".to_owned())
    } else {
        let token = grant.access_token().await;
        token.map(|token| format!("token {}", number(token.secret().expose())))
    };
    say(&match ended {
        Ok(ended) => format!("{ENDED}{ended}"),
        Err(GrantError::SignedOut) => format!("{ENDED}nothing: signed out"),
        Err(error) => format!("{ENDED}an error: {error}"),
    });
}

/// Another process, killed and reaped when this is dropped.
pub(crate) struct Process {
    child: Child,
    lines: mpsc::UnboundedReceiver<String>,
}

impl Process {
    /// One that asks for an access token, and stops at `stops_at`.
    pub(crate) fn refreshes(files: &Files, issuer: &str, stops_at: Option<Step>) -> Self {
        Self::start(files, issuer, stops_at, false)
    }

    /// One that signs out, and stops at `stops_at`.
    pub(crate) fn signs_out(files: &Files, issuer: &str, stops_at: Step) -> Self {
        Self::start(files, issuer, Some(stops_at), true)
    }

    fn start(files: &Files, issuer: &str, stops_at: Option<Step>, signs_out: bool) -> Self {
        let job = Job {
            directory: files.0.clone(),
            issuer: issuer.to_owned(),
            signs_out,
            stops_at,
        };
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([ENTRY, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, serde_json::to_string(&job).unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn the child");
        let output = BufReader::new(child.stdout.take().expect("its output"));
        let (tell, lines) = mpsc::unbounded_channel();
        // It ends with the child, whose output is then at its end.
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let _ = tell.send(line);
            }
        });
        Self { child, lines }
    }

    /// Waits until it stands at its step.
    pub(crate) async fn reaches_its_step(&mut self) {
        self.says(REACHED).await;
    }

    /// Lets it go on from its step.
    pub(crate) fn goes_on(&mut self) {
        let input = self.child.stdin.as_mut().expect("its input");
        input.write_all(b"\n").expect("the child listens");
    }

    /// What it ended with, once it has exited by itself: a coverage run writes its profile as the
    /// process exits, and a kill then would cut it short.
    pub(crate) async fn ends(mut self) -> String {
        let ended = self.says(ENDED).await;
        while self.lines.recv().await.is_some() {}
        let status = self.child.wait().expect("reap the child");
        assert!(status.success(), "the child failed: {status}");
        ended
    }

    /// Kills it outright, so it runs nothing more.
    pub(crate) fn dies(mut self) {
        self.child.kill().expect("kill the child");
        self.child.wait().expect("reap the child");
    }

    /// The rest of its next line that begins with `what`.
    async fn says(&mut self, what: &str) -> String {
        while let Some(line) = self.lines.recv().await {
            if let Some(rest) = line.strip_prefix(what) {
                return rest.to_owned();
            }
        }
        panic!("the child ended before it said {what:?}");
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
