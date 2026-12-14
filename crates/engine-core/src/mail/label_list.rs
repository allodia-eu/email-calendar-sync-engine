//! An account's labels as it lists them, and what the account lets a host do with them.
//!
//! Gmail and Microsoft keep a list of labels with a name and a colour on the server; IMAP and
//! JMAP keep none, only the keywords on the messages. [`LabelSupport`] says which, so a host knows
//! whether to read names and colours from the account ([`Label`]) or keep them itself.

use core::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use super::{Keyword, KeywordError, LabelId};

/// A colour as red, green and blue, written `#rrggbb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Rgb([u8; 3]);

impl Rgb {
    /// The colour of these three components.
    #[must_use]
    pub const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self([red, green, blue])
    }

    /// Its red, green and blue components.
    #[must_use]
    pub const fn components(self) -> [u8; 3] {
        self.0
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [red, green, blue] = self.0;
        write!(f, "#{red:02x}{green:02x}{blue:02x}")
    }
}

/// Text that is not a `#rrggbb` colour.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a #rrggbb colour: {0}")]
pub struct RgbError(String);

impl FromStr for Rgb {
    type Err = RgbError;

    /// Reads `#rrggbb`, in either case.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let error = || RgbError(text.to_owned());
        let hex = text.strip_prefix('#').ok_or_else(error)?;
        if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(error());
        }
        let part = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).map_err(|_| error());
        Ok(Self([part(0)?, part(2)?, part(4)?]))
    }
}

impl TryFrom<String> for Rgb {
    type Error = RgbError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Rgb> for String {
    fn from(rgb: Rgb) -> Self {
        rgb.to_string()
    }
}

/// A label's colour as the account keeps it: a background, and on Gmail the text drawn on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LabelColour {
    /// The colour the label is drawn in.
    pub background: Rgb,
    /// The colour of its name drawn on `background`, where the account keeps one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Rgb>,
}

impl LabelColour {
    /// A colour of `background` alone.
    #[must_use]
    pub const fn new(background: Rgb) -> Self {
        Self {
            background,
            text: None,
        }
    }

    /// The same colour with `text` drawn on it (builder-style).
    #[must_use]
    pub const fn with_text(mut self, text: Rgb) -> Self {
        self.text = Some(text);
        self
    }
}

/// One label as the account lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Label {
    /// The label, as a message carries it.
    pub id: LabelId,
    /// Its whole name; on an account whose labels nest, the names of the labels above it come
    /// first, joined by [`LabelSupport::nesting`].
    pub name: String,
    /// Its colour, or `None` where it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<LabelColour>,
}

impl Label {
    /// A label without a colour.
    #[must_use]
    pub fn new(id: LabelId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            colour: None,
        }
    }

    /// The same label with `colour` (builder-style).
    #[must_use]
    pub fn with_colour(mut self, colour: Option<LabelColour>) -> Self {
        self.colour = colour;
        self
    }
}

/// Which axis an account keeps its labels on, and so which [`LabelId`] a new label is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LabelAxis {
    /// Keywords (IMAP, JMAP): [`LabelId::Keyword`].
    Keyword,
    /// Mailboxes of kind label (Gmail): [`LabelId::Mailbox`].
    Mailbox,
    /// Categories (Microsoft): [`LabelId::Category`].
    Category,
}

impl LabelId {
    /// The axis this label lives on.
    #[must_use]
    pub fn axis(&self) -> LabelAxis {
        match self {
            Self::Keyword(_) => LabelAxis::Keyword,
            Self::Mailbox(_) => LabelAxis::Mailbox,
            Self::Category(_) => LabelAxis::Category,
        }
    }
}

/// How a label gets a new name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LabelRename {
    /// The account renames it, and every message keeps it (Gmail).
    InPlace,
    /// A label is its name, so a new name is a new label: it is created, put on every item that
    /// carries the old one, and the old one is deleted (Microsoft). It takes a while on a large
    /// mailbox.
    Retag,
    /// The account keeps no names: the host keeps the name it shows, and the label on the
    /// messages stays as it is (IMAP, JMAP).
    OnDevice,
}

/// Which colours a label may have on an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LabelColours {
    /// The account keeps no colour; a host that shows one keeps it itself (IMAP, JMAP).
    OnDevice,
    /// Only these, or none (Gmail's, Microsoft's presets). A colour matches by its background
    /// alone: Gmail takes any allowed text colour on an allowed background.
    Palette(Vec<LabelColour>),
}

