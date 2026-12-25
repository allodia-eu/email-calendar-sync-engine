//! One scope of every shape an adapter constructs, each with a cursor in a form that adapter
//! writes. Ids and tokens are made up.

use engine_core::{
    ids::{AccountId, AddressBookId, CalendarId, DavCollectionId, MailboxId},
    sync::{JmapDataType, MailboxWindows, StampedCursor, SyncScope, SyncState, SyncWindow},
};

fn account(id: &str) -> AccountId {
    AccountId::try_from(id).expect("account id")
}

pub(crate) fn mailbox(id: &str) -> MailboxId {
    MailboxId::try_from(id).expect("mailbox id")
}

fn calendar(id: &str) -> CalendarId {
    CalendarId::try_from(id).expect("calendar id")
}

fn address_book(id: &str) -> AddressBookId {
    AddressBookId::try_from(id).expect("address book id")
}

pub(crate) fn since(date: &str) -> SyncWindow {
    SyncWindow::since(date.parse().expect("date"))
}

/// Mail on JMAP, IMAP, Graph and Gmail. Email cursors are stored as the sync layer stores them:
/// bare over the whole history, and stamped with the depth they cover otherwise.
fn mail_scopes() -> Vec<(SyncScope, SyncState)> {
    let jmap = |id: &str, data_type| SyncScope::JmapType {
        account: account(id),
        data_type,
    };
    let imap = |id: &str| SyncScope::ImapMailbox {
        account: account("imap"),
        mailbox: mailbox(id),
    };
    let gmail = |id: &str| SyncScope::GmailMessages {
        account: account(id),
    };
    let graph = |id: &str| SyncScope::GraphFolder {
        account: account("graph"),
        folder: mailbox(id),
    };
    let folder = "AAMkAGI2TGuLAAA=";
    let covered = MailboxWindows::new(since("2026-04-01"))
        .deepen(mailbox("Sent\\Old"), since("2020-01-01"))
        .deepen(mailbox("Archive"), SyncWindow::full());
    vec![
        (
            jmap("jmap", JmapDataType::Mailbox),
            SyncState::new("sabcdq"),
        ),
        (jmap("jmap", JmapDataType::Email), SyncState::new("sabcdr")),
        (
            jmap("jmap-window", JmapDataType::Email),
            StampedCursor::new(SyncState::new("sabcds"), covered.clone()).to_state(),
        ),
        (
            jmap("jmap-widening", JmapDataType::Email),
            StampedCursor::new(SyncState::new("sabcdt"), covered)
                .widening_to(
                    MailboxWindows::new(since("2025-04-01"))
                        .deepen(mailbox("Archive"), SyncWindow::full())
                        .deepen(mailbox("Sent\\Old"), since("2020-01-01")),
                )
                .band_begun()
                .to_state(),
        ),
        // A widening's place beside the state: the last ids read, then the state.
        (
            jmap("jmap-band", JmapDataType::Email),
            StampedCursor::new(
                SyncState::new("band:eaaaaab eaaaaac\nsabcdy"),
                MailboxWindows::new(since("2026-04-01")),
            )
            .widening_to(MailboxWindows::new(since("2025-04-01")))
            .band_begun()
            .to_state(),
        ),
        (
            SyncScope::ImapMailboxList {
                account: account("imap"),
            },
            SyncState::new("imap-folders"),
        ),
        (
            imap("INBOX"),
            SyncState::new("v1782900000;n4392;g1;m715194045007;r"),
        ),
        // A first sync that has not reached the bottom, in a folder whose name JSON escapes.
        (
            imap("Projets/Été \"2026\"\\Überblick"),
            SyncState::new("v1782900001;n900;g1;b450"),
        ),
        // The same where the folder had a cursor of an older sync, with a mod-sequence and
        // without.
        (
            imap("Restarted"),
            SyncState::new("v1782900002;n900;g1;m715194045007;x;b450"),
        ),
        (
            imap("Restarted/No modseq"),
            SyncState::new("v1782900003;n900;g1;x;b450"),
        ),
        // A widening that has read down to 120.
        (
            imap("Widening"),
            StampedCursor::new(
                SyncState::new("v1782900004;n4392;g1;m715194045007;r;w120"),
                MailboxWindows::new(since("2026-04-01")),
            )
            .widening_to(MailboxWindows::new(since("2025-04-01")))
            .band_begun()
            .to_state(),
        ),
        // The same forms as version 2 writes them, whose `;r` says that the folder was counted.
        (
            imap("Counted"),
            SyncState::new("v1782900005;n4392;g2;m715194045007;r"),
        ),
        (
            imap("Counted/Descending"),
            SyncState::new("v1782900006;n900;g2;m715194045007;b450"),
        ),
        (
            imap("Counted/Widening"),
            SyncState::new("v1782900009;n4392;g2;m715194045007;r;w120"),
        ),
        (
            imap("Counted/Restarted"),
            SyncState::new("v1782900010;n900;g2;m715194045007;x;b450"),
        ),
        (
            imap("Counted/No modseq"),
            SyncState::new("v1782900011;n900;g2;r"),
        ),
        // A pass that could not count the folder, and one that may have missed a message as well.
        (
            imap("Uncounted"),
            SyncState::new("v1782900007;n4392;g2;m715194045007"),
        ),
        (
            imap("Uncounted/Missed"),
            SyncState::new("v1782900008;n4392;g2;m715194045007;x"),
        ),
        (
            SyncScope::GraphFolderList {
                account: account("graph"),
            },
            SyncState::new("graph-folders"),
        ),
        (
            SyncScope::GraphFolder {
                account: account("graph"),
                folder: mailbox(folder),
            },
            SyncState::new(format!(
                "https://graph.microsoft.com/v1.0/me/mailFolders('{folder}')/messages/delta\
                 ?$deltatoken=bWFpbA"
            )),
        ),
        // Listed for identities alone.
        (
            graph("AAMkAGI2TGuLIDE="),
            SyncState::new(
                "identity https://graph.microsoft.com/v1.0/me/mailFolders('AAMkAGI2TGuLIDE=')\
                 /messages/delta?$deltatoken=aWRz",
            ),
        ),
        // A listing that ended without a delta link.
        (graph("AAMkAGI2TGuLPEN="), SyncState::new("graph-pending")),
        (
            SyncScope::GmailLabelList {
                account: account("gmail"),
            },
            SyncState::new("gmail-labels"),
        ),
        (
            SyncScope::GmailMessages {
                account: account("gmail"),
            },
            SyncState::new("987654"),
        ),
        (
            SyncScope::GmailMessages {
                account: account("gmail-backfill"),
            },
            SyncState::new("backfill;h=987654;l=INBOX;p=09876543210987654321"),
        ),
        (gmail("gmail-listed"), SyncState::new("reconcile;h=987654")),
        // Restarted after the server no longer knew an older historyId.
        (
            gmail("gmail-restarted"),
            SyncState::new("backfill;h=987654;lost;p="),
        ),
        (
            gmail("gmail-restarted-label"),
            SyncState::new("backfill;h=987654;lost;l=INBOX;p=09876543210987654321"),
        ),
        (
            gmail("gmail-restarted-listed"),
            SyncState::new("reconcile;h=987654;lost"),
        ),
        (
            SyncScope::GmailMessages {
                account: account("gmail-over-imap"),
            },
            SyncState::new("imap;a=1.4392.715194.4100;s=2.12.715001.3;t=-"),
        ),
    ]
}

