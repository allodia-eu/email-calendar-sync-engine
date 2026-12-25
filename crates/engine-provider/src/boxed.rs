//! `Box<dyn Provider>` and `Box<dyn ContactsProvider>` blanket implementations.
//!
//! Lets a host hold a provider adapter behind dynamic dispatch and still drive it
//! through the `engine-sync`/`engine-api` functions that are generic over
//! `P: Provider` / `P: ContactsProvider`.

use async_trait::async_trait;
use engine_core::{
    calendar::Event,
    contact::{AddressBook, ContactCard, ContactDraft, ContactPatch, ContactResource},
    ids::{AccountId, CalendarId, ContactId, EventId, ProviderKey, Uid},
    mail::{Mailbox, Message, MessageMetadata},
    raw::RawMime,
    sync::{MailboxWindows, SyncScope, SyncState, SyncWindow, Widening},
    time::Horizon,
};

use crate::{
    CalendarListing, CalendarSync, CalendarUserAddresses, CalendarWrites, ConnectionInfo,
    ContactDestination, ContactPhoto, ContactSourceSync, ContactWriteReceipt, ContactsProvider,
    Draft, DraftReceipt, EmailStream, EventDeletion, EventDraft, EventEdit, EventRsvp, EventWrite,
    EventWriteReceipt, HandOver, MailEdit, MailEditReceipt, MailboxEdit, MailboxEditReceipt,
    MailboxWrites, MessageReport, Provider, ProviderResult, ReportReceipt, ScopeSync,
    SenderIdentity, SenderIdentityId, SharedAccount, SourceStream, SubmissionReceipt,
};

/// A boxed provider is itself a [`Provider`], delegating every method to the box's
/// contents — including a `Box<dyn Provider>`, so a host can hold an adapter behind
/// dynamic dispatch.
///
/// The `engine-sync`/`engine-api` functions are generic over `P: Provider`, so a host
/// that picks a concrete adapter at runtime — e.g. a language binding choosing IMAP vs
/// JMAP from account config — needs this to drive them through a trait object. The
/// `?Sized` bound covers the trait-object case for *any* lifetime: a plain
/// `impl Provider for Box<dyn Provider>` is fixed to `'static` and is "not general
/// enough" once the boxed provider is driven from an async task. Kept here, not
/// special-cased in `engine-api` (`engine-api.md`). Every method delegates, so an inner
/// adapter's overrides (submission, calendar writes, a custom drain, …) are honored,
/// not the trait defaults.
#[async_trait]
impl<P: Provider + ?Sized> Provider for Box<P> {
    fn connection_info(&self) -> ConnectionInfo {
        (**self).connection_info()
    }

    fn mailbox_scope(&self, account: &AccountId) -> SyncScope {
        (**self).mailbox_scope(account)
    }

    fn email_scope(&self, account: &AccountId) -> SyncScope {
        (**self).email_scope(account)
    }

    async fn sync_mailboxes(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Mailbox>> {
        (**self).sync_mailboxes(account, cursor).await
    }

    fn default_sync_window(&self) -> SyncWindow {
        (**self).default_sync_window()
    }

    fn stream_email<'a>(
        &'a self,
        account: &'a AccountId,
        cursor: Option<&'a SyncState>,
        window: MailboxWindows,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        (**self).stream_email(account, cursor, window, fetch_batch, chunk_size)
    }

