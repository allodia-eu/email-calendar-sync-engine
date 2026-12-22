//! Google People contact, suggested-person, directory, and group sources.

use async_trait::async_trait;
use engine_core::{
    contact::{AddressBook, ContactCard, ContactDraft, ContactKind, ContactPatch},
    error::FailureClass,
    ids::{AccountId, ContactId},
    sync::{SyncScope, SyncState, SyncUpdate},
};
use engine_provider::{
    CalendarSync, CalendarWrites, Capabilities, ConnectionInfo, ContactDestination, ContactPhoto,
    ContactSourceSync, ContactWriteReceipt, ContactsProvider, Provider, ProviderResult, ScopeSync,
    WriteGuard,
};
use serde_json::Value;

use crate::{
    contact_normalize,
    contact_photo::sized_photo_url,
    contact_source::{
        GoogleContactSource, contact_id, is_source_absent, person_fields, provider_key,
        require_owned, supported_fields,
    },
    contact_write,
    error::GoogleError,
    transport::{GoogleClient, encode_query_value},
    write_outcome::unread_answer,
};

/// Google People adapter bound to one source.
pub struct GoogleContactProvider {
    client: GoogleClient,
    source: GoogleContactSource,
    capabilities: Capabilities,
}

impl core::fmt::Debug for GoogleContactProvider {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("GoogleContactProvider")
            .field("source", &self.source)
            .field("capabilities", &self.capabilities)
            .finish_non_exhaustive()
    }
}

impl GoogleContactProvider {
    /// Binds to owned connections.
    #[must_use]
    pub fn connections(client: GoogleClient) -> Self {
        Self::new(client, GoogleContactSource::Connections)
    }

    /// Binds to Other Contacts.
    #[must_use]
    pub fn other_contacts(client: GoogleClient) -> Self {
        Self::new(client, GoogleContactSource::OtherContacts)
    }

    /// Binds to the Workspace directory.
    #[must_use]
    pub fn directory(client: GoogleClient) -> Self {
        Self::new(client, GoogleContactSource::Directory)
    }

    /// Binds to contact groups.
    #[must_use]
    pub fn groups(client: GoogleClient) -> Self {
        Self::new(client, GoogleContactSource::Groups)
    }

    fn new(client: GoogleClient, source: GoogleContactSource) -> Self {
        let mut capabilities = Capabilities::none()
            .with_changes_recorded()
            .with_contacts()
            .with_contact_photos();
        if source == GoogleContactSource::Connections {
            capabilities = capabilities.with_contact_writes(WriteGuard::Enforced);
        }
        if source == GoogleContactSource::Groups {
            capabilities = capabilities.with_contact_groups();
        }
        Self {
            client,
            source,
            capabilities,
        }
    }

    fn page_url(&self, page_token: Option<&str>, sync_token: Option<&str>) -> String {
        let mut url = self.client.people_url(&self.source.path());
        if let Some(token) = sync_token {
            url = format!("{url}&syncToken={}", encode_query_value(token));
        }
        if let Some(token) = page_token {
            url = format!("{url}&pageToken={}", encode_query_value(token));
        }
        url
    }

