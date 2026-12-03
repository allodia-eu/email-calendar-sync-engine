//! CardDAV address-book discovery, RFC 6578 sync, and conditional writes.

use std::collections::BTreeSet;

use async_trait::async_trait;
use engine_core::{
    contact::{
        AddressBook, ContactCard, ContactDraft, ContactPatch, ContactResource, ContactSourceClass,
        VcardVersion,
    },
    dav_href::DavHref,
    ids::{AccountId, AddressBookId, ContactId},
    sync::{SyncScope, SyncState, SyncUpdate},
};
use engine_provider::{
    CalendarSync, CalendarWrites, Capabilities, ConnectObserver, ConnectStep, ConnectionInfo,
    ContactDestination, ContactPhoto, ContactSourceSync, ContactUnavailable, ContactWriteReceipt,
    ContactsProvider, Provider, ProviderResult, ScopeSync, SharedAccount, SharedAccounts,
    WriteGuard,
};

use crate::{
    carddav_config::CardDavConfig,
    carddav_ops::{
        ADDRESSBOOK, advertised_classes, bind_collection, decode_data_uri, discover_home,
        list_address_books, new_card, normalize_response, require_writable, supported_fields,
    },
    carddav_shared::discover_shared_home,
    dav_endpoint::{DavEndpoint, DavEndpointConfig, Discovered, Settled},
    dav_ids::{DavAddressBookId, DavContactId},
    epoch::{Continuation, in_epoch},
    error::CalDavError,
    keyed::Keyed,
    multiget::Multigets,
    provider::Start,
    request::addressbook_multiget_report,
    target::Target,
    transport::{DavExecutor, DavMethod, Precondition, WriteRequest},
};

const LIST_CURSOR: &str = "carddav-address-book-list";

/// What a CardDAV collection can do: nothing on a server that does not advertise address books,
/// and otherwise gated on whether this principal may write to it. Other principals' address books
/// can be looked for once discovery named the credential's own principal (`crate::shared`).
fn capabilities(advertised: bool, writable: bool, principal: bool) -> Capabilities {
    if !advertised {
        return Capabilities::none();
    }
    let capabilities = Capabilities::none()
        .with_contacts()
        .with_contact_groups()
        .with_contact_photos();
    let capabilities = if principal {
        capabilities.with_shared_accounts(SharedAccounts::Enumerable)
    } else {
        capabilities
    };
    if writable {
        capabilities.with_contact_writes(WriteGuard::Enforced)
    } else {
        capabilities
    }
}

/// Why a pass over a server without address books reads as unavailable.
fn no_address_books() -> ContactUnavailable {
    ContactUnavailable {
        reason: "This server does not offer address books for this account.".to_owned(),
    }
}

/// CardDAV adapter bound to one address-book collection.
pub struct CardDavProvider {
    pub(crate) executor: Box<dyn DavExecutor>,
    pub(crate) home_href: String,
    /// The `current-user-principal` the server named during discovery, if it named one.
    principal: Option<String>,
    pub(crate) collection: DavAddressBookId,
    /// Every address book the home listed as writable at connect time. Kept so
    /// [`CardDavProvider::rebind`] can answer "may I write here?" for the collection it
    /// switches to without repeating discovery — the alternative, assuming the worst,
    /// silently turned a rebound provider read-only.
    writable_books: BTreeSet<DavAddressBookId>,
    pub(crate) writable: bool,
    /// Whether the server advertised the `addressbook` class (RFC 6352 §6.1). Without it the
    /// account has no contacts here, which is a capability the host reads, not an error.
    advertised: bool,
    capabilities: Capabilities,
    pub(crate) multigets: Multigets,
}

impl core::fmt::Debug for CardDavProvider {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("CardDavProvider")
            .field("home_href", &self.home_href)
            .field("collection", &self.collection)
            .field("writable", &self.writable)
            .finish_non_exhaustive()
    }
}

impl CardDavProvider {
    /// Connects, discovers the address-book home, asks it whether it supports CardDAV, and
    /// binds one collection.
    ///
    /// A server that does not advertise the `addressbook` class connects with no contact
    /// capabilities, and each pass over it reads as [`ContactSourceSync::Unavailable`].
    ///
    /// # Errors
    ///
    /// Returns [`CalDavError`] for transport, discovery, or malformed collection data.
    pub async fn connect(config: CardDavConfig) -> Result<Self, CalDavError> {
        let gate = config.retry.gate().clone();
        let mut endpoint = DavEndpointConfig::new(&config.base_url, config.user_agent.clone())
            .with_tls(config.tls.clone())
            .with_retry(config.retry.clone());
        endpoint.connect_observer = config.connect_observer.clone();
        endpoint.credential_hosts = config.credential_hosts.clone();
        DavEndpoint::new(endpoint)?
            .bind(config.source.clone())
            .with_gate(gate)
            .connect_contacts(
                &config.discovery_path,
                &config.address_book,
                config.shared_account.as_ref(),
            )
            .await
    }

