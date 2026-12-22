//! Replacing the account's rules over Graph, one `messageRule` at a time
//! (`filters-and-out-of-office.md`, §4: "Graph and Gmail adapters diff `base` against `rules`").
//!
//! 1. **Planned** by `plan_rules` in edit mode against [`vocabulary`], whose features and limits
//!    say everything the writer (`crate::rules_write`) cannot place. A rule the plan does not keep
//!    is not written, and the rule it was read as stays where it is, as it was: the edit did not
//!    apply, and the receipt names it ([`RulesReceipt::left_as_read`]), as it does every rule not
//!    kept whose read rule the write left in place.
//! 2. **Refused before sending** where `base` was not read (no version, or a raw form that is not
//!    the one its version names: `Permanent`), or where the listing moved since (`Conflict`).
//!    Graph's listing can lag a write it has just answered (observed: a rule `POST`ed a moment
//!    earlier was not yet listed), so the check narrows the race and does not close it.
//! 3. **Removed first**: every rule of `base` no rule handed in names is `DELETE`d (one already
//!    gone is the state asked for), so the positions below are those of the rules that stay.
//! 4. **Written in order, by position.** Graph keeps the rules as a list: `sequence` is a rule's
//!    position, renumbered on every change, and a number past the end is clamped to it (observed).
//!    So the writer keeps the server's list as it goes and sends only what moves it: a new rule is
//!    `POST`ed at the position it takes; a rule elsewhere than its position gets a `PATCH` of its
//!    `sequence` alone; a rule in place is not sent. Inserting or moving one rule moves no other.
//! 5. **Changed in place where Graph can.** A changed rule is `PATCH`ed whole, its recipients'
//!    names kept. Graph does not clear a part on `PATCH`: a predicate, an action or the name sent
//!    as `null` stays as it was (observed). So a change that drops a part is written as a new rule
//!    in its place, `POST`ed first, and the old one is `DELETE`d after it; a rule given no name
//!    gets the name Graph chooses for it (observed).
//! 6. **Read-only rules are never sent.** One whose position is still right is in its place; one
//!    the caller changed, moved out of place or removed is a `Permanent` failure.
//!
//! Each request's failure is a [`RuleWriteFailure`] in the receipt, by position and class, and the
//! rest go ahead. The rule's outcome says so too ([`LossReason::NotWritten`]): not kept where the
//! rule itself was not stored, reduced where only its place was not, so no outcome reads whole for
//! a rule the receipt lists as failed. A rule the writer cannot place despite the plan is a bug
//! handled the same way: the server's rule stays as it was. The receipt carries no version: the
//! listing can lag the writes just made, so the next write reads first.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::{
    error::FailureClass,
    ids::MailboxId,
    mail::MailboxRole,
    rules::{
        FailedRule, Kept, MailRule, PlanMode, RuleOutcome, RulePart, RuleSet, RuleWriteFailure,
        RulesReceipt, plan_rules,
    },
};
use engine_provider::{ProviderError, ProviderResult, RuleListing, RuleWriteEnding};
use serde_json::{Map, Value, json};

use crate::{
    error::GraphError,
    fetch::well_known_id,
    json::opt_str,
    mailbox_write::is_not_found,
    rules::{Listing, RULES, vocabulary},
    rules_write::{self, roles_needed, well_known},
    transport::GraphClient,
};

