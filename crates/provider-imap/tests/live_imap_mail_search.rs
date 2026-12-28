//! Gated live integration: a mailbox searched on the server (`ImapAccount::mail_search`), against
//! every configured IMAP server: the Stalwart harness and the two Dovecot services.
//!
//! Eight messages are imported into one new folder in UID order, with arrival dates **not** in UID
//! order, so that the newest-first order of an answer can only come from the server's `SORT`: the
//! first four arrive in January 2024 in UID order, the next four in June 2024 in the opposite
//! one. A second test flags messages from another connection between a search and the read of its
//! hits, and a third cuts the server's order into pages. `live_imap_mail_search_each.rs` asks for
//! many folders in one call.
//!
//! On Stalwart it runs as the scratch account `carol@`; the Dovecot harness has only Alice. Every
//! folder made here is deleted at the end. A search term is a marker no other marker contains, so
//! runs beside each other do not meet. Skips per server when its address variable is unset.

#![cfg(feature = "import")]
#![allow(clippy::field_reassign_with_default)]

#[path = "common/imap_live.rs"]
mod imap_live;
#[path = "common/search_live.rs"]
mod search_live;

use std::time::{Duration, Instant};

use engine_core::{
    error::FailureClass,
    ids::MailboxId,
    sync::SyncUpdate,
    time::{CalendarDate, UtcDateTime},
};
use engine_provider::{MailEdit, MailboxEdit, MailboxWrites, Provider};
use engine_search::{MailQuery, ScopedTerm, TextField};
use imap_live::{connect_account, connect_to};
use provider_imap::MailSearch;
use search_live::{SERVERS, account, import, nanos, terms};
use tokio_rustls::client::TlsStream;

type Search = MailSearch<TlsStream<tokio::net::TcpStream>>;

/// One message to import: its word, arrival, sender, extra subject text and whether it is flagged.
struct Mail {
    word: &'static str,
    arrived: (i32, u8, u8),
    from: &'static str,
    extra: &'static str,
    flagged: bool,
}

const MAILS: [Mail; 8] = [
    Mail {
        word: "alpha",
        arrived: (2024, 1, 1),
        from: "a1",
        extra: "reminder",
        flagged: false,
    },
    Mail {
        word: "beta",
        arrived: (2024, 1, 2),
        from: "b1",
        extra: "\u{dc}berweisung",
        flagged: true,
    },
    Mail {
        word: "gamma",
        arrived: (2024, 1, 3),
        from: "a1",
        extra: "",
        flagged: false,
    },
    Mail {
        word: "delta",
        arrived: (2024, 1, 4),
        from: "c1",
        extra: "remainder",
        flagged: false,
    },
    Mail {
        word: "epsilon",
        arrived: (2024, 6, 4),
        from: "b1",
        extra: "reminder",
        flagged: true,
    },
    Mail {
        word: "zeta",
        arrived: (2024, 6, 3),
        from: "c1",
        extra: "",
        flagged: false,
    },
    Mail {
        word: "eta",
        arrived: (2024, 6, 2),
        from: "a1",
        extra: "",
        flagged: false,
    },
    Mail {
        word: "theta",
        arrived: (2024, 6, 1),
        from: "b1",
        extra: "\u{dc}berweisung",
        flagged: false,
    },
];

fn arrival(mail: &Mail) -> UtcDateTime {
    let (y, m, d) = mail.arrived;
    UtcDateTime::new(y, m, d, 12, 0, 0).unwrap()
}

fn eml(marker: &str, mail: &Mail) -> Vec<u8> {
    format!(
        "From: {}@example.com\r\nTo: z@example.com\r\nSubject: {marker} {} {}\r\n\
         Message-ID: <{marker}-{}@example.com>\r\nDate: Mon, 01 Jan 2024 10:00:00 +0000\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nbody of {}\r\n",
        mail.from, mail.word, mail.extra, mail.word, mail.word
    )
    .into_bytes()
}

/// The words of the messages `uids` name, in the order given.
async fn words(
    search: &Search,
    folder: &MailboxId,
    validity: u32,
    uids: &[u32],
) -> Vec<&'static str> {
    let messages = search.messages(folder, validity, uids).await.unwrap();
    messages
        .iter()
        .map(|message| {
            let subject = format!("{} ", message.envelope.subject.clone().unwrap_or_default());
            MAILS
                .iter()
                .find(|mail| subject.contains(&format!(" {} ", mail.word)))
                .map_or("?", |mail| mail.word)
        })
        .collect()
}