    #[cfg(test)]
    pub(crate) async fn with_executor(
        executor: Box<dyn DavExecutor>,
        discovery_path: &str,
        address_book: &str,
        observer: &dyn ConnectObserver,
    ) -> Result<Self, CalDavError> {
        Ok(Self::establish(
            executor,
            Start::Discover(discovery_path),
            address_book,
            None,
            observer,
        )
        .await?
        .0)
    }

    /// Connects over `executor`: discovery from `start`, unless `known` holds what this
    /// subject's earlier connection settled on. A shared store's discovery starts at its
    /// principal and nowhere else (`crate::carddav_shared`). Returns the provider and what was
    /// settled.
    pub(crate) async fn establish(
        executor: Box<dyn DavExecutor>,
        start: Start<'_>,
        address_book: &str,
        known: Option<&Discovered>,
        observer: &dyn ConnectObserver,
    ) -> Result<(Self, Settled), CalDavError> {
        let home = match known.and_then(|known| known.contact_home.clone()) {
            Some(home) => home,
            None => match start {
                Start::Discover(path) => discover_home(executor.as_ref(), path, observer).await?,
                Start::Shared(principal) => {
                    discover_shared_home(executor.as_ref(), principal, observer).await?
                }
            },
        };
        observer.step(&ConnectStep::discovered(&home.href));
        let executor: Box<dyn DavExecutor> = Box::new(Keyed::new(executor));
        let home_href = executor.settle_on(&home.href);
        let principal = home.principal.clone();
        let lists = principal.is_some();
        let classes = match known.and_then(|known| known.classes.clone()) {
            Some(classes) => classes,
            None => advertised_classes(executor.as_ref(), &home_href).await?,
        };
        let listed: Vec<&str> = classes.iter().map(String::as_str).collect();
        observer.step(&ConnectStep::negotiated("CardDAV", &listed));
        let named = classes
            .iter()
            .any(|class| class.eq_ignore_ascii_case(ADDRESSBOOK));
        let collection = bind_collection(&home_href, address_book, &executor.href_context())?;
        // Nothing to list on a server that names classes without `addressbook`, so nothing is
        // spent listing it. One that names none has said nothing (Google answers `OPTIONS` with
        // `400`, GOOGLE-6): its home is listed, and a home that refuses the listing holds none.
        // Any other failure (a throttle, a server error, a refused credential) is the connect's.
        let books = if named {
            list_address_books(executor.as_ref(), &home_href).await?
        } else if classes.is_empty() {
            match list_address_books(executor.as_ref(), &home_href).await {
                Err(CalDavError::Status {
                    status: 400 | 403 | 404 | 405 | 501,
                    ..
                }) => Vec::new(),
                listed => listed?,
            }
        } else {
            Vec::new()
        };
        let advertised = named || !books.is_empty();
        let cx = executor.href_context();
        let writable_books: BTreeSet<DavAddressBookId> = books
            .into_iter()
            .filter(|book| book.is_writable)
            .map(|book| DavAddressBookId::incoming(&book.id, &cx))
            .collect::<Result<_, _>>()?;
        let writable = writable_books.contains(&collection);
        let settled = Settled {
            calendar_home: None,
            contact_home: Some(home),
            scheduling: None,
            classes: Some(classes),
        };
        let provider = Self {
            executor,
            home_href,
            principal,
            capabilities: capabilities(advertised, writable, lists),
            collection,
            writable_books,
            writable,
            advertised,
            multigets: Multigets::default(),
        };
        Ok((provider, settled))
    }

    /// The principal URL the server named during discovery, absolute, when it named one: what a
    /// host stores and starts the next connect from (RFC 6764 §6, RFC 6352 §9.3), rather than
    /// the home, which the principal names afresh on every connect.
    #[must_use]
    pub fn principal_url(&self) -> Option<&str> {
        self.principal.as_deref()
    }

