//! The scope names a discovered server may advertise for mail, calendars and contacts, and which of
//! them to ask for; and what a grant turned out to carry.
//!
//! The names are the ones `draft-ietf-mailmaint-oauth-public` standardises, with those of its
//! earlier revisions, which deployed servers still advertise. An issuer a host integrates by hand
//! has names of its own, and those are the host's to list.

use crate::AuthServerMetadata;

/// The scope that asks for a refresh token (RFC 6749 §1.5 / OIDC). Without it an access token
/// expires in an hour and the sign-in with it, so it is always requested.
const OFFLINE_ACCESS: &str = "offline_access";

/// One kind of data a host asks a server for, and the names a server may advertise for it.
struct Capability {
    /// The profile's names, matched on a scope's **last segment** so the URN form
    /// (`urn:ietf:params:oauth:scope:mail`), a bare `mail` and a URL form are all recognised.
    standard: &'static [&'static str],
    /// The protocol-named scopes of `draft-ietf-mailmaint-oauth-public-00` and `-01`, matched
    /// whole. Later revisions replaced them with the names above, and deployed servers still
    /// advertise them, so they are asked for only where the standard name is not offered.
    earlier_draft: &'static [&'static str],
}

/// Mail, as the account's protocol names it in the earlier drafts.
const fn mail(protocol: MailProtocol) -> Capability {
    Capability {
        standard: &["mail"],
        earlier_draft: match protocol {
            MailProtocol::Imap => &["imap", "smtp"],
            MailProtocol::Jmap => &["jmap"],
        },
    }
}

/// Calendars and contacts are asked for too: the account presents the same grant to CalDAV and
/// CardDAV, and contacts decide whether a sender's face appears beside their mail. A server
/// that advertises neither is unaffected, since the selection only asks for what it offers.
const CALENDARS: Capability = Capability {
    standard: &["calendars", "calendar"],
    earlier_draft: &["caldav"],
};
const CONTACTS: Capability = Capability {
    standard: &["contacts"],
    earlier_draft: &["carddav"],
};

/// Which protocol carries the account's mail, which decides the earlier drafts' mail scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailProtocol {
    /// IMAP for reading and SMTP submission for sending.
    Imap,
    /// JMAP for both.
    Jmap,
}

/// A use of an account that its mail grant reaches over DAV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DavUse {
    /// CalDAV.
    Calendars,
    /// CardDAV.
    Contacts,
}

/// Whether `requested` (the scopes a sign-in asked for) names `dav_use`: its standard name, or
/// the earlier drafts' `caldav`/`carddav`.
///
/// The **requested** set, not the granted one: a server may answer in its own vocabulary
/// (`urn:ietf:params:jmap:calendars` for a request naming
/// `urn:ietf:params:oauth:scope:calendars`, say), so the granted set says only
/// what was refused when it is written in the request's names. A grant that asked for no
/// calendar scope has no claim on a calendar server, whatever that server accepts: a server is not
/// relied on to refuse a token without the scope, so this check is the client's to make.
///
/// A sign-in that named no scope beyond `offline_access` is not refused: its issuer advertised
/// none, applies its own default grant (RFC 6749 §3.3), and said nothing either way, as
/// [`grants_mail_access`] reads the same case for mail.
#[must_use]
pub fn requests_dav_use(requested: &[String], dav_use: DavUse) -> bool {
    if requested.iter().all(|scope| scope == OFFLINE_ACCESS) {
        return true;
    }
    let capability = dav_capability(dav_use);
    requested.iter().any(|scope| {
        capability.standard.contains(&last_segment(scope))
            || capability.earlier_draft.contains(&scope.as_str())
    })
}

/// A scope's last segment: `mail` for `urn:ietf:params:oauth:scope:mail` and for `mail`.
fn last_segment(scope: &str) -> &str {
    scope.rsplit([':', '/']).next().unwrap_or(scope)
}

/// The advertised scopes that name `capability`: the standard names when any is offered, the
/// earlier drafts' otherwise. Never both, so a server offering the two forms shows one
/// permission per kind of data on its consent screen.
fn advertised<'a>(metadata: &'a AuthServerMetadata, capability: &Capability) -> Vec<&'a str> {
    let standard: Vec<&str> = metadata
        .scopes_supported
        .iter()
        .map(String::as_str)
        .filter(|scope| capability.standard.contains(&last_segment(scope)))
        .collect();
    if !standard.is_empty() {
        return standard;
    }
    metadata
        .scopes_supported
        .iter()
        .map(String::as_str)
        .filter(|scope| capability.earlier_draft.contains(scope))
        .collect()
}

/// Chooses the scopes to request from what the server advertises.
///
/// Always includes `offline_access` (no refresh token, no account an hour later). Beyond
/// that it requests **only** the advertised scopes naming mail, calendars or contacts, in the
/// order the server lists them; never the whole `scopes_supported` list, which on a real server
/// includes administration and other grants a mail client has no business holding.
///
/// A server that advertises no scopes at all gets `offline_access` alone and is left to apply
/// its own default grant, which is the RFC 6749 §3.3 behaviour.
#[must_use]
pub fn select_scopes(metadata: &AuthServerMetadata, protocol: MailProtocol) -> Vec<String> {
    let wanted: Vec<&str> = [mail(protocol), CALENDARS, CONTACTS]
        .iter()
        .flat_map(|capability| advertised(metadata, capability))
        .collect();
    let mut scopes = vec![OFFLINE_ACCESS.to_owned()];
    scopes.extend(
        metadata
            .scopes_supported
            .iter()
            .filter(|scope| *scope != OFFLINE_ACCESS && wanted.contains(&scope.as_str()))
            .cloned(),
    );
    scopes
}

