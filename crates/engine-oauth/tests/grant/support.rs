//! A clock that stands still, and a store and a guard that two grants can share as two processes
//! would.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use async_trait::async_trait;
use engine_http::test_server::{reply, scripted, user_agent};
use engine_oauth::{
    Change, ClientConfig, Clock, Decide, Grant, GrantError, GrantId, GrantRecord, GrantStore, Held,
    PortError, Ports, RefreshEvent, RefreshGuard, RefreshObserver, SignIn, SuspensionHold,
    Timestamp, TokenClient, TokenEndpoint, TokenSet,
};
use engine_provider::Secret;
use engine_tls::TlsClientConfig;
use serde_json::Value;

use crate::issuer::{Issuer, Reuse};

pub(crate) const T0: u64 = 1_800_000_000;
/// The life of an access token here.
pub(crate) const LIFE: u64 = 3600;

#[derive(Debug)]
pub(crate) struct TestClock(AtomicU64);

impl TestClock {
    pub(crate) fn unix(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    pub(crate) fn set(&self, unix: u64) {
        self.0.store(unix, Ordering::SeqCst);
    }

    pub(crate) fn pass(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix(self.unix())
    }
}

/// The disk: one record, and how many writes from now on fail.
#[derive(Debug, Default)]
pub(crate) struct Disk {
    record: Mutex<Option<Vec<u8>>>,
    /// Writes that still succeed before `failing` ones do not.
    pub(crate) good_writes: AtomicU64,
    pub(crate) failing_writes: AtomicU64,
    pub(crate) reads_fail: AtomicBool,
}

fn take_one(count: &AtomicU64) -> bool {
    count
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
            left.checked_sub(1)
        })
        .is_ok()
}

impl Disk {
    /// The record as JSON.
    pub(crate) fn json(&self) -> Value {
        let bytes = self.record.lock().unwrap().clone().expect("a record");
        serde_json::from_slice(&bytes).expect("JSON")
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.record.lock().unwrap().is_none()
    }

    pub(crate) fn put(&self, bytes: impl Into<Vec<u8>>) {
        *self.record.lock().unwrap() = Some(bytes.into());
    }

    /// Changes one member behind everyone's back.
    pub(crate) fn edit(&self, member: &str, value: impl Into<Value>) {
        let mut record = self.json();
        record[member] = value.into();
        self.put(record.to_string());
    }

    /// Fails the write after `good` more.
    pub(crate) fn fail_a_write_after(&self, good: u64) {
        self.good_writes.store(good, Ordering::SeqCst);
        self.failing_writes.store(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl GrantStore for Disk {
    async fn read(&self, _: &GrantId) -> Result<Option<Vec<u8>>, PortError> {
        if self.reads_fail.load(Ordering::SeqCst) {
            return Err(PortError::new("the keychain is locked"));
        }
        Ok(self.record.lock().unwrap().clone())
    }

    async fn replace(&self, _: &GrantId, decide: &Decide<'_>) -> Result<(), PortError> {
        let mut record = self.record.lock().unwrap();
        // A store that writes on a condition may ask twice; the second answer is the one to do.
        let _ = decide(None);
        let change = decide(record.as_deref());
        if !take_one(&self.good_writes) && take_one(&self.failing_writes) {
            return Err(PortError::new("the disk is full"));
        }
        if let Change::Write(bytes) = change {
            *record = Some(bytes);
        }
        Ok(())
    }

    async fn erase(&self, _: &GrantId) -> Result<(), PortError> {
        *self.record.lock().unwrap() = None;
        Ok(())
    }
}

/// A guard every grant over one [`World`] shares.
#[derive(Debug, Default)]
pub(crate) struct OneAtATime {
    lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) broken: AtomicBool,
}

impl OneAtATime {
    /// Holds the guard, as another process refreshing would.
    pub(crate) async fn elsewhere(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.lock).lock_owned().await
    }

    pub(crate) fn is_held(&self) -> bool {
        self.lock.try_lock().is_err()
    }
}

#[async_trait]
impl RefreshGuard for OneAtATime {
    async fn acquire(&self, _: &GrantId) -> Result<Held, PortError> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(PortError::new("no lock file"));
        }
        Ok(Held::new(self.elsewhere().await))
    }
}

/// Counts what is held against suspension now, and ever was.
#[derive(Debug, Default, Clone)]
pub(crate) struct Awake {
    pub(crate) now: Arc<AtomicU64>,
    pub(crate) ever: Arc<AtomicU64>,
}

