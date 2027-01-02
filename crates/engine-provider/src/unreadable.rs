//! [`UnreadableItem`]: one entry of a listing its adapter could not read, named rather than
//! failing every entry beside it.
//!
//! An adapter sorts what it reads with [`readable`] and hands the named entries to
//! [`ScopeSync::with_unreadable`](crate::ScopeSync::with_unreadable), which holds the rule for
//! what they mean to a pass.

use core::fmt::Display;

use engine_core::ids::ProviderKey;
use serde::{Deserialize, Serialize};

/// An entry of a listing the adapter could not read: the server holds it, and the engine does
/// not have it as it is now.
///
/// The reason says what was wrong, never what the entry holds: an error that quotes a value
/// (`bad DATE-TIME "…"`, ``unknown variant `…` ``) has it taken out here, whichever adapter wrote
/// it, so the reason may be logged. The key may not be: a provider's key can carry an address.
///
/// # Examples
///
/// ```
/// use engine_core::ids::ProviderKey;
/// use engine_provider::UnreadableItem;
///
/// let key = ProviderKey::new("e1")?;
/// let item = UnreadableItem::new(key, &r#"bad TZID "Room 4, \"Annex\"": empty"#);
/// assert_eq!(item.reason(), "bad TZID …: empty");
/// # Ok::<(), engine_core::ids::IdError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadableItem {
    key: ProviderKey,
    reason: String,
}

impl UnreadableItem {
    /// Names the entry stored under `key`, which could not be read because of `reason`.
    #[must_use]
    pub fn new(key: ProviderKey, reason: &dyn Display) -> Self {
        Self {
            key,
            reason: without_quoted(&reason.to_string()),
        }
    }

    /// The key the entry is stored under, if it is stored.
    #[must_use]
    pub fn key(&self) -> &ProviderKey {
        &self.key
    }

    /// The entry's key, by value.
    #[must_use]
    pub fn into_key(self) -> ProviderKey {
        self.key
    }

    /// What was wrong with it, without the value that was.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// The value of `read`, or `None` with the entry added to `unreadable` under `key`.
///
/// `key` is the one the entry is stored under: for a part of an event read on its own (an edited
/// occurrence), the event's.
///
/// # Errors
///
/// Returns `read`'s error when the entry has no usable key: it cannot be named, so the pass fails.
pub fn readable<T, E: Display>(
    read: Result<T, E>,
    key: impl FnOnce() -> Result<ProviderKey, E>,
    unreadable: &mut Vec<UnreadableItem>,
) -> Result<Option<T>, E> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(error) => match key() {
            Ok(key) => {
                unreadable.push(UnreadableItem::new(key, &error));
                Ok(None)
            }
            Err(_) => Err(error),
        },
    }
}

/// `text` with everything in double quotes or backticks replaced by `…`: how an error writes a
/// value it refused. A quote that does not close takes the rest of the text with it.
fn without_quoted(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(quote) = chars.next() {
        if !matches!(quote, '"' | '`') {
            kept.push(quote);
            continue;
        }
        kept.push('…');
        while let Some(inner) = chars.next() {
            if inner == quote {
                break;
            }
            if inner == '\\' {
                chars.next();
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: &str) -> ProviderKey {
        ProviderKey::new(id).unwrap()
    }

    #[test]
    fn a_reason_loses_every_value_it_quotes() {
        for (error, reason) in [
            (
                "missing string field dateTime",
                "missing string field dateTime",
            ),
            (
                r#"bad DATE-TIME "lunch": malformed"#,
                "bad DATE-TIME …: malformed",
            ),
            (r#"a "x \" alice" b "bob" c"#, "a … b … c"),
            (
                "unknown variant `alice`, expected `daily`",
                "unknown variant …, expected …",
            ),
            (r#"never closed "alice"#, "never closed …"),
        ] {
            assert_eq!(UnreadableItem::new(key("e1"), &error).reason(), reason);
        }
        let typed = serde_json::from_str::<u32>(r#""alice \"at\" example""#).unwrap_err();
        let item = UnreadableItem::new(key("e1"), &typed);
        assert!(!item.reason().contains("alice") && !item.reason().contains("example"));
    }

    #[test]
    fn an_entry_is_read_named_or_when_it_has_no_key_the_failure_it_was() {
        let mut unreadable = Vec::new();
        let read = readable(Ok::<_, &str>(7), || unreachable!(), &mut unreadable);
        assert_eq!(read, Ok(Some(7)));
        let named = readable(Err::<u8, _>("bad start"), || Ok(key("e1")), &mut unreadable);
        assert_eq!(named, Ok(None));
        let nameless = readable(Err::<u8, _>("bad end"), || Err("no id"), &mut unreadable);
        assert_eq!(nameless, Err("bad end"));
        assert_eq!(unreadable, [UnreadableItem::new(key("e1"), &"bad start")]);
        assert_eq!(unreadable.remove(0).into_key(), key("e1"));
    }
}
