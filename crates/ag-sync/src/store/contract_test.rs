//! The behavior every store shares, as scenarios over `&dyn Store` that
//! each adapter's suite runs against a fresh, empty store of its own, so
//! the adapters cannot drift apart.

#[path = "contract_test/acceptance_test.rs"]
pub(crate) mod acceptance_test;
#[path = "contract_test/agent_decision_test.rs"]
pub(crate) mod agent_decision_test;
#[path = "contract_test/block_test.rs"]
pub(crate) mod block_test;
#[path = "contract_test/call_test.rs"]
pub(crate) mod call_test;
#[path = "contract_test/change_decision_test.rs"]
pub(crate) mod change_decision_test;
#[path = "contract_test/checkpoint_test.rs"]
pub(crate) mod checkpoint_test;
#[path = "contract_test/claim_release_test.rs"]
pub(crate) mod claim_release_test;
#[path = "contract_test/claim_test.rs"]
pub(crate) mod claim_test;
#[path = "contract_test/claim_worker_test.rs"]
pub(crate) mod claim_worker_test;
#[path = "contract_test/closing_check_test.rs"]
pub(crate) mod closing_check_test;
#[path = "contract_test/closure_test.rs"]
pub(crate) mod closure_test;
#[path = "contract_test/concurrency_test.rs"]
pub(crate) mod concurrency_test;
#[path = "contract_test/decision_answer_test.rs"]
pub(crate) mod decision_answer_test;
#[path = "contract_test/decision_test.rs"]
pub(crate) mod decision_test;
#[path = "contract_test/dependency_test.rs"]
pub(crate) mod dependency_test;
#[path = "contract_test/digest_test.rs"]
pub(crate) mod digest_test;
#[path = "contract_test/earlier_decision_test.rs"]
pub(crate) mod earlier_decision_test;
#[path = "contract_test/edit_test.rs"]
pub(crate) mod edit_test;
#[path = "contract_test/embedding_test.rs"]
pub(crate) mod embedding_test;
#[path = "contract_test/empty_milestone_test.rs"]
pub(crate) mod empty_milestone_test;
#[path = "contract_test/follow_up_test.rs"]
pub(crate) mod follow_up_test;
#[path = "contract_test/funnel_test.rs"]
pub(crate) mod funnel_test;
#[path = "contract_test/human_input_test.rs"]
pub(crate) mod human_input_test;
#[path = "contract_test/idea_decision_test.rs"]
pub(crate) mod idea_decision_test;
#[path = "contract_test/idea_planning_test.rs"]
pub(crate) mod idea_planning_test;
#[path = "contract_test/idea_test.rs"]
pub(crate) mod idea_test;
#[path = "contract_test/invitation_test.rs"]
pub(crate) mod invitation_test;
#[path = "contract_test/kind_test.rs"]
pub(crate) mod kind_test;
#[path = "contract_test/leave_test.rs"]
pub(crate) mod leave_test;
#[path = "contract_test/link_test.rs"]
pub(crate) mod link_test;
#[path = "contract_test/member_test.rs"]
pub(crate) mod member_test;
#[path = "contract_test/milestone_dependency_test.rs"]
pub(crate) mod milestone_dependency_test;
#[path = "contract_test/milestone_test.rs"]
pub(crate) mod milestone_test;
#[path = "contract_test/milestone_usage_test.rs"]
pub(crate) mod milestone_usage_test;
#[path = "contract_test/notice_test.rs"]
pub(crate) mod notice_test;
#[path = "contract_test/other_claims_test.rs"]
pub(crate) mod other_claims_test;
#[path = "contract_test/ownership_test.rs"]
pub(crate) mod ownership_test;
#[path = "contract_test/person_only_test.rs"]
pub(crate) mod person_only_test;
#[path = "contract_test/person_wait_test.rs"]
pub(crate) mod person_wait_test;
#[path = "contract_test/project_test.rs"]
pub(crate) mod project_test;
#[path = "contract_test/pull_request_test.rs"]
pub(crate) mod pull_request_test;
#[path = "contract_test/quota_test.rs"]
pub(crate) mod quota_test;
#[path = "contract_test/recorded_decision_test.rs"]
pub(crate) mod recorded_decision_test;
#[path = "contract_test/released_test.rs"]
pub(crate) mod released_test;
#[path = "contract_test/repair_test.rs"]
pub(crate) mod repair_test;
#[path = "contract_test/repository_test.rs"]
pub(crate) mod repository_test;
#[path = "contract_test/review_due_test.rs"]
pub(crate) mod review_due_test;
#[path = "contract_test/review_record_test.rs"]
pub(crate) mod review_record_test;
#[path = "contract_test/review_schedule_test.rs"]
pub(crate) mod review_schedule_test;
#[path = "contract_test/roadmap_test.rs"]
pub(crate) mod roadmap_test;
#[path = "contract_test/roster_test.rs"]
pub(crate) mod roster_test;
#[path = "contract_test/rule_test.rs"]
pub(crate) mod rule_test;
#[path = "contract_test/settle_test.rs"]
pub(crate) mod settle_test;
#[path = "contract_test/spike_test.rs"]
pub(crate) mod spike_test;
#[path = "contract_test/stale_notice_test.rs"]
pub(crate) mod stale_notice_test;
#[path = "contract_test/status_test.rs"]
pub(crate) mod status_test;
#[path = "contract_test/support_test.rs"]
pub(crate) mod support_test;
#[path = "contract_test/task_test.rs"]
pub(crate) mod task_test;
#[path = "contract_test/task_time_test.rs"]
pub(crate) mod task_time_test;
#[path = "contract_test/token_test.rs"]
pub(crate) mod token_test;
#[path = "contract_test/undelivered_test.rs"]
pub(crate) mod undelivered_test;
#[path = "contract_test/unfinished_test.rs"]
pub(crate) mod unfinished_test;
#[path = "contract_test/usage_test.rs"]
pub(crate) mod usage_test;
#[path = "contract_test/wait_test.rs"]
pub(crate) mod wait_test;
#[path = "contract_test/work_test.rs"]
pub(crate) mod work_test;
#[path = "contract_test/work_time_test.rs"]
pub(crate) mod work_time_test;
#[path = "contract_test/worker_test.rs"]
pub(crate) mod worker_test;

