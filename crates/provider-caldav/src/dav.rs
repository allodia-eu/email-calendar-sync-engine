//! Parsing a WebDAV `multistatus` response (RFC 4918 §14.16) into a structured,
//! prefix-agnostic form.
//!
//! Servers choose their own namespace prefixes (`D:`/`d:`, `A:`/`C:`/`cal:`), and
//! a property can be requested but absent — returned in a separate `propstat`
//! with a `404` status. So this parser matches on **local element names** (the
//! part after the prefix) and keeps only the properties from `2xx` `propstat`s.
//! A response carrying a response-level `404` status is a `sync-collection`
//! removal (RFC 6578). CDATA (the `calendar-data` payload) and entity-escaped
//! text are both handled by `quick-xml`.

use std::collections::{BTreeMap, BTreeSet};

use quick_xml::{Reader, escape::resolve_predefined_entity, events::Event, name::LocalName};

use crate::error::CalDavError;

#[path = "dav_components.rs"]
mod components;
use components::record_component;

/// A parsed `multistatus`: its member responses and the top-level `sync-token`
/// (present on a `sync-collection` REPORT, RFC 6578).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MultiStatus {
    /// Each `<response>`, in document order.
    pub responses: Vec<DavResponse>,
    /// The `<sync-token>` reported for the whole collection, if any.
    pub sync_token: Option<String>,
}

impl MultiStatus {
    /// Whether any response named the requester `<DAV:unauthenticated/>` (RFC 5397 §3).
    pub(crate) fn names_unauthenticated(&self) -> bool {
        self.responses
            .iter()
            .any(|response| response.props.names_unauthenticated())
    }
}

/// One `<response>`: its href(s), an optional response-level status (a `404`
/// marks a `sync-collection` removal), and the properties from its `2xx`
/// `propstat`s.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DavResponse {
    /// The resource href(s), URL-encoded as the server returned them. Usually one;
    /// RFC 4918 §14.16 allows several in a status-only response (e.g. a multi-href
    /// removal), so all are kept.
    pub hrefs: Vec<String>,
    /// The response-level HTTP status code, if the response carried one directly.
    pub status: Option<u16>,
    /// The successfully-read properties.
    pub props: Props,
}

impl DavResponse {
    /// The primary (first) href, or `""` when the response carried none. Used by
    /// single-resource consumers (a calendar collection, a changed object); the
    /// removal path iterates [`hrefs`](Self::hrefs) directly.
    pub(crate) fn href(&self) -> &str {
        self.hrefs.first().map_or("", String::as_str)
    }

    /// Whether this response reports the resource(s) as removed (a `sync-collection`
    /// `404`, RFC 6578 §3.4).
    pub(crate) fn is_removed(&self) -> bool {
        self.status.is_some_and(|status| status == 404)
    }
}

/// The properties read from a response's successful `propstat`s.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Props {
    /// Leaf/text (or inner-href) properties, keyed by lowercased local name.
    text: BTreeMap<String, String>,
    /// The local names of `<resourcetype>`'s child elements (e.g. `collection`,
    /// `calendar`).
    resourcetype: BTreeSet<String>,
    /// The local names of the privileges inside `<current-user-privilege-set>` (e.g.
    /// `read`, `write-content`), or `None` when the server did not report the property
    /// at all. The distinction matters: an empty set means "you may do nothing here",
    /// whereas `None` means "this server does not say".
    privileges: Option<BTreeSet<String>>,
    /// Every property reported, keyed like `text`, with the `<href>`s inside it in document
    /// order: empty for a property that holds none. A property that holds several hrefs
    /// (`calendar-user-address-set`) is read here, since `text` keeps only one.
    hrefs: BTreeMap<String, Vec<String>>,
    /// Whether `current-user-principal` held the `<DAV:unauthenticated/>` pseudo-principal: the
    /// server answered without knowing who asked (RFC 5397 §3).
    unauthenticated: bool,
    /// The component names in `supported-calendar-component-set` (RFC 4791 §5.2.3), uppercased,
    /// or `None` when the server did not report it.
    components: Option<BTreeSet<String>>,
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

/// Parses a `multistatus` XML document.
///
/// Whether a WebDAV `DAV:error` body contains a precondition **element** with the
/// given (lowercase) local name — e.g. `valid-sync-token` (RFC 6578 §3.2).
///
/// Matched as an XML element, not a raw substring, so a genuine `403` whose body
/// merely *mentions* the phrase in prose is not misclassified. Malformed XML
/// yields `false` (no precondition recognized).
pub(crate) fn has_precondition(body: &str, local: &str) -> bool {
    let mut reader = Reader::from_str(body);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => {
                if local_name(e.local_name()) == local {
                    return true;
                }
            }
            Ok(Event::Eof) | Err(_) => return false,
            _ => {}
        }
    }
}