pub(crate) async fn replace(
    client: &GraphClient,
    base: &RuleSet,
    rules: &[MailRule],
) -> ProviderResult<RulesReceipt> {
    let plan = plan_rules(rules, &vocabulary(), PlanMode::Edit);
    RuleListing::of_base(base, Listing::from_raw, |read| &read.listing)?;
    let now = Listing::read(client).await?;
    now.listing.unchanged_since(base)?;
    let len = now.rules.len();
    let mut keep = BTreeSet::new();
    let mut claimed = BTreeMap::new();
    let mut order = Vec::with_capacity(plan.rules.len());
    for planned in &plan.rules {
        let existing = now
            .listing
            .index_of(&planned.rule, len)
            .filter(|index| keep.insert(*index));
        if let Some(index) = existing {
            claimed.insert(index, planned.source);
        }
        order.push((planned.source, &planned.rule, existing));
    }
    // A rule the plan does not keep leaves the rule it was read as where it is: the edit did not
    // apply, and nothing is removed for it.
    let mut left = BTreeSet::new();
    for outcome in plan.outcomes.iter().filter(|o| o.kept == Kept::NotKept) {
        if let Some(index) = now.listing.index_of(&rules[outcome.source], len)
            && !keep.contains(&index)
            && left.insert(index)
        {
            claimed.insert(index, outcome.source);
        }
    }
    let mut write = Write {
        client,
        now: &now,
        outcomes: plan.outcomes,
        failures: Vec::new(),
        folders: BTreeMap::new(),
        live: (0..now.rules.len()).map(Slot::Read).collect(),
        placed: 0,
        pending: keep.clone(),
        ending: RuleWriteEnding::default(),
    };
    for index in (0..len).filter(|index| !keep.contains(index) && !left.contains(index)) {
        write.remove(index).await;
    }
    for (source, rule, existing) in order {
        write.one(source, rule, existing).await;
    }
    // A rule not kept, whether the plan left it out or its write failed, leaves the rule it
    // claimed as it was read.
    let left_as_read = now.listing.left_as_read(
        rules,
        &write.outcomes,
        &write.failures,
        len,
        |source, index| claimed.get(&index) == Some(&source),
    );
    // The listing can lag the writes just answered (observed), so a read now names no version a
    // later write could trust: the receipt carries none, and the next write reads first.
    Ok(RulesReceipt::new(None, write.outcomes)
        .with_failures(write.failures)
        .with_left_as_read(left_as_read))
}

struct Write<'a> {
    client: &'a GraphClient,
    now: &'a Listing,
    outcomes: Vec<RuleOutcome>,
    failures: Vec<RuleWriteFailure>,
    /// The folder each role resolved to; `None` where the account has none.
    folders: BTreeMap<MailboxRole, Option<MailboxId>>,
    /// The server's list as the writes leave it, in position order.
    live: Vec<Slot>,
    /// How many of `live`'s first entries are final: the rules written so far, and any the
    /// writer could not move or remove among them.
    placed: usize,
    /// The rules read that are still to be written.
    pending: BTreeSet<usize>,
    /// The failure that reaches every later rule, once one is met: nothing more is sent.
    ending: RuleWriteEnding,
}

/// One entry of the server's list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// The rule at this index of the listing read.
    Read(usize),
    /// A rule this write created.
    Created,
}

/// What part of a rule a failure cost it: the rule as given, or only its place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cost {
    Rule,
    Place,
}

