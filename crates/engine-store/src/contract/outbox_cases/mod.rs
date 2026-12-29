//! Outbox contract cases: enqueue (idempotent), claim (dependency/resource
//! filtering, op-lease expiry, backoff), mark, retry parking, cancellation, and
//! the queue read.

mod claim;
mod hand_over;
mod hidden;
mod interrupted;
mod keeping;
mod keyword_edits;
mod label_edits;
mod let_go;
mod lifecycle;
mod order;
mod queue;
mod removals;
mod replaced;

pub(super) use self::{
    claim::{
        a_dead_lease_holds_no_resource, a_targeted_claim_names_why_it_refused,
        a_targeted_claim_reaches_an_op_behind_a_backlog,
    },
    hand_over::{
        a_confirmation_ends_the_old_attempts_say,
        a_dead_send_that_handed_over_awaits_confirmation_on_every_path,
        a_dead_send_that_never_handed_over_is_retried_on_every_path,
        the_hand_over_is_recorded_under_the_current_lease_only,
    },
    hidden::{
        a_conversation_stands_at_its_newest_message_left,
        a_labelled_message_leaves_what_its_provider_takes_off,
        a_moved_message_shows_where_it_arrived, a_queued_delete_hides_from_the_stored_trash,
        a_queued_move_hides_its_message_until_it_is_refused,
        a_removal_hides_nothing_of_another_account, a_settled_move_hides_its_message_until_a_sync,
    },
    interrupted::{
        a_sent_copy_resolves_a_dead_send_nothing_recovered_yet,
        an_op_the_previous_process_left_in_flight_is_recovered,
    },
    keeping::{
        a_renewed_lease_keeps_a_slow_attempt_its_own,
        a_send_that_failed_stays_listed_until_the_host_acts,
    },
    keyword_edits::{
        FLAGGED, SEEN, a_change_accepted_within_the_second_a_pass_began_outlasts_it,
        a_change_to_a_message_not_yet_held_shows_when_it_arrives,
        a_queued_keyword_change_shows_at_once_and_survives_a_sync, accepted,
        an_accepted_change_outlasts_a_pass_that_read_before_it, flag,
        only_a_change_that_will_not_happen_goes_back, passes_over, queue,
        queued_changes_compose_and_one_can_drop_out, refused, server_reports, settle, stored,
    },
    label_edits::{
        a_queued_change_never_leaves_a_message_in_no_mailbox,
        a_queued_label_change_shows_on_its_own_axis,
    },
    let_go::{
        a_change_let_go_never_covers_a_later_one, a_change_let_go_shows_until_the_server_says,
        a_change_with_an_unknown_outcome_is_let_go, a_draft_save_with_an_unknown_outcome_is_held,
        unknown,
    },
    lifecycle::{
        claim_filters_dependencies_and_resources, claim_respects_limit, enqueue_is_idempotent,
        expired_op_lease_is_rejected, outcomes_record_failure_and_ambiguity,
        unknown_op_is_rejected_and_stateless, withdrawing_an_op_withdraws_what_waits_on_it,
    },
    order::{
        a_waiting_op_goes_before_a_newer_one, an_op_can_take_the_turn_of_an_older_one,
        an_op_out_of_attempts_holds_nothing, an_op_that_cannot_run_holds_nothing,
        an_op_that_may_run_yet_holds_its_place, the_later_of_two_waiting_choices_stands,
        the_waiting_ops_of_a_resource_are_listed,
    },
    queue::{
        a_cancelled_op_is_never_attempted, a_parked_retry_can_be_hurried,
        a_queue_read_lists_what_has_not_settled,
        a_retryable_failure_comes_back_when_its_backoff_elapses,
        a_retryable_failure_settles_once_its_attempts_run_out,
        the_host_verbs_refuse_what_they_cannot_act_on,
    },
    removals::{
        a_removal_stays_listed_until_a_sync_has_shown_it,
        a_removal_that_will_not_happen_leaves_at_once,
        a_removal_waits_for_every_folder_that_holds_the_message,
    },
    replaced::{
        a_newer_change_takes_only_its_own_values, a_newer_op_replaces_what_it_repeats,
        an_older_change_never_runs_over_a_newer_one,
    },
};