/// Appends the character a `&…;` reference stands for to `text`: a character reference, or one
/// of the five predefined entities. A `multistatus` or an error body carries no DTD, so any other
/// entity is undeclared and the document is not well-formed. The one rule every DAV body reader
/// resolves references by.
///
/// # Errors
///
/// Returns [`CalDavError::Xml`] for a malformed or undeclared reference.
pub(crate) fn push_reference(
    text: &mut String,
    reference: &quick_xml::events::BytesRef<'_>,
) -> Result<(), CalDavError> {
    let resolved = reference
        .resolve_char_ref()
        .map_err(|e| CalDavError::xml(e.to_string()))?;
    match resolved {
        Some(character) => text.push(character),
        None => match resolve_predefined_entity(reference) {
            Some(expansion) => text.push_str(expansion),
            None => {
                return Err(CalDavError::xml(format!(
                    "undeclared entity `&{};` in a DAV body",
                    &**reference
                )));
            }
        },
    }
    Ok(())
}

/// # Errors
///
/// Returns [`CalDavError::Xml`] on malformed XML.
pub(crate) fn parse_multistatus(xml: &str) -> Result<MultiStatus, CalDavError> {
    let mut reader = Reader::from_str(xml);
    let mut result = MultiStatus::default();
    let mut path: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut response: Option<DavResponse> = None;
    let mut propstat: Option<(Option<u16>, Props)> = None;

    loop {
        match reader
            .read_event()
            .map_err(|e| CalDavError::xml(e.to_string()))?
        {
            Event::Eof => {
                // A truncated document (elements still open at EOF) must be an
                // error, never a partial result: a short snapshot would tombstone
                // resources the server never meant to remove.
                if !path.is_empty() {
                    return Err(CalDavError::xml("unexpected end of multistatus document"));
                }
                break;
            }
            Event::Start(start) => {
                let name = local_name(start.local_name());
                if name == "response" {
                    response = Some(DavResponse::default());
                } else if name == "propstat" {
                    propstat = Some((None, Props::default()));
                }
                record_resourcetype_child(&path, &name, &mut propstat);
                record_privilege(&path, &name, &mut propstat);
                record_component(&path, &name, &start, &mut propstat);
                record_property(&path, &name, &mut propstat);
                record_unauthenticated(&path, &name, &mut propstat);
                path.push(name);
                text.clear();
            }
            Event::Empty(empty) => {
                // Self-closing elements (e.g. `<D:collection/>`, `<D:write/>`) never
                // push state; only `<resourcetype>`'s and `<privilege>`'s children
                // carry meaning here — plus an empty `<current-user-privilege-set/>`,
                // which is a server saying "no privileges", not "no answer", and any other
                // property reported empty.
                let name = local_name(empty.local_name());
                record_resourcetype_child(&path, &name, &mut propstat);
                record_privilege(&path, &name, &mut propstat);
                record_component(&path, &name, &empty, &mut propstat);
                record_property(&path, &name, &mut propstat);
                record_unauthenticated(&path, &name, &mut propstat);
            }
            // A `Text` run is already the literal characters: the reader hands every
            // `&…;` back separately as `GeneralRef`, so the run itself can never hold
            // one. Line endings are deliberately *not* normalized (`xml10_content()`):
            // the payload here is an iCalendar/vCard object whose CRLF is significant
            // and which we hand back to a server verbatim, so the bytes are kept.
            Event::Text(chunk) => text.push_str(&chunk),
            Event::GeneralRef(reference) => push_reference(&mut text, &reference)?,
            Event::CData(chunk) => text.push_str(&chunk),
            Event::End(_) => {
                route_closed_element(
                    &path,
                    text.trim(),
                    &mut result,
                    &mut response,
                    &mut propstat,
                );
                if let Some(name) = path.pop() {
                    if name == "propstat" {
                        commit_propstat(&mut propstat, response.as_mut());
                    } else if name == "response"
                        && let Some(done) = response.take()
                    {
                        result.responses.push(done);
                    }
                }
                text.clear();
            }
            _ => {}
        }
    }
    Ok(result)
}

/// Routes the trimmed text content of the element being closed to the right field
/// based on the element path (all lowercased local names).
fn route_closed_element(
    path: &[String],
    text: &str,
    result: &mut MultiStatus,
    response: &mut Option<DavResponse>,
    propstat: &mut Option<(Option<u16>, Props)>,
) {
    let Some(closing) = path.last() else { return };
    let parent = path.len().checked_sub(2).map(|i| path[i].as_str());

    match (closing.as_str(), parent) {
        ("href", Some("response")) => {
            if let Some(response) = response.as_mut()
                && !text.is_empty()
            {
                // Keep every response-level href (RFC 4918 §14.16 allows several).
                response.hrefs.push(text.to_owned());
            }
        }
        ("status", Some("response")) => {
            if let Some(response) = response.as_mut() {
                response.status = parse_http_status(text);
            }
        }
        ("status", Some("propstat")) => {
            if let Some((status, _)) = propstat.as_mut() {
                *status = parse_http_status(text);
            }
        }
        ("sync-token", Some("multistatus")) => result.sync_token = Some(text.to_owned()),
        _ => store_prop_text(path, text, propstat),
    }
}

