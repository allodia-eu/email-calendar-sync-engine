//! Scope-keyed contract cases: claim, apply (delta and snapshot), reconcile,
//! maintenance, and release.

mod apply;
mod arrival;
mod categories;
mod collection_tag;
mod conversations;
mod fetch_window;
mod forget;
mod labels;
mod lease;
mod list_ordered;
mod list_page;
mod mail;
mod mailbox;
mod mailbox_counts_of;
mod mailbox_page;
mod mailbox_window;
mod occurrences;
mod read;
mod state_change;
mod threading;

pub(super) use self::{
    apply::{
        container_and_member_scopes_are_independent, reconciliation_resolves_matching_op,
        reconciliation_skips_regressed_op, replay_is_idempotent, snapshot_tombstones_only_absent,
        streaming_page_keeps_cursor,
    },
    arrival::{
        a_date_ahead_of_the_pass_that_reads_it_comes_back,
        a_latest_arrival_bounds_only_a_message_stored_anew,
        a_message_without_an_arrival_is_dated_by_the_start_of_its_pass,
        a_message_without_an_arrival_is_dated_once_by_the_device,
        arrivals_are_read_from_the_scope_asked,
    },
    categories::categories_are_kept_until_a_change_carries_them,
    collection_tag::collection_tag_travels_with_the_cursor,
    conversations::{
        a_conversation_in_two_folders_stands_once_in_both,
        a_conversation_that_left_the_folder_is_gone_from_it,
        a_conversation_that_moves_is_found_by_its_messages,
        a_deleted_message_leaves_the_place_of_its_page,
        a_page_counts_conversations_and_not_their_messages,
        conversations_stand_at_their_newest_message_in_the_folder,
    },
    fetch_window::fetch_window_travels_with_the_cursor,
    forget::{
        forget_scope_drops_objects_rows_and_cursor, forget_scope_under_a_stale_lease_is_rejected,
    },
    labels::{
        a_stored_value_that_is_no_label_is_skipped,
        labels_in_use_come_from_the_messages_memberships,
        replacing_an_accounts_labels_replaces_the_whole_list,
        rewriting_a_label_changes_every_message_of_the_account, store_message,
    },
    lease::{
        a_renewed_scope_lease_keeps_a_long_pass_its_own,
        abandon_sync_leases_preserves_cursor_and_fences_old_worker, maintenance_is_lease_gated,
        release_with_stale_token_is_noop, scope_lease_is_exclusive_until_released,
        stale_lease_is_rejected,
    },
    list_ordered::{
        a_filtered_listing_keeps_what_it_names_and_counts_it,
        a_sorted_listing_ranks_the_whole_folder,
    },
    list_page::{
        INBOX, a_changed_message_is_in_the_list_or_gone_from_it,
        a_list_of_messages_is_paged_by_message, inbox, page, places,
    },
    mail::{
        a_resent_object_keeps_the_columns_no_provider_supplies,
        list_mail_by_keys_resolves_named_messages, list_mail_merges_accounts_into_one_order,
        list_mail_on_threads_gathers_only_the_named_threads,
        list_mail_orders_by_date_and_excludes_tombstones,
    },
    mailbox::{
        a_mailbox_span_reads_one_mailbox_between_two_instants,
        mailbox_counts_total_and_unread_per_mailbox,
    },
    mailbox_counts_of::{
        mailbox_counts_follow_every_change, mailbox_counts_of_agrees_with_the_account_wide_counts,
    },
    mailbox_page::pages_after_a_place_join_into_the_list_whatever_changes_above_it,
    mailbox_window::{
        apply_in, apply_threaded, filed_in_reads_the_scopes_of_an_account_as_one_list,
        the_newest_mail_filed_in_chosen_mailboxes_is_one_ordered_window,
    },
    occurrences::{
        scope_occurrences_keep_overrides_and_drop_with_the_event,
        scope_occurrences_reads_the_overlapping_window,
    },
    read::{
        account_scopes_enumerates_an_accounts_scopes,
        schema_status_reports_a_store_this_build_can_use, scope_objects_batch_reads_live_objects,
        structured_index_rows_replace_and_clear,
    },
    state_change::{
        state_change_carrying_filing_moves_the_message,
        state_change_for_an_unknown_message_writes_nothing,
        state_change_keeps_the_tokens_it_did_not_carry,
        state_change_moves_flags_and_leaves_the_rest,
    },
    threading::{
        a_bare_message_threads_alone_and_stays, a_provider_thread_is_never_joined_or_moved,
        a_reply_joins_its_original_across_scopes, a_smaller_owned_id_rekeys_every_member, message,
        one_page_that_shares_an_id_is_one_thread, other_scope, sync_page,
        ungrouped_graphed_mail_is_visible_to_the_store,
    },
};
