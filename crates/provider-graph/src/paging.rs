//! Reading a collection to its end: one `value` array per page, linked by `@odata.nextLink`.

use std::collections::HashSet;

use serde_json::Value;

use crate::{error::GraphError, transport::GraphClient};

impl GraphClient {
    /// Every item of the collection at `url`, in the order Graph lists them, following
    /// `@odata.nextLink`.
    ///
    /// `what` names the collection in a protocol error. A `nextLink` seen twice is refused, so a
    /// server that loops cannot hold the caller. A delta read (`@odata.deltaLink`) keeps its own
    /// pager, and so does a read that may stop early.
    ///
    /// # Errors
    ///
    /// The first failed request, a page without a `value` array, or a repeated `nextLink`
    /// ([`GraphError::Protocol`]).
    pub(crate) async fn all_values(
        &self,
        url: &str,
        what: &'static str,
    ) -> Result<Vec<Value>, GraphError> {
        let mut items = Vec::new();
        // The starting URL counts as seen, in the form Graph's links take, so a link back to the
        // first page ends the read too.
        let mut seen = HashSet::from([self.rebase(url)]);
        let mut url = url.to_owned();
        loop {
            let page = self.get(&url).await?;
            let values = page.get("value").and_then(Value::as_array).ok_or_else(|| {
                GraphError::protocol(format!("{what} response had no value array"))
            })?;
            items.extend(values.iter().cloned());
            match page.get("@odata.nextLink").and_then(Value::as_str) {
                Some(next) if seen.insert(self.rebase(next)) => next.clone_into(&mut url),
                Some(_) => {
                    return Err(GraphError::protocol(format!(
                        "{what} response repeated a nextLink"
                    )));
                }
                None => return Ok(items),
            }
        }
    }
}

#[cfg(test)]
#[path = "paging_tests.rs"]
mod tests;
