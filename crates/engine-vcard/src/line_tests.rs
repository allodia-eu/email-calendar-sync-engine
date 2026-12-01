use super::{Line, encode_param, fold, unfold};

#[test]
fn a_line_splits_at_the_first_colon_outside_quotes() {
    let line = Line::parse(
        "item1.ADR;type=WORK,pref;LABEL=\"Keizersgracht 1:Floor 2\";GEO=\"geo:52.3,4.8\":;;Keizersgracht 1",
    )
    .unwrap();
    assert_eq!(line.group.as_deref(), Some("item1"));
    assert_eq!(line.name, "ADR");
    assert_eq!(line.params.get("LABEL"), Some("Keizersgracht 1:Floor 2"));
    assert_eq!(line.params.get("GEO"), Some("geo:52.3,4.8"));
    assert_eq!(line.params.types().collect::<Vec<_>>(), ["work", "pref"]);
    assert_eq!(line.value, ";;Keizersgracht 1");
}

#[test]
fn bare_parameters_of_vcard_2_1_read_as_types() {
    let line = Line::parse("TEL;WORK;VOICE:+31 20 123").unwrap();
    assert_eq!(line.params.types().collect::<Vec<_>>(), ["work", "voice"]);
    assert!(Line::parse("NO VALUE").is_none());
    assert!(Line::parse(".:value").is_none());
}

#[test]
fn a_parameter_value_round_trips_through_its_encoding() {
    for value in [
        "plain",
        "with, comma",
        "semi;colon",
        "co:lon",
        "quote \" inside",
        "caret ^ and\nnewline",
    ] {
        let encoded = encode_param(value);
        let line = Line::parse(&format!("ADR;LABEL={encoded}:x")).unwrap();
        assert_eq!(line.params.get("LABEL"), Some(value), "{encoded}");
    }
    assert_eq!(encode_param("a\r\nb"), "a^nb");
}

#[test]
fn folding_keeps_every_chunk_within_75_octets_and_unfolds_back() {
    let line = format!("NOTE:{}", "Ünïcödé ".repeat(40));
    let folded = fold(&line);
    for chunk in folded.split("\r\n") {
        assert!(chunk.len() <= 75, "{} octets", chunk.len());
    }
    assert_eq!(unfold(&folded), vec![line]);
    assert_eq!(fold("FN:short"), "FN:short");
}

#[test]
fn unfolding_joins_continuations_and_drops_empty_lines() {
    assert_eq!(
        unfold("BEGIN:VCARD\r\nNOTE:a\r\n b\r\n\tc\r\n\r\nEND:VCARD\n"),
        ["BEGIN:VCARD", "NOTE:abc", "END:VCARD"]
    );
}

/// A quoted `TYPE` value is one value, except RFC 6350's own `TYPE="voice,home"`, a list of the
/// type words every vCard knows; a context that holds a comma (`encode_param` quotes it) is not.
#[test]
fn a_quoted_type_is_one_value_unless_it_lists_known_types() {
    let types = |text: &str| {
        Line::parse(text)
            .unwrap()
            .params
            .types()
            .collect::<Vec<_>>()
    };
    assert_eq!(types("TEL;TYPE=\"voice,home\":1"), ["voice", "home"]);
    assert_eq!(types("TEL;TYPE=\"North,South\":1"), ["north,south"]);
    assert_eq!(types("TEL;TYPE=\"work,Team A,B\":1"), ["work,team a,b"]);
    assert_eq!(types("TEL;TYPE=work,\"a,b\":1"), ["work", "a,b"]);
}