struct Awoken(Arc<AtomicU64>);

impl Drop for Awoken {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SuspensionHold for Awake {
    fn hold(&self) -> Held {
        self.now.fetch_add(1, Ordering::SeqCst);
        self.ever.fetch_add(1, Ordering::SeqCst);
        Held::new(Awoken(Arc::clone(&self.now)))
    }
}

#[derive(Debug, Default)]
pub(crate) struct Log(pub(crate) Mutex<Vec<RefreshEvent>>);

impl RefreshObserver for Log {
    fn observed(&self, event: &RefreshEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

/// An issuer and everything a host provides.
pub(crate) struct World {
    pub(crate) issuer: Issuer,
    pub(crate) clock: Arc<TestClock>,
    pub(crate) disk: Arc<Disk>,
    pub(crate) guard: Arc<OneAtATime>,
    pub(crate) awake: Awake,
    pub(crate) log: Arc<Log>,
}

impl World {
    /// A signed-in person whose refresh token has yet to be used.
    pub(crate) fn new(reuse: Reuse) -> Self {
        let clock = Arc::new(TestClock(AtomicU64::new(T0)));
        let world = Self {
            issuer: Issuer::new(reuse, &clock),
            clock,
            disk: Arc::default(),
            guard: Arc::default(),
            awake: Awake::default(),
            log: Arc::default(),
        };
        let record = GrantRecord::new(Some(&Secret::new("rt-1")), Some("the host's own"));
        world.disk.put(record.to_bytes());
        world
    }

    /// The same, with an access token `at-1` issued now.
    pub(crate) fn with_access(reuse: Reuse) -> Self {
        let world = Self::new(reuse);
        let mut record = world.disk.json();
        record["access_token"] = "at-1".into();
        record["obtained_at"] = T0.into();
        record["expires_at"] = (T0 + LIFE).into();
        world.disk.put(record.to_string());
        world
    }

    /// A grant over all of it: a process that has just started.
    pub(crate) fn process(&self) -> Grant {
        self.process_at(self.issuer.endpoint())
    }

    pub(crate) fn process_at(&self, endpoint: TokenEndpoint) -> Grant {
        let ports = Ports::new(
            Arc::clone(&self.disk) as Arc<dyn GrantStore>,
            Arc::clone(&self.guard) as Arc<dyn RefreshGuard>,
        )
        .with_clock(Arc::clone(&self.clock) as Arc<dyn Clock>)
        .with_suspension_hold(Arc::new(self.awake.clone()))
        .with_observer(Arc::clone(&self.log) as Arc<dyn RefreshObserver>);
        let client = TokenClient::new(TlsClientConfig::bundled(), user_agent());
        Grant::new(GrantId::new("alice@test.local"), endpoint, client, ports)
    }

    pub(crate) fn events(&self) -> Vec<RefreshEvent> {
        self.log.0.lock().unwrap().clone()
    }
}

/// The tokens a person signing in anew brings home: `rt-9` and `at-9`.
pub(crate) async fn a_new_sign_in(at: u64) -> TokenSet {
    let body = format!(r#"{{"access_token":"at-9","refresh_token":"rt-9","expires_in":{LIFE}}}"#);
    let (base, _) = scripted(vec![reply("200 OK", "application/json", &body)]);
    let endpoint = TokenEndpoint::new(&format!("{base}/token"), "client-1").expect("an endpoint");
    let config = ClientConfig::new(&format!("{base}/authorize"), endpoint, "app.test:/callback")
        .expect("a configuration");
    let client = TokenClient::new(TlsClientConfig::bundled(), user_agent());
    let sign_in = SignIn::new(config, client);
    let pending = sign_in.begin(&[]).expect("a request");
    let callback = format!(
        "app.test:/callback?code=c&state={}",
        pending.state().expose()
    );
    let now = Timestamp::from_unix(at);
    sign_in
        .complete(&pending, &callback, now)
        .await
        .expect("tokens")
}

/// The access token `result` gave, or why there is none.
pub(crate) fn given(result: Result<engine_oauth::AccessToken, GrantError>) -> String {
    match result {
        Ok(token) => token.secret().expose().to_owned(),
        Err(error) => panic!("{error:?}"),
    }
}

/// Waits for `condition`, which something on another task brings about.
pub(crate) async fn eventually(condition: impl Fn() -> bool) {
    for _ in 0..5000 {
        if condition() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    panic!("it never came about");
}
