//! Gated live integration: the folder-list contract, asserted against **every** configured
//! IMAP server — Stalwart (IMAP4rev2) and Dovecot (IMAP4rev1).
//!
//! Dialect-independent on purpose. These are things a client must get right on any correct
//! server, so the file is organized by the contract rather than by vendor, and each test
//! loops over whichever harnesses are up (`docs/agent-guidance/imap-smtp.md` → "Which
//! server proves what"). What makes the loop worth its round trips is that servers differ
//! in **strictness**, not only in dialect: a server that volunteers data cannot show you
//! that you forgot to ask for it, so the strictest configured server is the one that fails.
//! Which server that is changes with a version bump, so no test hard-codes it.
//!
//! Assertions are seed-relative (`> 0`, `== 0`, "no such name") rather than absolute,
//! because the two harnesses share `docker/stalwart/seed/mail` but not the whole dataset.
//! Skips per server when its address variable is unset, so the offline
//! `cargo test --workspace` stays green.

#[path = "common/imap_live.rs"]
mod imap_live;

use engine_core::{ids::AccountId, mail::MailboxRole, sync::SyncWindow, time::CalendarDate};
use engine_provider::{ConnectObserver, ConnectStep, Credential, Provider};
use futures_util::StreamExt;
use imap_live::{SERVERS, connect, find, folders, no_verify_connector};
use provider_imap::{ImapAccount, ImapConfig};

#[tokio::test]
async fn the_account_has_exactly_one_folder_for_each_special_role() {
    for server in &SERVERS {
        let Some(provider) = connect(
            server,
            "the_account_has_exactly_one_folder_for_each_special_role",
        )
        .await
        else {
            continue;
        };
        let all = folders(&provider).await;
        let with_role =
            |role: &MailboxRole| all.iter().filter(|m| m.role.as_ref() == Some(role)).count();

        // Asserted by **role**, never by name: the two harnesses call these folders
        // different things ("Sent" vs "Sent Items"), which is exactly why a client sorts
        // and badges by role and `place.rs` resolves the sent-copy destination by role.
        // On a strict server the roles arrive only because the folder list asked for them;
        // on a lenient one they would arrive regardless — same assertion, and only one of
        // the two can catch the omission.
        for role in [
            MailboxRole::Inbox,
            MailboxRole::Sent,
            MailboxRole::Drafts,
            MailboxRole::Trash,
            MailboxRole::Junk,
        ] {
            let names: Vec<&str> = all.iter().map(|m| m.name.as_str()).collect();
            assert_eq!(
                with_role(&role),
                1,
                "{}: expected one {role:?} folder among {names:?}",
                server.label
            );
        }
    }
}

#[tokio::test]
async fn a_nested_folder_names_itself_and_points_at_its_parent() {
    for server in &SERVERS {
        let Some(provider) = connect(
            server,
            "a_nested_folder_names_itself_and_points_at_its_parent",
        )
        .await
        else {
            continue;
        };
        let all = folders(&provider).await;
        let by_name = |name: &str| {
            all.iter().find(|m| m.name == name).unwrap_or_else(|| {
                let names: Vec<&str> = all.iter().map(|m| m.name.as_str()).collect();
                panic!("{}: no folder named {name} among {names:?}", server.label)
            })
        };

        // The harnesses hold `Archive` -> `Nested` -> `Deeper`. What each server puts on the
        // wire for that is its own business: the delimiter is the server's to choose and rev1
        // and rev2 do not even agree on how a name is encoded. What must be the same on all
        // three is the shape the model ends up with.
        let archive = by_name("Archive");
        let nested = by_name("Nested");
        let deeper = by_name("Deeper");
        assert_eq!(
            nested.parent.as_ref(),
            Some(&archive.id),
            "{}",
            server.label
        );
        assert_eq!(deeper.parent.as_ref(), Some(&nested.id), "{}", server.label);

        // The id is the whole path, because that is what `SELECT` and `APPEND` take, and the
        // name is the folder's own, because a pane draws it underneath the parent the id
        // names. A folder called `Archive/Nested` on screen, indented under `Archive`, is the
        // failure these two assertions are here for.
        assert!(
            nested.id.as_str().ends_with(&nested.name),
            "{}: the id {} should end in the folder's own name",
            server.label,
            nested.id.as_str()
        );
        assert!(
            nested.id.as_str().len() > nested.name.len(),
            "{}: the id {} should carry the path the name no longer does",
            server.label,
            nested.id.as_str()
        );

        // And the folder it nests under is not itself nested: the chain has a top.
        assert_eq!(archive.parent, None, "{}", server.label);
    }
}

