//! The connect over an executor: discovery (or what an endpoint kept), capabilities, and the
//! writable books, shared by `connect`, the endpoint and the tests.

use std::collections::BTreeSet;

use engine_provider::{ConnectObserver, ConnectStep};

use super::{CardDavProvider, Multigets, capabilities};
use crate::{
    carddav_ops::{
        ADDRESSBOOK, advertised_classes, bind_collection, discover_home, list_address_books,
    },
    carddav_shared::discover_shared_home,
    dav_endpoint::{Discovered, Settled},
    dav_ids::DavAddressBookId,
    error::CalDavError,
    keyed::Keyed,
    provider::Start,
    transport::DavExecutor,
};

impl CardDavProvider {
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
            #[cfg(feature = "import")]
            import_limits: crate::import_limits::Limits::default(),
            #[cfg(feature = "import")]
            uid_listings: crate::uid_listing::Listings::default(),
        };
        Ok((provider, settled))
    }
}