/// Stores a property's text (or its inner `<href>`) inside the current propstat,
/// keyed by the property's local name.
fn store_prop_text(path: &[String], text: &str, propstat: &mut Option<(Option<u16>, Props)>) {
    let Some((_, props)) = propstat.as_mut() else {
        return;
    };
    let Some(prop_idx) = path.iter().position(|name| name == "prop") else {
        return;
    };
    let after = &path[prop_idx + 1..];
    let key = match after {
        // A direct leaf property: `<getetag>`, `<getctag>`, `<calendar-data>`, …
        [prop] => prop,
        // A property whose value is a nested `<href>`, at any depth — e.g.
        // `<current-user-principal><href>…` or a server that wraps it deeper like
        // `<current-user-principal><authenticated-as><href>…`.
        [prop, .., last] if last == "href" => {
            if !text.is_empty() {
                props
                    .hrefs
                    .entry(prop.clone())
                    .or_default()
                    .push(text.to_owned());
            }
            prop
        }
        _ => return,
    };
    if !text.is_empty() {
        props.text.insert(key.clone(), text.to_owned());
    }
}

/// Records that a property was reported, when its element opens directly inside `<prop>`,
/// so one reported with no `<href>` in it still reads as reported.
fn record_property(path: &[String], name: &str, propstat: &mut Option<(Option<u16>, Props)>) {
    if path.last().map(String::as_str) == Some("prop")
        && let Some((_, props)) = propstat.as_mut()
    {
        props.hrefs.entry(name.to_owned()).or_default();
    }
}

/// Records `<DAV:unauthenticated/>` inside `current-user-principal` (RFC 5397 §3).
fn record_unauthenticated(
    path: &[String],
    name: &str,
    propstat: &mut Option<(Option<u16>, Props)>,
) {
    if name == "unauthenticated"
        && path.last().map(String::as_str) == Some("current-user-principal")
        && let Some((_, props)) = propstat.as_mut()
    {
        props.unauthenticated = true;
    }
}

/// Records a `<resourcetype>` child (e.g. `calendar`) into the current propstat.
fn record_resourcetype_child(
    path: &[String],
    name: &str,
    propstat: &mut Option<(Option<u16>, Props)>,
) {
    if path.last().map(String::as_str) == Some("resourcetype")
        && let Some((_, props)) = propstat.as_mut()
    {
        props.resourcetype.insert(name.to_owned());
    }
}

/// Records the `current-user-privilege-set` (RFC 3744 §5.4) into the current propstat:
/// the property's presence when the element itself opens, and each granted privilege
/// when a `<privilege>`'s child element (`<D:write/>`, `<A:read-free-busy/>`, …) does.
///
/// Presence is tracked separately from content because "the server granted me nothing"
/// and "the server did not answer" mean opposite things for a write affordance.
fn record_privilege(path: &[String], name: &str, propstat: &mut Option<(Option<u16>, Props)>) {
    let Some((_, props)) = propstat.as_mut() else {
        return;
    };
    match path.last().map(String::as_str) {
        Some("prop") if name == "current-user-privilege-set" => {
            props.privileges.get_or_insert_with(BTreeSet::new);
        }
        Some("privilege") => {
            props
                .privileges
                .get_or_insert_with(BTreeSet::new)
                .insert(name.to_owned());
        }
        _ => {}
    }
}

/// Merges a finished propstat's properties into the response, but only when its
/// status was a success (RFC 4918 §14.22: a `404` propstat lists absent props).
fn commit_propstat(
    propstat: &mut Option<(Option<u16>, Props)>,
    response: Option<&mut DavResponse>,
) {
    let Some((status, props)) = propstat.take() else {
        return;
    };
    let succeeded = status.is_none_or(|code| (200..300).contains(&code));
    if let (true, Some(response)) = (succeeded, response) {
        response.props.text.extend(props.text);
        response.props.resourcetype.extend(props.resourcetype);
        response.props.unauthenticated |= props.unauthenticated;
        if let Some(components) = props.components {
            response
                .props
                .components
                .get_or_insert_with(BTreeSet::new)
                .extend(components);
        }
        for (name, hrefs) in props.hrefs {
            response.props.hrefs.entry(name).or_default().extend(hrefs);
        }
        if let Some(privileges) = props.privileges {
            response
                .props
                .privileges
                .get_or_insert_with(BTreeSet::new)
                .extend(privileges);
        }
    }
}

/// An element's already-unprefixed local name, lowercased
/// (`D:calendar-home-set` → `calendar-home-set`).
fn local_name(local: LocalName<'_>) -> String {
    local.as_ref().to_ascii_lowercase()
}

/// Extracts the numeric code from an HTTP status line (`HTTP/1.1 200 OK` → 200).
fn parse_http_status(line: &str) -> Option<u16> {
    line.split_whitespace()
        .find_map(|token| token.parse::<u16>().ok())
        .filter(|code| (100..600).contains(code))
}

// The parser's tests outgrew this file once the privilege set joined it; they live in a
// sibling so this one stays under the line limit.
#[cfg(test)]
#[path = "dav_tests.rs"]
mod tests;
