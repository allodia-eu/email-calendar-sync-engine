//! Gated live integration: forty folders searched in one pipelined call
//! (`MailSearch::search_each`) answer as forty one-folder searches do, and the call says how long
//! each took. See `live_imap_mail_search.rs` for the single-folder suite and the servers.
//!
//! The folders are made under one parent, which is deleted at the end. Skips per server when its
//! address variable is unset.

#![cfg(feature = "import")]
#![allow(clippy::field_reassign_with_default)]

#[path = "common/imap_live.rs"]
mod imap_live;
#[path = "common/search_live.rs"]
mod search_live;

use std::time::{Duration, Instant};

use engine_core::{ids::MailboxId, time::UtcDateTime};
use engine_provider::{MailboxEdit, MailboxWrites};
use engine_search::MailQuery;
use imap_live::connect_account;
use search_live::{SERVERS, account, import, nanos, terms};

#[tokio::test]
async fn forty_folders_in_one_call_answer_as_forty_searches_do() {
    let test = "mail_search_each";
    let nanos = nanos();
    for server in &SERVERS {
        let Some(account_live) = connect_account(server, test).await else {
            continue;
        };
        let label = server.label;
        let search = account_live.mail_search().unwrap();
        let importer = account_live.provider(MailboxId::try_from("INBOX").unwrap());
        let marker = format!("each{nanos}");
        let parent: MailboxId = importer
            .edit_mailbox(
                &account(),
                &MailboxEdit::create(format!("MailSearchEach{nanos}"), None),
            )
            .await
            .unwrap_or_else(|err| panic!("create the parent on {label}: {err}"))
            .mailbox
            .unwrap();
        let mut folders = Vec::new();
        for n in 0..40_u8 {
            let folder = importer
                .edit_mailbox(
                    &account(),
                    &MailboxEdit::create(format!("f{n}"), Some(parent.clone())),
                )
                .await
                .unwrap_or_else(|err| panic!("create folder {n} on {label}: {err}"))
                .mailbox
                .unwrap();
            // Every folder holds one message; the odd ones are flagged.
            let raw = format!(
                "From: a1@example.com\r\nTo: z@example.com\r\nSubject: {marker} n{n}\r\n\
                 Message-ID: <{marker}-{n}@example.com>\r\nDate: Mon, 01 Jan 2024 10:00:00 +0000\r\n\r\nbody\r\n"
            );
            let at = UtcDateTime::new(2024, 3, 1, 12, 0, n).unwrap();
            import(&importer, &folder, raw.into_bytes(), at, n % 2 == 1).await;
            folders.push(folder);
        }
        let gone =
            MailboxId::try_from(format!("{}/gone{nanos}", parent.as_str()).as_str()).unwrap();
        let mut asked = folders.clone();
        asked.insert(7, gone.clone());

        let mut query = MailQuery::default();
        query.text.unscoped = terms(&[&marker]);
        query.keyword = terms(&["$flagged"]);
        // Wait for the index (Stalwart's runs behind the import): flagged folders answer one UID.
        let started = Instant::now();
        loop {
            let each = search.search_each(&folders, &query).await.unwrap();
            let right = each
                .iter()
                .enumerate()
                .all(|(n, (_, found))| found.as_ref().is_ok_and(|found| found.uids.len() == n % 2));
            if right || started.elapsed() > Duration::from_secs(90) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        let started = Instant::now();
        let each = search.search_each(&asked, &query).await.unwrap();
        let pipelined = started.elapsed();

        let started = Instant::now();
        let mut one_by_one = Vec::new();
        for folder in &asked {
            one_by_one.push(search.search(folder, &query).await);
        }
        let sequential_one_call_each = started.elapsed();
        eprintln!(
            "{label}: 41 folders pipelined {pipelined:?}; one search_each call per folder {sequential_one_call_each:?}"
        );

        assert_eq!(each.len(), 41, "{label}");
        for ((folder, found), single) in each.iter().zip(&one_by_one) {
            if *folder == gone {
                assert!(
                    found.is_err() && single.is_err(),
                    "{label}: a missing folder is its own entry"
                );
                continue;
            }
            let (found, single) = (found.as_ref().unwrap(), single.as_ref().unwrap());
            assert_eq!(found.validity, single.validity, "{label}: {folder:?}");
            assert_eq!(found.uids, single.uids, "{label}: {folder:?}");
        }
        let hits = each
            .iter()
            .filter(|(_, found)| found.as_ref().is_ok_and(|f| !f.uids.is_empty()))
            .count();
        assert_eq!(hits, 20, "{label}: the flagged folders");
        assert!(
            each.iter().map(|(folder, _)| folder).eq(asked.iter()),
            "{label}: in the order asked"
        );

        importer
            .edit_mailbox(&account(), &MailboxEdit::Delete { target: parent })
            .await
            .unwrap_or_else(|err| panic!("delete the folders on {label}: {err}"));
    }
}