#[tokio::test]
async fn the_folder_list_carries_its_unread_counts() {
    for server in &SERVERS {
        let Some(provider) = connect(server, "the_folder_list_carries_its_unread_counts").await
        else {
            continue;
        };
        let all = folders(&provider).await;

        // Every listed mailbox is counted — absent would render as no badge, which is
        // indistinguishable from "nothing unread" and so must not happen silently.
        for mailbox in &all {
            assert!(
                mailbox.unread_count.is_some(),
                "{} left {} uncounted",
                server.label,
                mailbox.name
            );
        }
    }
}

#[tokio::test]
async fn the_folder_list_carries_the_servers_total_for_each_folder() {
    for server in &SERVERS {
        let Some(provider) = connect(
            server,
            "the_folder_list_carries_the_servers_total_for_each_folder",
        )
        .await
        else {
            continue;
        };
        let all = folders(&provider).await;

        // The total rides the same `STATUS` as the unread count, so it is asked for or it is
        // absent; and a folder cannot hold fewer messages than it holds unread ones.
        for mailbox in &all {
            let total = mailbox.total_count.unwrap_or_else(|| {
                panic!("{} left {} without a total", server.label, mailbox.name)
            });
            assert!(
                mailbox.unread_count.is_some_and(|unread| total >= unread),
                "{}: {} holds {total} but {:?} unread",
                server.label,
                mailbox.name,
                mailbox.unread_count
            );
        }

        // An independent count: every message one unbounded pass over INBOX streams, which
        // reads the folder by UID rather than through `STATUS`. At least, not equal: `MESSAGES`
        // also counts a message flagged `\Deleted` that is not expunged yet, which a pass may
        // skip.
        let inbox = all
            .iter()
            .find(|mailbox| mailbox.role == Some(MailboxRole::Inbox))
            .expect("an inbox");
        let streamed = u32::try_from(streamed(&provider, SyncWindow::full()).await).unwrap();
        assert!(
            streamed > 0,
            "{}: the seeded inbox streams mail",
            server.label
        );
        assert!(
            inbox.total_count.is_some_and(|total| total >= streamed),
            "{}: the inbox's total {:?} counts every message streaming it yields ({streamed})",
            server.label,
            inbox.total_count
        );
    }
}

#[tokio::test]
async fn no_mailbox_is_invented_from_a_completion_line() {
    for server in &SERVERS {
        let Some(provider) = connect(server, "no_mailbox_is_invented_from_a_completion_line").await
        else {
            continue;
        };
        let all = folders(&provider).await;

        // A tagged completion's detail begins with the command name, and on some servers
        // ends in a period — four items whose last is a bare `.` sitting where the mailbox
        // name goes. Read as data it becomes a folder the user can see, which then takes a
        // sync scope of its own.
        let names: Vec<&str> = all.iter().map(|m| m.name.as_str()).collect();
        assert!(
            !names.contains(&"."),
            "{} invented a mailbox: {names:?}",
            server.label
        );
        assert!(
            !names.iter().any(|name| name.is_empty()),
            "{} listed an empty name: {names:?}",
            server.label
        );
    }
}

#[tokio::test]
async fn a_mailbox_id_addresses_the_mailbox_it_names() {
    for server in &SERVERS {
        let Some(provider) = connect(server, "a_mailbox_id_addresses_the_mailbox_it_names").await
        else {
            continue;
        };
        let all = folders(&provider).await;

        // The id is the decoded **path** on either dialect, and the transport puts the wire
        // form back — so selecting by id must reach the mailbox the list named. A rev1
        // server whose id was left in modified UTF-7 would still pass a `SELECT`; one whose
        // decoded id was sent unencoded would not.
        //
        // The name is the folder's own, the last segment of that path, so the two are equal
        // exactly at the top level and the id carries the rest of the way down. The inbox is
        // the exception: its id is `INBOX` however the server spells its name.
        for mailbox in &all {
            if mailbox.role == Some(MailboxRole::Inbox) {
                assert_eq!(mailbox.id.as_str(), "INBOX", "{}", server.label);
                continue;
            }
            assert!(
                mailbox.id.as_str().ends_with(&mailbox.name),
                "{}: the id {} should address the folder it names, {}",
                server.label,
                mailbox.id.as_str(),
                mailbox.name
            );
            if mailbox.parent.is_none() {
                assert_eq!(
                    mailbox.id.as_str(),
                    mailbox.name,
                    "{}: a top-level folder's id is its name",
                    server.label
                );
            }
        }
    }
}

