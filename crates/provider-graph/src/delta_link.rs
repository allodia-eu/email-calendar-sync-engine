//! Whether a stored cursor holds a delta link at all.
//!
//! Graph's cursors are its own `@odata.deltaLink` addresses. Where Graph ends a listing with none,
//! what is stored is a placeholder. A string that is no address never reaches Graph, so Graph
//! cannot answer that the cursor is gone, and the request fails the same way on every pass.

/// `stored`, if it is an absolute web address; otherwise only a new snapshot can replace it.
pub(crate) fn delta_link(stored: &str) -> Option<&str> {
    let url = reqwest::Url::parse(stored).ok()?;
    matches!(url.scheme(), "https" | "http").then_some(stored)
}

#[cfg(test)]
#[path = "delta_link_tests.rs"]
mod tests;
