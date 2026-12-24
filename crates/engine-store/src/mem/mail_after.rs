//! `MemStore`'s [`MailAfter`]: the reference answer, by a scan of the account's mail.

use async_trait::async_trait;
use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{MailListRow, MailPosition},
};

use super::{
    MemStore,
    read::{categories_of, keywords_of, mailboxes_of},
};
use crate::{
    error::Result,
    lease::Clock,
    mail_after::{HeldDepth, HeldMail, MailAfter},
};

#[async_trait]
impl<C: Clock> MailAfter for MemStore<C> {
    async fn mail_after(
        &self,
        account: &AccountId,
        mailbox: &MailboxId,
        after: Option<&MailPosition>,
        limit: usize,
    ) -> Result<HeldMail> {
        let inner = self.lock();
        let mut depth: Option<HeldDepth> = None;
        let mut rows: Vec<MailListRow> = Vec::new();
        for (scope, cell) in &inner.scopes {
            if scope.account() != account {
                continue;
            }
            let Some(own) = HeldDepth::of(scope, cell.state.as_ref(), mailbox) else {
                continue;
            };
            depth = Some(depth.map_or(own, |held| held.and(own)));
            for (key, mail) in &cell.messages {
                let mailboxes = mailboxes_of(cell, key);
                if mailboxes.contains(mailbox) {
                    rows.push(MailListRow {
                        account: account.clone(),
                        mailboxes,
                        keywords: keywords_of(cell, key),
                        categories: categories_of(cell, key),
                        mail: mail.clone(),
                    });
                }
            }
        }
        let Some(depth) = depth else {
            return Ok(HeldMail::NotHeld);
        };
        rows.retain(|row| {
            depth.reaches(&row.mail) && after.is_none_or(|after| row.position() < *after)
        });
        rows.sort_by_key(|row| core::cmp::Reverse(row.position()));
        rows.dedup_by_key(|row| row.position());
        let more = rows.len() > limit;
        rows.truncate(limit);
        Ok(HeldMail::Held {
            rows,
            more,
            since: depth.since,
        })
    }
}