    /// Rebinds to another address book in the same home, without repeating discovery.
    ///
    /// Write capability is re-derived for the new collection from the privileges the
    /// home reported at connect time, so a rebind onto a writable book stays writable
    /// and one onto a read-only book stops advertising a destination.
    ///
    /// # Errors
    ///
    /// Returns [`CalDavError`] when `address_book` cannot form a valid address-book id.
    pub fn rebind(self, address_book: &str) -> Result<Self, CalDavError> {
        let collection =
            bind_collection(&self.home_href, address_book, &self.executor.href_context())?;
        let writable = self.writable_books.contains(&collection);
        Ok(Self {
            collection,
            writable,
            capabilities: capabilities(self.advertised, writable, self.principal.is_some()),
            ..self
        })
    }

    pub(crate) fn href(&self) -> &DavHref {
        self.collection.href()
    }
}

#[async_trait]
impl Provider for CardDavProvider {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo {
            http_version: self.executor.http_version(),
            tls_version: self.executor.tls_version(),
            ..ConnectionInfo::new(self.capabilities)
        }
    }

    /// CardDAV imports cards by `PUT` (`crate::contact_import`), on a server with address books.
    #[cfg(feature = "import")]
    fn contact_importer(&self) -> Option<&dyn engine_provider::import::ContactImporter> {
        self.advertised.then_some(self)
    }

    /// The other principals' address-book homes the credential may read (`crate::carddav_shared`).
    async fn list_shared_accounts(&self) -> ProviderResult<Vec<SharedAccount>> {
        crate::carddav_shared::list_shared(self.executor.as_ref(), self.principal.as_deref()).await
    }

    /// An extended `MKCOL` (`crate::contact_create`), on a server with address books.
    fn address_book_collections(&self) -> Option<&dyn engine_provider::AddressBookCollections> {
        self.advertised.then_some(self)
    }
}

impl CalendarSync for CardDavProvider {}

impl engine_provider::MailboxWrites for CardDavProvider {}
impl CalendarWrites for CardDavProvider {}

