use super::*;

/// The plan of a listing over `scope`, as SQLite's `EXPLAIN QUERY PLAN` details it.
fn plan(conn: &Connection, scope: &Scope, filter: Option<&Filter>, order: MailOrder) -> String {
    let mut params = Vec::new();
    let source = source(scope, filter, &mut params);
    params.push(Value::Integer(10));
    let sql = format!(
        "EXPLAIN QUERY PLAN SELECT {COLUMNS} FROM {source} {} LIMIT ?",
        order_by(order)
    );
    let mut statement = conn.prepare(&sql).unwrap();
    let details: Vec<String> = statement
        .query_map(rusqlite::params_from_iter(params), |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .map(|detail| detail.unwrap())
        .collect();
    details.join("\n")
}

fn store_connection() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    crate::pool::tune(&conn, false).unwrap();
    crate::migrations::migrate(&mut conn).unwrap();
    conn
}

/// A folder's sorted list visits the folder's members, never the account's other mail: the
/// membership walk is the outer loop and `message` is probed by its primary key.
#[test]
fn a_folder_listing_walks_the_folder_not_the_account() {
    let conn = store_connection();
    let scope = Scope::FiledIn(vec![(
        AccountId::try_from("acct").unwrap(),
        MailboxId::try_from("inbox").unwrap(),
    )]);
    let order = MailOrder {
        key: MailSortKey::Sender,
        direction: SortDirection::Ascending,
    };
    let plan = plan(&conn, &scope, Some(&Filter::Unread), order);
    assert!(plan.contains("membership_lookup"), "{plan}");
    assert!(
        plan.contains("SEARCH m USING PRIMARY KEY"),
        "message is probed, not scanned: {plan}"
    );
    assert!(!plan.contains("SCAN m"), "{plan}");
}

/// The registered functions answer as the engine's own rules do.
#[test]
fn the_registered_functions_are_the_engine_rules() {
    let conn = store_connection();
    let one = |sql: &str| -> Option<String> { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
    assert_eq!(
        one("SELECT mail_sender_key(' ', 'Émile@Example.com')").as_deref(),
        Some("emile@example.com")
    );
    assert_eq!(one("SELECT mail_subject_key('Re: re:  ')"), None);
    let number = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
    assert_eq!(number("SELECT mail_importance_rank('high')"), 2);
    assert_eq!(number("SELECT mail_importance_rank('unknown')"), 1);
    assert_eq!(
        number("SELECT mail_is_unread(4)"),
        0,
        "a draft is not unread"
    );
    assert_eq!(number("SELECT mail_is_unread(2)"), 1);
    assert_eq!(number("SELECT mail_is_flagged(2)"), 1);
}