    async fn source_sync(
        &self,
        cursor: Option<&SyncState>,
    ) -> Result<ContactSourceSync<ContactCard>, GoogleError> {
        // contactGroups.list has pagination but no incremental sync-token contract.
        // Its stable sentinel is only a store cursor: every pass remains a snapshot.
        let delta_cursor = self.source.is_incremental().then_some(cursor).flatten();
        let mut cursor_recovered = false;
        let mut is_delta = delta_cursor.is_some();
        let mut active_sync_token = delta_cursor.map(SyncState::as_str);
        let mut url = self.page_url(None, active_sync_token);
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        loop {
            let page = match self.client.get(&url).await {
                Ok(page) => page,
                Err(error)
                    if active_sync_token.is_some()
                        && changed.is_empty()
                        && error.failure_class() == FailureClass::NeedsResync =>
                {
                    cursor_recovered = true;
                    is_delta = false;
                    active_sync_token = None;
                    url = self.client.people_url(&self.source.path());
                    continue;
                }
                // An optional source may be refused by *shape* as well as by permission:
                // a consumer account has no Workspace directory, and
                // `people:listDirectoryPeople` answers `400 FAILED_PRECONDITION`
                // ("Must be a G Suite domain user"), never `403`. Both mean "this source
                // does not exist for this account", so both degrade rather than fail the
                // sync.
                //
                // The `400` arm keys on `FAILED_PRECONDITION` specifically, **not** on
                // the bare status: People also answers `400 INVALID_ARGUMENT` when a
                // request is simply wrong (an unsupported `readMask` field), and
                // degrading that would turn a permanent adapter bug into a silently
                // empty address book.
                Err(error) if !self.source.writable() && is_source_absent(&error) => {
                    return Ok(ContactSourceSync::Unavailable(
                        engine_provider::ContactUnavailable {
                            reason: "Google People source unavailable for this account".into(),
                        },
                    ));
                }
                Err(error) => return Err(error),
            };
            let entries = match page.get(self.source.page_key()).and_then(Value::as_array) {
                Some(entries) => entries.as_slice(),
                // A People page with nothing to report **omits the collection key
                // entirely** — a quiet incremental sync answers exactly
                // `{"nextSyncToken": "…"}`. That is the steady state, not a malformed
                // page, so it must read as "no entries" and advance the cursor. Only a
                // page that proves itself well-formed by carrying a cursor may be read
                // this way; one with neither collection nor token is malformed and must
                // not advance anything (a token-less source like `contactGroups` is
                // therefore still strict, so a bad page can never empty the store).
                None if self.source.is_incremental() && page.get("nextSyncToken").is_some() => &[],
                None => {
                    return Err(GoogleError::protocol(format!(
                        "Google contact page missing {}",
                        self.source.page_key()
                    )));
                }
            };
            for value in entries {
                if contact_normalize::deleted(value) {
                    if let Some(id) = value.get("resourceName").and_then(Value::as_str) {
                        removed.push(provider_key(id)?);
                    }
                } else if self.source == GoogleContactSource::Groups {
                    changed.push(contact_normalize::group_card(
                        value,
                        self.source.address_book(),
                    )?);
                } else {
                    changed.push(contact_normalize::person(
                        value,
                        self.source.address_book(),
                        self.source.source_class(),
                        self.source.writable(),
                    )?);
                }
            }
            if let Some(next) = page.get("nextPageToken").and_then(Value::as_str) {
                url = self.page_url(Some(next), active_sync_token);
                continue;
            }
            let next = if self.source == GoogleContactSource::Groups {
                "google-groups-snapshot"
            } else {
                page.get("nextSyncToken")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        GoogleError::protocol("Google contact page missing nextSyncToken")
                    })?
            };
            let update = if is_delta {
                SyncUpdate::delta(changed, removed)
            } else {
                let present = changed.iter().map(|card| card.id.key().clone()).collect();
                SyncUpdate::snapshot(changed, present)
            };
            return Ok(ContactSourceSync::Available {
                sync: ScopeSync::new(update, SyncState::new(next)),
                cursor_recovered,
            });
        }
    }
}

#[async_trait]
impl Provider for GoogleContactProvider {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo {
            http_version: self.client.http_version(),
            tls_version: self.client.tls_version(),
            ..ConnectionInfo::new(self.capabilities)
        }
    }
}

impl CalendarSync for GoogleContactProvider {}

impl engine_provider::MailboxWrites for GoogleContactProvider {}
impl CalendarWrites for GoogleContactProvider {}

