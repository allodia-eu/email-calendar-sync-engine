//! A folder's list sorted or narrowed by the person reading it: `list_mail_ordered` and
//! `count_mail`.

use engine_core::{
    ids::{AccountId, MailboxId, ProviderKey},
    mail::{Importance, MailFlags},
    search_index::{AddressField, MailAddressRow, MailRow, MembershipKind, MembershipRow},
    sync::{SyncState, SyncUpdate},
};

use super::{
    super::{TestObject, acct, email_scope, lease_request, pk},
    mail::row,
};
use crate::{
    apply::{ApplyBatch, DerivedWrite},
    lease::ManualClock,
    list_order::{MailFilter, MailListScope, MailOrder, MailSortKey, SortDirection},
    read::{MailSelector, StoreRead},
    store::Store,
};

/// One message to store, its mailboxes, and its `To` addresses.
struct Seeded {
    row: MailRow,
    mailboxes: &'static [&'static str],
    to: &'static [&'static str],
}

fn seeded(key: &str, date: &str, mailboxes: &'static [&'static str]) -> Seeded {
    Seeded {
        row: row(key, Some(date), None),
        mailboxes,
        to: &[],
    }
}

async fn apply<S: Store + StoreRead>(store: &S, account: &AccountId, mail: Vec<Seeded>) {
    let scope = email_scope(account);
    let mut derived = DerivedWrite::empty();
    for seeded in &mail {
        for mailbox in seeded.mailboxes {
            derived.memberships.push(MembershipRow {
                key: seeded.row.key.clone(),
                kind: MembershipKind::Mailbox,
                value: (*mailbox).to_owned(),
            });
        }
        for addr in seeded.to {
            derived.addresses.push(MailAddressRow {
                key: seeded.row.key.clone(),
                field: AddressField::To,
                addr: (*addr).to_owned(),
                name: None,
            });
        }
    }
    let update = SyncUpdate::delta(
        mail.iter()
            .map(|seeded| TestObject::new(seeded.row.key.as_str(), "body"))
            .collect(),
        vec![],
    );
    derived.messages = mail.into_iter().map(|seeded| seeded.row).collect();
    let claim = store
        .claim_sync_scope(account.clone(), &scope, lease_request("worker", 300))
        .await
        .unwrap();
    store
        .apply_sync_update(
            &claim.lease,
            ApplyBatch::new(&update, &derived, &[], &SyncState::new("o-1")),
        )
        .await
        .unwrap();
    store.release_sync_scope(claim.lease).await.unwrap();
}

fn order(key: MailSortKey, direction: SortDirection) -> MailOrder {
    MailOrder { key, direction }
}

fn names(keys: &[&str]) -> Vec<ProviderKey> {
    keys.iter().map(|key| pk(key)).collect()
}

/// The inbox of `acct-ordered-a` (and an archive beside it) with one value of every key set.
async fn seed_inbox<S: Store + StoreRead>(store: &S, a: &AccountId) {
    let mut zoe = seeded("zoe", "2026-01-05T09:00:00Z", &["inbox"]);
    zoe.row.from_name = Some("Zoë".to_owned());
    zoe.row.subject = Some("Re: budget".to_owned());
    zoe.row.size_octets = Some(500);
    zoe.row.flags = MailFlags::from_bits(1);
    let mut emile = seeded("emile", "2020-03-01T09:00:00Z", &["inbox", "work"]);
    emile.row.from_name = Some("Émile".to_owned());
    emile.row.subject = Some("Agenda".to_owned());
    emile.row.size_octets = Some(9_000);
    emile.row.importance = Importance::High;
    emile.row.has_attachment = true;
    emile.row.flags = MailFlags::from_bits(2);
    emile.to = &["me@example.com"];
    let mut addr_only = seeded("addr-only", "2026-02-01T09:00:00Z", &["inbox"]);
    addr_only.row.from_addr = Some("bob@example.com".to_owned());
    addr_only.row.subject = Some("Fwd: Crates".to_owned());
    addr_only.row.importance = Importance::Low;
    addr_only.to = &["someone@example.com"];
    let nobody = seeded("nobody", "2025-06-01T09:00:00Z", &["inbox"]);
    let mut archived = seeded("archived", "2026-03-01T09:00:00Z", &["archive"]);
    archived.row.from_name = Some("Aaron".to_owned());
    apply(store, a, vec![zoe, emile, addr_only, nobody, archived]).await;
}

