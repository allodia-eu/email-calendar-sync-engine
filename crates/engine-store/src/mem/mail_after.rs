//! `MemStore`'s [`MailAfter`]: the reference answer, by a scan of the account's mail.

use async_trait::async_trait;
use engine_core::{mail::MailListRow, sync::ObjectKind};

use super::{
    Inner, MemStore,
    read::{categories_of, keywords_of, mailboxes_of},
};
use crate::{
    error::Result,
    lease::Clock,
    mail_after::{HeldDepth, HeldMail, MailAfter, MailPlace},
};

#[async_trait]
impl<C: Clock> MailAfter for MemStore<C> {
    async fn mail_after(&self, places: &[MailPlace], limit: usize) -> Result<Vec<HeldMail>> {
        let inner = self.lock();
        Ok(places
            .iter()
            .map(|place| held(&inner, place, limit))
            .collect())
    }
}

fn held(inner: &Inner, place: &MailPlace, limit: usize) -> HeldMail {
    let MailPlace {
        account,
        mailbox,
        after,
    } = place;
    let mut depth: Option<HeldDepth> = None;
    let mut rows: Vec<MailListRow> = Vec::new();
    let (mut listed, mut named) = (false, false);
    for (scope, cell) in &inner.scopes {
        if scope.account() != account {
            continue;
        }
        if scope.object_kind() == Some(ObjectKind::Mailbox) && cell.state.is_some() {
            listed = true;
            named |= cell.objects.contains_key(mailbox.key());
        }
        let own = HeldDepth::of(scope, cell.state.as_ref(), mailbox);
        depth = match (depth, own) {
            (Some(held), Some(own)) => Some(held.and(own)),
            (held, own) => held.or(own),
        };
        for (key, mail) in &cell.messages {
            let mailboxes = mailboxes_of(cell, key);
            if mailboxes.contains(mailbox) {
                named = true;
                if own.is_none() {
                    continue;
                }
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
    if listed && !named {
        return HeldMail::NoSuchMailbox;
    }
    let Some(depth) = depth else {
        return HeldMail::NotHeld;
    };
    rows.retain(|row| {
        depth.reaches(&row.mail) && after.as_ref().is_none_or(|after| row.position() < *after)
    });
    rows.sort_by_key(|row| core::cmp::Reverse(row.position()));
    rows.dedup_by_key(|row| row.position());
    let more = rows.len() > limit;
    rows.truncate(limit);
    HeldMail::Held {
        rows,
        more,
        since: depth.since,
    }
}
