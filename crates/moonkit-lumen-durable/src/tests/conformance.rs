//! The cases every store must pass, over real files.
use {
    super::support::{boot, marker},
    crate::{
        SqliteStore,
        disk::Disk,
        files::Files,
        marker::{Marker, State},
    },
    moonkit_lumen::durable::{
        SessionScope, Sessions,
        conformance::{
            self, Fixture,
            driver::{self, DriverFixture},
        },
    },
    rusqlite::{Connection, OpenFlags, config::DbConfig},
    std::{
        cell::Cell,
        fs,
        path::{Path, PathBuf},
    },
    tempfile::TempDir,
};

struct Sqlite {
    directory: TempDir,
    store: SqliteStore,
    marks: Cell<u32>,
}

impl Sqlite {
    fn new() -> Self {
        let directory = TempDir::new().unwrap();
        let store = SqliteStore::new(directory.path().join("sessions"), Some(boot('a')));
        Self {
            directory,
            store,
            marks: Cell::new(0),
        }
    }

    fn files(&self, scope: &SessionScope) -> Files {
        Files::existing(&self.store.path(scope)).unwrap().unwrap()
    }
}

type JournalRow = (String, i64, String);

fn journal(database: &Path) -> Vec<JournalRow> {
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut query = db
        .prepare("SELECT effect, format, record FROM journal")
        .unwrap();
    query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

impl Fixture for Sqlite {
    /// A copy of the database as it was.
    type Mark = PathBuf;
    type Store = SqliteStore;

    fn store(&self) -> &SqliteStore {
        &self.store
    }

    /// Copied by SQLite. Closing a descriptor of our own would drop the locks
    /// of the writer, which may be open.
    fn mark(&self, scope: &SessionScope) -> PathBuf {
        let number = self.marks.replace(self.marks.get() + 1);
        let copy = self.directory.path().join(format!("mark-{number}"));
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
        Connection::open_with_flags(self.files(scope).database, flags)
            .unwrap()
            .execute("VACUUM INTO ?1", [copy.to_str().unwrap()])
            .unwrap();
        copy
    }

    /// The log is a prefix, so a synced journal entry implies everything
    /// before it. Falling back further than that takes a damaged file system,
    /// which this plays by putting today's journal into the old records.
    fn hard_reset(&self, scope: &SessionScope, mark: PathBuf) {
        let files = self.files(scope);
        let rows = journal(&files.database);
        for path in [&files.log, &files.shared_memory] {
            fs::remove_file(path).unwrap();
        }
        // Into the same file, which is private.
        fs::write(&files.database, fs::read(mark).unwrap()).unwrap();
        let db = Connection::open(&files.database).unwrap();
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.execute("DELETE FROM journal", []).unwrap();
        for row in rows {
            db.execute("INSERT INTO journal VALUES (?1, ?2, ?3)", row)
                .unwrap();
        }
        let now = marker(&files).unwrap();
        Marker {
            state: State::Open,
            boot: Some(boot('b')),
            ..now
        }
        .replace(&files, &mut Disk::default())
        .unwrap();
    }

    fn lose_database(&self, scope: &SessionScope) {
        let files = self.files(scope);
        for path in [&files.database, &files.log, &files.shared_memory] {
            fs::remove_file(path).unwrap();
        }
    }
}

impl DriverFixture for Sqlite {
    fn sessions(&self) -> Sessions<SqliteStore> {
        let root = self.directory.path().join("sessions");
        Sessions::new(SqliteStore::new(root, Some(boot('a'))))
    }
}

macro_rules! cases {
    ($($case:ident,)*) => {
        $(
            #[test]
            fn $case() {
                let cases = conformance::cases::<Sqlite>();
                let (_, case) = cases
                    .into_iter()
                    .find(|(name, _)| *name == stringify!($case))
                    .expect("the suite no longer has this case");
                case(Sqlite::new()).unwrap();
            }
        )*

        #[test]
        fn every_case_of_the_suite_has_a_test() {
            let tested = [$(stringify!($case),)*];
            for (name, _) in conformance::cases::<Sqlite>() {
                assert!(tested.contains(&name), "add {name} to this list");
            }
        }
    };
}

cases! {
    // keep-sorted start
    a_batch_never_ends_untold,
    a_changed_head_stops_the_run,
    a_changed_payload_under_a_used_id_is_refused,
    a_confirmed_failure_settles,
    a_conversation_id_is_used_once,
    a_delayed_retry_is_unknown_before_and_after_review,
    a_deleted_answer_leaves_its_receipt,
    a_deleted_conversation_is_never_recreated,
    a_deleted_conversation_takes_its_log,
    a_dropped_read_runs_again,
    a_failed_run_keeps_the_calls_that_ran,
    a_failure_does_not_settle_an_uncertain_effect,
    a_finding_after_stop_reaches_its_call,
    a_full_journal_refuses_and_writes_nothing,
    a_lost_answer_still_costs_its_time,
    a_lost_database_is_not_a_new_session,
    a_lost_intent_is_not_told_as_never_run,
    a_lost_intent_is_still_reviewed,
    a_lost_model_response_waits_for_review,
    a_lost_request_repeats_only_once_confirmed,
    a_lost_run_still_names_its_edit,
    a_parked_run_keeps_its_slot_from_a_queued_prompt,
    a_plain_restart_asks_for_no_choice,
    a_queued_commit_and_answer_die_with_their_writer,
    a_read_given_up_on_holds_nothing_up,
    a_reset_goes_past_the_marker,
    a_reset_holds_the_session_until_release,
    a_reset_takes_records_and_step_alike,
    a_response_after_stop_adds_nothing,
    a_retry_gets_its_run_while_another_holds_the_slot,
    a_run_goes_through_every_step_across_restarts,
    a_run_parks_only_once_nothing_runs,
    a_second_hold_keeps_the_first_reason,
    a_second_reset_asks_about_the_run_again,
    a_second_reset_holds_again,
    a_session_has_one_writer,
    a_session_is_created_once_and_never_by_opening,
    a_step_and_its_records_are_saved_together,
    a_stop_survives_a_restart_during_cleanup,
    a_stopped_parked_run_keeps_its_batch,
    a_stopped_run_keeps_the_calls_that_ran,
    a_submission_waits_for_its_content,
    a_view_sees_commits_and_takes_no_lock,
    a_view_shows_a_loss_nobody_recorded,
    a_wait_expires_once,
    an_action_not_done_keeps_its_intent,
    an_expired_answer_never_runs_again,
    an_interrupted_edit_waits_for_review,
    an_interrupted_read_runs_again_if_both_policies_allow,
    an_unconfirmed_run_can_be_reviewed_and_ended,
    an_unreadable_batch_ends_and_holds_the_session,
    commits_from_before_a_rolled_back_writer_are_refused,
    completion_before_stop_wins,
    content_is_kept_by_what_it_is,
    content_nobody_names_outlives_a_hold,
    entries_come_in_pages,
    every_step_forward_needs_the_choice,
    late_results_after_stop_only_reconcile,
    long_actions_fit_the_journal,
    resolving_one_of_two_effects_still_blocks,
    results_go_in_the_commit_that_ends_their_batch,
    scopes_do_not_share_anything,
    stop_before_completion_wins,
    the_log_has_no_gaps,
    usage_counts_once,
    // keep-sorted end
}

macro_rules! proofs {
    ($($proof:ident,)*) => {
        $(
            #[tokio::test]
            async fn $proof() {
                let proofs = driver::proofs::<Sqlite>();
                let (_, proof) = proofs
                    .into_iter()
                    .find(|(name, _)| *name == stringify!($proof))
                    .expect("the suite no longer has this proof");
                proof(Sqlite::new()).await.unwrap();
            }
        )*

        #[test]
        fn every_proof_of_the_suite_has_a_test() {
            let tested = [$(stringify!($proof),)*];
            for (name, _) in driver::proofs::<Sqlite>() {
                assert!(tested.contains(&name), "add {name} to this list");
            }
        }
    };
}

proofs! {
    // keep-sorted start
    a_batch_continues_at_the_interrupted_call,
    a_call_cancelled_before_it_starts_did_not_run,
    a_cancelled_request_ends_the_run,
    a_cancelled_tool_stays_uncertain,
    a_child_is_one_uncertain_action,
    a_deadline_during_a_request_ends_the_run,
    a_deadline_during_an_edit_ends_the_run,
    a_fallback_sees_no_private_history,
    a_finished_run_answers_its_submission_again,
    a_lazy_run_can_be_stopped,
    a_lost_answer_uses_up_time,
    a_lost_intent_still_gets_its_result,
    a_lost_request_waits_for_an_answer,
    a_read_dropped_with_its_driver_runs_again,
    a_read_that_timed_out_holds_nothing_up,
    a_reset_asks_before_the_request_repeats,
    a_reset_leaves_a_log_to_continue,
    a_restart_keeps_who_answered,
    a_resumed_batch_stays_with_its_account,
    a_run_out_of_time_keeps_what_ran,
    a_run_stopped_after_its_first_response_stays_in_history,
    a_second_driver_leaves_the_first_alone,
    a_stop_during_a_request_ends_the_run,
    a_stop_during_a_tool_lets_it_end,
    a_stop_during_an_intent_starts_nothing,
    a_stop_needs_no_provider,
    a_stop_needs_no_readable_state,
    a_stop_needs_no_time,
    a_stop_outlives_its_worker,
    a_summary_is_a_request_of_its_own,
    a_summary_lost_in_a_crash_is_made_again,
    an_empty_answer_ends_the_run,
    an_unknown_account_is_nobody_seen_before,
    another_provider_sees_no_private_history,
    every_lost_commit_can_be_recovered,
    lazy_tools_stay_found,
    retries_and_fallbacks_are_recorded_first,
    // keep-sorted end
}
