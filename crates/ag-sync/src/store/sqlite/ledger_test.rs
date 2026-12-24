//! Reading rows the store did not write is a malformed row, never a guess.

use ag_sync_types::model::{Spike, SpikeOutcome, TaskKind};

use super::{
    Row, TaskStatus, claims, closures, digests, invitations, notices, parse_status, project, runs,
    stale_notices, status_name, task_row, tasks, token, usage, wait_notices, worker,
};
use crate::domain::task::test_support::open_task;
use crate::store::sqlite::SqliteError;

/// Returns whether `result` is the malformed-row failure.
fn is_malformed<Value>(result: &Result<Value, SqliteError>) -> bool {
    matches!(result, Err(SqliteError::Malformed))
}

#[test]
fn a_task_status_is_stored_by_a_name_that_reads_back() -> Result<(), SqliteError> {
    // Arrange
    let statuses = [TaskStatus::Open, TaskStatus::Done, TaskStatus::Canceled];

    // Act
    let read: Result<Vec<TaskStatus>, SqliteError> = statuses
        .iter()
        .map(|status| parse_status(status_name(*status)))
        .collect();

    // Assert
    assert_eq!(read?, statuses);
    assert!(is_malformed(&parse_status("weird")));

    Ok(())
}

#[test]
fn rows_with_a_value_the_domain_refuses_are_malformed() {
    // Arrange
    let blob = |len: usize| vec![0_u8; len];

    // Act
    let bad_key = project(
        &Row::new()
            .text("Bad Key")
            .int(1)
            .text("n")
            .int(1)
            .text("[]"),
    );
    let bad_invitation = invitations(&[Row::new().text("acme").text("nope").int(0)]);
    let bad_status = tasks(&[Row::new()
        .text("acme")
        .int(1)
        .text("[]")
        .opt_text(None)
        .text("brief")
        .opt_int(None)
        .int(0)
        .text("octocat")
        .opt_int(None)
        .flag(false)
        .opt_int(None)
        .opt_int(None)
        .opt_int(None)
        .opt_text(None)
        .opt_text(None)
        .opt_text(None)
        .text("\"task\"")
        .int(1)
        .opt_text(None)
        .opt_text(None)
        .opt_text(None)
        .opt_text(None)
        .opt_text(None)
        .text("weird")]);
    let short_hash = claims(&[Row::new()
        .text("acme")
        .int(1)
        .int(1)
        .text("octocat")
        .int(0)
        .int(0)
        .opt_text(None)
        .blob(&blob(31))]);
    let big_run = runs(&[Row::new().text("acme").text("idea").int(0).int(u64::MAX)]);
    let bad_outcome = notices(&[Row::new()
        .text("acme")
        .int(1)
        .int(1)
        .int(0)
        .int(0)
        .int(0)
        .opt_text(Some("lost"))
        .text("sent")]);
    let bad_notice_status = notices(&[Row::new()
        .text("acme")
        .int(1)
        .int(1)
        .int(0)
        .int(0)
        .int(0)
        .opt_text(None)
        .text("lost")]);
    let bad_closure_outcome = closures(&[Row::new()
        .text("acme")
        .int(1)
        .int(1)
        .int(0)
        .int(0)
        .int(0)
        .opt_text(Some("lost"))
        .text("sent")]);
    let bad_closure_status = closures(&[Row::new()
        .text("acme")
        .int(1)
        .int(1)
        .int(0)
        .int(0)
        .int(0)
        .opt_text(None)
        .text("lost")]);
    // Assert
    assert!(is_malformed(&bad_key));
    assert!(is_malformed(&bad_invitation));
    assert!(is_malformed(&bad_status));
    assert!(is_malformed(&short_hash));
    assert!(is_malformed(&big_run));
    assert!(is_malformed(&bad_outcome));
    assert!(is_malformed(&bad_notice_status));
    assert!(is_malformed(&bad_closure_outcome));
    assert!(is_malformed(&bad_closure_status));
}

#[test]
fn a_stale_claim_notice_row_with_a_value_the_domain_refuses_is_malformed() {
    // Act
    let bad_stale_outcome = stale_notices(&[Row::new()
        .text("acme")
        .int(1)
        .int(1)
        .flag(false)
        .int(0)
        .int(0)
        .int(0)
        .opt_text(Some("lost"))
        .text("sent")]);
    let bad_stale_status = stale_notices(&[Row::new()
        .text("acme")
        .int(1)
        .int(1)
        .flag(true)
        .int(0)
        .int(0)
        .int(0)
        .opt_text(None)
        .text("lost")]);

    // Assert
    assert!(is_malformed(&bad_stale_outcome));
    assert!(is_malformed(&bad_stale_status));
}

