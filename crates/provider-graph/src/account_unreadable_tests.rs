//! A message that cannot be read, through the feed: named, never dropped, and never the pass's
//! failure while there is a key to name it by.

use super::*;

/// A message whose folder cannot be read, which no normalizer accepts.
fn unreadable(id: &str) -> Value {
    json!({ "id": id, "parentFolderId": "", "@odata.etag": "e" })
}

#[tokio::test]
async fn a_message_that_cannot_be_read_is_named_and_the_pass_goes_on() {
    let entries = [message("m1"), unreadable("bad"), message("m2")];
    let account = answering(vec![("messages/delta", Ok(ending(&entries)))]);
    for (from, present) in [(Some(STORED), &[][..]), (None, &["m1", "bad", "m2"])] {
        let (changes, end) = pass(&account, from).await;
        assert_eq!(changed(&changes), ["m1", "m2"]);
        assert_eq!(names(&changes.unreadable), ["bad"]);
        // The server holds it, so a listing says that it is there.
        assert_eq!(names(&changes.present), present);
        assert_eq!(end.checkpoint(), &at(&account, FRESH));

        // The stream, whose store would pass over the message for good, still fails.
        let from = from.map(SyncState::new);
        let streamed = account.provider.sync_email(&host(), from.as_ref()).await;
        assert_eq!(streamed.unwrap_err().class(), FailureClass::Permanent);
    }
}

/// An entry without an `@odata.etag` is read again by its id: the answer may be the unreadable
/// one, and a `404` is a message that went away since, which a later pass reports.
#[tokio::test]
async fn a_message_read_again_is_named_when_its_answer_cannot_be_read() {
    let partial = json!({ "id": "m1", "subject": "s", "parentFolderId": "folder-inbox" });
    let read = async |answer: FakeRoute| {
        let account = answering(vec![
            ("deltatoken=A", Ok(ending(core::slice::from_ref(&partial)))),
            ("/me/messages/m1?", answer),
        ]);
        pass(&account, Some(STORED)).await.0
    };
    let named = read(Ok(json!({ "id": "m1" }))).await;
    assert_eq!(names(&named.unreadable), ["m1"]);
    let gone = read(Err((404, json!({})))).await;
    assert_eq!(gone, FeedChanges::default());
}

/// Only an id can name a message, so an entry without a usable one fails the pass rather than
/// going missing without a word.
#[tokio::test]
async fn an_entry_that_cannot_even_be_named_fails_the_pass() {
    let nameless = json!({ "parentFolderId": "folder-inbox", "@odata.etag": "e" });
    let account = answering(vec![(
        "messages/delta",
        Ok(ending(&[message("m1"), nameless])),
    )]);
    let (all, tuning) = (SyncWindow::full().into(), FeedTuning::default());
    let (items, failure) = items(&account, None, all, tuning).await;
    assert_eq!(items, []);
    let Some(PassFailure::Failed(error)) = failure else {
        panic!("{failure:?}");
    };
    assert_eq!(error.class(), FailureClass::Permanent);
}

/// Within one page the later entry stands, for an unreadable message as for any other.
#[tokio::test]
async fn a_message_removed_after_it_could_not_be_read_is_only_removed() {
    let entries = [
        unreadable("m1"),
        removed("m1"),
        removed("m2"),
        unreadable("m2"),
    ];
    let account = answering(vec![("deltatoken=A", Ok(ending(&entries)))]);
    let (changes, _) = pass(&account, Some(STORED)).await;
    assert_eq!(names(&changes.removed), ["m1"]);
    assert_eq!(names(&changes.unreadable), ["m2"]);
}