    fn mail_feed(&self, account: &AccountId) -> Option<Box<dyn crate::MailFeed + '_>> {
        (**self).mail_feed(account)
    }

    fn widen_email<'a>(
        &'a self,
        account: &'a AccountId,
        cursor: &'a SyncState,
        widening: &'a Widening,
        fetch_batch: usize,
        chunk_size: usize,
    ) -> EmailStream<'a> {
        (**self).widen_email(account, cursor, widening, fetch_batch, chunk_size)
    }

    async fn sync_email(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ScopeSync<Message>> {
        (**self).sync_email(account, cursor).await
    }

    async fn submit_email(
        &self,
        account: &AccountId,
        draft: &Draft,
        hand_over: &HandOver<'_>,
    ) -> ProviderResult<SubmissionReceipt> {
        (**self).submit_email(account, draft, hand_over).await
    }

    async fn file_sent_copy(
        &self,
        account: &AccountId,
        draft: &Draft,
    ) -> ProviderResult<ProviderKey> {
        (**self).file_sent_copy(account, draft).await
    }

    async fn put_draft(
        &self,
        account: &AccountId,
        draft: &Draft,
        replacing: Option<&ProviderKey>,
        metadata: &MessageMetadata,
    ) -> ProviderResult<DraftReceipt> {
        (**self)
            .put_draft(account, draft, replacing, metadata)
            .await
    }

    async fn delete_draft(&self, account: &AccountId, draft: &ProviderKey) -> ProviderResult<()> {
        (**self).delete_draft(account, draft).await
    }

    async fn edit_mail(
        &self,
        account: &AccountId,
        edit: &MailEdit,
    ) -> ProviderResult<MailEditReceipt> {
        (**self).edit_mail(account, edit).await
    }

    async fn fetch_message_source(
        &self,
        account: &AccountId,
        message: &Message,
    ) -> ProviderResult<RawMime> {
        (**self).fetch_message_source(account, message).await
    }

    fn fetch_message_sources<'a>(
        &'a self,
        account: &'a AccountId,
        messages: &'a [Message],
    ) -> SourceStream<'a> {
        (**self).fetch_message_sources(account, messages)
    }

    fn message_rebuilder(&self) -> Option<&dyn crate::MessageRebuilder> {
        (**self).message_rebuilder()
    }

    async fn report_message(
        &self,
        account: &AccountId,
        report: &MessageReport,
    ) -> ProviderResult<ReportReceipt> {
        (**self).report_message(account, report).await
    }

    async fn sender_identities(&self, account: &AccountId) -> ProviderResult<Vec<SenderIdentity>> {
        (**self).sender_identities(account).await
    }

    async fn set_sender_name(
        &self,
        account: &AccountId,
        identity: &SenderIdentityId,
        name: &str,
    ) -> ProviderResult<()> {
        (**self).set_sender_name(account, identity, name).await
    }

    async fn list_shared_accounts(&self) -> ProviderResult<Vec<SharedAccount>> {
        (**self).list_shared_accounts().await
    }

    async fn resolve_shared_account(&self, address: &str) -> ProviderResult<SharedAccount> {
        (**self).resolve_shared_account(address).await
    }

    #[cfg(feature = "import")]
    fn mail_importer(&self) -> Option<&dyn crate::import::MailImporter> {
        (**self).mail_importer()
    }

    fn vacation(&self) -> Option<&dyn crate::Vacation> {
        (**self).vacation()
    }

    fn free_busy(&self) -> Option<&dyn crate::FreeBusy> {
        (**self).free_busy()
    }

    fn rooms(&self) -> Option<&dyn crate::Rooms> {
        (**self).rooms()
    }

    fn mail_rules(&self) -> Option<&dyn crate::MailRules> {
        (**self).mail_rules()
    }

    fn mail_labels(&self) -> Option<&dyn crate::MailLabels> {
        (**self).mail_labels()
    }

    #[cfg(feature = "import")]
    fn rules_importer(&self) -> Option<&dyn crate::import::RulesImporter> {
        (**self).rules_importer()
    }

    #[cfg(feature = "import")]
    fn calendar_importer(&self) -> Option<&dyn crate::import::CalendarImporter> {
        (**self).calendar_importer()
    }

    fn calendar_collections(&self) -> Option<&dyn crate::CalendarCollections> {
        (**self).calendar_collections()
    }

    #[cfg(feature = "import")]
    fn contact_importer(&self) -> Option<&dyn crate::import::ContactImporter> {
        (**self).contact_importer()
    }

    fn address_book_collections(&self) -> Option<&dyn crate::AddressBookCollections> {
        (**self).address_book_collections()
    }
}

/// The calendar-sync half, delegated for the same reason and under the same `?Sized` bound
/// as the [`Provider`] impl above.
#[async_trait]
impl<P: CalendarSync + ?Sized> CalendarSync for Box<P> {
    fn calendar_scope(&self, account: &AccountId) -> SyncScope {
        (**self).calendar_scope(account)
    }

    fn event_scope(&self, account: &AccountId, calendar: &CalendarId) -> SyncScope {
        (**self).event_scope(account, calendar)
    }

    async fn sync_calendars(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<CalendarListing> {
        (**self).sync_calendars(account, cursor).await
    }

    async fn sync_events(
        &self,
        account: &AccountId,
        calendar: &CalendarId,
        cursor: Option<&SyncState>,
        window: Horizon,
    ) -> ProviderResult<ScopeSync<Event>> {
        (**self)
            .sync_events(account, calendar, cursor, window)
            .await
    }
}

/// The calendar-write half, delegated for the same reason and under the same `?Sized`
/// bound as the [`Provider`] impl above: a boxed adapter's overrides must be the ones
/// that run, never the rejecting defaults.
#[async_trait]
impl<P: CalendarWrites + ?Sized> CalendarWrites for Box<P> {
    async fn create_event(
        &self,
        account: &AccountId,
        draft: &EventDraft,
    ) -> ProviderResult<EventWriteReceipt> {
        (**self).create_event(account, draft).await
    }

