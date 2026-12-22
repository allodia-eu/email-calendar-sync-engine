//! The address a People photo is asked for at.

/// The pixel size requested for a People photo.
///
/// Matches the size asked of the other providers, so a row is drawn from comparable
/// bytes whichever account the sender is in.
const PHOTO_SIZE: u16 = 240;

/// Asks Google's photo CDN for an avatar-sized rendering.
///
/// The size is an **option suffix on the path**, `…=s240`, not a query parameter:
/// `?sz=` is accepted and silently ignored, answering 200 with the original bytes, so
/// a caller using it gets a plausible image and no signal that nothing happened.
/// `photos[].url` arrives already carrying a suffix (`=s100`, sometimes with flags
/// like `-c`), and it is replaced wholesale: a URL with none serves the full stored
/// image, measured at 512x512 and 65 KB against 17 KB for the sized rendering.
///
/// The URL keeps its original form on the card, so the cache key is unaffected.
pub(crate) fn sized_photo_url(uri: &str) -> String {
    if uri.is_empty() {
        return uri.to_owned();
    }
    let (path, tail) = uri
        .split_once(['?', '#'])
        .map_or((uri, ""), |(path, _)| (path, &uri[path.len()..]));
    // Photo ids are unpadded URL-safe base64, so a `=` in the last segment can only be
    // the option delimiter.
    let segment_start = path.rfind('/').map_or(0, |index| index + 1);
    let base = match path[segment_start..].rfind('=') {
        Some(index) => &path[..segment_start + index],
        None => path,
    };
    format!("{base}=s{PHOTO_SIZE}{tail}")
}

#[cfg(test)]
mod tests {
    use super::sized_photo_url;

    /// The size is an option suffix on the path, and `photos[].url` already carries one,
    /// so it is **replaced**. Appending would leave the original size in place and the
    /// CDN would serve that: a plausible image, at the wrong size, with no error.
    ///
    /// `?sz=` is not tested as an alternative because it is not one: the CDN accepts it
    /// and ignores it (see `docs/agent-guidance/google.md`). That is why this transform
    /// touches the path and why the live test asserts pixels.
    #[test]
    fn the_size_replaces_any_option_suffix_rather_than_appending() {
        let base = "https://lh3.googleusercontent.com/contacts/AbC-1_2";
        // The shape real payloads carry.
        assert_eq!(
            sized_photo_url(&format!("{base}=s100")),
            format!("{base}=s240")
        );
        // Options can carry flags beyond the size; the whole suffix goes.
        assert_eq!(
            sized_photo_url(&format!("{base}=s100-c")),
            format!("{base}=s240")
        );
        assert_eq!(
            sized_photo_url(&format!("{base}=w100-h100")),
            format!("{base}=s240")
        );
        // No suffix at all: the CDN would serve the full stored image, so one is added.
        assert_eq!(sized_photo_url(base), format!("{base}=s240"));
        // An empty URI is left alone: there is nothing to size.
        assert_eq!(sized_photo_url(""), "");
    }

    /// A `=` in an *earlier* path segment must not be mistaken for the option delimiter,
    /// and a query or fragment has to survive the rewrite rather than be truncated.
    #[test]
    fn only_the_last_segments_option_marker_counts() {
        assert_eq!(
            sized_photo_url("https://host.example/a=b/photo=s100"),
            "https://host.example/a=b/photo=s240"
        );
        assert_eq!(
            sized_photo_url("https://host.example/photo=s100?k=v"),
            "https://host.example/photo=s240?k=v"
        );
    }
}
