//! A clock that stands still, and a store and a guard that two grants can share as two processes
//! would.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use engine_http::test_server::{reply, scripted, user_agent};
use engine_oauth::{
    AddressPolicy, Awake, Change, ClientConfig, Clock, Decide, Grant, GrantError, GrantId,
    GrantRecord, GrantStore, Held, PortError, Ports, RefreshEvent, RefreshGuard, RefreshObserver,
    SignIn, SuspensionHold, Timestamp, TokenClient, TokenEndpoint, TokenSet,
};
use engine_provider::Secret;
use engine_tls::TlsClientConfig;
use serde_json::Value;
use tokio::sync::Notify;

use crate::issuer::{Issuer, Reuse};

pub(crate) const T0: u64 = 1_800_000_000;
/// The life of an access token here.
pub(crate) const LIFE: u64 = 3600;

#[derive(Debug)]
pub(crate) struct TestClock(AtomicU64);

impl TestClock {
    pub(crate) fn at(unix: u64) -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(unix)))
    }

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

/// What is done to the record just before the next write, as by another process.
type Meddling = Box<dyn FnOnce(&mut Option<Vec<u8>>) + Send>;

/// One process's way to the disk: the record it shares with the others, and what fails for it.
#[derive(Default)]
pub(crate) struct Disk {
    record: Arc<Mutex<Option<Vec<u8>>>>,
    meddling: Mutex<Option<Meddling>>,
    /// Writes that land and report a failure, once [`good_writes`](Self::good_writes) are used up.
    pub(crate) lying_writes: AtomicU64,
    /// Stops tokio's clock at the first write that fails, so that waits after it take no time.
    pub(crate) pauses: AtomicBool,
    /// How many seconds a read takes.
    pub(crate) slow: AtomicU64,
    /// Writes that still succeed before `failing` ones do not.
    pub(crate) good_writes: AtomicU64,
    pub(crate) failing_writes: AtomicU64,
    pub(crate) reads_fail: AtomicBool,
    /// Writes that never return, once [`good_writes`](Self::good_writes) are used up.
    pub(crate) hanging_writes: AtomicU64,
    /// Writes that land, once those are used up, and return only when `returns` is told.
    pub(crate) late_returns: AtomicU64,
    pub(crate) returns: Notify,
    /// How many milliseconds a write takes once they are used up, as on another thread.
    pub(crate) awaits: AtomicU64,
}

fn take_one(count: &AtomicU64) -> bool {
    count
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
            left.checked_sub(1)
        })
        .is_ok()
}

impl core::fmt::Debug for Disk {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Disk")
    }
}

impl Disk {
    /// The same record, for a process whose own writes work.
    pub(crate) fn for_another_process(&self) -> Arc<Self> {
        Arc::new(Self {
            record: Arc::clone(&self.record),
            ..Self::default()
        })
    }

    /// Changes the record just before the next write is decided.
    pub(crate) fn meddle(&self, how: impl FnOnce(&mut Option<Vec<u8>>) + Send + 'static) {
        *self.meddling.lock().unwrap() = Some(Box::new(how));
    }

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
        self.fail_writes_after(good, 1);
    }

    /// Fails `failing` writes after `good` more.
    pub(crate) fn fail_writes_after(&self, good: u64, failing: u64) {
        self.good_writes.store(good, Ordering::SeqCst);
        self.failing_writes.store(failing, Ordering::SeqCst);
    }
}

#[async_trait]
impl GrantStore for Disk {
    async fn read(&self, _: &GrantId) -> Result<Option<Vec<u8>>, PortError> {
        if self.reads_fail.load(Ordering::SeqCst) {
            return Err(PortError::new("the keychain is locked"));
        }
        let slow = Duration::from_secs(self.slow.load(Ordering::SeqCst));
        if !slow.is_zero() {
            tokio::time::sleep(slow).await;
        }
        Ok(self.record.lock().unwrap().clone())
    }

    async fn replace(&self, _: &GrantId, decide: &Decide<'_>) -> Result<(), PortError> {
        let none_good = self.good_writes.load(Ordering::SeqCst) == 0;
        if none_good && take_one(&self.hanging_writes) {
            std::future::pending::<()>().await;
        }
        let awaits = Duration::from_millis(self.awaits.load(Ordering::SeqCst));
        if none_good && !awaits.is_zero() {
            if self.pauses.swap(false, Ordering::SeqCst) {
                tokio::time::pause();
            }
            tokio::time::sleep(awaits).await;
        }
        self.write(decide)?;
        if none_good && take_one(&self.late_returns) {
            self.returns.notified().await;
        }
        Ok(())
    }

    async fn erase(&self, _: &GrantId) -> Result<(), PortError> {
        *self.record.lock().unwrap() = None;
        Ok(())
    }
}

