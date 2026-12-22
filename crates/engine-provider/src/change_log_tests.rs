use std::sync::Mutex;

use async_trait::async_trait;
use engine_core::error::FailureClass;
use futures_util::future::join;

use super::*;
use crate::HandOverLog;

/// What happened, in order.
#[derive(Default)]
struct Diary {
    entries: Mutex<Vec<&'static str>>,
    refuse: bool,
}

impl Diary {
    fn write(&self, entry: &'static str) {
        self.entries.lock().unwrap().push(entry);
    }

    fn entries(&self) -> Vec<&'static str> {
        self.entries.lock().unwrap().clone()
    }
}

#[async_trait]
impl HandOverLog for Diary {
    async fn record_hand_over(&self) -> Result<(), String> {
        if self.refuse {
            return Err("disk full".to_owned());
        }
        self.write("recorded");
        Ok(())
    }
}

#[tokio::test]
async fn the_record_is_written_before_the_first_change_and_once() {
    let diary = Diary::default();
    let hand_over = HandOver::new(&diary);
    let done = recording_changes(&hand_over, async {
        diary.write("read");
        tokio::task::yield_now().await;
        before_change().await.unwrap();
        diary.write("first change");
        before_change().await.unwrap();
        diary.write("second change");
        7
    })
    .await;
    assert_eq!(done, 7);
    assert_eq!(
        diary.entries(),
        ["read", "recorded", "first change", "second change"]
    );
}

#[tokio::test]
async fn a_call_that_changes_nothing_records_nothing() {
    let diary = Diary::default();
    let hand_over = HandOver::new(&diary);
    recording_changes(&hand_over, tokio::task::yield_now()).await;
    assert!(!hand_over.is_committed());
    assert_eq!(diary.entries(), Vec::<&str>::new());
}

#[tokio::test]
async fn a_change_whose_record_cannot_be_written_is_told_to_stop_every_time() {
    let diary = Diary {
        refuse: true,
        ..Diary::default()
    };
    let hand_over = HandOver::new(&diary);
    recording_changes(&hand_over, async {
        for _ in 0..2 {
            let err = before_change().await.unwrap_err();
            assert_eq!(err.class(), FailureClass::Retryable);
            assert!(!err.requires_confirmation());
            assert!(err.detail().contains("disk full"), "{err}");
        }
    })
    .await;
}

#[tokio::test]
async fn two_calls_polled_in_turn_keep_their_records_apart() {
    let (writes, reads) = (Diary::default(), Diary::default());
    let (writing, reading) = (HandOver::new(&writes), HandOver::new(&reads));
    join(
        recording_changes(&writing, async {
            tokio::task::yield_now().await;
            before_change().await.unwrap();
        }),
        recording_changes(&reading, async {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        }),
    )
    .await;
    assert!(writing.is_committed());
    assert!(!reading.is_committed());
}

#[tokio::test]
async fn a_change_outside_the_outbox_has_nothing_to_record_into() {
    assert!(ChangeLog::current().is_none());
    before_change().await.unwrap();
}
