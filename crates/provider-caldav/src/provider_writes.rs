//! The calendar write verbs of [`CalDavProvider`]: each names its event by the canonical href of
//! the id it was given, whatever spelling the host kept it in.

use async_trait::async_trait;
use engine_core::{
    calendar::Event,
    ids::{AccountId, CalendarId, EventId, Uid},
};
use engine_provider::{
    CalendarUserAddresses, CalendarWrites, EventDeletion, EventDraft, EventEdit, EventRsvp,
    EventWrite, EventWriteReceipt, ProviderResult,
};

use crate::{CalDavProvider, discovery, provider::CALDAV_RSVP};

#[async_trait]
impl CalendarWrites for CalDavProvider {
    /// Mints the href from the draft's `UID` inside the calendar the draft names, then `PUT`s
    /// the built document there.
    async fn create_event(
        &self,
        _account: &AccountId,
        draft: &EventDraft,
    ) -> ProviderResult<EventWriteReceipt> {
        engine_provider::refuse_native_conference(draft.conference.as_ref())?;
        let href = self.minted(&draft.calendar, &draft.uid)?;
        crate::write::create_event(self.executor.as_ref(), href, draft)
            .await
            .map_err(|err| err.into_write_error("writing an event"))
    }

    async fn patch_event(
        &self,
        _account: &AccountId,
        base: &Event,
        edit: &EventEdit,
    ) -> ProviderResult<EventWriteReceipt> {
        edit.refuse_conference_on_occurrence()?;
        engine_provider::refuse_native_conference(
            edit.patch
                .conference_edit()
                .and_then(engine_provider::ConferenceEdit::adds),
        )?;
        Ok(crate::write::patch_event(self.executor.as_ref(), base, edit).await?)
    }

    async fn put_event(
        &self,
        _account: &AccountId,
        write: &EventWrite,
    ) -> ProviderResult<EventWriteReceipt> {
        crate::write::put_event(self.executor.as_ref(), write)
            .await
            .map_err(|err| err.into_write_error("writing an event"))
    }

    /// [`event_href`](CalDavProvider::event_href), the rule every create here uses.
    fn new_event_id(&self, calendar: &CalendarId, uid: &Uid) -> ProviderResult<EventId> {
        Ok(self.event_href(calendar, uid)?)
    }

    async fn rsvp_event(
        &self,
        _account: &AccountId,
        base: &Event,
        rsvp: &EventRsvp,
    ) -> ProviderResult<EventWriteReceipt> {
        CALDAV_RSVP.accept(rsvp)?;
        Ok(crate::write::rsvp_event(
            self.executor.as_ref(),
            base,
            rsvp,
            self.capabilities.calendar_scheduling(),
        )
        .await?)
    }

    async fn delete_event(
        &self,
        _account: &AccountId,
        base: Option<&Event>,
        deletion: &EventDeletion,
    ) -> ProviderResult<()> {
        Ok(crate::write::delete_event(self.executor.as_ref(), base, deletion).await?)
    }

    /// The principal's `calendar-user-address-set`: kept from discovery when it read the
    /// principal, otherwise asked of the principal now. Unknown when the server named none.
    ///
    /// In a shared store the user may only read, the answer is `NotEnabled`: they schedule as
    /// nobody there, whatever the owner's principal lists (`engine_provider::calendar_user`).
    /// Whether they may write is read off the home's calendars, one listing, asked only when
    /// the owner's set names anyone.
    async fn calendar_user_addresses(
        &self,
        _account: &AccountId,
    ) -> ProviderResult<CalendarUserAddresses> {
        if let Some(addresses) = &self.addresses {
            if self.is_bound() && !addresses.addresses().is_empty() {
                let listed = discovery::list_calendars(self.executor.as_ref(), self.home()).await?;
                if !listed
                    .iter()
                    .any(|(calendar, ..)| calendar.access.may_write)
                {
                    return Ok(CalendarUserAddresses::NotEnabled);
                }
            }
            return Ok(addresses.clone());
        }
        let Some(principal) = &self.principal else {
            return Ok(CalendarUserAddresses::Unknown);
        };
        Ok(discovery::principal_addresses(self.executor.as_ref(), principal).await?)
    }
}
