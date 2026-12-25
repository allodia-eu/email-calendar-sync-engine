//! A server that refuses a whole command for one message, or for the time being.

use super::{stream::stream, *};

/// Refuses every command for the content or the structure of UID 3 with `code`, in `sets` alone or
/// by itself too.
fn refuses(item: &'static str, code: &'static str, alone_too: bool) -> Quirk {
    Box::new(move |command, folder| {
        let (set, items) = command.strip_prefix("UID FETCH ")?.split_once(' ')?;
        let named = folder.in_set(set);
        let refused = items.contains(item) && named.contains(&3) && (alone_too || named.len() > 1);
        refused.then(|| format!("%tag NO {code}cannot read it\r\n"))
    })
}

#[tokio::test]
async fn a_refused_group_is_asked_for_one_message_at_a_time() {
    for (capabilities, from, window) in unread::passes() {
        let name = format!("{capabilities:?} {from:?} {window:?}");
        let quirk = refuses("ENVELOPE", "", false);
        let given = read(capabilities, from, window, Folder::of(4), quirk).await;
        assert!(given.changed().contains(&3), "{name}: {}", given.sent);
        assert_eq!(given.unreadable(), [] as [u32; 0], "{name}");

        let quirk = refuses("ENVELOPE", "", true);
        let feed = read(capabilities, from, window, Folder::of(4), quirk).await;
        assert!(feed.changed().contains(&4), "{name}: {}", feed.sent);
        assert_eq!(feed.unreadable(), [3], "{name}: {}", feed.sent);
        feed.ends_unproven();

        // The folder goes on past it, and is known again from the pass after.
        let quirk = refuses("ENVELOPE", "", true);
        let first = stream(capabilities, from, window, Folder::of(4), quirk).await;
        assert_eq!(first.present, None, "{name}: {}", first.sent);
        let next = Some(first.cursor.as_str());
        let next = stream(capabilities, next, window, Folder::of(4), as_it_is()).await;
        assert_eq!(
            next.present,
            Some(vec![1, 2, 3, 4]),
            "{name}: {}",
            next.sent
        );
    }
}

/// One message refused where nothing else was asked for, and a refusal that says it will pass, are
/// no word on the message: the pass fails and leaves the cursor.
#[tokio::test]
async fn a_refusal_that_may_be_of_everything_fails_the_pass() {
    let window = SyncWindow::full();
    let only: Quirk = refuses("ENVELOPE", "", true);
    let mut arrival = Folder::of(3);
    arrival.messages.remove(&2);
    let mut cases = vec![(Some("v1000;n3;g2;m6;r"), arrival, only)];
    for code in ["[INUSE] ", "[UNAVAILABLE] ", "[LIMIT] "] {
        cases.push((None, Folder::of(4), refuses("ENVELOPE", code, true)));
    }
    for (from, folder, quirk) in cases {
        let read = read(QRESYNC, from, window, folder, quirk).await;
        assert!(
            matches!(read.failure, Some(PassFailure::Failed(_))),
            "{from:?}: {}",
            read.sent
        );
        let past = |item: &FeedItem| matches!(item, FeedItem::Checkpoint(at) if !at.state().as_str().contains(";b"));
        assert!(!read.items.iter().any(past), "{:?}", read.items);
        assert_eq!(read.unreadable(), [] as [u32; 0]);
    }
}

/// A message whose structure is refused has its content, so it is stored, and the pass is whole.
#[tokio::test]
async fn a_refused_structure_costs_the_message_nothing_else() {
    let mut folder = Folder::of(4);
    folder.multipart = true;
    let quirk = refuses("BODYSTRUCTURE", "", true);
    let read = read(WITHOUT[1], None, SyncWindow::full(), folder, quirk).await;
    read.completes_with(&[1, 2, 3, 4]);
    let open: Vec<bool> = read
        .changes()
        .flat_map(|changes| &changes.changed)
        .filter(|message| message.has_attachment)
        .map(|_| true)
        .collect();
    assert_eq!(open.len(), 3, "{}", read.sent);
}
