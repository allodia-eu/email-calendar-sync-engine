//! The scopes and cursors a host has stored are the ones a bridged feed offers and continues.

use super::*;

/// The scope keys and cursors an earlier engine stored, one row for every shape of scope an adapter
/// constructs (`store-sqlite/tests/fixtures/README.md`).
fn stored() -> Vec<(String, SyncState)> {
    include_str!("../../store-sqlite/tests/fixtures/stored_scopes.jsonl")
        .lines()
        .map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let text = |field: &str| row[field].as_str().unwrap().to_owned();
            (text("scope_key"), SyncState::new(text("cursor")))
        })
        .collect()
}

fn bytes(scope: &FeedScope) -> String {
    serde_json::to_string(scope.scope()).unwrap()
}

/// The feed version stays beside the scope: one byte more in the stored key and the account is
/// fetched again from the start. Calendar, contact and DAV scopes are read by the same types,
/// though no feed offers them.
#[test]
fn every_stored_scope_and_cursor_comes_back_from_the_feed_types_unchanged() {
    let rows = stored();
    assert_ne!(rows.len(), 0);
    for (stored_key, cursor) in rows {
        let scope = FeedScope::new(serde_json::from_str(&stored_key).unwrap(), RAW_STATE_FEED);
        let checkpoint = Checkpoint::new(scope, cursor.clone());
        assert_eq!(bytes(checkpoint.scope()), stored_key);
        assert_eq!(checkpoint.state().as_str(), cursor.as_str());
        assert_eq!(checkpoint.scope().version(), RAW_STATE_FEED);
    }
}

/// A bridged adapter offers the scope its mail was stored under, and is handed its own cursor: the
/// stored one without the depth the sync layer stamps on it.
#[tokio::test]
async fn a_bridged_feed_continues_every_stored_mail_scope() {
    let mut continued = std::collections::BTreeSet::new();
    for (stored_key, cursor) in stored() {
        let sync_scope: SyncScope = serde_json::from_str(&stored_key).unwrap();
        let holds_mail = matches!(
            &sync_scope,
            SyncScope::ImapMailbox { .. }
                | SyncScope::GraphFolder { .. }
                | SyncScope::GmailMessages { .. }
                | SyncScope::JmapType {
                    data_type: JmapDataType::Email,
                    ..
                }
        );
        if !holds_mail {
            continue;
        }
        let own = StampedCursor::parse(cursor).cursor().clone();
        let mut scripted = Scripted::streaming(one_page_delta());
        scripted.scope = sync_scope;
        let account = scripted.scope.account().clone();
        let bridged = Bridged::new(scripted, account);
        let feed = bridged.mail_feed().unwrap();
        let [offered] = &feed.scopes()[..] else {
            panic!("one scope each");
        };
        assert_eq!(bytes(offered), stored_key);
        let from = Checkpoint::new(offered.clone(), own.clone());
        let pass = read(feed, offered, Some(&from)).await;
        assert!(matches!(pass, Ok(Collected::Unfinished(_))), "{pass:?}");
        assert_eq!(*bridged.provider.given.lock().unwrap(), [Some(own)]);
        continued.insert(stored_key.split('"').nth(1).unwrap().to_owned());
    }
    let shapes = ["GmailMessages", "GraphFolder", "ImapMailbox", "JmapType"];
    assert!(continued.iter().eq(shapes), "{continued:?}");
}
