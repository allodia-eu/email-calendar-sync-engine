//! Creating a calendar over CalDAV: `MKCALENDAR` (RFC 4791 §5.3.1), then the new collection read
//! back as the listing reads one.
//!
//! - **The client names the collection, and names it afresh each time.** The name a person sees is
//!   the `displayname`; the path segment is the client's to choose, and it is a fresh unique token,
//!   so creating "Work" twice makes two calendars, as on every other target. A create whose answer
//!   was lost is "may be stored" (`CalDavError::after_write`), found in the list.
//! - **Every property goes in the one request.** RFC 4791 makes `MKCALENDAR` all or nothing: a
//!   property the server cannot set fails the whole request. Stalwart, SabreDAV and Nextcloud each
//!   set the name, the description and the Apple `calendar-color` (surveyed live).
//! - **The answer is the calendar as the server holds it**, read back with the listing's own
//!   `PROPFIND`, so a value the server rewrote or dropped shows as it is stored.
//! - **A server may file the calendar elsewhere.** Yahoo makes it under a number of its own,
//!   whatever the request named, and says nothing of where (YAHOO-21). So the home is listed before
//!   the create, and where the read-back finds nothing at the requested address, the calendar made
//!   is the one the home did not hold before (of several, the one of its name).

use std::hash::{BuildHasher, Hasher};

use async_trait::async_trait;
use engine_core::{calendar::Calendar, dav_href::DavHref, ids::AccountId};
use engine_provider::{CalendarCollections, NewCalendar, ProviderError, ProviderResult};

use crate::{
    CalDavProvider,
    calendar::calendar_from_response,
    request::{CALENDAR_LIST_PROPFIND, mkcalendar},
    target::Target,
    transport::{DavMethod, Precondition, WriteRequest},
};

#[async_trait]
impl CalendarCollections for CalDavProvider {
    async fn create_calendar(
        &self,
        _account: &AccountId,
        new: &NewCalendar,
    ) -> ProviderResult<Calendar> {
        // What the home holds now, to tell the new calendar by if the server files it elsewhere.
        let before = self.home_calendars().await.ok();
        let href = DavHref::collection(
            &format!("{}/{}/", self.home().trim_end_matches('/'), fresh_segment()),
            &self.executor().href_context(),
        )
        .map_err(|_| {
            ProviderError::invalid_state("the calendar home is not a collection's href")
        })?;
        self.executor()
            .send_write(WriteRequest {
                method: DavMethod::Mkcalendar,
                href: href.clone().into(),
                content_type: Some("application/xml; charset=utf-8"),
                precondition: Precondition::None,
                body: mkcalendar(&new.name, new.description.as_deref(), new.color.as_deref()),
            })
            .await
            .and_then(crate::response::HttpResponse::into_write_etag)
            .map_err(|err| err.content_free("creating a calendar"))?;
        // Created: a failure from here on must not read as "not created", or a retry makes a
        // second calendar.
        let created = || {
            ProviderError::needs_confirmation(
                "creating a calendar: it was created and could not be read back; find it in the \
                 calendar list",
            )
        };
        let target = Target::Href(&href);
        let answer = self
            .executor()
            .send(
                DavMethod::Propfind,
                target,
                "0",
                CALENDAR_LIST_PROPFIND.to_owned(),
            )
            .await
            .map_err(|_| created())?;
        let here = match answer.status {
            404 => Vec::new(),
            _ => calendars_in(
                &answer
                    .into_listing(&self.executor().reader(&target))
                    .map_err(|_| created())?,
            ),
        };
        if let Some(calendar) = here.into_iter().next() {
            return Ok(calendar);
        }
        let before = before.ok_or_else(created)?;
        let after = self.home_calendars().await.map_err(|_| created())?;
        // The one calendar the home did not hold before; of several, the one of this name, in
        // case another client made one meanwhile. A server may rewrite the name, so it only
        // chooses among several.
        let mut made: Vec<Calendar> = after
            .into_iter()
            .filter(|calendar| !before.iter().any(|held| held.id == calendar.id))
            .collect();
        if made.len() > 1 {
            made.retain(|calendar| calendar.name == new.name);
        }
        match <[Calendar; 1]>::try_from(made) {
            Ok([calendar]) => Ok(calendar),
            Err(_) => Err(created()),
        }
    }
}

impl CalDavProvider {
    /// The calendars the home lists.
    async fn home_calendars(&self) -> Result<Vec<Calendar>, crate::error::CalDavError> {
        let home = DavHref::collection(self.home(), &self.executor().href_context())
            .map_err(|_| crate::error::CalDavError::protocol("the calendar home is no href"))?;
        let target = Target::Href(&home);
        let listing = self
            .executor()
            .send(
                DavMethod::Propfind,
                target,
                "1",
                CALENDAR_LIST_PROPFIND.to_owned(),
            )
            .await?
            .into_listing(&self.executor().reader(&target))?;
        Ok(calendars_in(&listing))
    }
}

/// The calendars a listing holds, as the calendar list reads them.
fn calendars_in(listing: &crate::dav::MultiStatus) -> Vec<Calendar> {
    listing
        .responses
        .iter()
        .filter(|response| response.props.is_calendar())
        .filter_map(|response| calendar_from_response(response).ok())
        .collect()
}

/// A path segment no earlier create chose (a calendar's or an address book's): 128 bits from two
/// hashers the standard library seeds from the operating system's randomness, mixed with the clock.
/// Unique, not secret, and free of anything a host said.
pub(crate) fn fresh_segment() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let draw = |salt: u64| {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u64(salt);
        hasher.finish()
    };
    format!("{:016x}{:016x}", draw(1), draw(2))
}

#[cfg(test)]
#[path = "calendar_create_tests.rs"]
mod tests;
