use engine_core::{contact::VcardVersion, time::UtcDateTime};

use super::{read, read_timestamp, write, write_timestamp};
use crate::line::{Line, Params};

fn params(line: &str) -> Params {
    Line::parse(line).unwrap().params
}

#[test]
fn every_date_form_reads_as_the_models() {
    let none = Params::default();
    assert_eq!(read("18151210", &none), "1815-12-10");
    assert_eq!(read("1815-12-10", &none), "1815-12-10");
    assert_eq!(read("18151210T115900Z", &none), "1815-12-10");
    assert_eq!(read("--1210", &none), "--12-10");
    assert_eq!(read("--12-10", &none), "--12-10");
    assert_eq!(read("1815-12", &none), "1815-12");
    assert_eq!(read("circa 1800", &none), "circa 1800");
    assert_eq!(
        read("1604-12-10", &params("BDAY;X-APPLE-OMIT-YEAR=1604:x")),
        "--12-10"
    );
}

#[test]
fn a_date_writes_in_each_versions_form_and_reads_back() {
    for date in ["1815-12-10", "--12-10", "1815-12", "1815", "circa 1800"] {
        for version in [VcardVersion::V3, VcardVersion::V4] {
            let (value, param) = write(date, version);
            let line = match &param {
                Some(param) => format!("BDAY;{param}:{value}"),
                None => format!("BDAY:{value}"),
            };
            let parsed = Line::parse(&line).unwrap();
            assert_eq!(read(&parsed.value, &parsed.params), date, "{line}");
        }
    }
    assert_eq!(write("1815-12-10", VcardVersion::V4).0, "18151210");
    assert_eq!(write("--12-10", VcardVersion::V4).0, "--1210");
    assert_eq!(write("1815-12-10", VcardVersion::V3).0, "1815-12-10");
}

#[test]
fn a_timestamp_reads_in_either_form_and_writes_in_the_basic_one() {
    let instant = UtcDateTime::new(2026, 11, 30, 10, 15, 0).unwrap();
    assert_eq!(write_timestamp(instant), "20261130T101500Z");
    assert_eq!(read_timestamp("20261130T101500Z"), Some(instant));
    assert_eq!(read_timestamp("2026-11-30T10:15:00Z"), Some(instant));
    assert_eq!(read_timestamp("2026-11-30T11:15:00+01:00"), Some(instant));
    assert_eq!(read_timestamp("20261130"), None);
    assert_eq!(read_timestamp("2026113XT101500Z"), None);
}
