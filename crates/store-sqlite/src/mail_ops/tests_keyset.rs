//! The paged read's plan and cost, and undated mail, which no apply leaves behind today and a
//! stored row may still be.

use super::{
    super::{
        mailbox::newest_filed_in,
        tests::{account, keys, plan, seed},
    },
    *,
};

/// A database whose account `a` has a finished pass over its JMAP mail, stored under the scope
/// key returned.
fn open(cursor: &str) -> (Connection, String) {
    let conn = super::super::tests::open();
    let scope = convert::scope_key(&SyncScope::JmapType {
        account: account("a"),
        data_type: engine_core::sync::JmapDataType::Email,
    });
    conn.execute(
        "INSERT INTO sync_scope (scope_key, account, token, cursor) VALUES (?1, 'a', 1, ?2)",
        (&scope, cursor),
    )
    .unwrap();
    // The scopes of the shared fixture have no name a scope has.
    conn.execute("DELETE FROM sync_scope WHERE scope_key LIKE 'scope-%'", [])
        .unwrap();
    (conn, scope)
}

fn inbox() -> engine_core::ids::MailboxId {
    "inbox".try_into().unwrap()
}

fn at(date: Option<&str>, key: &str) -> MailPosition {
    MailPosition {
        date: date.map(|date| date.parse().unwrap()),
        key: key.to_owned().try_into().unwrap(),
    }
}

fn page(conn: &Connection, start: ListStart, limit: usize) -> (Vec<String>, bool) {
    let place = MailPlace {
        account: account("a"),
        mailbox: inbox(),
        start,
    };
    match mail_after(conn, &[place], limit).unwrap().remove(0) {
        HeldMail::Held { rows, more, .. } => (keys(&rows), more),
        other => panic!("a pass has finished: {other:?}"),
    }
}

fn words(value: &str) -> Vec<String> {
    value.split(' ').map(str::to_owned).collect()
}

#[test]
fn a_page_is_a_range_of_its_index_with_no_sort_and_no_scan() {
    let (conn, _) = open("s1");
    let text = |value: &str| Value::Text(value.to_owned());
    let dated = [
        text("inbox"),
        text("scope"),
        text(""),
        Value::Integer(51),
        text("2026-03-01T00:00:00.000000000Z"),
        text("k"),
    ];
    let place = ListStart::After(at(Some("2026-03-01T00:00:00Z"), "k"));
    let end = ListStart::Before("2026-03-01T00:00:00Z".parse().unwrap());
    let undated = [text("inbox"), text("scope"), Value::Integer(51), text("k")];
    for (sql, params, range) in [
        (dated_sql(&ListStart::Top), &dated[..4], "date_utc>?"),
        (
            dated_sql(&place),
            &dated[..],
            "date_utc>? AND (date_utc,provider_key)<(?,?)",
        ),
        (dated_sql(&end), &dated[..5], "date_utc>? AND date_utc<?"),
        (undated_sql(false), &undated[..3], "date_utc=?"),
        (
            undated_sql(true),
            &undated[..],
            "date_utc=? AND provider_key<?",
        ),
    ] {
        let plan = plan(&conn, &sql, params);
        let sought = format!(
            "SEARCH d USING COVERING INDEX membership_mailbox_date (value=? AND scope_key=? AND \
             {range})"
        );
        assert_eq!(plan, sought);
    }
}

/// A page near the end of a mailbox does the work of one near its top, counted in the steps SQLite
/// takes and not in time.
#[test]
fn a_page_far_down_costs_what_one_near_the_top_does() {
    let (conn, scope) = open("s1");
    let date = |n: usize| format!("2026-03-{:02}T00:{:02}:00.000000000Z", 1 + n / 60, n % 60);
    for n in 0..1_500 {
        let key = format!("k{n:05}");
        seed(
            &conn,
            &scope,
            "a",
            &key,
            Some(&date(n)),
            None,
            0,
            &["inbox"],
        );
    }
    let steps = |n: usize| {
        let sql = dated_sql(&ListStart::After(at(Some("2026-03-01T00:00:00Z"), "k")));
        let mut statement = conn.prepare(&sql).unwrap();
        let params = ("inbox", &scope, "", 20, date(n), format!("k{n:05}"));
        let rows = statement.query_map(params, |_| Ok(())).unwrap().count();
        assert_eq!(rows, 20);
        statement.get_status(rusqlite::StatementStatus::VmStep)
    };
    assert_eq!(steps(30), steps(1_480));
}

#[test]
fn undated_mail_ends_the_list_by_key_and_is_paged_like_the_rest() {
    let (conn, scope) = open("s1");
    for (key, date) in [
        ("u1", None),
        ("d1", Some("2026-03-01T00:00:00.000000000Z")),
        ("u3", None),
        ("d2", Some("2026-03-02T00:00:00.000000000Z")),
        ("u2", None),
    ] {
        seed(&conn, &scope, "a", key, date, None, 0, &["inbox"]);
    }
    assert_eq!(
        page(&conn, ListStart::Top, 10),
        (words("d2 d1 u3 u2 u1"), false)
    );
    assert_eq!(page(&conn, ListStart::Top, 3), (words("d2 d1 u3"), true));
    let after = |date, key| ListStart::After(at(date, key));
    let first = after(Some("2026-03-01T00:00:00Z"), "d1");
    assert_eq!(page(&conn, first, 2), (words("u3 u2"), true));
    let rest = (words("u2 u1"), false);
    assert_eq!(page(&conn, after(None, "u3"), 9), rest);
    let end = ListStart::Before("2026-03-02T00:00:00Z".parse().unwrap());
    let below = (words("d1 u3 u2 u1"), false);
    assert_eq!(page(&conn, end, 9), below);

    // The list the other reads give of this mailbox is the same one.
    let newest = newest_filed_in(&conn, &[account("a")], &[(account("a"), inbox())], 10).unwrap();
    assert_eq!(keys(&newest), page(&conn, ListStart::Top, 10).0);
}

#[test]
fn a_copy_that_ends_at_a_date_does_not_reach_its_undated_mail() {
    let window = engine_core::sync::SyncWindow::since("2026-03-02".parse().unwrap());
    let cursor = engine_core::sync::StampedCursor::new(SyncState::new("s1"), window.into());
    let (conn, scope) = open(cursor.to_state().as_str());
    for (key, date) in [
        ("undated", None),
        ("d1", Some("2026-03-01T00:00:00.000000000Z")),
        ("d2", Some("2026-03-02T00:00:00.000000000Z")),
    ] {
        seed(&conn, &scope, "a", key, date, None, 0, &["inbox"]);
    }
    assert_eq!(page(&conn, ListStart::Top, 10), (words("d2"), false));
}

/// The row a page ended at is deleted for good, and the next page is where it was.
#[test]
fn the_row_a_place_was_taken_from_can_be_deleted() {
    let (conn, scope) = open("s1");
    for key in ["k1", "k2", "k3", "k4"] {
        let date = Some("2026-03-01T00:00:00.000000000Z");
        seed(&conn, &scope, "a", key, date, None, 0, &["inbox"]);
    }
    assert_eq!(page(&conn, ListStart::Top, 2), (words("k4 k3"), true));
    for table in ["message", "membership"] {
        let sql = format!("DELETE FROM {table} WHERE provider_key = 'k3'");
        conn.execute(&sql, []).unwrap();
    }
    let place = ListStart::After(at(Some("2026-03-01T00:00:00Z"), "k3"));
    assert_eq!(page(&conn, place, 2), (words("k2 k1"), false));
}
