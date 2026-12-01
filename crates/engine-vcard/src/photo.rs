//! Bringing the photos a card names by reference into the card.

use engine_core::{contact::ContactCard, ids::AccountId};
use engine_provider::{ContactsProvider, ProviderResult};

/// What follows the scheme of a `data:` URI (RFC 2397), whose scheme is case-insensitive
/// (RFC 3986 §3.1): the one test of whether a resource is inline.
pub(crate) fn data_uri_rest(uri: &str) -> Option<&str> {
    let (scheme, rest) = (uri.get(..5)?, uri.get(5..)?);
    scheme.eq_ignore_ascii_case("data:").then_some(rest)
}

/// Fetches every photo, logo and sound `card` names by reference and puts each in the card as a
/// `data:` URI (RFC 2397), so that [`write()`](crate::write) writes the image itself.
///
/// A source that serves media only on request leaves the URI empty (Graph: the photo is a
/// request of its own, `contacts.md`), and another source's URI may need that source's
/// credential, so a card written for elsewhere carries the bytes. A resource the source holds
/// no image for is removed: the card has none. One already inline is left as it is.
///
/// # Errors
///
/// The first failed fetch, classified by `provider`; the card is then unchanged from that
/// resource on.
pub async fn inline_photos(
    provider: &dyn ContactsProvider,
    account: &AccountId,
    card: &mut ContactCard,
) -> ProviderResult<()> {
    let referenced: Vec<_> = card
        .media
        .iter()
        .filter(|(_, media)| data_uri_rest(&media.value.uri).is_none())
        .map(|(id, media)| (id.clone(), media.value.clone()))
        .collect();
    for (id, media) in referenced {
        match provider.fetch_contact_photo(account, card, &media).await? {
            Some(photo) => {
                let kind = photo
                    .media_type
                    .clone()
                    .or_else(|| media.media_type.clone())
                    .unwrap_or_else(|| sniff(photo.as_bytes()).to_owned());
                let uri = format!(
                    "data:{kind};base64,{}",
                    engine_rfc5322::base64_encode(photo.as_bytes())
                );
                if let Some(entry) = card.media.get_mut(&id) {
                    entry.value.uri = uri;
                    entry.value.media_type = Some(kind);
                }
            }
            None => {
                card.media.remove(&id);
            }
        }
    }
    Ok(())
}

/// The media type of an image from its first bytes, for a source that names none: Graph serves
/// a photo's bytes alone.
fn sniff(bytes: &[u8]) -> &'static str {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
#[path = "photo_tests.rs"]
mod tests;
