//! JMAP Contacts (RFC 9610) normalization and provider contract.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use engine_core::{
    contact::{
        AddressBook, ContactCard, ContactDraft, ContactEmail, ContactField, ContactFieldSet,
        ContactKind, ContactMember, ContactName, ContactPatch, ContactProperty, ContactResource,
        ContactSourceClass, NameComponent, NameComponentKind, PropertyId,
    },
    ids::{AccountId, AddressBookId, ContactId, Uid},
    membership::Memberships,
    raw::{RawJsContact, RawProviderJson},
    sync::SyncState,
};
use engine_provider::{
    ContactDestination, ContactPhoto, ContactSourceSync, ContactWriteReceipt, ContactsProvider,
    Provider, ProviderResult,
};
use serde_json::{Value, json};

use crate::{
    JmapProvider, contact_fields, contact_write,
    error::{JmapError, set_error_type, set_refusal},
    executor, fetch, fetch_scope,
    request::{Request, capability},
    uid_lookup,
};

const CREATION_ID: &str = "new";

pub(crate) fn address_book(value: &Value) -> Result<AddressBook, JmapError> {
    let id = address_book_id(required_text(value, "id")?)?;
    let mut book = AddressBook::new(
        id,
        value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Address book"),
        ContactSourceClass::Personal,
    );
    book.description = value
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_owned);
    book.is_default = value
        .get("isDefault")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    book.is_subscribed = value
        .get("isSubscribed")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let rights = value.get("myRights").and_then(Value::as_object);
    book.is_writable = rights
        .and_then(|rights| rights.get("mayWrite"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(rights) = rights {
        book.rights.extend(
            rights
                .iter()
                .filter(|(_, allowed)| allowed.as_bool() == Some(true))
                .map(|(name, _)| name.clone()),
        );
    }
    book.raw_provider_json = Some(RawProviderJson::new(value.to_string()));
    Ok(book)
}

pub(crate) fn card(value: &Value) -> Result<ContactCard, JmapError> {
    let id = ContactId::try_from(required_text(value, "id")?)
        .map_err(|error| JmapError::protocol(error.to_string()))?;
    let books = value
        .get("addressBookIds")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|values| values.iter())
        .filter(|(_, present)| present.as_bool() == Some(true))
        .map(|(id, _)| address_book_id(id))
        .collect::<Result<Vec<_>, _>>()?;
    let memberships =
        Memberships::new(books).map_err(|error| JmapError::protocol(error.to_string()))?;
    let mut card = ContactCard::new(id, memberships);
    // A `uid` no `Uid` takes (empty, or over its 1024 octets) reads as none, never as a failed
    // card; the raw JSContact keeps it as sent.
    card.uid = value
        .get("uid")
        .and_then(Value::as_str)
        .and_then(|uid| Uid::new(uid).ok());
    card.kind = match value
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("individual")
    {
        "individual" => ContactKind::Individual,
        "org" | "organization" => ContactKind::Organization,
        "group" => ContactKind::Group,
        "location" => ContactKind::Location,
        "device" => ContactKind::Device,
        "application" => ContactKind::Application,
        other => ContactKind::Other(other.to_owned()),
    };
    card.name = normalize_name(value.get("name"));
    card.emails = property_map(value.get("emails"), |entry| {
        entry
            .get("address")
            .and_then(Value::as_str)
            .map(|address| ContactEmail::new(address.to_owned()))
    })?;
    card.members = members(value.get("members"))?;
    card.source_class = ContactSourceClass::Personal;
    card.is_writable = value
        .get("isReadOnly")
        .and_then(Value::as_bool)
        .is_none_or(|read_only| !read_only);
    contact_fields::apply(&mut card, value)?;
    card.raw_jscontact = Some(RawJsContact::new(value.to_string()));
    Ok(card)
}

fn normalize_name(value: Option<&Value>) -> Option<ContactName> {
    let value = value?.as_object()?;
    let mut name = ContactName {
        full: value.get("full").and_then(Value::as_str).map(str::to_owned),
        ..ContactName::default()
    };
    for component in value
        .get("components")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = match component.get("kind").and_then(Value::as_str)? {
            "title" => NameComponentKind::Prefix,
            "given" => NameComponentKind::Given,
            "given2" => NameComponentKind::Middle,
            "surname" => NameComponentKind::Surname,
            "surname2" => NameComponentKind::Surname2,
            "credential" => NameComponentKind::Suffix,
            other => NameComponentKind::Other(other.to_owned()),
        };
        let mut part = NameComponent::new(kind, component.get("value")?.as_str()?);
        part.phonetic = component
            .get("phonetic")
            .and_then(Value::as_str)
            .map(str::to_owned);
        name.components.push(part);
    }
    name.phonetic_system = value
        .get("phoneticSystem")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // A form with a script and no system (RFC 9553 §1.5.4 allows either).
    name.declare_phonetic_script();
    Some(name)
}

