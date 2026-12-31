//! An importer without a replacement refuses every object. That a boxed or shared importer reaches
//! its adapter's replacement is in `calendar_tests` and `contact_tests`.

use async_trait::async_trait;
use engine_core::{
    error::FailureClass,
    ids::{AccountId, AddressBookId, CalendarId, ContactId, EventId},
    raw::{RawIcal, RawVcard},
    sync::SyncState,
    version::{ETag, RevisionTokens},
};

use super::{ContactReplacement, EventReplacement};
use crate::{
    ProviderError, ProviderResult,
    import::{
        CalendarImportLimits, CalendarImporter, ContactImport, ContactImportLimits,
        ContactImporter, EventImport, ImportedContact, ImportedEvent,
    },
};

fn account() -> AccountId {
    AccountId::try_from("acct").unwrap()
}

fn seen() -> RevisionTokens {
    RevisionTokens::from_etag(ETag::new("\"1\""))
}

fn events() -> Vec<EventReplacement> {
    ["a", "b"]
        .map(|name| {
            EventReplacement::new(
                EventImport::new(
                    RawIcal::new("SUMMARY:private"),
                    CalendarId::try_from("/cal/work/").unwrap(),
                ),
                EventId::try_from(format!("/cal/work/{name}.ics").as_str()).unwrap(),
                seen(),
            )
        })
        .to_vec()
}

fn cards() -> Vec<ContactReplacement> {
    ["a", "b"]
        .map(|name| {
            ContactReplacement::new(
                ContactImport::new(
                    RawVcard::new("FN:Private"),
                    AddressBookId::try_from("/card/u/friends/").unwrap(),
                ),
                ContactId::try_from(format!("/card/u/friends/{name}.vcf").as_str()).unwrap(),
                seen(),
            )
        })
        .to_vec()
}

/// An importer without a replacement.
struct ImportsOnly;

#[async_trait]
impl CalendarImporter for ImportsOnly {
    async fn calendar_import_limits(
        &self,
        _account: &AccountId,
        _calendar: &CalendarId,
    ) -> ProviderResult<CalendarImportLimits> {
        Ok(CalendarImportLimits::new())
    }

    async fn import_cursor(
        &self,
        _account: &AccountId,
        _calendar: &CalendarId,
    ) -> ProviderResult<SyncState> {
        Err(ProviderError::permanent("unused"))
    }

    async fn import_events(
        &self,
        _account: &AccountId,
        _batch: &[EventImport],
    ) -> Vec<ProviderResult<ImportedEvent>> {
        Vec::new()
    }
}

#[async_trait]
impl ContactImporter for ImportsOnly {
    async fn contact_import_limits(
        &self,
        _account: &AccountId,
        _book: &AddressBookId,
    ) -> ProviderResult<ContactImportLimits> {
        Ok(ContactImportLimits::new())
    }

    async fn import_cursor(
        &self,
        _account: &AccountId,
        _book: &AddressBookId,
    ) -> ProviderResult<SyncState> {
        Err(ProviderError::permanent("unused"))
    }

    async fn import_contacts(
        &self,
        _account: &AccountId,
        _batch: &[ContactImport],
    ) -> Vec<ProviderResult<ImportedContact>> {
        Vec::new()
    }
}

#[tokio::test]
async fn an_adapter_without_a_replacement_refuses_each_object() {
    let mut answers = ImportsOnly.replace_events(&account(), &events()).await;
    answers.extend(ImportsOnly.replace_contacts(&account(), &cards()).await);
    assert_eq!(answers.len(), 4);
    for answer in answers {
        let refused = answer.unwrap_err();
        assert_eq!(refused.class(), FailureClass::Permanent);
        assert!(!refused.requires_confirmation());
    }
}
