//! Gated live integration: changes to one message that waited together, drained into Stalwart over
//! JMAP (`waiting_writes/mod.rs`). Skips with no `STALWART_HTTP_ADDR`.

#![cfg(feature = "import")]

use engine_core::ids::MailboxId;
use provider_jmap::JmapProvider;
use stalwart_harness::Harness;

#[allow(dead_code, reason = "shared with the lost-answer suites")]
mod lost_answer;
#[allow(
    dead_code,
    reason = "the IMAP suite makes changes of its own with these"
)]
#[path = "waiting_writes/mod.rs"]
mod waiting_writes;

use lost_answer::{connect, harness};
use waiting_writes::{Site, check};

struct Jmap(Harness);

impl Site for Jmap {
    type Provider = JmapProvider;

    async fn bound(&self, _mailbox: &MailboxId) -> JmapProvider {
        let base = format!("http://{}", self.0.http_addr);
        connect(&base, self.0.scratch[0].auth()).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_changes_that_waited_together_leave_the_message_where_it_was_last_put() {
    if let Some(harness) = harness() {
        check(&Jmap(harness)).await;
    }
}
