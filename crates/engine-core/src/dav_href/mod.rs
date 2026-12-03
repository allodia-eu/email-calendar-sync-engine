//! One canonical spelling for every CalDAV and CardDAV href.
//!
//! A server lists one object under its own spelling of its name (`a+b.ics`, `a%2bb.ics`,
//! `a%2Bb.ics`), and the engine mints a third; a host that compares ids as strings then holds one
//! object twice. [`DavHref`] is the one answer to "which string names this object?": an adapter
//! builds every DAV id from one, so the id a write returns is the id a listing reports, whichever
//! server spelling or listing method produced it. Ids stay the plain [`ProviderKey`] newtypes
//! (`EventId` and its siblings); `DavHref` is a guarantee at construction, not a new id.
//!
//! The rule, per path segment: read every `%XX` once to a byte (a `%` that starts no escape is a
//! literal `%`), then write `A-Z a-z 0-9 - . _ ~ @ : ( )` as themselves and every other byte as
//! `%` and two upper-case hex digits. The design, with the probes behind it, is
//! `docs/design/canonical-dav-hrefs.md`.
//!
//! [`ProviderKey`]: crate::ids::ProviderKey

mod canonical;
mod context;
mod rekey;
mod rekey_types;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_mint;
#[cfg(test)]
mod tests_properties;
#[cfg(test)]
mod tests_rekey;

use core::fmt;

pub use self::{
    context::HrefContext,
    rekey::{RekeyIds, respell_contact_payload, respell_json},
};

/// The byte two hex digits (either case) write, as in a `%XX` escape: the strict reader every
/// percent decoder in the engine shares. `None` unless both are ASCII hex digits, so a leading `+`
/// (which `u8::from_str_radix` accepts) is not a digit.
///
/// ```
/// use engine_core::dav_href::hex_byte;
///
/// assert_eq!(hex_byte(b'4', b'0'), Some(0x40));
/// assert_eq!(hex_byte(b'+', b'f'), None);
/// ```
#[must_use]
pub const fn hex_byte(high: u8, low: u8) -> Option<u8> {
    match (canonical::hex_value(high), canonical::hex_value(low)) {
        (Some(high), Some(low)) => Some((high << 4) | low),
        _ => None,
    }
}

/// Why an href was refused. Carries no part of the href: it can hold content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DavHrefError {
    /// The href is empty.
    #[error("the href is empty")]
    Empty,
    /// The href is neither an absolute path nor an `http` or `https` URL.
    #[error("the href is neither an absolute path nor an http or https URL")]
    NotAbsolute,
    /// The href starts with `//`, a network-path reference.
    #[error("the href is a network-path reference")]
    NetworkPath,
    /// The authority of an absolute href is not a host with an optional port.
    #[error("the href has no usable authority")]
    Authority,
    /// The authority carries a user name or a password.
    #[error("the href carries userinfo")]
    Userinfo,
    /// The href has a query.
    #[error("the href has a query")]
    Query,
    /// The href has a fragment.
    #[error("the href has a fragment")]
    Fragment,
    /// A segment is `.` or `..`, spelled any way.
    #[error("the href has a dot segment")]
    DotSegment,
    /// The href holds U+FFFD, which marks a byte that was not UTF-8.
    #[error("the href holds a replacement character")]
    ReplacementCharacter,
    /// A member href ends in `/`.
    #[error("a member href ends in a slash")]
    TrailingSlash,
}

/// The canonical href of a CalDAV or CardDAV collection or member.
///
/// Always canonical: the only ways in are [`collection`](Self::collection),
/// [`member`](Self::member) and [`mint`](Self::mint), so two values are equal exactly when they
/// name the same bytes. A path (`/dav/cal/a%40example.com/work/`) names something on the home the
/// [`HrefContext`] was made for; an href on another origin keeps it
/// (`https://other.example.net/cal/`). A collection ends in `/` and a member does not.
///
/// `Debug` shows the value only where [`crate::redact::SHOWS_VALUES`] holds: a name can be a
/// contact's address.
///
/// ```
/// use engine_core::dav_href::{DavHref, HrefContext};
///
/// let cx = HrefContext::at_home("https://dav.example.net/dav/")?;
/// // One name, as Stalwart lists it and as SabreDAV does.
/// let stalwart = DavHref::member("/dav/cal/carol%40example.org/work/a+b.ics", &cx)?;
/// let sabredav = DavHref::member("/dav/cal/carol@example.org/work/a%2bb.ics", &cx)?;
/// assert_eq!(stalwart, sabredav);
/// assert_eq!(
///     stalwart.as_str(),
///     "/dav/cal/carol@example.org/work/a%2Bb.ics"
/// );
/// # Ok::<(), engine_core::dav_href::DavHrefError>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DavHref(Box<str>);

impl DavHref {
    /// The canonical href of the collection `raw` names. A missing trailing slash is added.
    ///
    /// `raw` is an href as a response carried it, XML-unescaped and already resolved against the
    /// URL of the request that returned it (RFC 3986 §5): an absolute path or an `http` or
    /// `https` URL. An origin equal to the context's home is dropped, so the id is a path.
    ///
    /// # Errors
    ///
    /// A [`DavHrefError`] for an href that is empty, relative, a network-path reference, has no
    /// usable authority, carries userinfo, a query or a fragment, holds a dot segment or a
    /// U+FFFD.
    pub fn collection(raw: &str, cx: &HrefContext) -> Result<Self, DavHrefError> {
        let mut href = Self::build(raw, cx)?;
        if !href.ends_with('/') {
            href.push('/');
        }
        Ok(Self(href.into_boxed_str()))
    }