/// Invokes `$adapter!` with every scenario as `module::scenario`, so each
/// adapter's suite runs the same list.
macro_rules! scenarios {
    ($adapter:ident) => {
        $adapter! {
            acceptance_test::a_task_and_a_milestone_keep_their_criteria_in_order_from_creation,
            acceptance_test::a_tasks_criteria_are_replaced_whole_while_open_and_logged_once,
            acceptance_test::a_milestones_criteria_are_replaced_whole_while_open_and_logged_once,
            acceptance_test::a_closed_milestone_takes_no_criteria_until_it_is_reopened,
            acceptance_test::a_task_finished_with_every_criterion_named_reads_confirmed,
            acceptance_test::a_checkpoints_own_refusal_comes_before_one_about_its_criteria,
            acceptance_test::a_milestone_closed_as_done_with_every_criterion_named_reads_confirmed_until_reopened,
            funnel_test::the_funnel_counts_each_step_of_the_projects_created_in_the_window,
            human_input_test::a_task_is_filed_with_its_forecast_and_every_read_carries_it,
            human_input_test::a_forecast_is_set_and_changed_and_each_change_is_logged_once,
            human_input_test::a_forecast_stores_reads_and_changes_its_topic_and_each_change_is_logged_once,
            human_input_test::a_person_records_input_that_replaces_the_one_before_and_the_log_keeps_both,
            human_input_test::a_person_records_no_input_a_task_does_not_forecast_nor_text_outside_its_limits,
            human_input_test::an_unanswered_required_forecast_due_before_start_refuses_every_way_to_take_the_task,
            human_input_test::a_claim_held_when_the_forecast_became_required_stays_and_an_answer_lifts_the_gate,
            human_input_test::an_unanswered_required_forecast_due_at_landing_refuses_only_the_finish,
            human_input_test::an_input_due_at_landing_gates_no_other_move_and_an_answer_lifts_it,
            human_input_test::a_task_gated_before_start_reads_blocked_until_it_is_claimed_or_answered,
            human_input_test::a_status_and_the_roadmap_list_a_task_gated_before_start_as_blocked,
            human_input_test::the_owner_queue_counts_the_open_tasks_forecast_to_need_input_that_has_none,
            member_test::a_project_does_not_exist_for_an_account_that_is_not_its_member,
            invitation_test::an_invitee_accepts_into_the_project_and_reads_it_by_its_key,
            invitation_test::only_the_owner_invites_and_revokes,
            invitation_test::only_the_invitee_answers_and_an_expired_invitation_is_gone,
            invitation_test::inviting_again_renews_the_pending_invitation,
            invitation_test::a_project_keeps_to_its_members_and_pending_invitations,
            invitation_test::simultaneous_acceptances_and_a_revocation_settle_once,
            invitation_test::an_invitee_reads_its_invitations_the_oldest_first,
            invitation_test::an_account_keeps_to_its_limit_of_pending_invitations,
            invitation_test::simultaneous_invitations_of_one_account_keep_to_its_limit,
            leave_test::the_owner_removes_a_member_whose_claims_end_and_whose_work_stays,
            leave_test::the_waits_on_a_departing_member_become_outside_waits,
            leave_test::a_removed_member_reaches_the_project_no_more,
            leave_test::a_member_leaves_and_only_the_owner_removes_others,
            leave_test::a_removed_member_rejoins_through_a_new_invitation,
            ownership_test::the_owner_hands_the_project_to_a_member_that_every_reader_sees_at_once,
            ownership_test::the_new_owner_alone_manages_the_project_and_the_former_owner_may_leave,
            ownership_test::only_the_owner_hands_ownership_and_only_to_another_member,
            ownership_test::a_project_keeps_the_account_that_created_it_when_ownership_moves,
            dependency_test::dependencies_are_stored_and_logged_on_the_dependent,
            milestone_dependency_test::a_milestone_is_created_with_its_dependencies_in_one_step,
            milestone_dependency_test::dependencies_are_changed_and_logged_on_the_dependent,
            milestone_dependency_test::a_refused_milestone_dependency_change_changes_nothing,
            milestone_dependency_test::a_milestone_names_only_its_own_projects_milestones,
            dependency_test::a_change_that_changes_nothing_appends_nothing,
            dependency_test::a_refused_change_changes_nothing,
            dependency_test::a_task_is_created_with_its_dependencies_in_one_step,
            dependency_test::a_creation_with_a_bad_dependency_creates_nothing,
            dependency_test::a_task_answers_twenty_dependents_and_counts_the_rest,
            dependency_test::a_canceled_dependency_stays_until_removed,
            dependency_test::a_cycle_is_refused_through_open_tasks_only,
            dependency_test::simultaneous_halves_of_a_cycle_pass_once,
            dependency_test::every_read_says_what_a_task_waits_on_as_its_dependencies_close,
            dependency_test::each_new_dependency_answers_what_it_costs,
            roadmap_test::a_roadmap_reads_what_each_task_waits_on_and_adds_up_to_the_status,
            roadmap_test::a_roadmap_scope_names_a_milestone_of_the_project,
            roadmap_test::too_many_open_tasks_are_counted_without_dependencies,
            roadmap_test::a_roadmap_answers_a_scopes_done_work_on_request_latest_first,
            roadmap_test::a_roadmap_counts_checkpoints_in_scope_and_names_one_its_chain_passes,
            call_test::a_call_creates_its_tasks_in_order_with_their_dependencies,
            call_test::a_refused_call_creates_nothing,
            call_test::two_sessions_filing_one_plan_are_refused_whole,
            call_test::a_call_never_counts_a_task_one_depends_on_as_similar,
            checkpoint_test::a_held_checkpoint_produces_tasks_and_its_finish_rewires_its_dependents,
            checkpoint_test::a_checkpoint_finishes_only_with_what_it_produced_or_nothing_needed,
            checkpoint_test::a_rewiring_into_a_cycle_or_past_twenty_refuses_the_finish,
            checkpoint_test::a_task_past_the_planning_horizon_must_be_a_checkpoint,
            checkpoint_test::a_start_of_work_never_takes_a_checkpoint,
            checkpoint_test::the_guard_compares_a_new_checkpoint_only_within_its_milestone,
            checkpoint_test::a_call_compares_a_new_checkpoint_only_within_its_milestone,
            block_test::a_block_keeps_its_first_time_and_each_change_is_logged,
            block_test::closing_a_blocked_task_clears_its_block_without_an_unblocking,
            block_test::the_status_and_the_roadmap_answer_blocked_tasks,
            block_test::a_block_keeps_its_wait_and_check_date_and_every_read_answers_them,
            block_test::another_wait_replaces_the_one_before_and_unblocking_clears_it,
            block_test::closing_a_task_clears_what_its_block_waits_on,
            block_test::one_member_blocks_five_open_tasks_on_another_and_any_number_on_itself,
            block_test::a_wait_on_an_account_that_is_no_member_is_refused_and_changes_nothing,
            block_test::members_are_known_by_the_logins_of_the_roster_their_tokens_and_their_tasks,
            person_only_test::an_agent_never_edits_an_unanswered_question_away_from_the_person_it_needs,
            person_only_test::a_standing_decision_never_answers_a_persons_question_through_an_agents_edit,
            person_only_test::an_agent_rewords_and_raises_a_persons_question_and_edits_it_once_answered,
            person_wait_test::the_waits_of_an_account_are_those_on_it_and_those_it_set_for_others,
            person_wait_test::a_block_put_off_ages_only_from_its_check_date_in_the_board_health,
            undelivered_test::a_failed_notice_of_each_kind_counts_and_the_next_sent_one_of_any_kind_clears_them,
            undelivered_test::a_retried_skipped_or_obsolete_notice_neither_counts_nor_clears_a_failed_one,
            undelivered_test::undelivered_notices_are_those_of_the_project_a_member_asks_for,
            claim_test::a_fresh_claim_holds_the_task_and_replaces_nothing,
            claim_test::another_claim_is_refused_until_a_stale_takeover_with_a_decision,
            claim_test::a_revoked_takeover_decision_refuses_another_accounts_stale_claim,
            claim_test::the_holding_accounts_own_claims_are_taken_over_without_a_decision,
            claim_test::claims_refuse_a_missing_or_closed_task,
            claim_test::a_note_needs_the_live_claim_and_counts_as_activity,
            claim_test::finishing_records_the_outcome_and_ends_the_claim,
            claim_test::the_holder_releases_with_its_claim_and_a_note,
            claim_test::an_administrator_releases_any_live_claim,
            claim_test::a_note_marks_its_claim_held_and_a_later_one_keeps_moves_or_clears_the_mark,
            claim_test::a_held_claim_is_neither_stale_nor_taken_over_until_its_date_passes,
            claim_test::a_release_and_a_takeover_drop_the_time_a_claim_was_held_until,
            claim_release_test::a_quiet_claim_is_warned_of_once_and_the_warning_is_no_activity,
            claim_release_test::a_warned_claim_is_released_and_its_task_keeps_all_but_the_claim,
            claim_release_test::a_note_or_a_finish_before_the_release_wins,
            claim_release_test::a_mark_and_a_block_put_the_release_off,
            claim_release_test::the_end_of_a_block_is_activity_of_the_claim,
            claim_release_test::simultaneous_steps_warn_and_release_once,
            claim_release_test::the_next_releases_are_listed_across_projects_earliest_first,
            released_test::only_open_tasks_that_an_automatic_release_left_unclaimed_wait_to_be_resumed,
            released_test::a_call_with_a_released_claim_is_told_of_the_release_and_records_nothing,
            released_test::the_former_holder_claims_a_released_task_back_while_its_other_claims_are_old,
            repair_test::the_tasks_that_open_bugs_follow_up_are_answered_as_they_stand,
            repair_test::a_second_open_bug_on_a_finished_task_is_refused_unless_it_names_the_first,
            repair_test::bugs_that_follow_up_no_finished_work_are_compared_by_title_alone,
            repair_test::a_call_with_two_bugs_on_one_finished_task_files_nothing,
            repair_test::simultaneous_reports_of_one_failure_make_one_repair,
            concurrency_test::simultaneous_creations_of_one_key_make_one_project,
            concurrency_test::simultaneous_claims_grant_exactly_one,
            concurrency_test::simultaneous_guarded_creates_make_one_task,
            concurrency_test::simultaneous_creates_number_tasks_and_events_without_gaps,
            concurrency_test::simultaneous_starts_of_the_same_work_hold_it_once,
            concurrency_test::simultaneous_milestone_moves_serialize_and_keep_dense_positions,
            edit_test::a_title_is_corrected_in_any_state_and_a_brief_while_open,
            edit_test::a_corrected_title_is_searched_and_guarded_only_in_its_project,
            embedding_test::tasks_wait_for_a_vector_oldest_first_across_projects_and_page_after_a_position,
            embedding_test::a_vector_is_stored_over_the_text_it_was_made_from_and_per_model,
            embedding_test::every_change_of_a_tasks_text_drops_its_vector_and_nothing_else_does,
            embedding_test::search_finds_tasks_close_in_meaning_by_the_queries_model_in_its_own_project,
            embedding_test::a_task_whose_title_is_the_query_ranks_first_though_a_brief_quotes_it,
            embedding_test::the_open_tasks_with_a_vector_of_a_model_are_listed_in_their_own_project,
            embedding_test::tasks_without_a_vector_still_appear_by_their_words_and_a_changed_text_loses_its_meaning,
            empty_milestone_test::a_milestone_whose_last_open_task_moved_out_gets_one_check_after_the_quiet_hours,
            empty_milestone_test::a_milestone_that_misses_no_check_is_listed_with_its_reason_and_gets_none,
            empty_milestone_test::the_home_of_an_enabled_schedule_is_listed_and_checked_only_once_it_is_disabled,
            empty_milestone_test::a_change_of_the_milestone_or_its_tasks_puts_the_check_off,
            empty_milestone_test::a_home_that_a_schedule_leaves_keeps_the_quiet_hours_it_had,
            empty_milestone_test::a_canceled_check_that_moves_away_no_longer_stands_for_its_milestone,
            empty_milestone_test::simultaneous_sweeps_file_one_check,
            empty_milestone_test::the_next_checks_are_listed_across_projects_earliest_first,
            follow_up_test::a_follow_up_names_a_done_or_canceled_task_and_may_be_followed_up,
            follow_up_test::a_task_answers_its_first_follow_ups_and_how_many_more,
            kind_test::a_bug_names_where_it_was_found_and_its_kind_is_corrected_while_open,
            spike_test::a_spike_keeps_its_experiment_and_every_read_shows_it,
            spike_test::the_creator_or_the_holder_changes_the_experiment_while_it_is_open,
            spike_test::a_spike_keeps_its_kind,
            spike_test::the_holders_first_write_after_the_box_records_it_once_until_it_is_raised,
            spike_test::a_claim_notes_the_box_for_its_new_holder_and_another_accounts_edit_does_not,
            spike_test::a_spike_finishes_only_with_an_outcome_and_no_pull_request,
            spike_test::a_held_spike_takes_follow_ups_and_a_confirmed_one_may_finish_with_none,
            spike_test::the_finished_spikes_are_listed_with_their_findings_and_the_vector_of_a_model,
            spike_test::recent_spike_outcomes_of_open_milestones_are_listed_latest_first_with_their_follow_ups,
            link_test::links_keep_their_order_and_each_change_is_logged,
            link_test::a_held_task_answers_its_latest_link_on_the_board_and_the_status,
            link_test::a_task_created_with_links_appends_its_creation_alone,
            link_test::a_change_is_refused_whole_and_a_finish_keeps_to_the_pull_request,
            milestone_test::milestones_are_numbered_from_one_logged_and_counted,
            milestone_test::milestones_go_last_or_before_or_after_an_open_milestone,
            milestone_test::move_milestone_places_before_or_after_and_skips_noops,
            milestone_test::move_milestone_refuses_closed_self_and_missing,
            milestone_test::effective_position_lifts_dependency_and_closing_first_advances_next,
            milestone_test::a_task_is_created_only_under_an_open_milestone,
            milestone_test::a_tasks_milestone_changes_and_is_logged,
            milestone_test::editing_closing_and_reopening_follow_the_status,
            milestone_test::refiling_under_a_closed_current_milestone_changes_nothing,
            milestone_test::unknown_milestones_are_not_found,
            milestone_test::each_project_files_under_its_own_milestone_of_a_shared_number,
            milestone_test::a_milestone_read_shows_open_tasks_first_and_counts_the_rest,
            milestone_test::a_canceled_milestone_reopens_and_milestones_stay_in_their_project,
            work_time_test::a_task_and_its_milestone_read_the_first_claim_from_the_log,
            work_time_test::a_milestone_follows_its_tasks_when_one_is_filed_elsewhere,
            work_time_test::a_task_read_by_its_earliest_claim_not_its_latest_entry_in_the_log,
            task_time_test::a_task_with_more_events_than_a_read_answers_has_the_times_of_its_whole_history,
            task_time_test::a_canceled_task_and_one_never_claimed_have_their_times,
            unfinished_test::a_release_lowers_the_stale_count_and_keeps_the_task_unfinished_at_its_age,
            unfinished_test::a_released_task_that_waits_is_unfinished_and_raises_no_signal,
            unfinished_test::an_open_milestone_with_no_open_task_counts_unless_it_is_a_schedules_home,
            project_test::projects_are_created_once_per_key_and_listed_by_key,
            project_test::projects_are_seeded_with_their_onboarding,
            project_test::a_seeded_task_is_claimed_at_once_when_it_asks_for_a_claim,
            project_test::the_list_answers_the_open_milestones_of_each_project,
            project_test::counts_follow_the_derived_state,
            project_test::overviews_answer_open_tasks_the_latest_closed_and_the_latest_events,
            project_test::every_method_refuses_an_unknown_or_another_accounts_project,
            project_test::changes_answer_the_events_after_a_seq_up_to_a_limit,
            project_test::search_ranks_matched_words_then_title_words_then_newer_within_its_scope,
            project_test::search_does_not_count_the_words_the_projects_open_titles_share,
            pull_request_test::a_merge_finishes_each_task_that_links_it_once_as_its_holder_or_the_owner,
            pull_request_test::a_merge_that_may_not_finish_leaves_one_note_and_the_claim_as_it_was,
            pull_request_test::a_close_without_merging_leaves_a_note_and_a_later_merge_still_finishes,
            pull_request_test::only_open_tasks_of_the_accounts_projects_that_list_the_repository_are_matched,
            pull_request_test::a_project_that_does_not_list_the_repository_is_never_changed,
            pull_request_test::a_finish_that_empties_a_milestone_closes_it_and_queues_its_notice,
            quota_test::the_eleventh_owned_project_is_refused_until_one_is_handed_away,
            quota_test::the_fourth_creation_of_a_utc_day_is_refused_until_the_next_day,
            quota_test::creations_outside_the_quota_count_that_day_and_handing_them_away_resets_nothing,
            quota_test::a_taken_key_is_refused_before_a_limit_and_a_plain_creation_passes_both,
            quota_test::simultaneous_creations_by_one_account_keep_to_both_limits,
            status_test::a_status_counts_the_project_and_each_milestone,
            status_test::a_status_answers_stale_active_and_done_tasks_within_its_limits,
            status_test::a_status_reads_only_its_own_project,
            status_test::a_status_derives_the_times_of_done_tasks_from_the_log,
            status_test::a_status_compares_the_forecasts_of_closed_tasks_with_their_blocks,
            task_test::tasks_are_numbered_from_one_and_logged,
            task_test::a_task_created_with_a_claim_is_held_at_once,
            task_test::a_task_stores_the_account_identifier_of_its_creator,
            task_test::a_created_event_carries_the_session_label_a_caller_gives,
            task_test::the_guard_refuses_similar_open_tasks_until_each_is_named,
            task_test::the_guard_never_counts_a_task_the_new_one_depends_on,
            task_test::the_guard_ignores_the_words_a_projects_open_titles_share,
            task_test::a_retry_with_the_printed_list_passes_unless_new_work_appeared,
            task_test::a_task_view_answers_its_latest_events_or_all_of_them,
            task_test::numbers_beyond_any_task_are_not_found,
            task_test::canceling_closes_an_open_task_and_ends_its_claim,
            token_test::tokens_are_listed_per_account_newest_first,
            token_test::revoking_stops_only_the_named_token_of_the_account_at_once,
            token_test::revoking_all_stops_every_token_of_the_account_and_no_other,
            token_test::authenticating_records_the_last_use_at_most_once_a_minute,
            token_test::ephemeral_tokens_are_hidden_scoped_pruned_and_revoked,
            worker_test::a_report_adds_a_worker_and_a_later_report_of_its_name_replaces_it,
            worker_test::an_account_reads_only_its_own_workers_by_name,
            worker_test::the_fifty_first_worker_is_refused_and_a_known_name_still_reports,
            worker_test::simultaneous_reports_of_new_names_keep_to_the_limit,
            worker_test::an_online_worker_is_not_removed_and_an_offline_one_loses_only_its_row,
            usage_test::a_repeated_report_of_a_source_replaces_all_of_its_row,
            usage_test::another_accounts_row_and_sources_that_share_a_label_stay,
            usage_test::a_report_is_taken_whatever_the_state_or_the_claim_of_the_task,
            usage_test::simultaneous_reports_of_one_source_leave_the_later_one,
            usage_test::a_report_and_a_removal_append_no_event_and_leave_the_claim_as_it_was,
            usage_test::the_fifty_first_source_of_an_account_on_a_task_is_refused,
            usage_test::simultaneous_reports_of_new_sources_keep_to_the_limit,
            usage_test::an_account_removes_its_own_report_and_the_owner_anyones,
            usage_test::a_refused_report_changes_nothing,
            usage_test::usage_needs_a_task_of_the_project_and_a_member_asking,
            milestone_usage_test::a_milestones_usage_is_the_sum_of_its_tasks_totals_with_their_coverage,
            milestone_usage_test::a_milestones_usage_needs_a_milestone_of_the_project_and_a_member,
            settle_test::an_own_claim_stale_for_a_day_refuses_a_new_claim_and_writes_nothing,
            settle_test::the_claims_to_settle_carry_the_latest_link_and_are_capped,
            settle_test::settling_calls_pass_and_let_the_account_claim_again,
            settle_test::a_held_a_blocked_and_another_accounts_claim_never_refuse,
            settle_test::a_claim_counts_only_for_its_own_worker,
            settle_test::taking_over_another_accounts_claim_is_checked_and_a_start_of_work_is_not,
            other_claims_test::the_other_claims_follow_the_label_of_the_task_just_handled,
            other_claims_test::the_other_claims_name_their_holder_and_are_a_members_alone,
            claim_worker_test::a_claim_names_one_of_the_accounts_workers_and_refuses_any_other,
            claim_worker_test::one_worker_never_takes_over_another_workers_live_claim,
            claim_worker_test::an_accounts_worker_claims_are_its_live_claims_that_name_a_worker,
            roster_test::members_get_ascending_identifiers_and_a_login_is_held_once_in_any_case,
            roster_test::a_removed_members_identifier_is_never_issued_again,
            roster_test::a_roster_token_acts_as_its_member_until_the_member_is_removed,
            roster_test::a_roster_token_needs_the_account_of_a_member_of_the_roster,
            roster_test::a_member_of_a_project_stays_on_the_roster,
            roster_test::simultaneous_token_creation_and_removal_leave_no_token_of_a_removed_member,
            work_test::a_start_creates_its_task_once_a_milestone_fits_it,
            work_test::a_start_finds_no_project_the_account_is_not_a_member_of,
            work_test::a_start_with_no_close_open_milestone_is_refused_and_creates_nothing,
            work_test::a_start_claims_the_open_task_that_says_the_same_thing,
            work_test::a_start_is_refused_while_another_session_holds_the_work,
            work_test::a_takeover_follows_the_claim_rules,
            work_test::an_activity_report_needs_the_live_claim_and_changes_nothing_else,
            work_test::a_start_files_a_new_task_under_the_closest_milestone,
            work_test::a_start_that_claims_a_filed_task_keeps_its_milestone,
            work_test::a_start_by_task_number_claims_explicitly_with_dependencies_and_links,
            repository_test::a_task_names_a_listed_repository_as_the_list_spells_it,
            repository_test::a_project_without_repositories_files_tasks_naming_none,
            repository_test::a_task_moves_to_another_listed_repository_in_any_state,
            repository_test::the_owner_changes_the_repositories_and_each_change_is_an_event,
            repository_test::a_roadmap_answers_the_repository_of_each_open_and_done_task,
            repository_test::a_search_keeps_to_the_tasks_of_a_repository,
            repository_test::a_start_records_the_listed_repository_of_its_remote,
            repository_test::a_start_files_its_task_in_the_listed_repository_of_its_remote,
            decision_test::the_owner_sets_edits_lists_and_revokes_decisions_and_each_change_is_an_event,
            decision_test::a_decision_refuses_text_outside_its_limits_and_a_topic_a_person_always_answers,
            review_schedule_test::the_owner_sets_edits_lists_and_removes_schedules_and_each_change_is_an_event,
            review_schedule_test::a_changed_schedule_keeps_the_time_its_next_review_is_due_and_a_new_one_is_due_at_once,
            review_schedule_test::the_preset_adds_each_lens_the_project_lacks_with_one_event_each_and_keeps_the_others,
            review_schedule_test::a_schedule_outside_its_limits_is_refused_and_one_at_its_limits_is_kept,
            review_schedule_test::a_schedule_or_preset_on_a_milestone_that_cannot_be_its_home_is_refused,
            review_schedule_test::a_milestone_that_is_the_home_of_an_enabled_schedule_stays_open_when_its_last_task_closes,
            review_due_test::a_due_schedule_files_one_review_in_its_home_milestone_and_moves_on,
            review_due_test::a_lens_with_an_open_review_files_no_second_and_the_next_review_moves_on,
            review_due_test::a_stop_of_many_periods_files_one_review_and_never_a_backlog,
            review_due_test::the_due_reviews_come_in_the_order_they_are_due,
            review_due_test::the_board_lens_files_no_task_and_a_disabled_schedule_is_never_due,
            review_due_test::a_review_whose_home_milestone_closed_files_no_task_and_moves_on,
            review_due_test::a_brief_outside_its_limits_is_refused_and_nothing_is_filed,
            review_due_test::a_request_for_the_board_an_unscheduled_lens_or_a_closed_home_is_refused,
            review_due_test::a_review_keeps_its_kind_and_its_holder_hears_when_its_box_passed,
            review_record_test::finishing_a_review_stores_its_findings_by_severity_with_follow_ups_and_still_open,
            review_record_test::a_review_that_found_nothing_is_recorded_clean,
            review_record_test::a_filed_finding_must_follow_up_the_review_and_not_be_canceled_or_nothing_is_finished,
            review_record_test::a_finding_fixed_during_its_review_counts_by_severity_and_not_as_still_open,
            review_record_test::a_still_open_finding_names_an_open_task_of_the_project,
            review_record_test::a_proposal_becomes_the_owners_required_decision_in_the_milestone_it_concerns,
            review_record_test::a_proposal_on_a_milestone_that_is_missing_or_closed_is_refused_and_nothing_changes,
            review_record_test::the_board_lens_keeps_a_daily_record_of_how_the_board_reads,
            review_record_test::a_finding_reported_as_still_open_adds_no_task_and_stays_in_the_standing,
            review_record_test::the_tasks_earlier_reviews_filed_are_listed_with_their_lens_state_and_severity,
            recorded_decision_test::an_agents_decision_settles_its_tasks_question_and_never_reads_as_a_persons,
            recorded_decision_test::no_agent_settles_a_question_that_needs_a_person,
            recorded_decision_test::an_agent_decides_only_the_task_it_holds_and_settles_nothing_answered,
            recorded_decision_test::a_changed_question_opens_again_and_the_same_one_stays_settled,
            recorded_decision_test::a_persons_answer_ends_the_agents_decision_and_a_standing_one_leaves_it,
            recorded_decision_test::recorded_decisions_are_read_latest_first_by_what_a_query_asks,
            recorded_decision_test::a_rule_is_approved_replaced_and_revoked_and_settles_no_question,
            recorded_decision_test::a_rule_names_only_a_decision_and_a_live_rule_of_the_project,
            rule_test::a_project_keeps_a_limited_number_of_live_rules,
            recorded_decision_test::agents_decide_in_a_project_until_its_owner_turns_it_off,
            earlier_decision_test::a_live_decision_waits_for_the_vector_of_its_question_in_the_embedders_order,
            earlier_decision_test::a_question_is_compared_with_every_rule_and_the_newest_other_live_decisions,
            recorded_decision_test::a_digest_is_recorded_once_per_last_decision_and_ends_once,
            recorded_decision_test::due_digests_are_the_pending_ones_by_due_time_across_projects,
            recorded_decision_test::recorded_decisions_do_not_exist_for_an_account_that_is_no_member,
            agent_decision_test::only_a_question_that_needs_a_person_waits_where_agents_decide,
            agent_decision_test::recent_decisions_are_the_live_ones_of_agents_by_the_tasks_creator,
            digest_test::a_digest_reads_the_live_decisions_of_agents_in_its_range_oldest_first,
            change_decision_test::each_answer_of_a_person_is_a_decision_that_ends_the_one_before,
            change_decision_test::an_open_task_finishes_only_once_its_work_follows_the_change,
            change_decision_test::a_merge_leaves_a_task_open_whose_decision_a_person_changed,
            change_decision_test::a_change_on_a_done_task_files_one_follow_up_and_reopens_its_milestone,
            change_decision_test::a_second_change_on_a_done_task_files_the_work_of_the_latest_answer,
            change_decision_test::a_follow_up_names_no_earlier_one_that_was_never_filed_or_is_closed,
            change_decision_test::a_change_on_a_canceled_task_is_only_recorded,
            change_decision_test::a_change_that_names_no_standing_decision_of_the_task_changes_nothing,
            decision_answer_test::a_decision_answers_a_matching_task_at_filing_and_at_a_forecast_change,
            decision_answer_test::setting_a_decision_answers_each_matching_open_task_and_no_person_is_replaced,
            decision_answer_test::a_required_gate_a_decision_answered_lets_the_claim_and_the_finish_succeed,
            decision_answer_test::editing_a_decision_re_records_the_open_tasks_it_answered,
            decision_answer_test::revoking_a_decision_withdraws_only_its_answers_on_open_tasks_and_they_gate_again,
            decision_answer_test::a_forecast_that_leaves_its_decisions_topic_loses_the_answer_and_a_persons_stays,
            idea_test::a_member_submits_ideas_and_every_read_answers_them_and_each_is_an_event,
            idea_test::the_twenty_first_idea_of_a_utc_day_is_refused_and_the_next_day_takes_one,
            idea_test::another_projects_ideas_are_never_read_or_counted,
            idea_test::ideas_with_one_submission_time_list_by_identifier_descending,
            idea_planning_test::the_planner_takes_the_oldest_submitted_idea_of_any_project_once,
            idea_planning_test::a_planning_idea_is_proposed_or_failed_and_each_is_an_event,
            idea_planning_test::an_idea_that_is_not_planning_or_not_there_is_not_ended_and_nothing_is_appended,
            idea_planning_test::simultaneous_takers_take_each_idea_once,
            idea_planning_test::a_snapshot_reads_what_a_proposal_is_checked_against,
            idea_planning_test::a_run_a_recovery_ended_cannot_end_the_run_that_replaced_it,
            idea_planning_test::a_run_that_started_before_its_idea_was_submitted_ends_it,
            idea_planning_test::an_idea_a_stopped_run_left_planning_waits_again_and_is_taken_again,
            idea_planning_test::an_idea_whose_runs_are_spent_is_failed_by_recovery_and_not_taken_again,
            idea_planning_test::recovery_requeues_the_ideas_of_every_project_and_leaves_the_rest_alone,
            idea_planning_test::a_run_within_its_lease_keeps_its_idea_while_an_older_run_is_recovered,
            idea_planning_test::simultaneous_recoverers_recover_each_idea_once,
            idea_decision_test::an_accept_creates_the_milestone_and_the_tasks_in_one_step_and_logs_them,
            idea_decision_test::an_edited_proposal_is_what_an_accept_applies_and_the_idea_keeps,
            idea_decision_test::a_refused_accept_applies_nothing_and_leaves_the_idea_proposed,
            idea_decision_test::the_owner_rejects_a_proposal_with_a_reason_and_nothing_is_created,
            idea_decision_test::only_an_idea_that_is_proposed_is_decided_and_only_once,
        }
    };
}