/// Calendars on JMAP, CalDAV, Graph and Google.
fn calendar_scopes() -> Vec<(SyncScope, SyncState)> {
    let jmap = |data_type| SyncScope::JmapType {
        account: account("jmap"),
        data_type,
    };
    let collection = |href: &str| SyncScope::DavCollection {
        account: account("dav"),
        collection: DavCollectionId::try_from(href).expect("collection id"),
    };
    let graph = "AAMkAGI2TGuLCAL=";
    vec![
        (jmap(JmapDataType::Calendar), SyncState::new("sabcdu")),
        (jmap(JmapDataType::CalendarEvent), SyncState::new("sabcdv")),
        (
            SyncScope::DavCollectionList {
                account: account("dav"),
            },
            SyncState::new("caldav-calendar-list"),
        ),
        (
            collection("/dav/cal/alice@test.local/default/"),
            SyncState::new("dav1:urn:stalwart:davsync:16"),
        ),
        // A server without sync-tokens, and a path that keeps its percent-encoding.
        (
            collection("/remote.php/dav/calendars/alice/%C3%A9quipe%20A/"),
            SyncState::new("dav1:ctag:\"3145\""),
        ),
        (
            SyncScope::GraphCalendarList {
                account: account("graph"),
            },
            SyncState::new("graph-calendars"),
        ),
        (
            SyncScope::GraphCalendar {
                account: account("graph"),
                calendar: calendar(graph),
            },
            SyncState::new(format!(
                "utc-series https://graph.microsoft.com/v1.0/me/calendars/{graph}/calendarView/\
                 delta?$deltatoken=Y2Fs"
            )),
        ),
        (
            SyncScope::GoogleCalendarList {
                account: account("google"),
            },
            SyncState::new("google-calendars"),
        ),
        (
            SyncScope::GoogleCalendar {
                account: account("google"),
                calendar: calendar("team@example.com"),
            },
            SyncState::new("v1;CPDAlvWDx70CEPDAlvWDx70CGAU="),
        ),
    ]
}

