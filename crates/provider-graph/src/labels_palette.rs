//! The colours of a Graph category: the presets `preset0` to `preset24`, as the background each
//! is drawn in.
//!
//! Graph stores only the preset's name (`outlookCategory.color`), so the table maps each name to
//! the swatch Outlook draws for it. `none` is no colour. A host picks from [`palette`] and the
//! preset sent is read back from the colour chosen ([`preset`]); a colour is therefore always one
//! of the table's, never a free `#rrggbb`.

use engine_core::mail::{LabelColour, Rgb};

/// Each preset's name and the background Outlook draws for it, in preset order.
const PRESETS: [(&str, Rgb); 25] = [
    ("preset0", Rgb::new(0xe7, 0xa1, 0xa2)),
    ("preset1", Rgb::new(0xf9, 0xba, 0x89)),
    ("preset2", Rgb::new(0xf7, 0xdd, 0xc3)),
    ("preset3", Rgb::new(0xfc, 0xfa, 0x90)),
    ("preset4", Rgb::new(0x78, 0xd1, 0x68)),
    ("preset5", Rgb::new(0x9f, 0xdc, 0xc9)),
    ("preset6", Rgb::new(0xc6, 0xd2, 0xb0)),
    ("preset7", Rgb::new(0x9d, 0xb7, 0xe8)),
    ("preset8", Rgb::new(0xb5, 0xa1, 0xe2)),
    ("preset9", Rgb::new(0xda, 0xae, 0xc2)),
    ("preset10", Rgb::new(0xda, 0xd9, 0xdc)),
    ("preset11", Rgb::new(0x6b, 0x7a, 0x8f)),
    ("preset12", Rgb::new(0xbf, 0xbf, 0xbf)),
    ("preset13", Rgb::new(0x8c, 0x8c, 0x8c)),
    ("preset14", Rgb::new(0x2b, 0x2b, 0x2b)),
    ("preset15", Rgb::new(0xd1, 0x34, 0x38)),
    ("preset16", Rgb::new(0xf7, 0x63, 0x0c)),
    ("preset17", Rgb::new(0x8e, 0x56, 0x2e)),
    ("preset18", Rgb::new(0xc9, 0xa4, 0x00)),
    ("preset19", Rgb::new(0x10, 0x7c, 0x10)),
    ("preset20", Rgb::new(0x03, 0x83, 0x87)),
    ("preset21", Rgb::new(0x6b, 0x7f, 0x3a)),
    ("preset22", Rgb::new(0x0f, 0x4c, 0x9a)),
    ("preset23", Rgb::new(0x5c, 0x2e, 0x91)),
    ("preset24", Rgb::new(0x9b, 0x2a, 0x5f)),
];

/// The wire name of "no colour".
pub(crate) const NONE: &str = "none";

/// Every colour a category can have, in preset order.
pub(crate) fn palette() -> Vec<LabelColour> {
    PRESETS
        .iter()
        .map(|(_, background)| LabelColour::new(*background))
        .collect()
}

/// The colour `preset` stands for, or `None` for `none`, an absent colour or a name that is no
/// preset (an unknown one is drawn as no colour rather than refused).
pub(crate) fn colour(preset: &str) -> Option<LabelColour> {
    PRESETS
        .iter()
        .find(|(name, _)| *name == preset)
        .map(|(_, background)| LabelColour::new(*background))
}

/// The preset that draws `colour`, `none` for no colour, and `None` for a colour outside the
/// table.
pub(crate) fn preset(colour: Option<&LabelColour>) -> Option<&'static str> {
    let Some(colour) = colour else {
        return Some(NONE);
    };
    PRESETS
        .iter()
        .find(|(_, background)| *background == colour.background)
        .map(|(name, _)| *name)
}

#[cfg(test)]
#[path = "labels_palette_tests.rs"]
mod tests;
