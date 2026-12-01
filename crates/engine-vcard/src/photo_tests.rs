use async_trait::async_trait;
use engine_core::{
    contact::{ContactCard, ContactProperty, ContactResource},
    ids::AccountId,
};
use engine_provider::{
    CalendarSync, CalendarWrites, Capabilities, ConnectionInfo, ContactPhoto, ContactsProvider,
    MailboxWrites, Provider, ProviderError, ProviderResult,
};

use super::{inline_photos, sniff};
use crate::test_cards::{id, writable_card};

/// Serves a JPEG for a resource with an empty URI, nothing for `absent`, and fails for `broken`.
struct Photos;

#[async_trait]
impl Provider for Photos {
    fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo::new(Capabilities::none().with_contacts())
    }
}

impl CalendarSync for Photos {}
impl MailboxWrites for Photos {}
impl CalendarWrites for Photos {}

#[async_trait]
impl ContactsProvider for Photos {
    async fn fetch_contact_photo(
        &self,
        _account: &AccountId,
        _card: &ContactCard,
        media: &ContactResource,
    ) -> ProviderResult<Option<ContactPhoto>> {
        match media.uri.as_str() {
            "" => Ok(Some(ContactPhoto::new(
                vec![0xFF, 0xD8, 0xFF, 0xE0],
                None,
                "1",
            ))),
            "https://example.test/absent" => Ok(None),
            "https://example.test/png" => Ok(Some(ContactPhoto::new(
                b"\x89PNG".to_vec(),
                Some("image/png".into()),
                "2",
            ))),
            _ => Err(ProviderError::permanent("fetching a photo")),
        }
    }
}

fn media(uri: &str) -> ContactProperty<ContactResource> {
    ContactProperty::new(ContactResource {
        uri: uri.into(),
        kind: Some("photo".into()),
        ..ContactResource::default()
    })
}

#[tokio::test]
async fn referenced_photos_come_into_the_card_and_absent_ones_leave_it() {
    let account = AccountId::try_from("account").unwrap();
    let mut card = writable_card();
    card.media.insert(id("graph"), media(""));
    card.media
        .insert(id("absent"), media("https://example.test/absent"));
    card.media
        .insert(id("png"), media("https://example.test/png"));
    card.media
        .insert(id("inline"), media("data:image/gif;base64,R0lGOA=="));
    inline_photos(&Photos, &account, &mut card).await.unwrap();

    let uris: Vec<_> = card
        .media
        .iter()
        .map(|(id, media)| {
            (
                id.as_str(),
                media.value.uri.as_str(),
                media.value.media_type.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        uris,
        [
            (
                "graph",
                "data:image/jpeg;base64,/9j/4A==",
                Some("image/jpeg")
            ),
            ("inline", "data:image/gif;base64,R0lGOA==", None),
            ("png", "data:image/png;base64,iVBORw==", Some("image/png")),
        ]
    );

    card.media
        .insert(id("broken"), media("https://example.test/broken"));
    assert!(inline_photos(&Photos, &account, &mut card).await.is_err());
}

#[test]
fn an_image_without_a_media_type_is_known_by_its_first_bytes() {
    assert_eq!(sniff(b"GIF89a"), "image/gif");
    assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), "image/webp");
    assert_eq!(sniff(b"plain"), "application/octet-stream");
}
