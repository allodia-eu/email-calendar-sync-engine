//! Gated live integration: a folder's feed ends where the server is, on every configured server
//! and as each kind of session an IMAP server gives.
//!
//! The offline suite scripts its servers. Here each test has a folder of its own, made for it and
//! deleted after it, and another client changes it. A reader's copy kept from the feed's items
//! alone is compared with what that client reads back. The harness servers all have QRESYNC, so a
//! proxy hides it, or every mod-sequence, for the sessions without.
//!
//! On Stalwart it runs as the scratch account `carol@`; the Dovecot harness has only Alice.
//!
//! ```sh
//! STALWART_IMAP_ADDR=127.0.0.1:11993 DOVECOT_REV1_IMAP_ADDR=127.0.0.1:11994 \
//!   DOVECOT_REV2_IMAP_ADDR=127.0.0.1:11995 \
//!   cargo test -p provider-imap --all-features --test live_account_feed -- --nocapture
//! ```

use core::time::Duration;
use std::{collections::BTreeSet, sync::Arc};

use engine_core::{
    error::FailureClass,
    ids::MailboxId,
    mail::{Keyword, SystemKeyword},
    sync::{MailboxWindows, SyncWindow},
    time::CalendarDate,
};
use engine_provider::{
    Checkpoint, FeedItem, FeedPass, ListedAfter, MailFeed, PassFailure, PassOutcome, Provider,
};
use engine_store::{MailListRow, MailSelector, ManualClock, StoreRead, WorkerId};
use engine_sync::{MailSyncReport, StreamTuning, SyncCommit, sync_mail};
use provider_imap::ImapError;
use store_sqlite::SqliteStore;

#[path = "common/feed_site.rs"]
mod feed_site;
#[path = "common/imap_live.rs"]
mod imap_live;
#[path = "common/imap_proxy.rs"]
mod imap_proxy;

use feed_site::{Mail, Site, TUNING, account, end, on_every_server, read_all, read_into};
use imap_proxy::Hides;

/// Reads `pass` up to its first checkpoint.
async fn to_checkpoint(pass: &mut FeedPass<'_>, copy: &mut Mail) -> Checkpoint {
    loop {
        match pass.next().await.expect("the first part") {
            FeedItem::Checkpoint(at) => return at,
            FeedItem::End(outcome) => panic!("it ended in one part: {outcome:?}"),
            item @ FeedItem::Changes(..) => read_into(copy, &mut BTreeSet::new(), &item),
        }
    }
}