impl Write<'_> {
    /// Writes one planned rule at the next position: the rule at `existing` in the listing, or a
    /// new one.
    async fn one(&mut self, source: usize, rule: &MailRule, existing: Option<usize>) {
        self.skip_unplaced();
        let Some(index) = existing else {
            if let Some(body) = self.body(source, rule, None).await
                && self.create(source, body).await
            {
                self.live.insert(self.placed, Slot::Created);
                self.placed += 1;
            }
            return;
        };
        self.pending.remove(&index);
        let Some(at) = self.live.iter().position(|slot| *slot == Slot::Read(index)) else {
            return;
        };
        let old = &self.now.rules[index];
        // Graph names every rule and clears nothing on a `PATCH`: a name the rule no longer has
        // is left as it was, and the outcome says so.
        let mut wanted = rule.clone();
        let mut name_kept = false;
        if wanted.name.is_none()
            && let Some(name) = self.now.rule(index).and_then(|read| read.name)
        {
            wanted.name = Some(name);
            name_kept = true;
        }
        let rule = &wanted;
        let unchanged = self.now.rule(index).as_ref() == Some(rule);
        if read_only(old) {
            // Never sent. In its place where its position is already right.
            if !unchanged {
                self.failed(source, Cost::Rule, refused(source));
            } else if at != self.placed {
                self.failed(source, Cost::Place, refused(source));
            }
            if at == self.placed {
                self.placed += 1;
            }
            return;
        }
        if name_kept && !read_only(old) {
            self.lost(source, RulePart::Name);
        }
        let Some(url) = self.rule_url(index) else {
            // An id Graph would split into two path segments is not sent until proven live.
            if !unchanged {
                self.failed(source, Cost::Rule, refused(source));
            } else if at != self.placed {
                self.failed(source, Cost::Place, refused(source));
            }
            if at == self.placed {
                self.placed += 1;
            }
            return;
        };
        let mut patch = Map::new();
        if !unchanged {
            let Some(body) = self.body(source, rule, Some(old)).await else {
                if at == self.placed {
                    self.placed += 1;
                }
                return;
            };
            if rules_write::drops(&body, old) {
                // Graph keeps on a `PATCH` what it is asked to clear: a new rule in its place.
                if self.create(source, body).await {
                    self.live.insert(self.placed, Slot::Created);
                    self.placed += 1;
                    let at = at + 1;
                    if self.delete(FailedRule::Removed(index), index).await {
                        self.live.remove(at);
                    } else {
                        // The old rule stays beside the new one: the outcome says so too.
                        self.outcomes[source].left_beside();
                    }
                }
                return;
            }
            patch = body;
        }
        let moved = at != self.placed;
        if moved {
            patch.insert("sequence".to_owned(), json!(self.placed + 1));
        }
        if patch.is_empty() {
            self.placed += 1;
            return;
        }
        let answer = if let Some(unsent) = self.ending.unsent(FailedRule::Written(source)) {
            Err(unsent)
        } else {
            let client = self.client;
            match client
                .patch(&url, "application/json", None, encode(&patch))
                .await
            {
                Ok(_) => Ok(()),
                Err(err) => Err(self.ended_by(failure(source, &err), err)),
            }
        };
        match answer {
            Ok(()) => {
                let slot = self.live.remove(at);
                self.live.insert(self.placed, slot);
                self.placed += 1;
            }
            Err(failed) => {
                let cost = if unchanged { Cost::Place } else { Cost::Rule };
                self.failed(source, cost, failed);
                if !moved {
                    self.placed += 1;
                }
            }
        }
    }

    /// Steps over the entries at the next position that no written rule will take: a read-only
    /// rule left out, a rule whose removal failed, a rule left out of place by a failed move.
    fn skip_unplaced(&mut self) {
        // Every rule still to be written is found later in the list; what sits at the next
        // position and is not one of them stays where it is.
        while let Some(Slot::Read(index)) = self.live.get(self.placed).copied() {
            if self.pending.contains(&index) {
                break;
            }
            self.placed += 1;
        }
    }

    /// `POST`s a new rule at the next position; whether Graph took it.
    async fn create(&mut self, source: usize, mut body: Map<String, Value>) -> bool {
        if let Some(unsent) = self.ending.unsent(FailedRule::Written(source)) {
            self.failed(source, Cost::Rule, unsent);
            return false;
        }
        body.insert("sequence".to_owned(), json!(self.placed + 1));
        let url = self.client.url(RULES);
        match self
            .client
            .post(&url, "application/json", encode(&body))
            .await
        {
            Ok(_) => true,
            Err(err) => {
                let failed = self.ended_by(failure(source, &err), err);
                self.failed(source, Cost::Rule, failed);
                false
            }
        }
    }

    /// `failed`, the failure `err` gave its rule, after noting whether it ends the write: a
    /// failure that reaches every later rule ([`ProviderError::ends_batch`]) stops every later
    /// request.
    fn ended_by(&mut self, failed: RuleWriteFailure, err: GraphError) -> RuleWriteFailure {
        self.ending.note(failed, &ProviderError::from(err))
    }

    /// Records `failure`, and on the rule's outcome what it cost.
    fn failed(&mut self, source: usize, cost: Cost, failure: RuleWriteFailure) {
        self.failures.push(failure);
        self.outcomes[source].not_written(match cost {
            Cost::Rule => RulePart::Rule,
            Cost::Place => RulePart::Order,
        });
    }

    /// Records on a rule's outcome a part not written as asked though the rule was stored: its
    /// name left as it was, or an old copy left beside it.
    fn lost(&mut self, source: usize, part: RulePart) {
        self.outcomes[source].written_short(part);
    }

    /// Removes a rule left out, unless it is read-only.
    async fn remove(&mut self, index: usize) {
        if read_only(&self.now.rules[index]) {
            let refused =
                RuleWriteFailure::new(FailedRule::Removed(index), FailureClass::Permanent);
            self.failures.push(refused);
            return;
        }
        if self.delete(FailedRule::Removed(index), index).await {
            self.live.retain(|slot| *slot != Slot::Read(index));
        }
    }

    /// `DELETE`s the rule at `index`; whether it is gone, one already gone included.
    async fn delete(&mut self, rule: FailedRule, index: usize) -> bool {
        let Some(url) = self.rule_url(index) else {
            // Not sent, so never counted as gone.
            self.failures
                .push(RuleWriteFailure::new(rule, FailureClass::Permanent));
            return false;
        };
        if let Some(unsent) = self.ending.unsent(rule) {
            self.failures.push(unsent);
            return false;
        }
        match self.client.delete(&url, None).await {
            Err(err) if !is_not_found(&err) => {
                let failed = with_outcome(RuleWriteFailure::new(rule, err.failure_class()), &err);
                let failed = self.ended_by(failed, err);
                self.failures.push(failed);
                false
            }
            _ => true,
        }
    }

    /// The rule's own URL, its id one percent-encoded path segment; `None` for an id holding a
    /// `/`, which Graph decodes and splits (`crate::principal`), until one is proven live.
    fn rule_url(&self, index: usize) -> Option<String> {
        let id = opt_str(&self.now.rules[index], "id").filter(|id| !id.contains('/'))?;
        Some(self.client.url(&format!("{RULES}/{}", encode_id(id))))
    }

    /// `rule`'s body, or `None` where it is not written, the failure recorded: a folder it names
    /// by role could not be looked up, or the writer cannot place a part the plan let through (a
    /// bug: the server's rule stays as it was).
    async fn body(
        &mut self,
        source: usize,
        rule: &MailRule,
        old: Option<&Value>,
    ) -> Option<Map<String, Value>> {
        for role in roles_needed(rule) {
            if self.folders.contains_key(&role) {
                continue;
            }
            let found = match well_known(&role) {
                None => None,
                // A lookup is a request, which an ended write no longer sends.
                Some(_) if self.ending.has_ended() => {
                    let unsent = self.ending.unsent(FailedRule::Written(source));
                    self.failed(source, Cost::Rule, unsent.expect("the write has ended"));
                    return None;
                }
                Some(alias) => match well_known_id(self.client, alias).await {
                    Ok(id) => Some(id),
                    Err(err) if is_not_found(&err) => None,
                    Err(err) => {
                        let failed = self.ended_by(unsent_after(source, &err), err);
                        self.failed(source, Cost::Rule, failed);
                        return None;
                    }
                },
            };
            self.folders.insert(role, found);
        }
        let folders = &self.folders;
        let mut body = rules_write::body(rule, &|role| folders.get(role).cloned().flatten()).ok();
        match (&mut body, old) {
            (None, _) => self.failed(source, Cost::Rule, refused(source)),
            (Some(body), Some(old)) => rules_write::keep_names(body, old),
            (Some(_), None) => {}
        }
        body
    }
}

