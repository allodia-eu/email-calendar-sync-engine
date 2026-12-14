use std::collections::BTreeSet;

use super::{NONE, colour, palette, preset};

#[test]
fn every_preset_round_trips_through_its_colour() {
    for index in 0..25 {
        let name = format!("preset{index}");
        let drawn = colour(&name).unwrap_or_else(|| panic!("{name} has a colour"));
        assert_eq!(preset(Some(&drawn)), Some(name.as_str()));
    }
}

#[test]
fn the_palette_holds_each_preset_once_with_a_colour_of_its_own() {
    let palette = palette();
    assert_eq!(palette.len(), 25);
    let distinct: BTreeSet<_> = palette.iter().map(|colour| colour.background).collect();
    assert_eq!(distinct.len(), 25, "two presets must not share a colour");
    assert!(palette.iter().all(|colour| colour.text.is_none()));
}

#[test]
fn no_colour_is_none_and_an_unknown_name_reads_as_none() {
    assert_eq!(preset(None), Some(NONE));
    assert_eq!(colour(NONE), None);
    assert_eq!(colour("preset99"), None);
}

#[test]
fn a_colour_outside_the_table_has_no_preset() {
    let outside = engine_core::mail::LabelColour::new(engine_core::mail::Rgb::new(1, 2, 3));
    assert_eq!(preset(Some(&outside)), None);
}
