//! Colours as text, and keywords minted from a label's name as Thunderbird mints them.

use super::{LabelColour, Rgb, keyword_for_label};
use crate::mail::{Category, LabelAxis, LabelId};

#[test]
fn a_colour_reads_and_writes_as_hex() {
    let rgb: Rgb = "#FB4C2F".parse().unwrap();
    assert_eq!(rgb.components(), [0xfb, 0x4c, 0x2f]);
    assert_eq!(rgb.to_string(), "#fb4c2f");
    for bad in ["fb4c2f", "#fb4c2", "#fb4c2fa", "#gg0000", "#fb4c2\u{e9}"] {
        assert!(bad.parse::<Rgb>().is_err(), "{bad}");
    }
    let colour = LabelColour::new(rgb).with_text(Rgb::new(255, 255, 255));
    let json = serde_json::to_value(colour).unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "background": "#fb4c2f", "text": "#ffffff" })
    );
    assert_eq!(serde_json::from_value::<LabelColour>(json).unwrap(), colour);
}

#[test]
fn a_keyword_is_minted_from_a_name_as_thunderbird_mints_it() {
    let minted = |name: &str| keyword_for_label(name).unwrap().as_str().to_owned();
    assert_eq!(minted("Follow up"), "follow_up");
    assert_eq!(minted("To Do (urgent)/now"), "to_do__urgent__now");
    assert_eq!(minted("R&D"), "r&-d");
    // "Café" is "Caf" and U+00E9 as UTF-16BE `00 e9`, BASE64 `AOk`.
    assert_eq!(minted("Café"), "caf&aok-");
    // RFC 3501's own example, `&ZeVnLIqe-`, lowercased.
    assert_eq!(minted("日本語"), "&zevnliqe-");
    assert!(keyword_for_label("").is_err());
}

#[test]
fn a_minted_keyword_is_a_label() {
    let keyword = keyword_for_label("Klanten").unwrap();
    assert!(LabelId::is_label_keyword(&keyword));
    assert_eq!(LabelId::Keyword(keyword).axis(), LabelAxis::Keyword);
    assert_eq!(
        LabelId::Category(Category::new("Red").unwrap()).axis(),
        LabelAxis::Category
    );
}