fn read_only(rule: &Value) -> bool {
    rule.get("isReadOnly").and_then(Value::as_bool) == Some(true)
}

/// The failure of the request that writes the rule handed in at `source`, by class, and whether
/// it may have landed.
fn failure(source: usize, err: &GraphError) -> RuleWriteFailure {
    with_outcome(
        RuleWriteFailure::new(FailedRule::Written(source), err.failure_class()),
        err,
    )
}

/// The failure of a request a rule needed first (a lookup of what it names): the rule handed in at
/// `source` was not sent, whatever became of that request.
fn unsent_after(source: usize, err: &GraphError) -> RuleWriteFailure {
    with_credential(
        RuleWriteFailure::new(FailedRule::Written(source), err.failure_class()),
        err,
    )
}

/// `failed`, with what `err` says beyond its class: whether the change may have landed, and
/// whether no credential could be had for it.
fn with_outcome(failed: RuleWriteFailure, err: &GraphError) -> RuleWriteFailure {
    let failed = with_credential(failed, err);
    if err.may_have_been_applied() {
        failed.outcome_unknown()
    } else {
        failed
    }
}

fn with_credential(failed: RuleWriteFailure, err: &GraphError) -> RuleWriteFailure {
    match err {
        GraphError::Credential(source) if source.is_credential_failure() => {
            failed.credential_failure()
        }
        _ => failed,
    }
}

/// A rule this adapter does not send: it will not be stored as given, whatever is retried.
fn refused(source: usize) -> RuleWriteFailure {
    RuleWriteFailure::new(FailedRule::Written(source), FailureClass::Permanent)
}

/// A rule id as one path segment: every byte but RFC 3986's unreserved ones percent-encoded, so a
/// `/`, `+` or `=` in a base64 id is data.
fn encode_id(id: &str) -> String {
    use core::fmt::Write as _;

    id.bytes()
        .fold(String::with_capacity(id.len()), |mut out, byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                out.push(char::from(byte));
            } else {
                let _ = write!(out, "%{byte:02X}");
            }
            out
        })
}

fn encode(body: &Map<String, Value>) -> Vec<u8> {
    // A map of JSON values always serializes.
    serde_json::to_vec(body).unwrap_or_default()
}

#[cfg(test)]
#[path = "rules_apply_list_tests.rs"]
mod list_tests;
#[cfg(test)]
#[path = "rules_apply_order_tests.rs"]
mod order_tests;
#[cfg(test)]
#[path = "rules_apply_tests.rs"]
mod tests;