impl Disk {
    fn write(&self, decide: &Decide<'_>) -> Result<(), PortError> {
        let mut record = self.record.lock().unwrap();
        if let Some(meddle) = self.meddling.lock().unwrap().take() {
            meddle(&mut record);
        }
        // A store that writes on a condition may ask twice; the second answer is the one to do.
        let _ = decide(None);
        let change = decide(record.as_deref());
        let good = take_one(&self.good_writes);
        if !good && take_one(&self.failing_writes) {
            if self.pauses.swap(false, Ordering::SeqCst) {
                tokio::time::pause();
            }
            return Err(PortError::new("the disk is full"));
        }
        if let Change::Write(bytes) = change {
            *record = Some(bytes);
        }
        if !good && take_one(&self.lying_writes) {
            return Err(PortError::new("the disk went away"));
        }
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

/// A system that suspends processes, and what was held against it.
#[derive(Debug, Default, Clone)]
pub(crate) struct System {
    pub(crate) now: Arc<AtomicU64>,
    pub(crate) ever: Arc<AtomicU64>,
    /// It gives no time at all.
    pub(crate) refuses: Arc<AtomicBool>,
    /// The seconds it gives, or 0 for no limit.
    pub(crate) gives: Arc<AtomicU64>,
    /// Each question about the time left takes a second of it.
    pub(crate) runs_down: Arc<AtomicBool>,
    /// Tells everyone that their time is over.
    pub(crate) ends: Arc<Notify>,
    /// Whether the time was ever let go of with the guard still held.
    pub(crate) out_of_order: Arc<AtomicBool>,
    pub(crate) guard: Arc<OneAtATime>,
}

struct Time(System);

impl Drop for Time {
    fn drop(&mut self) {
        self.0.now.fetch_sub(1, Ordering::SeqCst);
        if self.0.guard.is_held() {
            self.0.out_of_order.store(true, Ordering::SeqCst);
        }
    }
}

impl SuspensionHold for System {
    fn hold(&self) -> Option<Arc<dyn Awake>> {
        if self.refuses.load(Ordering::SeqCst) {
            return None;
        }
        self.now.fetch_add(1, Ordering::SeqCst);
        self.ever.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Time(self.clone())))
    }
}

#[async_trait]
impl Awake for Time {
    fn remaining(&self) -> Option<Duration> {
        let gives = self.0.gives.load(Ordering::SeqCst);
        if self.0.runs_down.load(Ordering::SeqCst) {
            self.0.gives.fetch_sub(1, Ordering::SeqCst);
        }
        (gives > 0).then(|| Duration::from_secs(gives))
    }

    async fn ending(&self) {
        self.0.ends.notified().await;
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
    pub(crate) awake: System,
    pub(crate) log: Arc<Log>,
}

impl World {
    /// A signed-in person whose refresh token has yet to be used.
    pub(crate) fn new(reuse: Reuse) -> Self {
        let clock = TestClock::at(T0);
        let guard: Arc<OneAtATime> = Arc::default();
        let world = Self {
            issuer: Issuer::new(reuse, &clock),
            clock,
            disk: Arc::default(),
            awake: System {
                guard: Arc::clone(&guard),
                ..System::default()
            },
            guard,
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
        self.process_with(endpoint, &self.disk)
    }

    /// Another process, whose own writes work.
    pub(crate) fn another_process(&self) -> Grant {
        self.process_with(self.issuer.endpoint(), &self.disk.for_another_process())
    }

    fn process_with(&self, endpoint: TokenEndpoint, disk: &Arc<Disk>) -> Grant {
        let ports = Ports::new(
            Arc::clone(disk) as Arc<dyn GrantStore>,
            Arc::clone(&self.guard) as Arc<dyn RefreshGuard>,
        )
        .with_clock(Arc::clone(&self.clock) as Arc<dyn Clock>)
        .with_suspension_hold(Arc::new(self.awake.clone()))
        .with_observer(Arc::clone(&self.log) as Arc<dyn RefreshObserver>);
        let client = TokenClient::new(TlsClientConfig::bundled(), user_agent(), AddressPolicy::Any);
        Grant::new(GrantId::new("alice@test.local"), endpoint, client, ports)
    }

    pub(crate) fn events(&self) -> Vec<RefreshEvent> {
        self.log.0.lock().unwrap().clone()
    }
}

/// The tokens a person signing in anew brings home: `rt-9` and `at-9`.
pub(crate) async fn a_new_sign_in(at: u64) -> TokenSet {
    let body = format!(r#"{{"access_token":"at-9","refresh_token":"rt-9","expires_in":{LIFE}}}"#);
    the_tokens_of(&body, at).await
}

/// The tokens of a sign-in that the issuer answers with `body`.
pub(crate) async fn the_tokens_of(body: &str, at: u64) -> TokenSet {
    let (base, _) = scripted(vec![reply("200 OK", "application/json", body)]);
    let endpoint = TokenEndpoint::new(&format!("{base}/token"), "client-1").expect("an endpoint");
    let config = ClientConfig::new(&format!("{base}/authorize"), endpoint, "app.test:/callback")
        .expect("a configuration");
    let client = TokenClient::new(TlsClientConfig::bundled(), user_agent(), AddressPolicy::Any);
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
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("it never came about");
}
