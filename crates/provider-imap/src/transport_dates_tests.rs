use super::uid_spans;

#[test]
fn spans_cover_the_uid_space_and_none_is_wider_than_the_limit() {
    assert_eq!(uid_spans(2501, 1000), ["1:1000", "1001:2000", "2001:2500"]);
    assert_eq!(uid_spans(2001, 1000), ["1:1000", "1001:2000"]);
    assert_eq!(uid_spans(1, 1000), [] as [String; 0]);
}