/// Drives `pass` to its failure. An end is the fault these tests are for.
async fn failure(pass: &mut FeedPass<'_>, label: &str) -> engine_provider::ProviderError {
    loop {
        match pass.next().await {
            Ok(FeedItem::End(outcome)) => panic!("{label}: it ended: {outcome:?}"),
            Ok(_) => {}
            Err(PassFailure::Failed(error)) => return error,
            Err(other) => panic!("{label}: {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_ends_as_the_kind_of_session_can_prove_and_holds_what_the_server_does() {
    on_every_server("the endings", async |site: &mut Site| {
        site.plant(4).await;
        let first = site.pass(None, SyncWindow::full()).await;
        let PassOutcome::Complete {
            to,
            fell_back: false,
            ..
        } = end(&first)
        else {
            panic!("{}: {:?}", site.label, end(&first));
        };
        site.assert_kind(false);
        let mut copy = Mail::new();
        read_all(&mut copy, &first);
        assert_eq!(copy, site.held().await, "{}", site.label);

        let uids = site.uids().await;
        site.flag(uids[0].0).await;
        site.move_away(uids[1].0).await;
        site.expunge(uids[2].0).await;
        site.append("arrival", "03-Mar-2026").await;
        let second = site.pass(Some(to), SyncWindow::full()).await;
        site.assert_kind(true);
        let next = match end(&second) {
            PassOutcome::Exhausted { from, to: next } if site.hides == Hides::Nothing => {
                assert_eq!(from, to);
                next
            }
            PassOutcome::Complete {
                to: next,
                fell_back: true,
                ..
            } if site.hides != Hides::Nothing => next,
            other => panic!("{}: {other:?}", site.label),
        };
        read_all(&mut copy, &second);
        let held = site.held().await;
        assert_eq!(copy, held, "{}", site.label);
        assert_eq!(held.values().filter(|flagged| **flagged).count(), 1);

        // Nothing changed since, and the end is as good.
        let third = site.pass(Some(next), SyncWindow::full()).await;
        read_all(&mut copy, &third);
        assert_eq!(copy, held, "{}", site.label);
        assert_eq!(
            matches!(end(&third), PassOutcome::Exhausted { .. }),
            site.hides == Hides::Nothing,
            "{}: {:?}",
            site.label,
            end(&third)
        );
    })
    .await;
}

/// The connection drops between the two parts of a first sync, after another client flagged a
/// message of the first part, moved the other one away, expunged one of the second and filed one
/// more. Nothing of it may read as the end of a pass, and all of it arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_sync_cut_between_its_parts_is_resumed_and_misses_nothing() {
    on_every_server("a cut first sync", async |site: &mut Site| {
        site.plant(4).await;
        let uids = site.uids().await;
        let mut copy = Mail::new();
        let at = {
            let provider = Arc::clone(&site.provider);
            let feed = provider.folder_feed(&account());
            let scope = feed.scopes().remove(0);
            let window = MailboxWindows::new(SyncWindow::full());
            let mut pass = feed.pass(&scope, None, window, TUNING);
            let at = to_checkpoint(&mut pass, &mut copy).await;
            assert_eq!(copy.len(), 2, "{}: the newest two", site.label);

            site.flag(uids[3].0).await;
            site.move_away(uids[2].0).await;
            site.expunge(uids[0].0).await;
            site.append("arrival", "03-Mar-2026").await;
            site.proxy.cut();
            let error = failure(&mut pass, &site.label).await;
            assert_eq!(error.class(), FailureClass::Retryable, "{}", site.label);
            at
        };

        let rest = site.pass(Some(&at), SyncWindow::full()).await;
        read_all(&mut copy, &rest);
        let PassOutcome::Listed {
            at,
            after: ListedAfter::NoCheckpoint,
        } = end(&rest)
        else {
            panic!("{}: {:?}", site.label, end(&rest));
        };
        assert_ne!(copy, site.held().await, "{}: not yet", site.label);

        let last = site.pass(Some(at), SyncWindow::full()).await;
        assert!(
            matches!(
                end(&last),
                PassOutcome::Complete {
                    fell_back: true,
                    ..
                }
            ),
            "{}: {:?}",
            site.label,
            end(&last)
        );
        read_all(&mut copy, &last);
        assert_eq!(copy, site.held().await, "{}", site.label);
    })
    .await;
}

/// The folder is deleted and another made under its name during a pass: once between the parts
/// of a listing, once when a delta or a reconcile has handed over all it read and has only its
/// end left to say.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_replaced_during_a_pass_ends_no_pass_and_the_next_starts_it_over() {
    on_every_server("a replaced folder", async |site: &mut Site| {
        site.plant(4).await;
        let first = site.pass(None, SyncWindow::full()).await;
        let mut copy = Mail::new();
        read_all(&mut copy, &first);
        let settled = end(&first).checkpoint().clone();
        for from in [None, Some(&settled)] {
            let old = site.held().await;
            let uid = site.uid(1).await;
            site.flag(uid).await;
            let provider = Arc::clone(&site.provider);
            let feed = provider.folder_feed(&account());
            let scope = feed.scopes().remove(0);
            let window = MailboxWindows::new(SyncWindow::full());
            let mut pass = feed.pass(&scope, from, window, TUNING);
            let first = pass.next().await.expect("what the old folder held");
            assert!(matches!(first, FeedItem::Changes(..)), "{first:?}");
            site.replace().await;
            let new = site.held().await;
            assert!(old.keys().all(|key| !new.contains_key(key)), "renumbered");

            let error = failure(&mut pass, &site.label).await;
            assert_eq!(error.class(), FailureClass::Retryable, "{}", site.label);
            let renumbered = core::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<ImapError>())
                .is_some_and(|source| matches!(source, ImapError::Renumbered));
            eprintln!(
                "  {}: from a cursor {}, noticed by its numbering {renumbered}",
                site.label,
                from.is_some()
            );
            drop(pass);

            // A cursor of the old numbering starts the folder over, and ends as well as any.
            let over = site.pass(Some(&settled), SyncWindow::full()).await;
            assert!(
                matches!(
                    end(&over),
                    PassOutcome::Complete {
                        fell_back: true,
                        ..
                    }
                ),
                "{}: {:?}",
                site.label,
                end(&over)
            );
            read_all(&mut copy, &over);
            assert_eq!(copy, new, "{}", site.label);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_windowed_pass_is_complete_for_its_window_and_says_which() {
    on_every_server("a window", async |site: &mut Site| {
        site.append("old", "02-Mar-2025").await;
        site.plant(3).await;
        let window = SyncWindow::since(CalendarDate::new(2026, 1, 1).unwrap());
        let items = site.pass(None, window).await;
        let PassOutcome::Complete {
            window: covered, ..
        } = end(&items)
        else {
            panic!("{}: {:?}", site.label, end(&items));
        };
        assert_eq!(covered, &MailboxWindows::new(window));
        let mut copy = Mail::new();
        read_all(&mut copy, &items);
        let mut held = site.held().await;
        held.pop_first();
        assert_eq!(copy, held, "{}: all but the old one", site.label);
    })
    .await;
}

fn open_store() -> SqliteStore<ManualClock> {
    let clock = ManualClock::new("2026-07-01T00:00:00Z".parse().unwrap());
    SqliteStore::open_in_memory(clock).unwrap()
}

/// One sync of the folder, `each` called at every commit.
async fn sync(
    site: &Site,
    store: &SqliteStore<ManualClock>,
    each: impl Fn() + Send + Sync,
) -> MailSyncReport {
    let observer = |_: &SyncCommit<'_>| each();
    sync_mail(
        core::slice::from_ref(&*site.provider),
        store,
        &account(),
        WorkerId::new("w-feed"),
        Duration::from_mins(1),
        StreamTuning::new(2, 0),
        &observer,
    )
    .await
}

async fn stored(site: &Site, store: &SqliteStore<ManualClock>) -> BTreeSet<String> {
    let scope = site.provider.email_scope(&account());
    let keys = store.object_keys(&scope).await.unwrap();
    keys.iter().map(|key| key.as_str().to_owned()).collect()
}

/// The sync layer reads the feed: a first sync, a flag, a move, a removal and an arrival, and a
/// pass over a folder nothing happened to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_synced_folder_holds_what_the_server_does_and_a_delta_opens_it_once() {
    on_every_server("a synced folder", async |site: &mut Site| {
        site.plant(4).await;
        let store = open_store();
        for pass in ["first", "changed", "unchanged"] {
            if pass == "changed" {
                let uids = site.uids().await;
                site.flag(uids[0].0).await;
                site.move_away(uids[1].0).await;
                site.expunge(uids[2].0).await;
                site.append("arrival", "03-Mar-2026").await;
            }
            site.proxy.take_sent();
            let report = sync(site, &store, || ()).await;
            let sent = site.proxy.take_sent();
            let name = format!("{}, {pass}: {sent:?}", site.label);
            assert!(report.is_ok(), "{name}: {report:?}");
            assert_eq!(report.folders[0].withheld, 0, "{name}");
            let rows = store
                .list_mail(&[account()], MailSelector::Newest, 10)
                .await;
            let flagged = Keyword::system(SystemKeyword::Flagged);
            let rows = rows.unwrap().into_iter().map(|row| {
                (
                    row.mail.key.as_str().to_owned(),
                    row.keywords.contains(&flagged),
                )
            });
            assert_eq!(rows.collect::<Mail>(), site.held().await, "{name}");
            let last = sent.last().expect("commands");
            let counted = pass == "first" || site.hides != Hides::Nothing;
            assert_eq!(last.starts_with("EXAMINE "), counted, "{name}");
        }
    })
    .await;
}

/// Mail expunged while a store had no cursor for its folder, whose new backfill was then cut and
/// resumed, once and twice: no delta names it, so the pass after the backfill lists the folder and
/// removes it, and nothing besides.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mail_expunged_before_a_resumed_backfill_leaves_the_store_and_nothing_else_does() {
    for cuts in [1, 2] {
        interrupted(cuts).await;
    }
}

async fn interrupted(cuts: usize) {
    on_every_server("a resumed backfill", async |site: &mut Site| {
        site.plant(6).await;
        let store = open_store();
        assert!(sync(site, &store, || ()).await.is_ok(), "{}", site.label);
        assert_eq!(stored(site, &store).await.len(), 6, "{}", site.label);

        let scope = site.provider.email_scope(&account());
        store.clear_scope_cursor(&scope).await.unwrap();
        let gone = site.uid(2).await;
        site.expunge(gone).await;

        for _ in 0..cuts {
            let cut = sync(site, &store, || site.proxy.cut()).await;
            assert!(!cut.is_ok(), "{}: the backfill was cut", site.label);
        }
        let resumed = sync(site, &store, || ()).await;
        assert!(resumed.is_ok(), "{}: {resumed:?}", site.label);
        assert_eq!(resumed.tombstoned(), 0, "{}", site.label);
        assert_eq!(stored(site, &store).await.len(), 6, "{}", site.label);

        site.proxy.take_sent();
        let after = sync(site, &store, || ()).await;
        let sent = site.proxy.take_sent();
        assert!(after.is_ok(), "{}: {after:?}", site.label);
        assert_eq!(after.tombstoned(), 1, "{}: {sent:?}", site.label);
        let held: BTreeSet<String> = site.held().await.into_keys().collect();
        assert_eq!(held.len(), 5);
        assert_eq!(stored(site, &store).await, held, "{}", site.label);
        if site.hides == Hides::Nothing {
            for asked in ["CHANGEDSINCE", "UID SEARCH ALL"] {
                assert!(
                    sent.iter().any(|command| command.contains(asked)),
                    "{}: {asked} in {sent:?}",
                    site.label
                );
            }
        }
    })
    .await;
}

/// The store's rows of the folder after the last of `rows`, `limit` at a time, until none is left.
async fn page_on(
    site: &Site,
    store: &SqliteStore<ManualClock>,
    rows: &mut Vec<MailListRow>,
    limit: usize,
) {
    let mailbox = MailboxId::try_from(site.folder.as_str()).unwrap();
    let folder = [(account(), mailbox)];
    loop {
        let place = rows.last().map(MailListRow::place);
        let select = MailSelector::FiledIn(&folder, place.as_ref());
        let page = store.list_mail(&[account()], select, limit).await.unwrap();
        if page.is_empty() {
            return;
        }
        rows.extend(page);
    }
}

fn subjects(rows: &[MailListRow]) -> Vec<&str> {
    let subjects = rows.iter().map(|row| row.mail.subject.as_deref());
    subjects
        .map(|subject| subject.expect("a subject"))
        .collect()
}

/// Newest first, and the eight of one second by key from the greatest down, which is by text: UID
/// 9 comes before 12. A place holds after its message is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_synced_folder_is_paged_from_the_store_each_message_once_and_in_order() {
    const ORDER: [&str; 12] = [
        "paged 2", "paged 1", "paged 9", "paged 8", "paged 7", "paged 6", "paged 5", "paged 12",
        "paged 11", "paged 10", "paged 4", "paged 3",
    ];
    on_every_server("pages of the store", async |site: &mut Site| {
        for n in 1..=12 {
            let day = match n {
                1 | 2 => "05-Mar-2026",
                3 | 4 => "01-Mar-2026",
                _ => "03-Mar-2026",
            };
            site.append(&format!("paged {n}"), day).await;
        }
        let uids = site.uids().await;
        assert!(uids.iter().map(|(uid, _)| *uid).eq(1..=12), "{uids:?}");
        let store = open_store();
        assert!(sync(site, &store, || ()).await.is_ok(), "{}", site.label);

        for limit in [1, 3, 5, 12] {
            let mut rows = Vec::new();
            page_on(site, &store, &mut rows, limit).await;
            assert_eq!(subjects(&rows), ORDER, "{}: by {limit}", site.label);
        }

        // The message the first page of five ended on leaves the server, then the store.
        let mut rows = Vec::new();
        page_on(site, &store, &mut rows, 5).await;
        rows.truncate(5);
        let last = rows[4].mail.key.as_str().to_owned();
        site.expunge(7).await;
        assert!(sync(site, &store, || ()).await.is_ok(), "{}", site.label);
        let held = stored(site, &store).await;
        assert!(held.len() == 11 && !held.contains(&last), "{held:?}");
        page_on(site, &store, &mut rows, 5).await;
        assert_eq!(subjects(&rows), ORDER, "{}: the rest follows", site.label);
    })
    .await;
}