/// What an account lets a host do with its labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LabelSupport {
    /// The axis its labels live on.
    pub axis: LabelAxis,
    /// Whether the account keeps a list of its labels with their names and colours; without one
    /// its labels are the keywords its messages carry.
    pub listed: bool,
    /// How a label gets a new name.
    pub rename: LabelRename,
    /// Which colours a label may have.
    pub colours: LabelColours,
    /// The character that puts one label inside another by name (Gmail's `/`), where labels
    /// nest.
    pub nesting: Option<char>,
    /// The longest name the account takes, in characters, where it has a limit.
    pub max_name_len: Option<usize>,
}

impl LabelSupport {
    /// An account that keeps its labels as keywords and nothing else: no list, names and
    /// colours on the device.
    #[must_use]
    pub fn keywords() -> Self {
        Self {
            axis: LabelAxis::Keyword,
            listed: false,
            rename: LabelRename::OnDevice,
            colours: LabelColours::OnDevice,
            nesting: None,
            max_name_len: None,
        }
    }

    /// An account that lists its labels on `axis`, renaming them as `rename` says, in the
    /// colours of `palette`.
    #[must_use]
    pub fn listed(axis: LabelAxis, rename: LabelRename, palette: Vec<LabelColour>) -> Self {
        Self {
            axis,
            listed: true,
            rename,
            colours: LabelColours::Palette(palette),
            nesting: None,
            max_name_len: None,
        }
    }

    /// The same, with labels nested by `separator` (builder-style).
    #[must_use]
    pub fn with_nesting(mut self, separator: char) -> Self {
        self.nesting = Some(separator);
        self
    }

    /// The same, with names of at most `chars` characters (builder-style).
    #[must_use]
    pub fn with_max_name_len(mut self, chars: usize) -> Self {
        self.max_name_len = Some(chars);
        self
    }
}

/// The characters Thunderbird replaces with `_` when it turns a tag's name into a keyword.
const NOT_IN_A_KEYWORD: &[char] = &[' ', '(', ')', '/', '{', '%', '*', '<', '>', '\\', '"', ']'];

/// The keyword a label called `name` is kept as on an IMAP or JMAP account, minted the way
/// Thunderbird mints a tag's key: the characters a keyword cannot hold become `_`, the rest is
/// written in IMAP modified UTF-7 (RFC 3501 §5.1.3), and the result is lowercase. A label made here
/// is then the same keyword as one of that name made in Thunderbird.
///
/// The keyword does not keep the name: case, spaces and accents are lost, so a host shows the
/// name it was given, not one read back from the keyword.
///
/// # Errors
///
/// [`KeywordError`] when the name is empty or its keyword would be too long.
pub fn keyword_for_label(name: &str) -> Result<Keyword, KeywordError> {
    let replaced: String = name
        .chars()
        .map(|ch| {
            if NOT_IN_A_KEYWORD.contains(&ch) || ch.is_ascii_control() {
                '_'
            } else {
                ch
            }
        })
        .collect();
    Keyword::new(modified_utf7(&replaced))
}

/// `text` in IMAP modified UTF-7: printable ASCII as itself (`&` as `&-`), every other run as
/// `&`, the BASE64 of its UTF-16BE units with `,` for `/` and no padding, and `-`.
fn modified_utf7(text: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    fn flush(run: &mut Vec<u8>, out: &mut String) {
        if run.is_empty() {
            return;
        }
        out.push('&');
        for chunk in run.chunks(3) {
            let bits = chunk.iter().enumerate().fold(0u32, |bits, (at, byte)| {
                bits | u32::from(*byte) << (16 - 8 * at)
            });
            for at in 0..=chunk.len() {
                let index = (bits >> (18 - 6 * at)) & 0x3f;
                out.push(char::from(ALPHABET[index as usize]));
            }
        }
        out.push('-');
        run.clear();
    }
    let mut out = String::with_capacity(text.len());
    let mut run: Vec<u8> = Vec::new();
    for ch in text.chars() {
        if matches!(ch, '\u{20}'..='\u{7e}') {
            flush(&mut run, &mut out);
            out.push(ch);
            if ch == '&' {
                out.push('-');
            }
        } else {
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                run.extend_from_slice(&unit.to_be_bytes());
            }
        }
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(test)]
#[path = "label_list_tests.rs"]
mod tests;
