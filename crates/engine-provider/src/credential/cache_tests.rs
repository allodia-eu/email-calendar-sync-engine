//! What `SubjectCache` guarantees: entries belong to their subject, and are bounded.

use core::time::Duration;
use std::sync::Arc;

use super::{CredentialSubject, EndpointLimits, SubjectCache};

fn subject(name: &str) -> CredentialSubject {
    CredentialSubject::new(name)
}

fn limits(max: usize, ttl_secs: u64) -> EndpointLimits {
    EndpointLimits::new()
        .with_max_subjects(max)
        .with_idle_ttl(Duration::from_secs(ttl_secs))
}

#[test]
fn defaults_are_bounded() {
    let defaults = EndpointLimits::new();
    assert_eq!(defaults.max_subjects(), 10_000);
    assert_eq!(defaults.idle_ttl(), Duration::from_mins(15));
}

#[test]
fn a_subject_never_reads_another_subjects_entry() {
    let cache = SubjectCache::new(EndpointLimits::new());
    cache.insert(&subject("a"), Arc::new(1));
    assert_eq!(cache.get(&subject("a")), Some(Arc::new(1)));
    assert_eq!(cache.get(&subject("b")), None);
}

#[test]
fn get_or_insert_with_builds_once_per_subject() {
    let cache = SubjectCache::new(EndpointLimits::new());
    let mut built = 0;
    for _ in 0..3 {
        cache.get_or_insert_with(&subject("a"), || {
            built += 1;
            built
        });
    }
    assert_eq!(built, 1);
    assert_eq!(*cache.get_or_insert_with(&subject("b"), || 9), 9);
}

#[test]
fn invalidate_drops_that_subject_only() {
    let cache = SubjectCache::new(EndpointLimits::new());
    cache.insert(&subject("a"), Arc::new(1));
    cache.insert(&subject("b"), Arc::new(2));
    assert!(cache.invalidate(&subject("a")));
    assert!(!cache.invalidate(&subject("a")));
    assert_eq!(cache.get(&subject("a")), None);
    assert_eq!(cache.get(&subject("b")), Some(Arc::new(2)));
}

#[tokio::test(start_paused = true)]
async fn an_idle_entry_is_evicted_and_a_used_one_is_kept() {
    let cache = SubjectCache::new(limits(10, 60));
    cache.insert(&subject("idle"), Arc::new(1));
    cache.insert(&subject("busy"), Arc::new(2));
    tokio::time::advance(Duration::from_secs(40)).await;
    assert_eq!(cache.get(&subject("busy")), Some(Arc::new(2)));
    tokio::time::advance(Duration::from_secs(40)).await;
    assert_eq!(cache.get(&subject("idle")), None);
    assert_eq!(cache.get(&subject("busy")), Some(Arc::new(2)));
}

#[tokio::test(start_paused = true)]
async fn the_least_recently_used_goes_when_full() {
    let cache = SubjectCache::new(limits(2, 3600));
    cache.insert(&subject("a"), Arc::new(1));
    tokio::time::advance(Duration::from_secs(1)).await;
    cache.insert(&subject("b"), Arc::new(2));
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(cache.get(&subject("a")), Some(Arc::new(1)));
    tokio::time::advance(Duration::from_secs(1)).await;
    cache.insert(&subject("c"), Arc::new(3));
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.get(&subject("b")), None);
    assert_eq!(cache.get(&subject("a")), Some(Arc::new(1)));
    assert_eq!(cache.get(&subject("c")), Some(Arc::new(3)));
}

#[test]
fn a_host_override_replaces_the_default() {
    let cache = SubjectCache::new(limits(1, 3600));
    cache.insert(&subject("a"), Arc::new(1));
    cache.insert(&subject("b"), Arc::new(2));
    assert_eq!(cache.len(), 1);
}

#[test]
fn debug_prints_counts_and_no_subject() {
    let cache = SubjectCache::new(EndpointLimits::new());
    cache.insert(&subject("alice@example.com"), Arc::new(1));
    let shown = format!("{cache:?}");
    assert!(shown.contains("len: 1"), "{shown}");
    assert!(!shown.contains("alice"), "{shown}");
}

#[test]
fn racing_first_callers_share_one_value() {
    let cache = Arc::new(SubjectCache::new(EndpointLimits::new()));
    let made = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handles: Vec<_> = (0..16)
        .map(|_| {
            let (cache, made) = (Arc::clone(&cache), Arc::clone(&made));
            std::thread::spawn(move || {
                cache.get_or_insert_with(&subject("a"), || {
                    made.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                })
            })
        })
        .collect();
    let values: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(made.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(values.iter().all(|value| Arc::ptr_eq(value, &values[0])));
}

#[tokio::test(start_paused = true)]
async fn a_value_someone_holds_outlives_the_ttl_and_the_cap() {
    let cache = SubjectCache::new(limits(1, 60));
    let held = cache.get_or_insert_with(&subject("a"), || 1);
    tokio::time::advance(Duration::from_secs(600)).await;
    let again = cache.get_or_insert_with(&subject("a"), || 2);
    assert!(Arc::ptr_eq(&held, &again), "one subject, one value");
    // Past the cap, the held entry stays and the newcomer is kept beside it.
    cache.insert(&subject("b"), Arc::new(3));
    assert_eq!(cache.len(), 2);
    assert!(Arc::ptr_eq(&cache.get(&subject("a")).unwrap(), &held));
    tokio::time::advance(Duration::from_secs(600)).await;
    assert!(
        cache.get(&subject("a")).is_some(),
        "a read of a held entry past the TTL still finds it"
    );
    drop((held, again));
    tokio::time::advance(Duration::from_secs(600)).await;
    assert_eq!(cache.get(&subject("a")), None, "nobody holds it now");
}

/// A subject forgotten while its value is being replaced stays forgotten: the two are one step or
/// the other, never one inside the other.
#[test]
fn a_replacement_never_brings_back_a_subject_forgotten_meanwhile() {
    let cache = Arc::new(SubjectCache::new(EndpointLimits::new()));
    let kept = cache.get_or_insert_with(&subject("a"), || 1);
    let (done, forgotten) = std::sync::mpsc::channel();
    let mut signs_out = None;
    let replaced = cache.replace_if_current(&subject("a"), &kept, || {
        let cache = Arc::clone(&cache);
        signs_out = Some(std::thread::spawn(move || {
            let there = cache.invalidate(&subject("a"));
            let _ = done.send(());
            there
        }));
        // Long enough for a sign-out nothing holds back to land here.
        let _ = forgotten.recv_timeout(Duration::from_millis(200));
        Arc::new(2)
    });
    assert!(replaced);
    assert!(
        signs_out.unwrap().join().unwrap(),
        "it forgot the new value"
    );
    assert_eq!(cache.get(&subject("a")), None);
}

#[test]
fn only_the_value_it_names_is_replaced() {
    let cache = SubjectCache::new(EndpointLimits::new());
    let first = cache.get_or_insert_with(&subject("a"), || 1);
    assert!(cache.replace_if_current(&subject("a"), &first, || Arc::new(2)));
    assert_eq!(cache.get(&subject("a")), Some(Arc::new(2)));
    let unused = || panic!("nothing is made for a value that is not current");
    assert!(!cache.replace_if_current(&subject("a"), &first, unused));
    cache.invalidate(&subject("a"));
    assert!(!cache.replace_if_current(&subject("a"), &first, unused));
    assert_eq!(cache.len(), 0);
}