/// The whole folder is ranked before the cap, so the window is the top of the order whatever the
/// messages' dates; a value a message lacks ranks it last in either direction; the default order
/// is `list_mail`'s.
pub(in crate::contract) async fn a_sorted_listing_ranks_the_whole_folder<S: Store + StoreRead>(
    store: &S,
    _clock: &ManualClock,
) {
    let a = acct("acct-ordered-a");
    seed_inbox(store, &a).await;
    let inbox = [(a.clone(), MailboxId::try_from("inbox").unwrap())];
    let read = |order: MailOrder, limit: usize| {
        let inbox = inbox.clone();
        async move {
            let rows = store
                .list_mail_ordered(MailListScope::FiledIn(&inbox), None, order, limit)
                .await
                .unwrap();
            super::mail::keys(&rows)
        }
    };
    let asc = SortDirection::Ascending;
    let desc = SortDirection::Descending;

    assert_eq!(
        read(order(MailSortKey::Sender, asc), 2).await,
        names(&["addr-only", "emile"]),
        "the oldest message ranks in the window; an accent does not sort after Z"
    );
    assert_eq!(
        read(order(MailSortKey::Sender, desc), usize::MAX).await,
        names(&["zoe", "emile", "addr-only", "nobody"])
    );
    assert_eq!(
        read(order(MailSortKey::Subject, asc), usize::MAX).await,
        names(&["emile", "zoe", "addr-only", "nobody"]),
        "reply and forward prefixes are not the subject"
    );
    assert_eq!(
        read(order(MailSortKey::Size, desc), usize::MAX).await,
        names(&["emile", "zoe", "addr-only", "nobody"]),
        "an unknown size is last, then newest first"
    );
    assert_eq!(
        read(order(MailSortKey::Size, asc), usize::MAX).await,
        names(&["zoe", "emile", "addr-only", "nobody"])
    );
    assert_eq!(
        read(order(MailSortKey::Importance, desc), usize::MAX).await,
        names(&["emile", "zoe", "nobody", "addr-only"])
    );
    assert_eq!(
        read(order(MailSortKey::Flagged, desc), usize::MAX).await,
        names(&["emile", "addr-only", "zoe", "nobody"])
    );
    assert_eq!(
        read(order(MailSortKey::Date, asc), usize::MAX).await,
        names(&["emile", "nobody", "zoe", "addr-only"])
    );
    let newest = store
        .list_mail(
            core::slice::from_ref(&a),
            MailSelector::FiledIn(&inbox, None),
            usize::MAX,
        )
        .await
        .unwrap();
    assert_eq!(
        read(MailOrder::newest_first(), usize::MAX).await,
        super::mail::keys(&newest)
    );
    // The whole account: the archive's message is in it.
    let everything = store
        .list_mail_ordered(
            MailListScope::Accounts(core::slice::from_ref(&a)),
            None,
            order(MailSortKey::Sender, asc),
            1,
        )
        .await
        .unwrap();
    assert_eq!(super::mail::keys(&everything), names(&["archived"]));
}

/// A filter keeps what it names and nothing else, the count agrees with the list, a message filed
/// in two of the named mailboxes is one row, another account's mailbox of the same id is not
/// read, and an empty scope reads nothing.
pub(in crate::contract) async fn a_filtered_listing_keeps_what_it_names_and_counts_it<
    S: Store + StoreRead,
>(
    store: &S,
    _clock: &ManualClock,
) {
    let (a, b) = (acct("acct-ordered-a"), acct("acct-ordered-b"));
    seed_inbox(store, &a).await;
    let mut other = seeded("other-unread", "2026-04-01T09:00:00Z", &["inbox"]);
    other.to = &["me@example.com"];
    apply(store, &b, vec![other]).await;
    let both = [
        (a.clone(), MailboxId::try_from("inbox").unwrap()),
        (a.clone(), MailboxId::try_from("work").unwrap()),
    ];
    let me = vec!["ME@example.com".to_owned()];
    let cases: [(MailFilter<'_>, &[&str]); 4] = [
        (MailFilter::Unread, &["addr-only", "nobody", "emile"]),
        (MailFilter::Flagged, &["emile"]),
        (MailFilter::HasAttachment, &["emile"]),
        (MailFilter::AddressedTo(&me), &["emile"]),
    ];
    for (filter, expected) in cases {
        let rows = store
            .list_mail_ordered(
                MailListScope::FiledIn(&both),
                Some(filter),
                MailOrder::newest_first(),
                usize::MAX,
            )
            .await
            .unwrap();
        assert_eq!(super::mail::keys(&rows), names(expected), "{filter:?}");
        let counted = store
            .count_mail(MailListScope::FiledIn(&both), Some(filter))
            .await
            .unwrap();
        assert_eq!(counted, expected.len(), "{filter:?}");
    }
    assert_eq!(
        store
            .count_mail(MailListScope::FiledIn(&both), None)
            .await
            .unwrap(),
        4
    );
    assert_eq!(
        store
            .count_mail(
                MailListScope::Accounts(&[a.clone(), b.clone()]),
                Some(MailFilter::AddressedTo(&me)),
            )
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .count_mail(MailListScope::FiledIn(&[]), Some(MailFilter::Unread))
            .await
            .unwrap(),
        0
    );
    let nothing = store
        .list_mail_ordered(
            MailListScope::Accounts(&[]),
            None,
            MailOrder::newest_first(),
            usize::MAX,
        )
        .await
        .unwrap();
    assert_eq!(super::mail::keys(&nothing), Vec::<ProviderKey>::new());
}