#[async_trait]
impl ContactsProvider for GoogleContactProvider {
    fn address_book_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::GoogleContactSourceList {
            account: account.clone(),
        }
    }

    fn contact_scope(&self, account: &AccountId) -> SyncScope {
        match self.source {
            GoogleContactSource::Connections => SyncScope::GoogleContacts {
                account: account.clone(),
            },
            GoogleContactSource::OtherContacts => SyncScope::GoogleOtherContacts {
                account: account.clone(),
            },
            GoogleContactSource::Directory => SyncScope::GoogleDirectoryPeople {
                account: account.clone(),
            },
            GoogleContactSource::Groups => SyncScope::GoogleContactGroups {
                account: account.clone(),
            },
        }
    }

    fn contact_destination(&self) -> Option<ContactDestination> {
        self.source.writable().then(|| ContactDestination {
            address_book: self.source.address_book(),
            source_class: self.source.source_class(),
            writable: true,
            write_guard: Some(WriteGuard::Enforced),
            supported_fields: supported_fields(),
        })
    }

    async fn sync_address_books(
        &self,
        _account: &AccountId,
        _cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<AddressBook>> {
        let books = contact_normalize::source_books();
        let present = books.iter().map(|book| book.id.key().clone()).collect();
        Ok(ContactSourceSync::Available {
            sync: ScopeSync::new(
                SyncUpdate::snapshot(books, present),
                SyncState::new("google-contact-sources"),
            ),
            cursor_recovered: false,
        })
    }

    async fn sync_contacts(
        &self,
        _account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<ContactCard>> {
        Ok(self.source_sync(cursor).await?)
    }

    async fn fetch_contact(
        &self,
        _account: &AccountId,
        contact: &ContactId,
    ) -> ProviderResult<ContactCard> {
        let value = self
            .client
            .get(&self.client.people_url(&format!(
                "/v1/{}?personFields={}",
                contact.as_str(),
                person_fields()
            )))
            .await?;
        Ok(contact_normalize::person(
            &value,
            self.source.address_book(),
            self.source.source_class(),
            self.source.writable(),
        )?)
    }

    async fn create_contact(
        &self,
        _account: &AccountId,
        draft: &ContactDraft,
    ) -> ProviderResult<ContactWriteReceipt> {
        require_owned(self.source)?;
        if draft.card.kind != ContactKind::Individual {
            return Err(GoogleError::protocol(
                "Google People owned contacts support only individual cards",
            )
            .into());
        }
        let value = self
            .client
            .post(
                &self.client.people_url(&format!(
                    "/v1/people:createContact?personFields={}",
                    person_fields()
                )),
                "application/json",
                contact_write::create_body(draft)?,
            )
            .await
            .map_err(GoogleError::into_write_error)?
            .ok_or_else(|| unread_answer("createContact returned no person"))?;
        let name = value
            .get("resourceName")
            .and_then(Value::as_str)
            .ok_or_else(|| unread_answer("created person missing resourceName"))?;
        Ok(ContactWriteReceipt::new(contact_id(name).map_err(
            |error| unread_answer(&error.to_string()).with_source(error),
        )?))
    }

    async fn patch_contact(
        &self,
        _account: &AccountId,
        base: &ContactCard,
        patch: &ContactPatch,
    ) -> ProviderResult<ContactWriteReceipt> {
        require_owned(self.source)?;
        let fields = contact_write::update_fields(patch)?;
        if fields.is_empty() {
            return Ok(ContactWriteReceipt::new(base.id.clone()));
        }
        let answer = self
            .client
            .patch(
                &self.client.people_url(&format!(
                    "/v1/{}:updateContact?updatePersonFields={fields}&personFields={}",
                    base.id.as_str(),
                    person_fields()
                )),
                "application/json",
                base.revisions
                    .etag
                    .as_ref()
                    .map(engine_core::version::ETag::as_str),
                contact_write::patch_body(base, patch)?,
            )
            .await;
        GoogleError::optional_answer(answer)?;
        Ok(ContactWriteReceipt::new(base.id.clone()))
    }

    async fn delete_contact(&self, _account: &AccountId, base: &ContactCard) -> ProviderResult<()> {
        require_owned(self.source)?;
        match self
            .client
            .delete(
                &self
                    .client
                    .people_url(&format!("/v1/{}:deleteContact", base.id.as_str())),
                base.revisions
                    .etag
                    .as_ref()
                    .map(engine_core::version::ETag::as_str),
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(gone) if gone.says_gone() => Ok(()),
            Err(error) => Err(error.into_write_error()),
        }
    }

    async fn fetch_contact_photo(
        &self,
        _account: &AccountId,
        _card: &ContactCard,
        media: &engine_core::contact::ContactResource,
    ) -> ProviderResult<Option<ContactPhoto>> {
        let bytes = match self.client.get_bytes(&sized_photo_url(&media.uri)).await {
            Ok(bytes) => bytes,
            // A People photo URL that no longer resolves is a person without a
            // picture, not a broken sync.
            Err(GoogleError::Status {
                status: 404 | 410, ..
            }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok(Some(ContactPhoto::new(
            bytes,
            media.media_type.clone(),
            media
                .fingerprint
                .clone()
                .unwrap_or_else(|| media.uri.clone()),
        )))
    }
}