/// The words `query` finds, newest arrival first, asked again for up to a minute while the
/// server's index catches up with the import (Stalwart indexes text in the background).
async fn found(
    search: &Search,
    folder: &MailboxId,
    query: &MailQuery,
    expected: &[&str],
) -> Vec<&'static str> {
    let started = Instant::now();
    loop {
        let result = search.search(folder, query).await.unwrap();
        let got = words(search, folder, result.validity, &result.uids).await;
        if got == expected || started.elapsed() > Duration::from_secs(60) {
            return got;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn text(term: &str) -> MailQuery {
    let mut query = MailQuery::default();
    query.text.unscoped = terms(&[term]);
    query
}

#[tokio::test]
async fn a_folder_is_searched_newest_arrival_first() {
    let test = "mail_search";
    let nanos = nanos();
    for server in &SERVERS {
        let Some(account_live) = connect_account(server, test).await else {
            continue;
        };
        let label = server.label;
        let search = account_live
            .mail_search()
            .unwrap_or_else(|| panic!("{label} offers a server search"));
        let importer = account_live.provider(MailboxId::try_from("INBOX").unwrap());
        let marker = format!("ms{nanos}");
        let folder: MailboxId = importer
            .edit_mailbox(
                &account(),
                &MailboxEdit::create(format!("MailSearch{nanos}"), None),
            )
            .await
            .unwrap_or_else(|err| panic!("create the folder on {label}: {err}"))
            .mailbox
            .expect("the create names its folder");
        for mail in &MAILS {
            import(
                &importer,
                &folder,
                eml(&marker, mail),
                arrival(mail),
                mail.flagged,
            )
            .await;
        }
        eprintln!("{label}: ran");

        // Order comes from SORT: the UIDs are not in arrival order.
        let everything = MailQuery::default();
        let all = found(
            &search,
            &folder,
            &everything,
            &[
                "epsilon", "zeta", "eta", "theta", "delta", "gamma", "beta", "alpha",
            ],
        )
        .await;
        assert_eq!(
            all,
            [
                "epsilon", "zeta", "eta", "theta", "delta", "gamma", "beta", "alpha"
            ],
            "{label}: newest arrival first"
        );
        let result = search.search(&folder, &everything).await.unwrap();
        eprintln!(
            "{label}: uids newest first {:?} validity {}",
            result.uids, result.validity
        );
        assert!(
            !result.uids.is_sorted() && !result.uids.is_sorted_by(|a, b| a >= b),
            "{label}: not UID order"
        );

        // A word, and a part of one: IMAP matches a substring where the server keeps to RFC 9051.
        let whole = found(&search, &folder, &text("reminder"), &["epsilon", "alpha"]).await;
        assert_eq!(whole, ["epsilon", "alpha"], "{label}: a whole word");
        let part = search.search(&folder, &text("remin")).await.unwrap();
        let part = words(&search, &folder, part.validity, &part.uids).await;
        if label == "stalwart" {
            // STALWART-19: text criteria match whole words only.
            assert!(part.is_empty(), "{label}: {part:?}");
        } else {
            assert_eq!(part, ["epsilon", "alpha"], "{label}: a part of a word");
        }

        // A non-ASCII word goes as a literal.
        let umlaut = found(
            &search,
            &folder,
            &text("\u{dc}berweisung"),
            &["theta", "beta"],
        )
        .await;
        assert_eq!(umlaut, ["theta", "beta"], "{label}: through a literal");
        let mut subject = MailQuery::default();
        subject.text.scoped.push(ScopedTerm {
            field: TextField::Subject,
            text: "gamma".into(),
        });
        assert_eq!(
            found(&search, &folder, &subject, &["gamma"]).await,
            ["gamma"],
            "{label}"
        );

        // Alternatives of one field.
        let mut from = MailQuery::default();
        from.from = terms(&["a1@example.com", "c1@example.com"]);
        let expected = ["zeta", "eta", "delta", "gamma", "alpha"];
        assert_eq!(
            found(&search, &folder, &from, &expected).await,
            expected,
            "{label}: from"
        );

        // A flag, a date bound, and the two together.
        let mut flagged = MailQuery::default();
        flagged.keyword = terms(&["$flagged"]);
        assert_eq!(
            found(&search, &folder, &flagged, &["epsilon", "beta"]).await,
            ["epsilon", "beta"],
            "{label}"
        );
        let mut june = MailQuery::default();
        june.after = Some(CalendarDate::new(2024, 6, 1).unwrap());
        june.before = Some(CalendarDate::new(2024, 6, 4).unwrap());
        assert_eq!(
            found(&search, &folder, &june, &["zeta", "eta", "theta"]).await,
            ["zeta", "eta", "theta"],
            "{label}: dates"
        );
        flagged.after = june.after;
        assert_eq!(
            found(&search, &folder, &flagged, &["epsilon"]).await,
            ["epsilon"],
            "{label}"
        );

        // A match for nothing is no UIDs, not an error.
        let none = search
            .search(&folder, &text("nosuchwordanywhere"))
            .await
            .unwrap();
        assert!(none.uids.is_empty(), "{label}");

        // What a server cannot state is refused, and nothing is sent for it.
        let mut attachment = MailQuery::default();
        attachment.has_attachment = Some(true);
        let err = search.search(&folder, &attachment).await.unwrap_err();
        assert_eq!(err.class(), FailureClass::InvalidState, "{label}");

        // A term holding a command is a term: the connection goes on afterwards.
        let hostile = search
            .search(&folder, &text("x\r\nA9 LOGOUT\r\n"))
            .await
            .unwrap();
        assert!(hostile.uids.is_empty(), "{label}");
        assert_eq!(
            search.search(&folder, &everything).await.unwrap().uids,
            result.uids,
            "{label}"
        );

        // Arrivals and messages, by the ids a sync gives.
        let arrivals = search
            .arrivals(&folder, result.validity, &result.uids)
            .await
            .unwrap();
        let by_word = words(&search, &folder, result.validity, &result.uids).await;
        assert_eq!(arrivals.len(), 8, "{label}");
        for (uid, at) in &arrivals {
            let index = result.uids.iter().position(|u| u == uid).unwrap();
            let mail = MAILS
                .iter()
                .find(|mail| mail.word == by_word[index])
                .unwrap();
            assert_eq!(*at, arrival(mail), "{label}: arrival of {}", mail.word);
        }
        let listed = search
            .messages(&folder, result.validity, &result.uids)
            .await
            .unwrap();
        let reader = connect_to(server, folder.as_str(), test).await.unwrap();
        let SyncUpdate::Snapshot { objects, .. } =
            reader.sync_email(&account(), None).await.unwrap().update
        else {
            panic!("a first pass is a snapshot");
        };
        assert_eq!(objects.len(), 8, "{label}");
        for message in &listed {
            let synced = objects
                .iter()
                .find(|synced| synced.id == message.id)
                .unwrap_or_else(|| panic!("{label}: {:?} is not among the synced ids", message.id));
            assert_eq!(synced.mailboxes, message.mailboxes, "{label}");
            assert_eq!(synced.keywords, message.keywords, "{label}");
            assert_eq!(synced.received_at, message.received_at, "{label}");
        }

        // A folder renumbered since the search is a fresh start, not a wrong answer.
        let err = search
            .arrivals(&folder, result.validity.wrapping_add(1), &result.uids)
            .await
            .unwrap_err();
        assert_eq!(err.class(), FailureClass::NeedsResync, "{label}");

        importer
            .edit_mailbox(&account(), &MailboxEdit::Delete { target: folder })
            .await
            .unwrap_or_else(|err| panic!("delete the folder on {label}: {err}"));
    }
}

/// Dovecot answers the read of the hits with a flag row for every message another session flagged
/// since, one the read did not name included. Stalwart sends none.
#[tokio::test]
async fn a_flag_changed_elsewhere_adds_no_row_to_the_hits() {
    let test = "mail_search_flagged_elsewhere";
    let nanos = nanos();
    for server in &SERVERS {
        let Some(account_live) = connect_account(server, test).await else {
            continue;
        };
        let label = server.label;
        let search = account_live.mail_search().unwrap();
        let importer = account_live.provider(MailboxId::try_from("INBOX").unwrap());
        let folder: MailboxId = importer
            .edit_mailbox(
                &account(),
                &MailboxEdit::create(format!("MailSearchFlagged{nanos}"), None),
            )
            .await
            .unwrap_or_else(|err| panic!("create the folder on {label}: {err}"))
            .mailbox
            .expect("the create names its folder");
        let marker = format!("mf{nanos}");
        for mail in &MAILS[..3] {
            let raw = eml(&marker, mail);
            import(&importer, &folder, raw, arrival(mail), false).await;
        }
        let other = connect_to(server, folder.as_str(), test).await.unwrap();

        // The search leaves the folder open on the connection the read then runs on.
        let hits = search.search(&folder, &MailQuery::default()).await.unwrap();
        let all = search
            .messages(&folder, hits.validity, &hits.uids)
            .await
            .unwrap();
        assert_eq!(all.len(), 3, "{label}");
        // One the read below asks for, and one it does not.
        for message in &all[..2] {
            let edit = MailEdit::set_flagged(message.id.key().clone(), true);
            other.edit_mail(&account(), &edit).await.unwrap();
        }
        let read = search
            .messages(&folder, hits.validity, &hits.uids[..1])
            .await
            .unwrap();

        importer
            .edit_mailbox(&account(), &MailboxEdit::Delete { target: folder })
            .await
            .unwrap_or_else(|err| panic!("delete the folder on {label}: {err}"));
        let ids: Vec<_> = read.iter().map(|message| &message.id).collect();
        assert_eq!(ids, [&all[0].id], "{label}: only the message asked for");
        assert!(read[0].envelope.subject.is_some(), "{label}");
        eprintln!("{label}: ran");
    }
}

/// A page is a slice of the order the server sorts the folder in, asked for again for each page.
/// Which of two that arrived in one second comes first is the server's to say, the same each time.
#[tokio::test]
async fn the_servers_order_cut_into_pages_lists_every_message_once() {
    let test = "mail_search_pages";
    let nanos = nanos();
    for server in &SERVERS {
        let Some(account_live) = connect_account(server, test).await else {
            continue;
        };
        let label = server.label;
        let search = account_live.mail_search().unwrap();
        let importer = account_live.provider(MailboxId::try_from("INBOX").unwrap());
        let create = MailboxEdit::create(format!("MailSearchPages{nanos}"), None);
        let created = importer.edit_mailbox(&account(), &create).await;
        let folder = created
            .unwrap_or_else(|err| panic!("create the folder on {label}: {err}"))
            .mailbox
            .expect("the create names its folder");
        // UIDs 1 to 12: 5 to 10 of one second, the two before them the oldest.
        for n in 1..=12_u8 {
            let day = match n {
                3 | 4 => 1,
                5..=10 => 2,
                _ => 2 + n,
            };
            let raw = eml(&format!("mp{nanos}n{n:02}"), &MAILS[0]);
            let at = UtcDateTime::new(2024, 3, day, 12, 0, 0).unwrap();
            import(&importer, &folder, raw, at, false).await;
        }

        let everything = MailQuery::default();
        let whole = search.search(&folder, &everything).await.unwrap();
        eprintln!("{label}: ran, newest first {:?}", whole.uids);
        let mut runs = whole.uids.clone();
        runs[4..10].sort_unstable();
        runs[10..].sort_unstable();
        assert_eq!(runs, [12, 11, 2, 1, 5, 6, 7, 8, 9, 10, 3, 4], "{label}");
        let all = search.messages(&folder, whole.validity, &whole.uids).await;
        let all: Vec<_> = all.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(all.len(), 12, "{label}");

        for limit in [1, 3, 5] {
            let mut joined = Vec::new();
            for n in 0..12_usize.div_ceil(limit) {
                let found = search.search(&folder, &everything).await.unwrap();
                let page = found.uids.chunks(limit).nth(n).expect("a page");
                let read = search.messages(&folder, found.validity, page).await;
                joined.extend(read.unwrap().into_iter().map(|message| message.id));
            }
            assert_eq!(joined, all, "{label}: pages of {limit}");
        }

        importer
            .edit_mailbox(&account(), &MailboxEdit::Delete { target: folder })
            .await
            .unwrap_or_else(|err| panic!("delete the folder on {label}: {err}"));
    }
}
