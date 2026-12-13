use engine_core::{
    ids::{AccountId, ProviderKey},
    mail::{Importance, MailFlags},
    search_index::MailRow,
    time::UtcDateTime,
    version::RevisionTokens,
};

use super::*;

fn row(key: &str) -> MailRow {
    MailRow {
        key: ProviderKey::new(key).unwrap(),
        thread_id: None,
        message_id: None,
        date_utc: None,
        flags: MailFlags::default(),
        has_attachment: false,
        importance: Importance::Normal,
        size_octets: None,
        from_name: None,
        from_addr: None,
        subject: None,
        preview: None,
        revisions: RevisionTokens::default(),
        last_modified: None,
    }
}

fn dated(key: &str, date: &str) -> MailRow {
    MailRow {
        date_utc: Some(date.parse::<UtcDateTime>().unwrap()),
        ..row(key)
    }
}

fn order(key: MailSortKey, direction: SortDirection) -> MailOrder {
    MailOrder { key, direction }
}

/// Sorts `rows` (all in one account and scope) by `order`, returning their keys.
fn sorted(order: MailOrder, rows: &[MailRow]) -> Vec<String> {
    let account = AccountId::try_from("acct").unwrap();
    let mut refs: Vec<&MailRow> = rows.iter().collect();
    refs.sort_by(|a, b| {
        order.compare(
            Ranked {
                row: a,
                account: &account,
                scope: "s",
            },
            Ranked {
                row: b,
                account: &account,
                scope: "s",
            },
        )
    });
    refs.iter().map(|r| r.key.as_str().to_owned()).collect()
}

#[test]
fn sort_text_ignores_case_and_accents() {
    assert_eq!(sort_text("Émile Zoë"), "emile zoe");
    assert_eq!(sort_text("ÅNGSTRÖM"), "angstrom");
    assert!(sort_text("Émile") < sort_text("Zoë"));
    // Compatibility forms fold to their plain letters.
    assert_eq!(sort_text("ﬁle"), "file");
}

#[test]
fn the_sender_key_is_the_name_else_the_address() {
    assert_eq!(
        sender_sort_key(Some(" Ada "), Some("z@example.com")),
        Some("ada".to_owned())
    );
    assert_eq!(
        sender_sort_key(Some("  "), Some("Z@example.com")),
        Some("z@example.com".to_owned())
    );
    assert_eq!(sender_sort_key(None, Some(" ")), None);
    assert_eq!(sender_sort_key(None, None), None);
}

#[test]
fn the_subject_key_drops_reply_and_forward_prefixes() {
    assert_eq!(
        subject_sort_key(Some("RE: Fwd:re : Budget")),
        Some("budget".to_owned())
    );
    assert_eq!(subject_sort_key(Some("Budget")), Some("budget".to_owned()));
    // A translated prefix, or a colon inside the subject, is the subject.
    assert_eq!(
        subject_sort_key(Some("AW: Budget")),
        Some("aw: budget".to_owned())
    );
    assert_eq!(
        subject_sort_key(Some("Agenda: Monday")),
        Some("agenda: monday".to_owned())
    );
    assert_eq!(subject_sort_key(Some("Re: ")), None);
    assert_eq!(subject_sort_key(None), None);
}

#[test]
fn an_absent_value_sorts_last_in_either_direction() {
    let rows = [
        MailRow {
            size_octets: Some(10),
            ..dated("small", "2026-01-01T00:00:00Z")
        },
        dated("unknown", "2026-03-01T00:00:00Z"),
        MailRow {
            size_octets: Some(99),
            ..dated("large", "2026-02-01T00:00:00Z")
        },
    ];
    assert_eq!(
        sorted(order(MailSortKey::Size, SortDirection::Descending), &rows),
        ["large", "small", "unknown"]
    );
    assert_eq!(
        sorted(order(MailSortKey::Size, SortDirection::Ascending), &rows),
        ["small", "large", "unknown"]
    );
    let undated = [dated("old", "2020-01-01T00:00:00Z"), row("undated")];
    assert_eq!(
        sorted(order(MailSortKey::Date, SortDirection::Ascending), &undated),
        ["old", "undated"]
    );
}

#[test]
fn ties_on_the_key_fall_back_to_newest_first_then_identity() {
    let rows = [
        MailRow {
            flags: MailFlags::from_bits(2),
            ..dated("flag-old", "2026-01-01T00:00:00Z")
        },
        dated("plain-new", "2026-05-01T00:00:00Z"),
        MailRow {
            flags: MailFlags::from_bits(2),
            ..dated("flag-new", "2026-04-01T00:00:00Z")
        },
        dated("plain-a", "2026-02-01T00:00:00Z"),
        dated("plain-b", "2026-02-01T00:00:00Z"),
    ];
    assert_eq!(
        sorted(
            order(MailSortKey::Flagged, SortDirection::Descending),
            &rows
        ),
        ["flag-new", "flag-old", "plain-new", "plain-b", "plain-a"]
    );
}

#[test]
fn importance_runs_low_normal_high() {
    let rows = [
        MailRow {
            importance: Importance::High,
            ..row("high")
        },
        MailRow {
            importance: Importance::Low,
            ..row("low")
        },
        row("normal"),
    ];
    assert_eq!(
        sorted(
            order(MailSortKey::Importance, SortDirection::Descending),
            &rows
        ),
        ["high", "normal", "low"]
    );
    assert_eq!(
        sorted(
            order(MailSortKey::Importance, SortDirection::Ascending),
            &rows
        ),
        ["low", "normal", "high"]
    );
}

#[test]
fn the_default_order_is_newest_first() {
    let rows = [
        dated("old", "2020-01-01T00:00:00Z"),
        row("undated"),
        dated("new", "2026-01-01T00:00:00Z"),
    ];
    assert_eq!(
        sorted(MailOrder::newest_first(), &rows),
        ["new", "old", "undated"]
    );
}

#[test]
fn a_filter_keeps_what_it_names() {
    let unread = row("unread");
    let seen = MailRow {
        flags: MailFlags::from_bits(1),
        ..row("seen")
    };
    let draft = MailRow {
        flags: MailFlags::from_bits(4),
        ..row("draft")
    };
    let none = core::iter::empty::<&str>;
    assert!(MailFilter::Unread.keeps(&unread, none()));
    assert!(!MailFilter::Unread.keeps(&seen, none()));
    assert!(!MailFilter::Unread.keeps(&draft, none()));
    assert!(!MailFilter::Flagged.keeps(&unread, none()));
    let attached = MailRow {
        has_attachment: true,
        ..row("files")
    };
    assert!(MailFilter::HasAttachment.keeps(&attached, none()));
    let me = vec![" Me@Example.com ".to_owned()];
    assert!(MailFilter::AddressedTo(&me).keeps(&unread, ["me@example.com"].into_iter()));
    assert!(!MailFilter::AddressedTo(&me).keeps(&unread, ["you@example.com"].into_iter()));
    assert!(!MailFilter::AddressedTo(&[]).keeps(&unread, ["me@example.com"].into_iter()));
}

#[test]
fn an_empty_scope_names_nothing() {
    assert!(MailListScope::Accounts(&[]).is_empty());
    assert!(MailListScope::FiledIn(&[]).is_empty());
    let account = [AccountId::try_from("acct").unwrap()];
    assert!(!MailListScope::Accounts(&account).is_empty());
    assert_eq!(
        order(MailSortKey::Date, SortDirection::Descending),
        MailOrder::newest_first()
    );
}