pub(crate) use scenarios;

/// Invokes `$adapter!` with every scenario that needs a member who does not
/// own the project, each taking a [`support_test::Joinable`] store.
macro_rules! joinable_scenarios {
    ($adapter:ident) => {
        $adapter! {
            claim_worker_test::worker_claims_are_the_accounts_own_in_its_projects_quiet_ones_included,
            change_decision_test::only_the_owner_and_the_creator_change_what_an_agent_decided,
            member_test::a_member_finds_a_joined_project_by_its_key_and_no_other,
            member_test::no_account_creates_a_project_under_a_taken_key,
            member_test::an_owner_without_its_row_creates_its_project_again_nowhere,
            member_test::a_member_starts_work_in_a_joined_project,
            pull_request_test::an_owner_who_created_no_task_is_named_by_its_identifier,
            repository_test::only_the_owner_changes_the_repositories,
            decision_test::only_the_owner_changes_the_decisions_and_every_member_lists_them,
            recorded_decision_test::only_the_owner_changes_the_rules_and_whether_agents_decide,
            review_schedule_test::only_the_owner_changes_the_review_schedules_and_every_member_lists_them,
            review_due_test::a_member_asks_for_a_review_and_it_is_filed_at_once_with_the_reason_in_its_event,
            review_due_test::a_second_ask_names_the_open_review_and_a_stranger_finds_no_project,
            idea_decision_test::only_the_owner_decides_and_a_member_is_refused_before_anything_else,
        }
    };
}