#[test]
fn a_decision_digest_row_with_a_name_no_rule_spells_is_malformed() {
    // Arrange
    let row = |outcome: Option<&str>, status: &str| {
        Row::new()
            .text("acme")
            .int(1)
            .int(0)
            .int(0)
            .int(0)
            .opt_text(outcome)
            .text(status)
            .int(0)
    };

    // Act
    let bad_outcome = digests(&[row(Some("lost"), "sent")]);
    let bad_status = digests(&[row(None, "lost")]);

    // Assert
    assert!(is_malformed(&bad_outcome));
    assert!(is_malformed(&bad_status));
}

#[test]
fn a_token_row_with_a_bad_key_is_malformed() {
    // Act
    let bad_token_key = token(
        &Row::new()
            .blob(&[0_u8; 32])
            .int(1)
            .text("octocat")
            .int(0)
            .opt_int(None)
            .text("tok")
            .opt_int(None)
            .text("laptop")
            .opt_text(Some("Bad Key")),
    );

    // Assert
    assert!(is_malformed(&bad_token_key));
}

#[test]
fn a_worker_row_with_a_value_the_domain_refuses_is_malformed() {
    // Arrange
    let row = |cores: u64, load: &str, slots: u64, pressure: &str, repositories: &str| {
        Row::new()
            .int(1)
            .text("studio")
            .int(cores)
            .opt_int(None)
            .int(50)
            .int(100)
            .text(load)
            .text("1.5")
            .text("1")
            .int(slots)
            .text(pressure)
            .text("Studio")
            .text("home")
            .text(repositories)
            .int(7)
    };

    // Act
    let sound = worker(&row(8, "2.25", 4, "warn", "[\"octo/widgets\"]"));
    let many_cores = worker(&row(u64::MAX, "2", 4, "warn", "[]"));
    let no_load = worker(&row(8, "high", 4, "warn", "[]"));
    let many_slots = worker(&row(8, "2", u64::MAX, "warn", "[]"));
    let unknown_pressure = worker(&row(8, "2", 4, "Warn", "[]"));
    let no_list = worker(&row(8, "2", 4, "warn", "octo/widgets"));

    // Assert
    assert!(
        sound.is_ok_and(|(_, reported)| reported.report.load_1m.to_bits() == 2.25_f64.to_bits())
    );
    assert!(is_malformed(&many_cores));
    assert!(matches!(no_load, Err(SqliteError::Json)));
    assert!(is_malformed(&many_slots));
    assert!(is_malformed(&unknown_pressure));
    assert!(matches!(no_list, Err(SqliteError::Json)));
}

#[test]
fn a_spike_and_its_outcome_are_stored_in_their_own_columns_and_read_back() -> Result<(), SqliteError>
{
    // Arrange
    let mut spike = open_task(1, "Try the pool");
    spike.kind = TaskKind::Spike;
    spike.spike = Some(Spike {
        hypothesis: "A fixed pool halves the build time".to_owned(),
        out_of_scope: vec!["Windows".to_owned()],
        signal: "The cold build takes under ten minutes".to_owned(),
        time_box_hours: 8,
    });
    spike.status = TaskStatus::Done;
    spike.spike_outcome = Some(SpikeOutcome::Inconclusive);
    let plain = open_task(2, "Plain");
    let rows = [task_row("acme", &spike)?, task_row("acme", &plain)?];

    // Act
    let read = tasks(&rows)?;

    // Assert
    assert_eq!(read, [spike, plain]);

    Ok(())
}

#[test]
fn a_wait_notice_row_with_a_name_no_rule_spells_is_malformed() {
    // Arrange
    let wait_notice = |outcome: Option<&str>, status: &str| {
        wait_notices(&[Row::new()
            .text("acme")
            .int(1)
            .int(1)
            .int(7)
            .int(0)
            .int(0)
            .int(0)
            .opt_text(outcome)
            .text(status)
            .int(0)])
    };

    // Act
    let sound = wait_notice(Some("sent"), "sent");
    let bad_outcome = wait_notice(Some("lost"), "sent");
    let bad_status = wait_notice(None, "lost");

    // Assert
    assert!(sound.is_ok_and(|notices| notices.len() == 1));
    assert!(is_malformed(&bad_outcome));
    assert!(is_malformed(&bad_status));
}

#[test]
fn a_usage_row_with_a_basis_no_rule_spells_is_malformed() {
    // Arrange
    let row = |basis: Option<&str>| {
        usage(&[Row::new()
            .text("acme")
            .int(1)
            .int(7)
            .text("run-1")
            .text("octocat")
            .opt_text(None)
            .opt_int(Some(3))
            .opt_int(None)
            .opt_int(None)
            .opt_int(None)
            .opt_int(None)
            .opt_int(None)
            .opt_text(None)
            .opt_text(None)
            .opt_text(basis)
            .opt_int(None)
            .int(9)])
    };

    // Act
    let sound = row(Some("measured"));
    let unstated = row(None);
    let unknown = row(Some("guessed"));

    // Assert
    for read in [sound, unstated] {
        assert!(read.is_ok_and(|usage| usage.get(&1).is_some_and(|sources| sources.len() == 1)));
    }
    assert!(is_malformed(&unknown));
}
