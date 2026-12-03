//! What `SubjectCache` guarantees: entries belong to their subject, and are bounded.

use core::time::Duration;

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
    cache.insert(&subject("a"), 1);
    assert_eq!(cache.get(&subject("a")), Some(1));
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
    assert_eq!(cache.get_or_insert_with(&subject("b"), || 9), 9);
}

#[test]
fn invalidate_drops_that_subject_only() {
    let cache = SubjectCache::new(EndpointLimits::new());
    cache.insert(&subject("a"), 1);
    cache.insert(&subject("b"), 2);
    assert!(cache.invalidate(&subject("a")));
    assert!(!cache.invalidate(&subject("a")));
    assert_eq!(cache.get(&subject("a")), None);
    assert_eq!(cache.get(&subject("b")), Some(2));
}

#[tokio::test(start_paused = true)]
async fn an_idle_entry_is_evicted_and_a_used_one_is_kept() {
    let cache = SubjectCache::new(limits(10, 60));
    cache.insert(&subject("idle"), 1);
    cache.insert(&subject("busy"), 2);
    tokio::time::advance(Duration::from_secs(40)).await;
    assert_eq!(cache.get(&subject("busy")), Some(2));
    tokio::time::advance(Duration::from_secs(40)).await;
    assert_eq!(cache.get(&subject("idle")), None);
    assert_eq!(cache.get(&subject("busy")), Some(2));
}

#[tokio::test(start_paused = true)]
async fn the_least_recently_used_goes_when_full() {
    let cache = SubjectCache::new(limits(2, 3600));
    cache.insert(&subject("a"), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    cache.insert(&subject("b"), 2);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(cache.get(&subject("a")), Some(1));
    tokio::time::advance(Duration::from_secs(1)).await;
    cache.insert(&subject("c"), 3);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.get(&subject("b")), None);
    assert_eq!(cache.get(&subject("a")), Some(1));
    assert_eq!(cache.get(&subject("c")), Some(3));
}

#[test]
fn a_host_override_replaces_the_default() {
    let cache = SubjectCache::new(limits(1, 3600));
    cache.insert(&subject("a"), 1);
    cache.insert(&subject("b"), 2);
    assert_eq!(cache.len(), 1);
}

#[test]
fn debug_prints_counts_and_no_subject() {
    let cache = SubjectCache::new(EndpointLimits::new());
    cache.insert(&subject("alice@example.com"), 1);
    let shown = format!("{cache:?}");
    assert!(shown.contains("len: 1"), "{shown}");
    assert!(!shown.contains("alice"), "{shown}");
}
