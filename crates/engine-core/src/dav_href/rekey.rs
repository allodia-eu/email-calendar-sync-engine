//! [`RekeyIds`]: every DAV id a persisted value holds, listed once.

use std::collections::BTreeSet;

use super::DavHref;

/// A value that holds DAV ids, which a host that persists them can re-key.
///
/// A release that changes the spelling of an id ([`DavHref`]) leaves every stored value naming
/// its object by the old one. A host rewrites them with this trait, which lists the id fields of
/// each type once, instead of walking JSON by field name. Implement it for any new type that
/// holds a DAV id; a test per type builds a value with a distinct id in every such field and
/// checks that each one changed.
///
/// Apply it only to values of an account whose provider is CalDAV or CardDAV: the id types are
/// shared with providers whose ids are not hrefs. A value can mix them all the same (a `Person`
/// names contacts of several accounts), so **the closure must leave an id it does not recognise
/// unchanged**. [`respell_ids`](Self::respell_ids) does: a Graph or Google contact id is not an
/// href and `DavHref::respell` refuses it.
pub trait RekeyIds {
    /// Replaces every DAV id this value holds with `rekey(id)`.
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String);

    /// Replaces every DAV id with its canonical spelling ([`DavHref::respell`]). An id that
    /// spelling refuses is left as it is: a listed member that did not parse is kept under its
    /// verbatim href.
    fn respell_ids(&mut self) {
        self.rekey_ids(&mut |id| DavHref::respell(id).unwrap_or_else(|_| id.to_owned()));
    }
}

/// Implements [`RekeyIds`] for an id newtype. An empty result keeps the old id.
macro_rules! rekey_id {
    ($($name:ident),+ $(,)?) => {$(
        impl RekeyIds for crate::ids::$name {
            fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
                if let Ok(key) = crate::ids::ProviderKey::new(rekey(self.as_str())) {
                    *self = Self::new(key);
                }
            }
        }
    )+};
}

rekey_id!(
    EventId,
    CalendarId,
    ContactId,
    AddressBookId,
    DavCollectionId,
    SharedAccountId
);

impl<T: RekeyIds> RekeyIds for Vec<T> {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        for item in self {
            item.rekey_ids(rekey);
        }
    }
}

impl<T: RekeyIds + Ord> RekeyIds for BTreeSet<T> {
    fn rekey_ids(&mut self, rekey: &mut dyn FnMut(&str) -> String) {
        let old = std::mem::take(self);
        *self = old
            .into_iter()
            .map(|mut item| {
                item.rekey_ids(rekey);
                item
            })
            .collect();
    }
}

/// `text`, a JSON value of type `T`, with its ids respelled ([`RekeyIds::respell_ids`]), or `None`
/// when no id changes or `text` is not a `T`.
///
/// Compared as the value serializes before and after, not against `text`, so a document written
/// with other whitespace or field order is not reported as changed for nothing.
#[must_use]
pub fn respell_json<T>(text: &str) -> Option<String>
where
    T: RekeyIds + serde::Serialize + serde::de::DeserializeOwned,
{
    let mut value: T = serde_json::from_str(text).ok()?;
    let before = serde_json::to_string(&value).ok()?;
    value.respell_ids();
    let after = serde_json::to_string(&value).ok()?;
    (before != after).then_some(after)
}

/// The queued contact write of `kind` with its ids respelled, `None` where it holds none, is not
/// a contact write, or does not decode. The calendar kinds are `engine-provider`'s, which holds
/// their request types.
#[must_use]
pub fn respell_contact_payload(kind: crate::write::PendingOpKind, text: &str) -> Option<String> {
    use crate::write::PendingOpKind as Kind;
    match kind {
        Kind::ContactCreate => respell_json::<crate::contact::ContactDraft>(text),
        Kind::ContactPatch => respell_json::<crate::contact::ContactPatch>(text),
        Kind::ContactDelete => respell_json::<crate::ids::ContactId>(text),
        Kind::MailSubmit
        | Kind::MailEdit
        | Kind::MailReport
        | Kind::MailDraftPut
        | Kind::MailDraftDelete
        | Kind::MailboxEdit
        | Kind::MailLabelEdit
        | Kind::CalendarCreate
        | Kind::CalendarPatch
        | Kind::CalendarDocument
        | Kind::CalendarRsvp
        | Kind::CalendarDelete => None,
    }
}
