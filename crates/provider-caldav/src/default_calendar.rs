//! Which listed calendar is the account's default: the one the server files new scheduling
//! messages in (RFC 6638 §9.2). A server that names none leaves every calendar unmarked.

use engine_core::{calendar::Calendar, dav_href::DavHref, ids::CalendarId};
use engine_provider::IgnoreConnectSteps;

use crate::{
    CalDavProvider,
    dav::MultiStatus,
    dav_ids::DavCalendarId,
    discovery::{follow, propfind_principal},
    error::CalDavError,
    request::SCHEDULE_INBOX_PROPFIND,
    target::Target,
    transport::{DavExecutor, DavMethod},
};

impl CalDavProvider {
    /// Marks the calendar of `calendars` the server names as its default.
    ///
    /// The principal is asked on every listing, since the user can change the default at the
    /// server. A store bound to another principal has no default of the user's, and a read that
    /// fails leaves the listing unmarked: the listing it follows has already succeeded, and
    /// a missing default is the answer for a server that offers none.
    pub(crate) async fn mark_default(&self, calendars: &mut [Calendar]) {
        let Some(principal) = self.principal.as_deref().filter(|_| !self.is_bound()) else {
            return;
        };
        let named = principal_default_calendar(self.executor.as_ref(), principal)
            .await
            .ok()
            .flatten();
        mark(calendars, named);
    }
}

/// Sets [`Calendar::is_default`] on the calendar `named` is the href of, and on none other.
fn mark(calendars: &mut [Calendar], named: Option<DavHref>) {
    let Some(named) = named else { return };
    let id = CalendarId::from(DavCalendarId::from(named));
    for calendar in calendars {
        calendar.is_default = calendar.id == id;
    }
}

/// Asks `principal` for the calendar the server files new scheduling messages in (RFC 6638
/// §9.2), as the canonical href of the collection; `None` when the server names none.
///
/// The principal is read first: Sabre and Nextcloud carry the property there. Otherwise the
/// scheduling inbox it names is asked, which is where the RFC defines the property.
///
/// # Errors
///
/// Returns [`CalDavError`] on a transport/HTTP failure or a redirect loop.
pub(crate) async fn principal_default_calendar(
    exec: &dyn DavExecutor,
    principal: &str,
) -> Result<Option<DavHref>, CalDavError> {
    let (response, at) = propfind_principal(exec, principal, &IgnoreConnectSteps).await?;
    if let Some(href) = schedule_default(exec, &at, &response) {
        return Ok(Some(href));
    }
    let Some(inbox) =
        first_href(&response, "schedule-inbox-url").and_then(|href| follow(exec, &at, href).ok())
    else {
        return Ok(None);
    };
    let answer = exec
        .send(
            DavMethod::Propfind,
            Target::Issued(&inbox),
            "0",
            SCHEDULE_INBOX_PROPFIND.to_owned(),
        )
        .await?
        .into_multistatus()?;
    Ok(schedule_default(exec, &inbox, &answer))
}

/// The first href `name` holds in a discovery response.
fn first_href<'a>(multistatus: &'a MultiStatus, name: &str) -> Option<&'a String> {
    multistatus
        .responses
        .iter()
        .find_map(|response| response.props.hrefs(name)?.first())
}

/// The collection the first `schedule-default-calendar-URL` a response names refers to,
/// resolved against the request `at` that returned it and read as every listed collection is.
fn schedule_default(
    exec: &dyn DavExecutor,
    at: &str,
    multistatus: &MultiStatus,
) -> Option<DavHref> {
    let href = first_href(multistatus, "schedule-default-calendar-url")?;
    exec.reader(&Target::Issued(at)).collection(href)
}

#[cfg(test)]
#[path = "default_calendar_tests.rs"]
mod tests;