#[async_trait]
impl ContactsProvider for CardDavProvider {
    fn address_book_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::CardDavAddressBookList {
            account: account.clone(),
        }
    }

    fn contact_scope(&self, account: &AccountId) -> SyncScope {
        SyncScope::CardDavAddressBook {
            account: account.clone(),
            address_book: AddressBookId::from(self.collection.clone()),
        }
    }

    fn contact_destination(&self) -> Option<ContactDestination> {
        self.writable.then(|| ContactDestination {
            address_book: AddressBookId::from(self.collection.clone()),
            source_class: ContactSourceClass::Personal,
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
        if !self.advertised {
            return Ok(ContactSourceSync::Unavailable(no_address_books()));
        }
        let books = list_address_books(self.executor.as_ref(), &self.home_href).await?;
        let present = books.iter().map(|book| book.id.key().clone()).collect();
        Ok(ContactSourceSync::Available {
            sync: ScopeSync::new(
                SyncUpdate::snapshot(books, present),
                SyncState::new(LIST_CURSOR),
            ),
            cursor_recovered: false,
        })
    }

    async fn sync_contacts(
        &self,
        _account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<ContactCard>> {
        if !self.advertised {
            return Ok(ContactSourceSync::Unavailable(no_address_books()));
        }
        // The epoch comes off first. A cursor without it was written under an older id rule and
        // is not continued: the pass is a snapshot, which says so (`cursor_recovered`).
        let continuation = Continuation::of(cursor);
        let (sync, recovered) = self.read_contacts(continuation.inner.as_ref()).await?;
        Ok(ContactSourceSync::Available {
            sync: in_epoch(sync),
            cursor_recovered: recovered || continuation.stale,
        })
    }

    async fn fetch_contact(
        &self,
        _account: &AccountId,
        contact: &ContactId,
    ) -> ProviderResult<ContactCard> {
        // In 4.0, as the sync asks: a request with no version asks for 3.0 (RFC 6352 §10.4), and
        // SabreDAV and Nextcloud convert a stored 4.0 card to it.
        let contact = DavContactId::incoming(contact, &self.executor.href_context())?;
        let body = addressbook_multiget_report(&[contact.href().as_str().to_owned()]);
        let target = Target::Href(self.href());
        let report = self
            .executor
            .send(DavMethod::Report, target, "1", body)
            .await?
            .into_listing(&self.executor.reader(&target))?;
        report
            .responses
            .iter()
            .find_map(|response| normalize_response(response, &self.collection, self.writable))
            .ok_or_else(|| CalDavError::protocol("addressbook-multiget returned no card").into())
    }

    async fn create_contact(
        &self,
        _account: &AccountId,
        draft: &ContactDraft,
    ) -> ProviderResult<ContactWriteReceipt> {
        require_writable(self.writable)?;
        if AddressBookId::from(self.collection.clone()) != draft.address_book
            && DavAddressBookId::incoming(&draft.address_book, &self.executor.href_context())?
                != self.collection
        {
            return Err(engine_provider::ProviderError::invalid_state(
                "CardDAV draft targets a different address book",
            ));
        }
        // One naming rule for every create, an event's and an import's included.
        let (uid, name) = new_card(draft);
        let href = DavHref::mint(self.href(), &name, "vcf");
        let mut card = draft.card.clone();
        card.uid = Some(uid);
        let body = engine_vcard::write(&card, VcardVersion::V4)
            .map_err(|err| CalDavError::protocol(err.to_string()))?;
        let refused = |err: CalDavError| err.into_write_error("writing a contact");
        let response = self
            .executor
            .send_write(WriteRequest {
                method: DavMethod::Put,
                href: href.clone().into(),
                content_type: Some("text/vcard; charset=utf-8"),
                precondition: Precondition::IfNoneMatch,
                body: body.as_str().to_owned(),
            })
            .await
            .map_err(refused)?;
        let created = crate::created::created(self.executor.as_ref(), &href, response)
            .await
            .map_err(refused)?;
        Ok(ContactWriteReceipt::new(ContactId::from(
            DavContactId::from(created.at),
        )))
    }

    async fn patch_contact(
        &self,
        _account: &AccountId,
        base: &ContactCard,
        patch: &ContactPatch,
    ) -> ProviderResult<ContactWriteReceipt> {
        require_writable(self.writable)?;
        let etag = base
            .revisions
            .etag
            .as_ref()
            .ok_or_else(|| CalDavError::protocol("CardDAV patch requires ETag"))?;
        let raw = base
            .raw_vcard
            .as_ref()
            .ok_or_else(|| CalDavError::protocol("CardDAV patch requires raw vCard"))?;
        let patched = engine_vcard::patch(raw.as_str(), patch)
            .map_err(|err| CalDavError::protocol(err.to_string()))?;
        let contact = DavContactId::incoming(&base.id, &self.executor.href_context())?;
        self.executor
            .send_write(WriteRequest {
                method: DavMethod::Put,
                href: contact.href().clone().into(),
                content_type: Some("text/vcard; charset=utf-8"),
                precondition: Precondition::IfMatch(etag.as_str().to_owned()),
                body: patched.as_str().to_owned(),
            })
            .await?
            .into_write_etag()?;
        Ok(ContactWriteReceipt::new(ContactId::from(contact)))
    }

    async fn delete_contact(&self, _account: &AccountId, base: &ContactCard) -> ProviderResult<()> {
        require_writable(self.writable)?;
        let etag = base
            .revisions
            .etag
            .as_ref()
            .ok_or_else(|| CalDavError::protocol("CardDAV delete requires ETag"))?;
        let contact = DavContactId::incoming(&base.id, &self.executor.href_context())?;
        let result = self
            .executor
            .send_write(WriteRequest {
                method: DavMethod::Delete,
                href: contact.href().clone().into(),
                content_type: None,
                precondition: Precondition::IfMatch(etag.as_str().to_owned()),
                body: String::new(),
            })
            .await;
        match result {
            Ok(response) if (200..300).contains(&response.status) => Ok(()),
            Ok(response) if matches!(response.status, 404 | 410) => Ok(()),
            Ok(response) => Err(CalDavError::status(response.status, response.body)
                .after_write()
                .into()),
            Err(error) => Err(error.into()),
        }
    }

    async fn fetch_contact_photo(
        &self,
        _account: &AccountId,
        _card: &ContactCard,
        media: &ContactResource,
    ) -> ProviderResult<Option<ContactPhoto>> {
        let bytes = if let Some(data) = media.uri.strip_prefix("data:") {
            decode_data_uri(data)?
        } else {
            match self.executor.get_bytes(Target::Issued(&media.uri)).await {
                Ok(bytes) => bytes,
                // A `PHOTO` whose URI no longer resolves is a card without a picture.
                // The vCard still names one, so this cannot be answered by looking at
                // the card — only by asking.
                Err(CalDavError::Status {
                    status: 404 | 410, ..
                }) => return Ok(None),
                // A URL a card names never receives the account's credential (RFC 9110 §11.5:
                // a protection space does not extend beyond its server), so a refusal there
                // says only that the picture is not ours to fetch: iCloud keeps photos on
                // another host, behind the password. On an origin the credential does reach,
                // a refusal is the credential's, and stays an error.
                Err(CalDavError::Status {
                    status: 401 | 403, ..
                }) if !self.executor.sends_credential_to(&media.uri) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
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