    async fn patch_event(
        &self,
        account: &AccountId,
        base: &Event,
        edit: &EventEdit,
    ) -> ProviderResult<EventWriteReceipt> {
        (**self).patch_event(account, base, edit).await
    }

    async fn put_event(
        &self,
        account: &AccountId,
        write: &EventWrite,
    ) -> ProviderResult<EventWriteReceipt> {
        (**self).put_event(account, write).await
    }

    fn new_event_id(&self, calendar: &CalendarId, uid: &Uid) -> ProviderResult<EventId> {
        (**self).new_event_id(calendar, uid)
    }

    async fn rsvp_event(
        &self,
        account: &AccountId,
        base: &Event,
        rsvp: &EventRsvp,
    ) -> ProviderResult<EventWriteReceipt> {
        (**self).rsvp_event(account, base, rsvp).await
    }

    async fn delete_event(
        &self,
        account: &AccountId,
        base: Option<&Event>,
        deletion: &EventDeletion,
    ) -> ProviderResult<()> {
        (**self).delete_event(account, base, deletion).await
    }

    async fn calendar_user_addresses(
        &self,
        account: &AccountId,
    ) -> ProviderResult<CalendarUserAddresses> {
        (**self).calendar_user_addresses(account).await
    }
}

/// The folder-write half, delegated for the same reason as [`CalendarWrites`] above.
#[async_trait]
impl<P: MailboxWrites + ?Sized> MailboxWrites for Box<P> {
    async fn edit_mailbox(
        &self,
        account: &AccountId,
        edit: &MailboxEdit,
    ) -> ProviderResult<MailboxEditReceipt> {
        (**self).edit_mailbox(account, edit).await
    }
}

/// A boxed contacts adapter is itself a [`ContactsProvider`], for the same reason
/// its [`Provider`] counterpart above exists: `engine-sync`/`engine-api`'s contact
/// entry points are generic over a **sized** `P: ContactsProvider`, so a host that
/// resolves its adapter at runtime — CardDAV vs JMAP, decided by account config —
/// cannot reach them through a trait object without this.
///
/// Delegation matters more here than anywhere else in this file: **every method of
/// [`ContactsProvider`] has a default body that returns an error**, so a forwarding
/// impl that missed one would not fail to compile — it would silently answer
/// "provider does not support contact sync" for an adapter that supports it
/// perfectly well. Each method below therefore forwards, and the tests assert it.
#[async_trait]
impl<P: ContactsProvider + ?Sized> ContactsProvider for Box<P> {
    fn address_book_scope(&self, account: &AccountId) -> SyncScope {
        (**self).address_book_scope(account)
    }

    fn contact_scope(&self, account: &AccountId) -> SyncScope {
        (**self).contact_scope(account)
    }

    fn contact_destination(&self) -> Option<ContactDestination> {
        (**self).contact_destination()
    }

    async fn sync_address_books(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<AddressBook>> {
        (**self).sync_address_books(account, cursor).await
    }

    async fn sync_contacts(
        &self,
        account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<ContactCard>> {
        (**self).sync_contacts(account, cursor).await
    }

    async fn fetch_contact(
        &self,
        account: &AccountId,
        contact: &ContactId,
    ) -> ProviderResult<ContactCard> {
        (**self).fetch_contact(account, contact).await
    }

    async fn create_contact(
        &self,
        account: &AccountId,
        draft: &ContactDraft,
    ) -> ProviderResult<ContactWriteReceipt> {
        (**self).create_contact(account, draft).await
    }

    async fn patch_contact(
        &self,
        account: &AccountId,
        base: &ContactCard,
        patch: &ContactPatch,
    ) -> ProviderResult<ContactWriteReceipt> {
        (**self).patch_contact(account, base, patch).await
    }

    async fn delete_contact(&self, account: &AccountId, base: &ContactCard) -> ProviderResult<()> {
        (**self).delete_contact(account, base).await
    }

    async fn fetch_contact_photo(
        &self,
        account: &AccountId,
        card: &ContactCard,
        media: &ContactResource,
    ) -> ProviderResult<Option<ContactPhoto>> {
        (**self).fetch_contact_photo(account, card, media).await
    }
}

#[cfg(test)]
#[path = "boxed_contacts_tests.rs"]
mod contacts_tests;

#[cfg(test)]
#[path = "boxed_feed_tests.rs"]
mod feed_tests;
#[cfg(test)]
#[path = "boxed_free_busy_tests.rs"]
mod free_busy_tests;
#[cfg(test)]
#[path = "boxed_report_tests.rs"]
mod report_tests;
