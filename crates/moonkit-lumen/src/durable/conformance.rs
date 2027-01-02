//! What every [`Store`] must pass, run through its public traits.
//!
//! ```ignore
//! #[test]
//! fn sqlite_keeps_the_promises() {
//!     conformance::run(SqliteFixture::new);
//! }
//! ```
//!
//! [`driver`] holds the proofs that runs survive their worker, which are async.
//!
//! Cases assert, so a broken store fails with the line of the rule it broke.
//! They take times as inputs and never wait.

mod admission;
mod contents;
pub mod driver;
mod effects;
mod log;
mod reset;
mod runs;
mod script;
mod sessions;

use super::{SessionScope, Store};

/// A store to test, and a way to play out a hard reset of its computer.
pub trait Fixture {
    type Store: Store;
    /// What was on the disk at one moment.
    type Mark;

    fn store(&self) -> &Self::Store;

    /// Remembers what a session has committed. Its writer may be open.
    fn mark(&self, scope: &SessionScope) -> Self::Mark;

    /// Makes the next open of a session find what a hard reset left: the
    /// records as of `mark`, the action journal and marker as they are now,
    /// and the sign that commits may be missing. `mark` may be older than the
    /// last reset, as when a damaged file system falls back. Called with no handle open.
    fn hard_reset(&self, scope: &SessionScope, mark: Self::Mark);

    /// Removes a session's database and leaves its marker and its content.
    /// Called with no handle open.
    fn lose_database(&self, scope: &SessionScope);
}

type Failure = Box<dyn std::error::Error + Send + Sync>;
type Outcome = Result<(), Failure>;
type Case<F> = (&'static str, fn(F) -> Outcome);

/// Runs every case, each against a new fixture.
pub fn run<F: Fixture>(fixture: impl Fn() -> F) {
    for (name, case) in cases::<F>() {
        eprintln!("store case: {name}");
        let outcome = case(fixture());
        assert!(outcome.is_ok(), "{name}: {outcome:?}");
    }
}

/// Lists the cases by name, for a store that reports each as its own test.
#[must_use]
pub fn cases<F: Fixture>() -> Vec<Case<F>> {
    macro_rules! cases {
        ($($module:ident::$case:ident,)*) => {
            vec![$((stringify!($case), $module::$case::<F>),)*]
        };
    }
    cases![
        // keep-sorted start
        admission::a_changed_payload_under_a_used_id_is_refused,
        admission::a_deleted_answer_leaves_its_receipt,
        admission::a_deleted_conversation_is_never_recreated,
        admission::a_retry_gets_its_run_while_another_holds_the_slot,
        admission::an_expired_answer_never_runs_again,
        contents::a_submission_waits_for_its_content,
        contents::content_is_kept_by_what_it_is,
        contents::content_nobody_names_outlives_a_hold,
        effects::a_confirmed_failure_settles,
        effects::a_dropped_read_runs_again,
        effects::a_failure_does_not_settle_an_uncertain_effect,
        effects::a_full_journal_refuses_and_writes_nothing,
        effects::a_lost_model_response_waits_for_review,
        effects::a_read_given_up_on_holds_nothing_up,
        effects::an_action_not_done_keeps_its_intent,
        effects::an_interrupted_edit_waits_for_review,
        effects::an_interrupted_read_runs_again_if_both_policies_allow,
        effects::long_actions_fit_the_journal,
        effects::resolving_one_of_two_effects_still_blocks,
        log::a_batch_never_ends_untold,
        log::a_deleted_conversation_takes_its_log,
        log::a_lost_answer_still_costs_its_time,
        log::a_reset_takes_records_and_step_alike,
        log::a_response_after_stop_adds_nothing,
        log::a_step_and_its_records_are_saved_together,
        log::results_go_in_the_commit_that_ends_their_batch,
        log::the_log_has_no_gaps,
        reset::a_delayed_retry_is_unknown_before_and_after_review,
        reset::a_lost_database_is_not_a_new_session,
        reset::a_lost_intent_is_not_told_as_never_run,
        reset::a_lost_intent_is_still_reviewed,
        reset::a_lost_request_repeats_only_once_confirmed,
        reset::a_lost_run_still_names_its_edit,
        reset::a_plain_restart_asks_for_no_choice,
        reset::a_reset_goes_past_the_marker,
        reset::a_reset_holds_the_session_until_release,
        reset::a_second_reset_asks_about_the_run_again,
        reset::a_second_reset_holds_again,
        reset::a_view_shows_a_loss_nobody_recorded,
        reset::an_unconfirmed_run_can_be_reviewed_and_ended,
        reset::commits_from_before_a_rolled_back_writer_are_refused,
        reset::every_step_forward_needs_the_choice,
        runs::a_changed_head_stops_the_run,
        runs::a_failed_run_keeps_the_calls_that_ran,
        runs::a_finding_after_stop_reaches_its_call,
        runs::a_parked_run_keeps_its_slot_from_a_queued_prompt,
        runs::a_run_goes_through_every_step_across_restarts,
        runs::a_run_parks_only_once_nothing_runs,
        runs::a_stop_survives_a_restart_during_cleanup,
        runs::a_stopped_parked_run_keeps_its_batch,
        runs::a_stopped_run_keeps_the_calls_that_ran,
        runs::a_wait_expires_once,
        runs::an_unreadable_batch_ends_and_holds_the_session,
        runs::completion_before_stop_wins,
        runs::late_results_after_stop_only_reconcile,
        runs::stop_before_completion_wins,
        runs::usage_counts_once,
        sessions::a_conversation_id_is_used_once,
        sessions::a_queued_commit_and_answer_die_with_their_writer,
        sessions::a_second_hold_keeps_the_first_reason,
        sessions::a_session_has_one_writer,
        sessions::a_session_is_created_once_and_never_by_opening,
        sessions::a_view_sees_commits_and_takes_no_lock,
        sessions::entries_come_in_pages,
        sessions::scopes_do_not_share_anything,
        // keep-sorted end
    ]
}
