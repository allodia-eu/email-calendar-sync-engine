//! An event the adapter cannot read: the others sync, what is stored of it stays, the report names
//! it, and it arrives once a build that reads it opens the store.

use std::path::Path;

use engine_provider::UnreadableItem;
use engine_store::BuildId;

use super::*;

/// One calendar on a server whose cursor is how many changes it has made. Every event is titled
/// `v<n>` by the change that wrote it.
#[derive(Default)]
struct FakeCalendar {
    /// Each change: the event, and whether it wrote or removed it.
    log: Mutex<Vec<(&'static str, bool)>>,
    /// The events this build of the adapter cannot read.
    unreadable: Mutex<BTreeSet<&'static str>>,
    /// The cursor of every events request.
    asked: Mutex<Vec<Option<String>>>,
}

impl FakeCalendar {
    fn write(&self, ids: &[&'static str]) {
        self.log
            .lock()
            .unwrap()
            .extend(ids.iter().map(|id| (*id, true)));
    }

    fn remove(&self, id: &'static str) {
        self.log.lock().unwrap().push((id, false));
    }

    fn cannot_read(&self, ids: &[&'static str]) {
        *self.unreadable.lock().unwrap() = ids.iter().copied().collect();
    }

    fn last_asked(&self) -> Option<String> {
        self.asked.lock().unwrap().last().unwrap().clone()
    }
}

impl Provider for FakeCalendar {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(Capabilities::none().with_calendars())
    }
}
impl CalendarWrites for FakeCalendar {}
impl engine_provider::MailboxWrites for FakeCalendar {}

#[async_trait::async_trait]
impl CalendarSync for FakeCalendar {
    async fn sync_calendars(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<CalendarListing> {
        let listing = vec![Calendar::new(cal(), "home")];
        let present = listing.iter().map(|c| c.id.key().clone()).collect();
        let update = SyncUpdate::snapshot(listing, present);
        Ok(ScopeSync::new(update, SyncState::new("list")).into())
    }

    async fn sync_events(
        &self,
        _account: &AccountId,
        _calendar: &CalendarId,
        cursor: Option<&SyncState>,
        _window: Horizon,
    ) -> ProviderResult<ScopeSync<Event>> {
        let asked = cursor.map(|cursor| cursor.as_str().to_owned());
        self.asked.lock().unwrap().push(asked);
        let since: usize = cursor.map_or(0, |cursor| cursor.as_str().parse().unwrap());
        let log = self.log.lock().unwrap();
        let (mut changed, mut removed, mut unreadable) = (Vec::new(), Vec::new(), Vec::new());
        for (at, (id, written)) in log.iter().enumerate().skip(since) {
            if log[at + 1..].iter().any(|(later, _)| later == id) {
                continue;
            }
            if !written {
                removed.push(key(id));
            } else if self.unreadable.lock().unwrap().contains(id) {
                unreadable.push(UnreadableItem::new(key(id), &"bad start"));
            } else {
                changed.push(event(id, at));
            }
        }
        let update = if cursor.is_none() {
            let present = changed.iter().map(|e| e.id.key().clone()).collect();
            SyncUpdate::snapshot(changed, present)
        } else {
            SyncUpdate::delta(changed, removed)
        };
        let next = SyncState::new(log.len().to_string());
        Ok(ScopeSync::new(update, next).with_unreadable(unreadable))
    }
}

fn key(id: &str) -> ProviderKey {
    ProviderKey::new(id).unwrap()
}

fn cal() -> CalendarId {
    CalendarId::try_from("home").unwrap()
}

fn event(id: &str, version: usize) -> Event {
    let mut event = Event::new(
        EventId::try_from(id).unwrap(),
        Uid::new(format!("{id}@h")).unwrap(),
        Memberships::of_one(cal()),
        CalendarDateTime::utc(LocalDateTime::new(2026, 3, 9, 9, 0, 0).unwrap()),
    );
    event.title = format!("v{version}");
    event
}

fn open(path: &Path, build: &str) -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2026-03-01T00:00:00Z".parse().unwrap());
    SqliteStore::open_by(path, clock, Some(BuildId::new(build))).unwrap()
}

/// Syncs, and returns the keys the report names and what the store then holds.
async fn sync(
    provider: &FakeCalendar,
    store: &SqliteStore<ManualClock>,
) -> (Vec<String>, Vec<(String, String)>) {
    let report = sync_calendar(
        provider,
        store,
        &account(),
        worker(),
        Duration::from_mins(1),
        Horizon::new(
            "2026-03-01T00:00:00Z".parse().unwrap(),
            "2026-04-01T00:00:00Z".parse().unwrap(),
        )
        .unwrap(),
        &TimeZoneId::iana("Europe/Amsterdam").unwrap(),
        &IgnoreCommits,
    )
    .await
    .unwrap();
    assert_eq!(report.failures().count(), 0);
    let named = report.events.unreadable.iter();
    let named = named.map(|item| item.key().as_str().to_owned()).collect();
    let scope = provider.event_scope(&account(), &cal());
    let mut held: Vec<(String, String)> = store
        .scope_objects(&scope)
        .await
        .unwrap()
        .into_iter()
        .map(|(key, payload)| {
            let event: Event = serde_json::from_value(payload).unwrap();
            (key.as_str().to_owned(), event.title)
        })
        .collect();
    held.sort();
    (named, held)
}

fn rows(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    let rows = rows.iter();
    rows.map(|(id, title)| ((*id).to_owned(), (*title).to_owned()))
        .collect()
}

#[tokio::test]
async fn a_delta_leaves_an_unreadable_event_as_it_was_and_moves_on() {
    let store =
        SqliteStore::open_in_memory(ManualClock::new("2026-03-01T00:00:00Z".parse().unwrap()))
            .unwrap();
    let server = FakeCalendar::default();
    server.write(&["a", "b", "c"]);
    sync(&server, &store).await;

    server.write(&["a", "b"]);
    server.remove("c");
    server.cannot_read(&["b", "c"]);
    let (named, held) = sync(&server, &store).await;
    assert_eq!(named, ["b"], "a removed event is removed, not named");
    assert_eq!(held, rows(&[("a", "v3"), ("b", "v1")]));

    // The cursor moved: the next pass asks for what came after, and names nothing again.
    let (named, held) = sync(&server, &store).await;
    assert_eq!(server.last_asked().as_deref(), Some("6"));
    assert_eq!(named, [""; 0]);
    assert_eq!(held, rows(&[("a", "v3"), ("b", "v1")]));

    // A change to it that can be read arrives as any other.
    server.cannot_read(&[]);
    server.write(&["b"]);
    assert_eq!(
        sync(&server, &store).await.1,
        rows(&[("a", "v3"), ("b", "v6")])
    );
}

/// Nobody resets anything: the store reads the calendar afresh because another build opened it.
#[tokio::test]
async fn a_build_that_reads_an_unreadable_event_gets_it_on_its_next_pass() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let server = FakeCalendar::default();
    server.write(&["a", "b"]);
    let store = open(&path, "A");
    sync(&server, &store).await;