/// Normalizes a group Card's `members`.
///
/// RFC 9553 §2.1.7 types this as `String[Boolean]`: **each key is a member Card's
/// `uid`** and each value MUST be `true`. There is no `Member` object, so — unlike
/// every other property map — the uid cannot be read out of the entry, and
/// [`property_map`] does not apply. Reading it as an object with a `uid` field
/// silently yields *no members* against a real server.
fn members(
    value: Option<&Value>,
) -> Result<BTreeMap<PropertyId, ContactProperty<ContactMember>>, JmapError> {
    value
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|map| map.iter())
        // A value other than `true` is not a membership; the spec admits only `true`.
        .filter(|(_, flag)| flag.as_bool() == Some(true))
        .map(|(uid, _)| {
            Ok((
                property_id(uid)?,
                ContactProperty::new(ContactMember::new(uid.clone())),
            ))
        })
        .collect()
}

fn property_map<T>(
    value: Option<&Value>,
    normalize: impl Fn(&Value) -> Option<T>,
) -> Result<BTreeMap<PropertyId, ContactProperty<T>>, JmapError> {
    value
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|map| map.iter())
        .filter_map(|(id, entry)| normalize(entry).map(|normalized| (id, entry, normalized)))
        .map(|(id, entry, normalized)| {
            let mut property = ContactProperty::new(normalized);
            property.contexts = true_keys(entry.get("contexts"));
            property.preference = entry
                .get("pref")
                .and_then(Value::as_u64)
                .and_then(|value| u8::try_from(value).ok());
            property.label = entry
                .get("label")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok((property_id(id)?, property))
        })
        .collect()
}

fn true_keys(value: Option<&Value>) -> BTreeSet<String> {
    value
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|map| map.iter())
        .filter(|(_, present)| present.as_bool() == Some(true))
        .map(|(name, _)| name.clone())
        .collect()
}

#[async_trait]
impl ContactsProvider for JmapProvider {
    /// A destination only once a real address book has been bound: JMAP has no
    /// well-known default book, so advertising one before discovery would let a host's
    /// own validation pass and the server's `ContactCard/set` fail.
    fn contact_destination(&self) -> Option<ContactDestination> {
        let address_book = self.contact_address_book.clone()?;
        self.connection_info()
            .capabilities
            .contact_write_guard()
            .map(|guard| ContactDestination {
                address_book,
                source_class: ContactSourceClass::Personal,
                writable: true,
                write_guard: Some(guard),
                supported_fields: supported_fields(),
            })
    }