/// Contacts on JMAP, CardDAV, Graph and Google.
fn contact_scopes() -> Vec<(SyncScope, SyncState)> {
    let jmap = |data_type| SyncScope::JmapType {
        account: account("jmap"),
        data_type,
    };
    let graph = |id: &str| SyncScope::GraphContacts {
        account: account("graph"),
        address_book: address_book(id),
    };
    let link = |path: &str| {
        SyncState::new(format!(
            "https://graph.microsoft.com/v1.0/{path}/delta?$deltatoken=Y29u"
        ))
    };
    let google = || account("google");
    vec![
        (jmap(JmapDataType::AddressBook), SyncState::new("sabcdw")),
        (jmap(JmapDataType::ContactCard), SyncState::new("sabcdx")),
        (
            SyncScope::CardDavAddressBookList {
                account: account("dav"),
            },
            SyncState::new("carddav-address-book-list"),
        ),
        (
            SyncScope::CardDavAddressBook {
                account: account("dav"),
                address_book: address_book("/dav/card/alice@test.local/default/"),
            },
            SyncState::new("dav1:urn:stalwart:davsync:17"),
        ),
        (
            SyncScope::GraphContactFolderList {
                account: account("graph"),
            },
            SyncState::new("graph-contact-folders"),
        ),
        (graph("graph-personal-root"), link("me/contacts")),
        (
            graph("AAMkAGI2TGuLCON="),
            link("me/contactFolders/AAMkAGI2TGuLCON=/contacts"),
        ),
        (
            SyncScope::GraphOrgContacts {
                account: account("graph"),
            },
            link("contacts"),
        ),
        (
            SyncScope::GraphDirectoryUsers {
                account: account("graph"),
            },
            link("users"),
        ),
        (
            SyncScope::GoogleContactSourceList { account: google() },
            SyncState::new("google-contact-sources"),
        ),
        (
            SyncScope::GoogleContacts { account: google() },
            SyncState::new("EKDAlvWDx70C"),
        ),
        (
            SyncScope::GoogleOtherContacts { account: google() },
            SyncState::new("EKDAlvWDx70D"),
        ),
        (
            SyncScope::GoogleDirectoryPeople { account: google() },
            SyncState::new("EKDAlvWDx70E"),
        ),
        (
            SyncScope::GoogleContactGroups { account: google() },
            SyncState::new("google-groups-snapshot"),
        ),
    ]
}

pub(crate) fn scopes() -> Vec<(SyncScope, SyncState)> {
    let mut all = mail_scopes();
    all.extend(calendar_scopes());
    all.extend(contact_scopes());
    all
}