    /// The canonical href of the member `raw` names, in the same terms as
    /// [`collection`](Self::collection).
    ///
    /// # Errors
    ///
    /// The refusals of [`collection`](Self::collection), and [`DavHrefError::TrailingSlash`] for
    /// an href that ends in `/`.
    pub fn member(raw: &str, cx: &HrefContext) -> Result<Self, DavHrefError> {
        let href = Self::build(raw, cx)?;
        if href.ends_with('/') {
            return Err(DavHrefError::TrailingSlash);
        }
        Ok(Self(href.into_boxed_str()))
    }

    /// The href a new object is stored under: `collection`, then the name for `uid`, a dot and
    /// `ext` (`"ics"`, `"vcf"`).
    ///
    /// The name is `uid` itself when it is at most 251 bytes of RFC 3986 `unreserved`, `@` and `:`,
    /// and `sha256-` and the hex SHA-256 of `uid` otherwise. So a minted name never holds an
    /// escape: iCloud's CardDAV stores an escaped name decoded and never serves it again, Google's
    /// calendar stores `%20` as `+`, and Yahoo's CardDAV drops `( )`. 251 bytes and the extension
    /// fit a 255-byte name column (Nextcloud on PostgreSQL). Ids already listed under another name
    /// are unaffected: ids come from listings. `collection` is taken as a collection even if it was
    /// built as a member.
    #[must_use]
    pub fn mint(collection: &DavHref, uid: &[u8], ext: &str) -> Self {
        let mut href = String::with_capacity(collection.0.len() + uid.len() + ext.len() + 2);
        href.push_str(&collection.0);
        if !href.ends_with('/') {
            href.push('/');
        }
        href.push_str(&canonical::minted_name(uid));
        href.push('.');
        href.push_str(ext);
        Self(href.into_boxed_str())
    }

    /// Whether this href names something below `collection`: a member of it or a deeper
    /// descendant, never `collection` itself.
    #[must_use]
    pub fn is_inside(&self, collection: &DavHref) -> bool {
        collection.is_collection()
            && self.0.len() > collection.0.len()
            && self.0.starts_with(&*collection.0)
    }

    /// The canonical spelling of a stored id: the re-key function. It needs no context, so a
    /// migration can run it without a connection.
    ///
    /// An absolute id has its origin written as [`collection`](Self::collection) writes it (scheme
    /// and host in lower case, an IDN host as punycode, the default port dropped) but never
    /// dropped, since dropping the home origin needs a context. So for any absolute foreign origin
    /// `respell(build(x)) == build(x)`, and an id built by `collection` or `member` is unchanged.
    /// The trailing slash stays as it was, so a collection stays a collection. For any `stored`
    /// that is not refused, `respell(respell(stored)) == respell(stored)`.
    ///
    /// # Errors
    ///
    /// The refusals of [`collection`](Self::collection) that need no context.
    pub fn respell(stored: &str) -> Result<String, DavHrefError> {
        canonical::check_markers(stored)?;
        if stored.starts_with('/') {
            return canonical::canonical_path(stored);
        }
        let (scheme_authority, path) =
            canonical::split_absolute(stored).ok_or(DavHrefError::NotAbsolute)?;
        let origin = context::origin_of(scheme_authority)?;
        let path = if path.is_empty() { "/" } else { path };
        Ok(format!("{origin}{}", canonical::canonical_path(path)?))
    }

    /// The canonical href as a string, which is what an id holds.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this href names a collection, which is whether it ends in `/`.
    #[must_use]
    pub fn is_collection(&self) -> bool {
        self.0.ends_with('/')
    }

    /// The canonical form of `raw`, with the origin dropped when it is the home's. The caller
    /// settles the trailing slash.
    fn build(raw: &str, cx: &HrefContext) -> Result<String, DavHrefError> {
        canonical::check_markers(raw)?;
        if raw.starts_with('/') {
            return canonical::canonical_path(raw);
        }
        let (scheme_authority, path) =
            canonical::split_absolute(raw).ok_or(DavHrefError::NotAbsolute)?;
        let origin = context::origin_of(scheme_authority)?;
        let path = canonical::canonical_path(if path.is_empty() { "/" } else { path })?;
        if cx.is_home(&origin) {
            Ok(path)
        } else {
            Ok(format!("{origin}{path}"))
        }
    }
}

impl fmt::Debug for DavHref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DavHref")
            .field(&crate::redact::Content(&self.0))
            .finish()
    }
}

impl fmt::Display for DavHref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for DavHref {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<DavHref> for String {
    fn from(href: DavHref) -> Self {
        href.0.into()
    }
}

/// Implements `From<DavHref>` for an id newtype. A canonical href is never empty.
macro_rules! id_from_href {
    ($($name:ident),+ $(,)?) => {$(
        impl From<DavHref> for crate::ids::$name {
            fn from(href: DavHref) -> Self {
                Self::new(crate::ids::ProviderKey::new(String::from(href)).unwrap_or_else(
                    |_| unreachable!("a canonical href is never empty"),
                ))
            }
        }
    )+};
}

id_from_href!(
    EventId,
    CalendarId,
    ContactId,
    AddressBookId,
    DavCollectionId,
    SharedAccountId
);