#[tokio::test]
async fn one_mailbox_has_one_identity_on_either_dialect() {
    for server in &SERVERS {
        let Some(provider) =
            connect(server, "one_mailbox_has_one_identity_on_either_dialect").await
        else {
            continue;
        };
        let all = folders(&provider).await;

        // Both harnesses carry this folder, and put entirely different bytes on the wire
        // for it: `&ANw-berweisungen` on rev1, the UTF-8 name itself on rev2. It reaching
        // the model identically on both is the whole claim of the identity model — and it
        // is what keeps a message key stable the day a server starts offering rev2.
        let mailbox = find(&all, "Überweisungen");
        assert_eq!(mailbox.id.as_str(), "Überweisungen", "{}", server.label);
        assert!(!mailbox.id.as_str().contains('&'), "{}", server.label);
    }
}

/// Every message one pass over INBOX streams, under `window`.
async fn streamed(provider: &imap_live::LiveProvider, window: SyncWindow) -> usize {
    let account = AccountId::try_from("live-contract").unwrap();
    let mut stream = provider.stream_email(&account, None, window.into(), 50, 20);
    let mut total = 0;
    while let Some(chunk) = stream.next().await {
        total += chunk.expect("a streamed chunk").changed.len();
    }
    total
}

#[tokio::test]
async fn a_window_that_covers_the_whole_folder_streams_every_message() {
    for server in &SERVERS {
        let Some(provider) = connect(
            server,
            "a_window_that_covers_the_whole_folder_streams_every_message",
        )
        .await
        else {
            continue;
        };
        // Unbounded, the pass walks the UID range itself; bounded, it fetches what `UID
        // SEARCH SINCE` matched. A window older than every seeded message matches them all,
        // which on IMAP4rev2 arrives as one `ESEARCH ALL a:b` range: a parser that kept the
        // two ends streamed two messages here, and every folder a window covered whole lost
        // the rest.
        let everything = streamed(&provider, SyncWindow::full()).await;
        let since_long_ago = streamed(
            &provider,
            SyncWindow::since(CalendarDate::new(2000, 1, 1).unwrap()),
        )
        .await;
        assert!(everything > 2, "{}: the seed holds several", server.label);
        assert_eq!(since_long_ago, everything, "{}", server.label);
    }
}

/// Keeps the features a session reported.
#[derive(Default)]
struct Features(std::sync::Mutex<Vec<String>>);

impl ConnectObserver for Features {
    fn step(&self, step: &ConnectStep<'_>) {
        if let ConnectStep::Negotiated { features, .. } = step {
            *self.0.lock().unwrap() = features.iter().map(|f| (*f).to_owned()).collect();
        }
    }
}

#[tokio::test]
async fn a_host_is_told_the_session_can_move_and_expunge_by_uid() {
    for server in &SERVERS {
        let Ok(addr) = std::env::var(server.addr_var) else {
            eprintln!("skipping: {} unset", server.addr_var);
            continue;
        };
        let seen = std::sync::Arc::new(Features::default());
        let credential = Credential::password(server.account, server.password);
        let config =
            ImapConfig::new(&addr, "localhost", credential).with_connect_observer(seen.clone());
        ImapAccount::connect(&config, no_verify_connector())
            .await
            .unwrap_or_else(|err| panic!("{}: {err}", server.label));

        let features = seen.0.lock().unwrap().clone();
        for wanted in ["MOVE", "UIDPLUS", "SPECIAL-USE"] {
            assert!(
                features.iter().any(|feature| feature == wanted),
                "{}: no {wanted} in {features:?}",
                server.label
            );
        }
    }
}
