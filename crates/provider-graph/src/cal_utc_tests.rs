use serde_json::json;

use super::same_date_in_utc;

fn entry(start_date: Option<&str>) -> serde_json::Value {
    json!({ "recurrence": { "range": { "startDate": start_date } } })
}

fn read(date_time: &str) -> serde_json::Value {
    json!({ "start": { "dateTime": date_time, "timeZone": "UTC" } })
}

#[test]
fn a_first_occurrence_on_one_date_in_both_zones_reads_in_utc() {
    assert!(same_date_in_utc(
        &entry(Some("2020-04-25")),
        &read("2020-04-25T08:00:00.0000000")
    ));
}

#[test]
fn a_first_occurrence_on_another_date_in_utc_does_not() {
    for utc in ["2020-04-24T23:00:00.0000000", "2020-04-26T01:00:00.0000000"] {
        assert!(!same_date_in_utc(&entry(Some("2020-04-25")), &read(utc)));
    }
}

#[test]
fn a_series_that_does_not_say_its_own_date_does_not() {
    assert!(!same_date_in_utc(
        &entry(None),
        &read("2020-04-25T08:00:00.0000000")
    ));
    assert!(!same_date_in_utc(
        &json!({}),
        &read("2020-04-25T08:00:00.0000000")
    ));
}
