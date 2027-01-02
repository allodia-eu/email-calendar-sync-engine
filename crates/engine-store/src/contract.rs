//! The reusable store contract test suite.
//!
//! These are the invariants from `store-and-sync.md`, written once and run
//! against every [`Store`] + [`StoreRead`] backend (the in-memory reference store
//! here, `store-sqlite` and `store-postgres` later). Backends call [`run_all`]
//! from a `#[tokio::test]`.
//!
//! The cross-scope *apply ordering* invariant (containers before members) is an
//! orchestrator concern and is locked in `engine-sync`; this suite verifies the
//! store-level primitive it relies on — per-scope snapshot tombstoning is
//! isolated, and container and member scopes are independent units.
//!
//! Cases are split by surface — `scope_cases` (claim/apply/maintenance/release)
//! and `outbox_cases` (enqueue/claim/mark) — with the shared fixtures here.

use core::time::Duration;

use engine_core::{
    ids::{AccountId, ProviderKey},
    sync::{JmapDataType, Keyed, NoPatch, SyncObject, SyncScope},
    write::{IdempotencyKey, PendingOp, PendingOpKind, ResourceKey},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    lease::{BuildId, LeaseRequest, ManualClock, WorkerId},
    read::StoreRead,
    store::Store,
};

mod build_cases;
mod contact_cases;
mod outbox_cases;
mod recipient_cases;
mod scope_cases;
mod watch_cases;

/// A trivial storable object the suite applies and reads back. Real domain types
/// (`Message`, `CalendarEvent`, …) implement [`Keyed`] the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TestObject {
    key: ProviderKey,
    data: String,
}

impl TestObject {
    fn new(key: &str, data: &str) -> Self {
        Self {
            key: pk(key),
            data: data.to_owned(),
        }
    }
}

impl Keyed for TestObject {
    fn provider_key(&self) -> &ProviderKey {
        &self.key
    }
}

impl SyncObject for TestObject {
    // The suite drives partial writes through `DerivedWrite` directly, which is where a store
    // receives them; nothing here needs a partial *update* form.
    type Patch = NoPatch;
}

fn acct(name: &str) -> AccountId {
    AccountId::try_from(name).expect("valid account id")
}

fn pk(value: &str) -> ProviderKey {
    ProviderKey::new(value).expect("valid provider key")
}

fn email_scope(account: &AccountId) -> SyncScope {
    SyncScope::JmapType {
        account: account.clone(),
        data_type: JmapDataType::Email,
    }
}

fn mailbox_scope(account: &AccountId) -> SyncScope {
    SyncScope::JmapType {
        account: account.clone(),
        data_type: JmapDataType::Mailbox,
    }
}

fn event_scope(account: &AccountId) -> SyncScope {
    SyncScope::JmapType {
        account: account.clone(),
        data_type: JmapDataType::CalendarEvent,
    }
}

fn lease_request(owner: &str, ttl_secs: u64) -> LeaseRequest {
    LeaseRequest::new(WorkerId::new(owner), Duration::from_secs(ttl_secs))
}

fn pending_op(idempotency: &str, resource: &str) -> PendingOp {
    pending_op_of(PendingOpKind::MailEdit, idempotency, resource)
}

fn pending_op_of(kind: PendingOpKind, idempotency: &str, resource: &str) -> PendingOp {
    PendingOp::new(
        IdempotencyKey::new(idempotency).expect("valid idempotency key"),
        kind,
        ResourceKey::new(resource).expect("valid resource key"),
        json!({ "idempotency": idempotency }),
    )
}

/// Runs the full store contract against a fresh store from `make` for each case.
///
/// `make` returns a store wired to a [`ManualClock`] the suite advances to drive
/// lease/TTL expiry. Every backend must pass this suite unchanged.
///
/// The parts are separate futures, each boxed at its await. Inlined, one state
/// machine carries a variant per case and the suite's future outgrows the budget
/// `clippy::large_futures` guards; boxing also keeps adding a case from changing how
/// this function compiles.
pub async fn run_all<S, F>(make: F)
where
    S: Store + StoreRead,
    F: Fn() -> (S, ManualClock),
{
    Box::pin(run_scope_cases(&make)).await;
    Box::pin(run_outbox_cases(&make)).await;
    Box::pin(run_watch_cases(&make)).await;
}