    async fn sync_address_books(
        &self,
        _account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<AddressBook>> {
        let account = self.contact_account()?;
        let (sync, cursor_recovered) = fetch_scope::container_sync_with_status(
            self.executor(),
            &account,
            &[capability::CORE, capability::CONTACTS],
            "AddressBook",
            cursor,
            address_book,
        )
        .await?;
        Ok(ContactSourceSync::Available {
            sync,
            cursor_recovered,
        })
    }

    async fn sync_contacts(
        &self,
        _account: &AccountId,
        cursor: Option<&SyncState>,
    ) -> ProviderResult<ContactSourceSync<ContactCard>> {
        let account = self.contact_account()?;
        let fetch = fetch::MemberFetch {
            executor: self.executor(),
            account: &account,
            using: &[capability::CORE, capability::CONTACTS],
            type_name: "ContactCard",
            properties: None,
        };
        let (sync, cursor_recovered) =
            fetch_scope::member_sync_with_status(&fetch, cursor, card).await?;
        Ok(ContactSourceSync::Available {
            sync,
            cursor_recovered,
        })
    }

    async fn fetch_contact(
        &self,
        _account: &AccountId,
        contact: &ContactId,
    ) -> ProviderResult<ContactCard> {
        let result = self
            .contact_call(
                "ContactCard/get",
                json!({
                    "accountId": self.contact_account()?,
                    "ids": [contact.as_str()]
                }),
            )
            .await?;
        let value = result
            .get("list")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .ok_or_else(|| JmapError::protocol("ContactCard/get returned no card"))?;
        Ok(card(value)?)
    }

    async fn create_contact(
        &self,
        _account: &AccountId,
        draft: &ContactDraft,
    ) -> ProviderResult<ContactWriteReceipt> {
        let object = contact_write::create_object(draft);
        let account = self.contact_account()?;
        let result = self
            .contact_set(json!({
                "accountId": account,
                "create": { CREATION_ID: object }
            }))
            .await?;
        if let Some(refusal) = set_refusal(&result, "notCreated", CREATION_ID) {
            let uid = object.get("uid").cloned().unwrap_or(Value::Null);
            let refusal = uid_lookup::create_refusal(
                self.executor.as_ref(),
                &[capability::CORE, capability::CONTACTS],
                "ContactCard",
                &account,
                json!({ "uid": uid }),
                CREATION_ID,
                refusal,
            )
            .await;
            return Err(refusal.after_write().into());
        }
        let id = result
            .get("created")
            .and_then(|created| created.get(CREATION_ID))
            .and_then(|created| created.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| JmapError::unanswered(CREATION_ID, "created", "notCreated"))?;
        Ok(ContactWriteReceipt::new(
            contact_id(id).map_err(JmapError::after_write)?,
        ))
    }

    async fn patch_contact(
        &self,
        _account: &AccountId,
        base: &ContactCard,
        patch: &ContactPatch,
    ) -> ProviderResult<ContactWriteReceipt> {
        let object = contact_write::patch_object(patch)?;
        if object.is_empty() {
            return Ok(ContactWriteReceipt::new(base.id.clone()));
        }
        let result = self
            .contact_set(json!({
                "accountId": self.contact_account()?,
                "update": { base.id.as_str(): object }
            }))
            .await?;
        check_set_error(&result, "notUpdated", base.id.as_str())?;
        if result
            .get("updated")
            .and_then(|updated| updated.get(base.id.as_str()))
            .is_none()
        {
            return Err(JmapError::unanswered(base.id.as_str(), "updated", "notUpdated").into());
        }
        Ok(ContactWriteReceipt::new(base.id.clone()))
    }

    async fn delete_contact(&self, _account: &AccountId, base: &ContactCard) -> ProviderResult<()> {
        let result = self
            .contact_set(json!({
                "accountId": self.contact_account()?,
                "destroy": [base.id.as_str()]
            }))
            .await?;
        if let Some(refusal) = set_refusal(&result, "notDestroyed", base.id.as_str()) {
            // Already gone is the end state we asked for.
            if set_error_type(refusal) == "notFound" {
                return Ok(());
            }
            return Err(JmapError::refused(base.id.as_str(), refusal)
                .after_write()
                .into());
        }
        let destroyed = result
            .get("destroyed")
            .and_then(Value::as_array)
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(base.id.as_str())));
        if !destroyed {
            return Err(
                JmapError::unanswered(base.id.as_str(), "destroyed", "notDestroyed").into(),
            );
        }
        Ok(())
    }

    async fn fetch_contact_photo(
        &self,
        _account: &AccountId,
        _card: &ContactCard,
        media: &ContactResource,
    ) -> ProviderResult<Option<ContactPhoto>> {
        // Inline first: a card that reached the server as a vCard with
        // `PHOTO;ENCODING=b` has no blob to name, and its `uri` *is* the image.
        if let Some(bytes) = crate::blob::decode_data_uri(&media.uri) {
            return Ok(Some(ContactPhoto::new(
                bytes,
                media.media_type.clone(),
                media.uri.clone(),
            )));
        }
        let blob = media.fingerprint.as_deref().ok_or_else(|| {
            JmapError::protocol("JMAP media has neither a blobId nor inline data")
        })?;
        let bytes = match self
            .download_contact_blob(blob, media.media_type.as_deref())
            .await
        {
            Ok(bytes) => bytes,
            // The card named a blob the server no longer holds — a photo that is gone,
            // not a download that failed.
            Err(JmapError::Status {
                status: 404 | 410, ..
            }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok(Some(ContactPhoto::new(
            bytes,
            media.media_type.clone(),
            blob.to_owned(),
        )))
    }
}

fn supported_fields() -> ContactFieldSet {
    ContactFieldSet::from_fields([
        ContactField::Kind,
        ContactField::Name,
        ContactField::Nicknames,
        ContactField::Emails,
        ContactField::Phones,
        ContactField::Addresses,
        ContactField::Organizations,
        ContactField::Titles,
        ContactField::Anniversaries,
        ContactField::Notes,
        ContactField::Urls,
        ContactField::OnlineServices,
        ContactField::Relations,
        ContactField::Languages,
        ContactField::PersonalInfo,
        ContactField::Calendars,
        ContactField::SchedulingAddresses,
        ContactField::CryptoKeys,
        ContactField::Directories,
        ContactField::Keywords,
    ])
}

impl JmapProvider {
    /// One `ContactCard/set` that changes a card, its failures classified as a write's
    /// (`executor::write`).
    async fn contact_set(&self, arguments: Value) -> Result<Value, JmapError> {
        let mut request = Request::new([capability::CORE, capability::CONTACTS]);
        let call = request.invoke("ContactCard/set", arguments);
        executor::write(self.executor.as_ref(), &request, &call).await
    }
}

fn check_set_error(result: &Value, map: &str, target: &str) -> Result<(), JmapError> {
    set_refusal(result, map, target).map_or(Ok(()), |refusal| {
        Err(JmapError::refused(target, refusal).after_write())
    })
}

fn required_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, JmapError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| JmapError::protocol(format!("contact {field} missing")))
}

fn address_book_id(value: &str) -> Result<AddressBookId, JmapError> {
    AddressBookId::try_from(value).map_err(|error| JmapError::protocol(error.to_string()))
}

fn property_id(value: &str) -> Result<PropertyId, JmapError> {
    PropertyId::new(value).map_err(|error| JmapError::protocol(error.to_string()))
}

fn contact_id(value: &str) -> Result<ContactId, JmapError> {
    ContactId::try_from(value).map_err(|error| JmapError::protocol(error.to_string()))
}
