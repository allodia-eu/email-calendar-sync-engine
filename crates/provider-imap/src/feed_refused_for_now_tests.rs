//! A server that says `NO` for now, and keeps saying it of one message. The pass fails and keeps
//! what it settled, so that message holds back no more than what the pass asks for after it.

use engine_provider::PassMode;

use super::*;

const FOR_NOW: [&str; 2] = ["INUSE", "UNAVAILABLE"];

/// What a pass that failed handed over, and the cursor it left.
struct Failed {
    changed: Vec<u32>,
    patched: Vec<u32>,
    removed: Vec<u32>,
    cursor: Option<String>,
    error: Option<engine_provider::ProviderError>,
}

/// One pass of `stream_email` from `from`, in groups of eight.
async fn pass(provider: &ImapProvider<tokio::io::DuplexStream>, from: Option<&str>) -> Failed {
    let (account, state) = (account(), from.map(SyncState::new));
    let window = SyncWindow::full().into();
    let mut stream = provider.stream_email(&account, state.as_ref(), window, 8, 0);
    let mut read = Failed {
        changed: Vec::new(),
        patched: Vec::new(),
        removed: Vec::new(),
        cursor: from.map(str::to_owned),
        error: None,
    };
    let mut reconciles = false;
    while let Some(item) = stream.next().await {
        match item {
            Ok(chunk) => {
                let changed = chunk.changed.iter().map(|m| uid(m.id.as_str()));
                read.changed.extend(changed);
                let patched = chunk.patched.iter().map(|p| uid(p.key.as_str()));
                read.patched.extend(patched);
                read.removed
                    .extend(chunk.removed.iter().map(|key| uid(key.as_str())));
                reconciles |= chunk.mode == PassMode::Reconcile;
                if let Some(state) = chunk.advance_to {
                    read.cursor = Some(state.as_str().to_owned());
                }
            }
            Err(error) => read.error = Some(error),
        }
    }
    assert!(!reconciles || read.error.is_none(), "removes what it lacks");
    read.changed.sort_unstable();
    read
}

/// Refuses each `UID FETCH` of `item` that names `held_back`.
fn refusing(
    code: &'static str,
    item: &'static str,
    held_back: u32,
) -> impl Fn(&str, &[u32]) -> Option<String> + Send + Sync + 'static {
    move |command, uids| {
        let refused = command.contains(item) && uids.contains(&held_back);
        refused.then(|| format!("%tag NO [{code}] later\r\n"))
    }
}

/// UID 11 of the 128 that arrived. The two below it are read, those above it wait unless another
/// command than its own asks for them (without QRESYNC, eight messages a command here), and every
/// pass tells the changes since the cursor's mod-sequence, which it keeps: what one pass told may
/// have been lost with it.
#[tokio::test]
async fn new_mail_below_a_message_refused_for_now_arrives() {
    for code in FOR_NOW {
        for (capabilities, modseq) in [(QRESYNC, ";m6"), (WITHOUT[1], "")] {
            let mut folder = Folder::of(136);
            folder.messages.remove(&5);
            folder.flagged.insert(2, 7);
            folder.vanished.insert(5, 7);
            let told = |read: &Failed| {
                if capabilities == QRESYNC {
                    assert_eq!((&read.patched[..], &read.removed[..]), (&[2][..], &[5][..]));
                } else {
                    assert!(read.patched.contains(&2));
                }
            };
            let refuses = refusing(code, "ENVELOPE", 11);
            let (provider, _) = provider(capabilities, &folder, refuses).await;
            let from = format!("v1000;n9;g2{modseq};r");
            let first = pass(&provider, Some(&from)).await;
            let error = first.error.as_ref().expect("a failed pass");
            assert_eq!(error.class(), FailureClass::Retryable, "{error}");
            let above = if capabilities == QRESYNC { 137 } else { 17 };
            let others: Vec<u32> = (above..=136).collect();
            assert_eq!(
                first.changed,
                [&[9, 10], &others[..]].concat(),
                "{code} {from}"
            );
            told(&first);
            let stopped = format!("v1000;n11;g2{modseq}");
            assert_eq!(first.cursor.as_ref(), Some(&stopped));

            // It is refused still: nothing it holds back comes, and the flags do.
            let second = pass(&provider, Some(&stopped)).await;
            assert!(second.error.is_some());
            assert!(second.changed.iter().all(|&uid| uid > 16), "{code} {from}");
            told(&second);
            assert_eq!(second.cursor.as_ref(), Some(&stopped));

            let (provider, _) = super::provider(capabilities, &folder, |_, _| None).await;
            let last = pass(&provider, Some(&stopped)).await;
            assert!(last.error.is_none(), "{:?}", last.error);
            assert_eq!(last.changed, (11..=136).collect::<Vec<_>>());
            told(&last);
            assert_eq!(last.cursor.as_deref(), Some("v1000;n137;g2;m7;r"));
        }
    }
}