    // A change to a stored event (`b`) and a new one (`c`), neither readable.
    server.write(&["b", "c"]);
    server.cannot_read(&["b", "c"]);
    let (named, held) = sync(&server, &store).await;
    assert_eq!(named, ["b", "c"]);
    assert_eq!(held, rows(&[("a", "v0"), ("b", "v1")]));
    drop(store);

    // The same build goes on from its cursor.
    let store = open(&path, "A");
    sync(&server, &store).await;
    assert_eq!(server.last_asked().as_deref(), Some("4"));
    drop(store);

    // Build B reads `b` and not `c`: one fresh read, which keeps what is stored.
    server.cannot_read(&["c"]);
    let store = open(&path, "B");
    let (named, held) = sync(&server, &store).await;
    assert_eq!(server.last_asked(), None, "a fresh read");
    assert_eq!(named, ["c"]);
    assert_eq!(held, rows(&[("a", "v0"), ("b", "v2")]));
    drop(store);
    let store = open(&path, "B");
    sync(&server, &store).await;
    assert_eq!(server.last_asked().as_deref(), Some("4"), "and only one");
    drop(store);

    // Build C reads everything, and the build after it has nothing to read again.
    server.cannot_read(&[]);
    let store = open(&path, "C");
    let (named, held) = sync(&server, &store).await;
    assert_eq!(named, [""; 0]);
    assert_eq!(held, rows(&[("a", "v0"), ("b", "v2"), ("c", "v3")]));
    drop(store);
    sync(&server, &open(&path, "D")).await;
    assert_eq!(server.last_asked().as_deref(), Some("4"));
}