pub(crate) use joinable_scenarios;

/// Invokes `$adapter!` with every scenario that reads a notice in any status,
/// each taking a [`support_test::Noticed`] store.
macro_rules! noticed_scenarios {
    ($adapter:ident) => {
        $adapter! {
            notice_test::a_second_insert_for_one_task_and_forecast_time_changes_nothing,
            notice_test::a_changed_forecast_or_another_task_is_a_new_notice,
            notice_test::due_notices_list_the_pending_ones_that_are_due_by_time_across_projects,
            notice_test::a_notice_is_rescheduled_and_finished_as_the_notifier_decides,
            notice_test::a_missing_or_ended_notice_is_not_changed_by_finishing_or_rescheduling,
            notice_test::a_notice_needs_a_task_of_the_project_and_a_member_asking,
            notice_test::simultaneous_inserts_of_one_notice_insert_it_once,
            notice_test::project_heads_answer_each_projects_latest_event_by_key,
            notice_test::a_joining_member_changes_the_projects_head,
            stale_notice_test::a_second_insert_for_one_claim_activity_and_kind_changes_nothing,
            stale_notice_test::the_reminder_new_activity_and_another_task_are_new_notices,
            stale_notice_test::due_stale_notices_list_the_pending_ones_that_are_due_by_time_across_projects,
            stale_notice_test::a_stale_notice_is_rescheduled_and_finished_as_the_notifier_decides,
            stale_notice_test::a_missing_or_ended_stale_notice_is_not_changed_by_finishing_or_rescheduling,
            stale_notice_test::a_stale_notice_needs_a_task_of_the_project_and_a_member_asking,
            stale_notice_test::simultaneous_inserts_of_one_stale_notice_insert_it_once,
            closure_test::the_last_open_task_to_finish_closes_its_milestone_as_done_in_the_same_step,
            closure_test::the_last_open_task_to_be_canceled_closes_its_milestone_as_canceled_unless_one_is_done,
            closure_test::a_milestone_with_an_open_task_or_none_never_closes_by_itself_and_a_manual_close_works,
            closing_check_test::the_last_task_of_a_milestone_with_criteria_files_one_closing_check,
            closing_check_test::a_check_finished_with_every_criterion_closes_its_milestone_as_confirmed,
            closing_check_test::a_check_that_confirms_nothing_leaves_the_milestone_open_and_files_no_other,
            closing_check_test::a_check_waits_for_the_work_it_found_missing_and_no_other_is_filed,
            closing_check_test::work_finished_after_a_reopen_gets_a_new_check,
            closing_check_test::a_check_moved_to_another_milestone_is_an_ordinary_task_there,
            closing_check_test::a_milestone_with_criteria_whose_tasks_were_all_canceled_closes_without_a_check,
            closing_check_test::a_merge_that_finishes_the_last_task_files_the_check_as_the_owner,
            closure_test::each_close_of_a_reopened_milestone_queues_a_notice_that_ends_once,
            wait_test::the_next_waits_are_the_dates_and_the_members_not_yet_told_by_date_across_projects,
            wait_test::a_block_whose_date_passed_ends_once_as_the_account_that_set_it,
            wait_test::a_block_that_was_cleared_or_changed_or_waits_for_no_date_is_left_alone,
            wait_test::a_wait_notice_is_recorded_once_per_task_and_date_whoever_it_tells,
            wait_test::a_wait_notice_is_recorded_only_while_the_block_waits_on_the_member_until_the_date,
            wait_test::a_wait_notice_is_put_off_retried_and_ended_as_the_worker_decides,
            wait_test::the_sent_wait_notices_of_a_member_are_read_across_projects_latest_first,
            wait_test::a_wait_needs_a_task_of_the_project_and_a_member_asking,
        }
    };
}

pub(crate) use noticed_scenarios;