/// A backfill reads the newest first, so there it is the older mail that waits.
#[tokio::test]
async fn a_backfill_keeps_what_is_above_a_message_refused_for_now() {
    for capabilities in [QRESYNC, WITHOUT[1]] {
        let (one, _) = provider(
            capabilities,
            &Folder::of(16),
            refusing("INUSE", "ENVELOPE", 11),
        )
        .await;
        let read = pass(&one, None).await;
        assert!(read.error.is_some());
        assert_eq!(read.changed, (12..=16).collect::<Vec<_>>());
        assert_eq!(read.cursor.as_deref(), Some("v1000;n17;g2;m7;b12"));

        let (one, _) = provider(capabilities, &Folder::of(16), |_, _| None).await;
        let read = pass(&one, read.cursor.as_deref()).await;
        assert!(read.error.is_none(), "{:?}", read.error);
        assert_eq!(read.changed, (1..=11).collect::<Vec<_>>());
    }
}

/// The flags of a stored message are asked for before the new mail. The new mail comes all the
/// same, the pass fails, and nothing calls the flags read.
#[tokio::test]
async fn flags_refused_for_now_hold_back_no_new_mail() {
    let refuses = || refusing("UNAVAILABLE", "(UID FLAGS)", 3);
    let (one, _) = provider(WITHOUT[1], &Folder::of(16), refuses()).await;
    let read = pass(&one, Some("v1000;n9;g2;m6;r")).await;
    let error = read.error.expect("a failed pass");
    assert_eq!(error.class(), FailureClass::Retryable, "{error}");
    assert_eq!(read.changed, (9..=16).collect::<Vec<_>>());
    assert_eq!(read.patched, [1, 2, 4, 5, 6, 7, 8]);
    assert_eq!(read.cursor.as_deref(), Some("v1000;n17;g2;m6"));

    // The feed does not call them unreadable. Where nothing arrived the position is the one it was
    // given, and no end.
    for (from, checkpoints) in [("v1000;n9;g2;m6;r", 1), ("v1000;n17;g2;m6;r", 0)] {
        let (one, _) = provider(WITHOUT[1], &Folder::of(16), refuses()).await;
        let feed = one.folder_feed(&account());
        let (items, failure) = items(&feed, Some(&checkpoint(from)), SyncWindow::full()).await;
        let failed = matches!(failure, Some(PassFailure::Failed(_)));
        assert!(failed, "{items:?}");
        let mut reached = 0;
        for item in &items {
            match item {
                FeedItem::Changes(_, changes) => assert_eq!(changes.unreadable, []),
                FeedItem::Checkpoint(_) => reached += 1,
                end @ FeedItem::End(_) => panic!("{end:?}"),
            }
        }
        assert_eq!(reached, checkpoints, "{from}");
    }
}

/// Nor does an attachment flag hold back its message.
#[tokio::test]
async fn a_structure_refused_for_now_holds_back_nothing() {
    let mut folder = Folder::of(16);
    folder.multipart = true;
    for (capabilities, from) in [
        (WITHOUT[1], None),
        (QRESYNC, None),
        (QRESYNC, Some("v1000;n9;g2;m6;r")),
    ] {
        let refuses = refusing("UNAVAILABLE", "BODYSTRUCTURE", 11);
        let (one, _) = provider(capabilities, &folder, refuses).await;
        let read = pass(&one, from).await;
        assert!(read.error.is_none(), "{:?}", read.error);
        assert!(read.changed.contains(&11));
        assert_eq!(read.cursor.as_deref(), Some("v1000;n17;g2;m7;r"));
    }
}
