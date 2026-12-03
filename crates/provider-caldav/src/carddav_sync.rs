//! A CardDAV address book read: the `sync-collection` report where the server does it, the CTag
//! where it does not (`ctag_sync`). Kept beside [`CardDavProvider`], whose pass it is.

use engine_core::{contact::ContactCard, error::FailureClass, sync::SyncState};
use engine_provider::ScopeSync;

use crate::{
    CardDavProvider,
    carddav_ops::{contact_report, contact_update, fallback_contact_sync},
    ctag_sync::{is_ctag_cursor, refuses_sync_collection},
    error::CalDavError,
    multiget::fill_bodies,
    request::addressbook_multiget_report,
};

impl CardDavProvider {
    /// One contact pass on the inner cursor: the report where the server does it, the CTag
    /// where it does not. Whether the server's own cursor was refused rides along.
    pub(crate) async fn read_contacts(
        &self,
        cursor: Option<&SyncState>,
    ) -> Result<(ScopeSync<ContactCard>, bool), CalDavError> {
        if is_ctag_cursor(cursor) {
            let sync = self.by_ctag(cursor).await?;
            return Ok((sync, false));
        }
        let token = cursor.map_or("", SyncState::as_str);
        let mut recovered = false;
        let mut snapshot = token.is_empty();
        let mut report = match contact_report(self.executor.as_ref(), self.href(), token).await {
            Ok(report) if report.sync_token.is_some() => report,
            Err(error) if !snapshot && error.failure_class() == FailureClass::NeedsResync => {
                recovered = true;
                snapshot = true;
                contact_report(self.executor.as_ref(), self.href(), "").await?
            }
            Err(error) if !refuses_sync_collection(&error, snapshot) => return Err(error),
            // A refusal, or an answer without a sync-token: the server does not do the report.
            _ => return Ok((self.by_ctag(cursor).await?, cursor.is_some())),
        };
        fill_bodies(
            self.executor.as_ref(),
            &self.multigets,
            self.href(),
            &mut report,
            "address-data",
            addressbook_multiget_report,
        )
        .await?;
        let next = report
            .sync_token
            .as_deref()
            .map(SyncState::new)
            .ok_or_else(|| CalDavError::protocol("CardDAV sync response had no sync-token"))?;
        let update = contact_update(&report, &self.collection, self.writable, snapshot);
        Ok((ScopeSync::new(update, next), recovered))
    }

    async fn by_ctag(
        &self,
        cursor: Option<&SyncState>,
    ) -> Result<ScopeSync<ContactCard>, CalDavError> {
        fallback_contact_sync(
            self.executor.as_ref(),
            &self.multigets,
            &self.collection,
            self.writable,
            cursor,
        )
        .await
    }
}