/// Whether the selected scopes cover mail: the minimum for a usable mail account.
///
/// A server that advertises scopes but none that means mail would issue a token good for
/// nothing, and the failure would surface much later as an empty mailbox. Treat it as a server
/// whose sign-in cannot be discovered. A server advertising **no** scopes is a
/// different case (it applies its own default), so it passes.
///
/// An IMAP account needs the earlier drafts' `imap` **and** `smtp`: it reads over one and sends
/// over the other, and a token for only the first fails at the first message sent.
#[must_use]
pub fn grants_mail_access(
    metadata: &AuthServerMetadata,
    selected: &[String],
    protocol: MailProtocol,
) -> bool {
    let has = |name: &str| selected.iter().any(|scope| scope == name);
    metadata.scopes_supported.is_empty()
        || selected.iter().any(|scope| last_segment(scope) == "mail")
        || mail(protocol).earlier_draft.iter().all(|name| has(name))
}

/// Chooses the scopes to request for an account used for `uses` alone, at a calendar or address
/// book server signed in to on its own: `offline_access`, and the advertised names of each use,
/// as [`select_scopes`] chooses them. No mail scope, since the account has no mailbox.
#[must_use]
pub fn select_dav_scopes(metadata: &AuthServerMetadata, uses: &[DavUse]) -> Vec<String> {
    let wanted: Vec<&str> = uses
        .iter()
        .flat_map(|dav_use| advertised(metadata, dav_capability(*dav_use)))
        .collect();
    let mut scopes = vec![OFFLINE_ACCESS.to_owned()];
    scopes.extend(
        metadata
            .scopes_supported
            .iter()
            .filter(|scope| *scope != OFFLINE_ACCESS && wanted.contains(&scope.as_str()))
            .cloned(),
    );
    scopes
}

/// Whether `selected` asks for every one of `uses`: what a sign-in for them alone must cover. A
/// server advertising no scopes applies its own default, and passes, as [`grants_mail_access`]
/// reads the same case.
#[must_use]
pub fn grants_dav_access(
    metadata: &AuthServerMetadata,
    selected: &[String],
    uses: &[DavUse],
) -> bool {
    metadata.scopes_supported.is_empty()
        || uses
            .iter()
            .all(|dav_use| requests_dav_use(selected, *dav_use))
}

const fn dav_capability(dav_use: DavUse) -> &'static Capability {
    match dav_use {
        DavUse::Calendars => &CALENDARS,
        DavUse::Contacts => &CONTACTS,
    }
}

/// The scopes a grant actually carries, against what a host wanted.
///
/// A token response names the granted scope only when it **differs** from what was requested
/// (RFC 6749 §5.1), so an empty one means "you got what you asked for" and not "you got
/// nothing": the difference between a working account and one this type would report as broken.
/// Constructing it through [`GrantedScopes::from_response`] is what keeps that distinction in one
/// place instead of at every call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantedScopes(Vec<String>);

impl GrantedScopes {
    /// What the grant carries, from a token response's `scope` and the scopes that were asked
    /// for.
    ///
    /// `response_scope` empty ⇒ the request was granted as asked, so `requested` is the answer.
    #[must_use]
    pub fn from_response(response_scope: &str, requested: &[String]) -> Self {
        if response_scope.trim().is_empty() {
            return Self(requested.to_vec());
        }
        Self(
            response_scope
                .split_whitespace()
                .map(ToOwned::to_owned)
                .collect(),
        )
    }

    /// What a **refresh** response says the grant now carries, or `None` when it names nothing.
    ///
    /// A refresh sends no scope, which RFC 6749 §6 reads as the original grant, so a
    /// response that names none says "unchanged" and the stored set stands. Falling back to the
    /// requested set here, as [`from_response`](Self::from_response) does for an authorisation,
    /// would record the host's list of today over a grant issued before that list grew.
    #[must_use]
    pub fn from_refresh(response_scope: &str) -> Option<Self> {
        (!response_scope.trim().is_empty()).then(|| Self::from_response(response_scope, &[]))
    }

    /// Whether `other` carries the same scopes, in whatever order each server wrote them.
    #[must_use]
    pub fn same_as(&self, other: &[String]) -> bool {
        let mut mine: Vec<&String> = self.0.iter().collect();
        let mut theirs: Vec<&String> = other.iter().collect();
        mine.sort_unstable();
        mine.dedup();
        theirs.sort_unstable();
        theirs.dedup();
        mine == theirs
    }

    /// What was recorded for a grant a previous launch stored.
    #[must_use]
    pub fn from_stored(scopes: Vec<String>) -> Self {
        Self(scopes)
    }

    /// Whether the grant carries `scope`.
    #[must_use]
    pub fn grants(&self, scope: &str) -> bool {
        self.0.iter().any(|held| held == scope)
    }

    /// The ones in `wanted` this grant does not carry, in the order given.
    ///
    /// Empty means every wanted scope is held, which is the only shape a caller should treat as
    /// "nothing to ask for". A feature names the scope it needs and asks here, so adding a scope
    /// is one line at the feature rather than a new branch in a client.
    #[must_use]
    pub fn missing<'a>(&self, wanted: &[&'a str]) -> Vec<&'a str> {
        wanted
            .iter()
            .copied()
            .filter(|scope| !self.grants(scope))
            .collect()
    }

    /// The scopes themselves, for storing beside the grant.
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }
}

#[cfg(test)]
#[path = "scopes_tests.rs"]
mod tests;
