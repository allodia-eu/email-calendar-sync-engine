//! v25: the tzdata release an expansion window names.

use rusqlite::Connection;

use super::*;

/// A window recorded at v24 named no release. It reads back with an empty one, which no build
/// carries, so the next expansion redoes the scope instead of skipping it as unchanged.
#[test]
fn v25_reads_an_earlier_window_back_with_no_release() {
    let mut conn = Connection::open_in_memory().unwrap();
    run(&mut conn, &MIGRATIONS[..24]).unwrap();
    conn.execute(
        "INSERT INTO sync_scope
             (scope_key, account, token, horizon_start, horizon_end, expansion_zone)
         VALUES ('s', 'a', 1, '2026-01-01T00:00:00.000000000Z',
                 '2027-01-01T00:00:00.000000000Z', 'Europe/Amsterdam')",
        [],
    )
    .unwrap();

    migrate(&mut conn).unwrap();

    let window = crate::window_ops::expansion_window(&conn, "s")
        .unwrap()
        .expect("the window survives the step");
    assert_eq!(window.zone.as_str(), "Europe/Amsterdam");
    assert_eq!(window.tzdata.as_str(), "");
}