/// The scope half: claim, apply, reconcile, maintenance, release, and the reads over them.
#[allow(
    clippy::cognitive_complexity,
    reason = "a flat list of conformance cases, one call each; the count comes from the awaits, \
              not from branching"
)]
async fn run_scope_cases<S, F>(make: &F)
where
    S: Store + StoreRead,
    F: Fn() -> (S, ManualClock),
{
    let (store, clock) = make();
    scope_cases::stale_lease_is_rejected(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::replay_is_idempotent(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::streaming_page_keeps_cursor(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::snapshot_tombstones_only_absent(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::reconciliation_skips_regressed_op(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::container_and_member_scopes_are_independent(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::scope_lease_is_exclusive_until_released(&store, &clock).await;
    scope_cases::a_renewed_scope_lease_keeps_a_long_pass_its_own(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::abandon_sync_leases_preserves_cursor_and_fences_old_worker(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::maintenance_is_lease_gated(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::reconciliation_resolves_matching_op(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::release_with_stale_token_is_noop(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::forget_scope_drops_objects_rows_and_cursor(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::collection_tag_travels_with_the_cursor(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::fetch_window_travels_with_the_cursor(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::forget_scope_under_a_stale_lease_is_rejected(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::structured_index_rows_replace_and_clear(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::account_scopes_enumerates_an_accounts_scopes(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::schema_status_reports_a_store_this_build_can_use(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::scope_objects_batch_reads_live_objects(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::list_mail_orders_by_date_and_excludes_tombstones(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::list_mail_merges_accounts_into_one_order(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::list_mail_on_threads_gathers_only_the_named_threads(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::list_mail_by_keys_resolves_named_messages(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_mailbox_span_reads_one_mailbox_between_two_instants(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::mailbox_counts_total_and_unread_per_mailbox(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::mailbox_counts_of_agrees_with_the_account_wide_counts(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::mailbox_counts_follow_every_change(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::the_newest_mail_filed_in_chosen_mailboxes_is_one_ordered_window(&store, &clock)
        .await;
    let (store, clock) = make();
    scope_cases::filed_in_reads_the_scopes_of_an_account_as_one_list(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::pages_after_a_place_join_into_the_list_whatever_changes_above_it(&store, &clock)
        .await;
    let (store, clock) = make();
    scope_cases::conversations_stand_at_their_newest_message_in_the_folder(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_page_counts_conversations_and_not_their_messages(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_deleted_message_leaves_the_place_of_its_page(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_conversation_that_left_the_folder_is_gone_from_it(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_conversation_that_moves_is_found_by_its_messages(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_conversation_in_two_folders_stands_once_in_both(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_list_of_messages_is_paged_by_message(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_changed_message_is_in_the_list_or_gone_from_it(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_sorted_listing_ranks_the_whole_folder(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_filtered_listing_keeps_what_it_names_and_counts_it(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_resent_object_keeps_the_columns_no_provider_supplies(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_message_without_an_arrival_is_dated_once_by_the_device(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_message_without_an_arrival_is_dated_by_the_start_of_its_pass(&store, &clock)
        .await;
    let (store, clock) = make();
    scope_cases::a_date_ahead_of_the_pass_that_reads_it_comes_back(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_latest_arrival_bounds_only_a_message_stored_anew(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::arrivals_are_read_from_the_scope_asked(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_reply_joins_its_original_across_scopes(&store, &clock).await;
    scope_cases::a_smaller_owned_id_rekeys_every_member(&store, &clock).await;
    scope_cases::one_page_that_shares_an_id_is_one_thread(&store, &clock).await;
    scope_cases::a_provider_thread_is_never_joined_or_moved(&store, &clock).await;
    scope_cases::a_bare_message_threads_alone_and_stays(&store, &clock).await;
    scope_cases::ungrouped_graphed_mail_is_visible_to_the_store(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::state_change_moves_flags_and_leaves_the_rest(&store, &clock).await;
    scope_cases::state_change_carrying_filing_moves_the_message(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::state_change_for_an_unknown_message_writes_nothing(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::state_change_keeps_the_tokens_it_did_not_carry(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::categories_are_kept_until_a_change_carries_them(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::replacing_an_accounts_labels_replaces_the_whole_list(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::labels_in_use_come_from_the_messages_memberships(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::a_stored_value_that_is_no_label_is_skipped(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::rewriting_a_label_changes_every_message_of_the_account(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::scope_occurrences_reads_the_overlapping_window(&store, &clock).await;
    let (store, clock) = make();
    scope_cases::scope_occurrences_keep_overrides_and_drop_with_the_event(&store, &clock).await;
}

/// The outbox half: enqueue, claim, mark, retry parking, cancellation and the queue read.
async fn run_outbox_cases<S, F>(make: &F)
where
    S: Store + StoreRead,
    F: Fn() -> (S, ManualClock),
{
    let (store, clock) = make();
    outbox_cases::expired_op_lease_is_rejected(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::claim_filters_dependencies_and_resources(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::enqueue_is_idempotent(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::outcomes_record_failure_and_ambiguity(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::unknown_op_is_rejected_and_stateless(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::claim_respects_limit(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_targeted_claim_reaches_an_op_behind_a_backlog(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_targeted_claim_names_why_it_refused(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_dead_lease_holds_no_resource(&store, &clock).await;

    let (store, clock) = make();
    outbox_cases::a_retryable_failure_comes_back_when_its_backoff_elapses(&store, &clock).await;

    let (store, clock) = make();
    outbox_cases::a_retryable_failure_settles_once_its_attempts_run_out(&store, &clock).await;

    let (store, clock) = make();
    outbox_cases::a_cancelled_op_is_never_attempted(&store, &clock).await;

    let (store, clock) = make();
    outbox_cases::a_queue_read_lists_what_has_not_settled(&store, &clock).await;

    let (store, clock) = make();
    outbox_cases::a_parked_retry_can_be_hurried(&store, &clock).await;

    let (store, clock) = make();
    outbox_cases::the_host_verbs_refuse_what_they_cannot_act_on(&store, &clock).await;

    let (store, _) = make();
    outbox_cases::withdrawing_an_op_withdraws_what_waits_on_it(&store).await;

    let (store, clock) = make();
    outbox_cases::an_op_the_previous_process_left_in_flight_is_recovered(&store, &clock).await;

    Box::pin(run_hand_over_cases(make)).await;
}

/// The hand-over record and what the recovery of a dead send turns on.
#[allow(
    clippy::cognitive_complexity,
    reason = "a flat list of conformance cases, one call each; the count comes from the awaits, \
              not from branching"
)]
async fn run_hand_over_cases<S, F>(make: &F)
where
    S: Store + StoreRead,
    F: Fn() -> (S, ManualClock),
{
    let (store, clock) = make();
    outbox_cases::the_hand_over_is_recorded_under_the_current_lease_only(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_dead_send_that_never_handed_over_is_retried_on_every_path(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_dead_send_that_handed_over_awaits_confirmation_on_every_path(&store, &clock)
        .await;
    let (store, clock) = make();
    outbox_cases::a_confirmation_ends_the_old_attempts_say(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_renewed_lease_keeps_a_slow_attempt_its_own(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_send_that_failed_stays_listed_until_the_host_acts(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_sent_copy_resolves_a_dead_send_nothing_recovered_yet(&store, &clock).await;

    let (store, clock) = make();
    outbox_cases::a_queued_keyword_change_shows_at_once_and_survives_a_sync(&store, &clock).await;
    outbox_cases::a_change_with_an_unknown_outcome_is_let_go(&store, &clock).await;
    outbox_cases::a_draft_save_with_an_unknown_outcome_is_held(&store, &clock).await;
    outbox_cases::a_change_let_go_shows_until_the_server_says(&store, &clock).await;
    outbox_cases::a_change_let_go_never_covers_a_later_one(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::only_a_change_that_will_not_happen_goes_back(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::an_accepted_change_outlasts_a_pass_that_read_before_it(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_change_accepted_within_the_second_a_pass_began_outlasts_it(&store, &clock)
        .await;
    let (store, clock) = make();
    outbox_cases::queued_changes_compose_and_one_can_drop_out(&store, &clock).await;
    outbox_cases::a_queued_label_change_shows_on_its_own_axis(&store, &clock).await;
    outbox_cases::a_queued_change_never_leaves_a_message_in_no_mailbox(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_change_to_a_message_not_yet_held_shows_when_it_arrives(&store, &clock).await;
    outbox_cases::a_waiting_op_goes_before_a_newer_one(&store, &clock).await;
    outbox_cases::an_op_can_take_the_turn_of_an_older_one(&store, &clock).await;
    outbox_cases::the_waiting_ops_of_a_resource_are_listed(&store, &clock).await;
    outbox_cases::the_later_of_two_waiting_choices_stands(&store, &clock).await;
    outbox_cases::an_op_out_of_attempts_holds_nothing(&store, &clock).await;
    outbox_cases::an_op_that_cannot_run_holds_nothing(&store, &clock).await;
    outbox_cases::an_op_that_may_run_yet_holds_its_place(&store, &clock).await;
    outbox_cases::an_older_change_never_runs_over_a_newer_one(&store, &clock).await;
    outbox_cases::a_newer_change_takes_only_its_own_values(&store, &clock).await;
    outbox_cases::a_newer_op_replaces_what_it_repeats(&store, &clock).await;
}

/// What the watcher of the stored mail is told, and how long a removal stays listed.
async fn run_watch_cases<S, F>(make: &F)
where
    S: Store + StoreRead,
    F: Fn() -> (S, ManualClock),
{
    let (store, clock) = make();
    watch_cases::a_sync_tells_what_it_stored_and_removed(&store, &clock).await;
    let (store, clock) = make();
    watch_cases::an_arrival_tells_the_messages_it_threads_anew(&store, &clock).await;
    let (store, clock) = make();
    watch_cases::a_queued_change_is_told_as_it_comes_and_goes(&store, &clock).await;
    let (store, clock) = make();
    watch_cases::a_label_rewrite_tells_the_messages_that_carry_it(&store, &clock).await;
    let (store, clock) = make();
    watch_cases::a_forgotten_folder_tells_what_it_held(&store, &clock).await;
    let (store, clock) = make();
    watch_cases::a_large_write_tells_its_account_and_a_panic_stops_nothing(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_removal_stays_listed_until_a_sync_has_shown_it(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_removal_that_will_not_happen_leaves_at_once(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_removal_waits_for_every_folder_that_holds_the_message(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_conversation_stands_at_its_newest_message_left(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_queued_move_hides_its_message_until_it_is_refused(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_settled_move_hides_its_message_until_a_sync(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_removal_hides_nothing_of_another_account(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_queued_delete_hides_from_the_stored_trash(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_labelled_message_leaves_what_its_provider_takes_off(&store, &clock).await;
    let (store, clock) = make();
    outbox_cases::a_moved_message_shows_where_it_arrived(&store, &clock).await;
}

/// Runs contact-generation, people-CAS, and recipient-history contracts.
///
/// Kept separate from [`run_all`] so a backend can implement the generic sync
/// contract before opting into the contact-derived store surface.
pub async fn run_contacts<S, F>(make: F)
where
    S: Store + StoreRead + crate::ContactStore,
    F: Fn() -> (S, ManualClock),
{
    let (store, _) = make();
    contact_cases::contact_generation_and_people_cas(&store).await;
    let (store, _) = make();
    contact_cases::a_person_with_no_name_is_stored(&store).await;
    let (store, _) = make();
    contact_cases::recipient_idempotency_and_suppression(&store).await;
    let (store, _) = make();
    recipient_cases::a_replay_fills_a_missing_sent_instant(&store).await;
    let (store, _) = make();
    contact_cases::contact_photo_cache_is_fingerprint_bound(&store).await;
    contact_cases::contact_photo_cache_separates_resources_on_one_card(&store).await;
    let (store, clock) = make();
    contact_cases::a_recorded_absence_expires_and_is_revision_bound(&store, &clock).await;
    let (store, clock) = make();
    contact_cases::an_unrevisioned_photo_expires_and_a_revisioned_one_does_not(&store, &clock)
        .await;
    let (store, _) = make();
    contact_cases::people_resolve_from_a_batch_of_addresses(&store).await;
}

/// Runs the cases about a store one build of the host leaves and another opens.
///
/// `open` opens a store for a build: the one it is given, as that left it, or a new one. Every
/// call given `None` starts a case of its own.
pub async fn run_builds<S, F>(open: F)
where
    S: Store + StoreRead,
    F: Fn(Option<S>, Option<BuildId>) -> S,
{
    build_cases::another_build_rereads_what_one_could_not_read(&open).await;
    build_cases::a_delta_notes_what_it_skips_and_clears_no_note(&open).await;
    build_cases::a_delta_of_an_older_build_brings_one_more_fresh_read(&open).await;
    build_cases::only_a_named_build_writes_or_acts_on_a_note(&open).await;
    build_cases::forgetting_a_scope_drops_its_note(&open).await;
}
