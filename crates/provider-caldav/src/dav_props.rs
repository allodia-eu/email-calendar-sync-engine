//! The properties read from a response's `2xx` `propstat`s, and what they say.

use std::collections::{BTreeMap, BTreeSet};

/// The properties read from a response's successful `propstat`s.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Props {
    /// Leaf/text (or inner-href) properties, keyed by lowercased local name.
    pub(super) text: BTreeMap<String, String>,
    /// The local names of `<resourcetype>`'s child elements (e.g. `collection`,
    /// `calendar`).
    pub(super) resourcetype: BTreeSet<String>,
    /// The local names of the privileges inside `<current-user-privilege-set>` (e.g.
    /// `read`, `write-content`), or `None` when the server did not report the property
    /// at all. The distinction matters: an empty set means "you may do nothing here",
    /// whereas `None` means "this server does not say".
    pub(super) privileges: Option<BTreeSet<String>>,
    /// Every property reported, keyed like `text`, with the `<href>`s inside it in document
    /// order: empty for a property that holds none. A property that holds several hrefs
    /// (`calendar-user-address-set`) is read here, since `text` keeps only one.
    pub(super) hrefs: BTreeMap<String, Vec<String>>,
    /// Whether `current-user-principal` held the `<DAV:unauthenticated/>` pseudo-principal: the
    /// server answered without knowing who asked (RFC 5397 §3).
    pub(super) unauthenticated: bool,
    /// The component names in `supported-calendar-component-set` (RFC 4791 §5.2.3), uppercased,
    /// or `None` when the server did not report it.
    pub(super) components: Option<BTreeSet<String>>,
}

impl Props {
    /// Whether the server named the requester `<DAV:unauthenticated/>` (RFC 5397 §3): it let an
    /// anonymous request through rather than challenging it.
    pub(crate) fn names_unauthenticated(&self) -> bool {
        self.unauthenticated
    }

    /// The value of the text (or inner-href) property `name`, if present.
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.text.get(name).map(String::as_str)
    }

    /// Every `<href>` inside property `name`, or `None` when the server did not report the
    /// property. `Some` of an empty slice is a property reported with nothing in it, which is
    /// a different answer from not reporting it.
    pub(crate) fn hrefs(&self, name: &str) -> Option<&[String]> {
        self.hrefs.get(name).map(Vec::as_slice)
    }

    /// Whether `<resourcetype>` marked this collection a CalDAV calendar.
    pub(crate) fn is_calendar(&self) -> bool {
        self.resourcetype.contains("calendar")
    }

    /// Whether `<resourcetype>` marked this collection a subscription to a feed
    /// (`CS:subscribed`, the CalendarServer extension).
    pub(crate) fn is_subscription(&self) -> bool {
        self.resourcetype.contains("subscribed")
    }

    /// Whether `<resourcetype>` marked this collection a share of someone else's
    /// (`CS:shared`, the CalendarServer sharing extension, which the sharee's copy carries).
    pub(crate) fn is_shared_copy(&self) -> bool {
        self.resourcetype.contains("shared")
    }

    /// Whether `<resourcetype>` marked this collection a CardDAV address book.
    pub(crate) fn is_address_book(&self) -> bool {
        self.resourcetype.contains("addressbook")
    }

    /// The reported `current-user-privilege-set` (RFC 3744 §5.4), or `None` when the
    /// server did not report one.
    pub(crate) fn privileges(&self) -> Option<&BTreeSet<String>> {
        self.privileges.as_ref()
    }

    /// Whether the reported privilege set grants writing *members* of this collection
    /// — creating, replacing, or deleting a resource inside it.
    ///
    /// A write is `DAV:write` (the aggregate) or its `DAV:write-content` part, or the
    /// `DAV:all` aggregate above both. `DAV:write-properties` is **not** enough:
    /// SabreDAV grants exactly that on a read-only share, so treating it as a write
    /// would reintroduce the lie this mapping exists to remove.
    ///
    /// **A server that reports no privilege set at all is taken as writable.** RFC 4791
    /// §2 and RFC 6352 §6 both require WebDAV ACL support, so silence is
    /// non-conformance rather than a considered "no", and the failure modes are
    /// asymmetric: guessing "writable" costs a `403` on a write the user attempted,
    /// while guessing "read-only" hides the edit affordance entirely on a server that
    /// works fine. The `403` is the backstop.
    ///
    /// Calendars and address books share this one predicate deliberately — the
    /// spellings are the same RFC 3744 privileges, and two copies drifted apart once
    /// already (the address-book copy did not accept `DAV:all`, making a book that
    /// reports `{all, read}` permanently read-only).
    pub(crate) fn grants_member_writes(&self) -> bool {
        self.privileges.as_ref().is_none_or(|privileges| {
            ["all", "write", "write-content"]
                .iter()
                .any(|privilege| privileges.contains(*privilege))
        })
    }
}
