//! Message categories: tags a message carries **by name**.
//!
//! Microsoft Graph keeps no free-form keyword. What it has is `categories`, a list of names on
//! each message that Outlook shows the person, matched to the mailbox's master category list by
//! name (ignoring case). A category is therefore its name, case and spaces included, and it is
//! a state axis of its own ([`MailState::categories`](super::MailState::categories)): a keyword
//! cannot hold one, since the keyword grammar refuses spaces and folds case.

use core::fmt;

use serde::{Deserialize, Serialize};

/// Error returned when constructing a [`Category`] fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CategoryError {
    /// The name was empty or only whitespace.
    #[error("a category must have a name")]
    Blank,
    /// The name contained a control character.
    #[error("a category name must not contain a control character")]
    ControlCharacter,
}

/// A category a message carries, by its name as the provider stores it.
///
/// Surrounding whitespace is trimmed; case is kept, because it is what the person reads.
/// Equality is exact: whether two spellings name the same category is the provider's rule
/// ([`Category::same_name`] answers it for the providers that match ignoring case).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Category(Box<str>);

impl Category {
    /// Creates a category named `name`.
    ///
    /// # Errors
    ///
    /// Returns [`CategoryError`] if the name is blank or holds a control character.
    pub fn new(name: impl AsRef<str>) -> Result<Self, CategoryError> {
        let name = name.as_ref().trim();
        if name.is_empty() {
            return Err(CategoryError::Blank);
        }
        if name.chars().any(char::is_control) {
            return Err(CategoryError::ControlCharacter);
        }
        Ok(Self(name.into()))
    }

    /// The category's name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `self` and `other` name the same category, ignoring case, as Outlook matches a
    /// message's categories against the master list.
    #[must_use]
    pub fn same_name(&self, other: &str) -> bool {
        Self::names_match(&self.0, other)
    }

    /// Whether two category names name the same category, ignoring case (see
    /// [`same_name`](Self::same_name)), for a caller holding the names as text.
    #[must_use]
    pub fn names_match(one: &str, other: &str) -> bool {
        one.trim().to_lowercase() == other.trim().to_lowercase()
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for Category {
    type Error = CategoryError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Category> for String {
    fn from(value: Category) -> Self {
        value.0.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_category_keeps_its_case_and_spaces_and_loses_the_surrounding_blanks() {
        let category = Category::new("  Project X ").unwrap();
        assert_eq!(category.as_str(), "Project X");
        assert_eq!(category.to_string(), "Project X");
    }

    #[test]
    fn a_blank_or_control_character_name_is_no_category() {
        assert_eq!(Category::new(""), Err(CategoryError::Blank));
        assert_eq!(Category::new(" \t "), Err(CategoryError::Blank));
        assert_eq!(
            Category::new("a\u{7}b"),
            Err(CategoryError::ControlCharacter)
        );
    }

    #[test]
    fn two_spellings_name_one_category_ignoring_case() {
        let category = Category::new("Rode categorie").unwrap();
        assert!(category.same_name("rode CATEGORIE "));
        assert!(!category.same_name("Rode"));
        assert_ne!(category, Category::new("rode categorie").unwrap());
    }

    #[test]
    fn a_category_roundtrips_through_json_and_refuses_a_blank_name() {
        let category = Category::new("Groen").unwrap();
        let json = serde_json::to_string(&category).unwrap();
        assert_eq!(json, "\"Groen\"");
        assert_eq!(serde_json::from_str::<Category>(&json).unwrap(), category);
        assert!(serde_json::from_str::<Category>("\" \"").is_err());
    }
}
