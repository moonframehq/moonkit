use {
    crate::{CheckpointMode, Result, Retry, WalCheckpoint},
    rusqlite::{Connection, ErrorCode},
    std::{
        thread,
        time::{Duration, Instant},
    },
};

/// How to request WAL on each attempt.
///
/// Probes read only `main`. An assignment targets `main` and every attached
/// database, and can persistently change their journal modes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WalRequest {
    /// Issue the assignment even if `main` is already in WAL.
    Direct,
    /// Skip the assignment if `main` is already in WAL.
    Probe,
    /// Probe first and retry a successful assignment that returned another mode.
    ProbeAndRetryOtherModes,
}

/// The mode actually reported by SQLite.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WalStatus {
    /// The database is in WAL mode.
    Enabled,
    /// SQLite accepted the statement but retained this mode (e.g. memory).
    Other(String),
}

/// Whether a failed SQLite operation reported BUSY or LOCKED.
#[must_use]
pub fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Request WAL with a single retry budget across reads and writes. Blocks
/// the calling thread. Leaves the SQLite busy handler and all other pragmas
/// alone. A non-WAL response is returned even after retry exhaustion so the
/// caller can decide whether to accept it, as the audited stores do.
///
/// The probe checks only `main`, but the unqualified `PRAGMA journal_mode = WAL`
/// applies to all attached databases too. Call this before attaching other
/// databases if their journal modes must stay unchanged.
///
/// ```
/// use {moonkit_sqlite::{enable_wal, Retry, WalRequest, WalStatus}, std::time::Duration};
/// # fn setup(db: &rusqlite::Connection) -> moonkit_sqlite::Result<WalStatus> {
/// db.busy_timeout(Duration::from_secs(5))?;
/// let retry = Retry::fixed(Duration::from_secs(10), Duration::from_millis(5))?;
/// enable_wal(db, WalRequest::Probe, retry)
/// # }
/// ```
pub fn enable_wal(db: &Connection, request: WalRequest, mut retry: Retry) -> Result<WalStatus> {
    let start = Instant::now();
    loop {
        let outcome = attempt(db, request);
        let Some(delay) = retry_delay(request, &outcome, &mut retry, start.elapsed()) else {
            return Ok(outcome?);
        };
        thread::sleep(delay);
    }
}

fn retry_delay(
    request: WalRequest,
    outcome: &rusqlite::Result<WalStatus>,
    retry: &mut Retry,
    elapsed: Duration,
) -> Option<Duration> {
    match outcome {
        Ok(WalStatus::Enabled) => None,
        Ok(WalStatus::Other(_)) => match request {
            WalRequest::Direct | WalRequest::Probe => None,
            WalRequest::ProbeAndRetryOtherModes => retry.next_delay(elapsed),
        },
        Err(error) if is_busy(error) => retry.next_delay(elapsed),
        Err(_) => None,
    }
}

fn attempt(db: &Connection, request: WalRequest) -> rusqlite::Result<WalStatus> {
    match request {
        WalRequest::Direct => {},
        WalRequest::Probe | WalRequest::ProbeAndRetryOtherModes => {
            let mode: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
            if mode.eq_ignore_ascii_case("wal") {
                return Ok(WalStatus::Enabled);
            }
        },
    }
    let mode: String = db.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if mode.eq_ignore_ascii_case("wal") {
        return Ok(WalStatus::Enabled);
    }
    Ok(WalStatus::Other(mode))
}

/// Run one checkpoint under the connection's current busy policy. Contention
/// reported in the result row is distinct from a statement error.
pub fn checkpoint(db: &Connection, mode: CheckpointMode) -> Result<WalCheckpoint> {
    Ok(db.query_row(mode.sql(), [], |row| {
        Ok(WalCheckpoint {
            busy: row.get(0)?,
            log_frames: row.get(1)?,
            checkpointed_frames: row.get(2)?,
        })
    })?)
}

/// Try TRUNCATE with zero busy timeout. On a busy row or statement error,
/// return the result of PASSIVE instead. Restore the original timeout before
/// falling back, and propagate timeout configuration errors.
///
/// Only use on connections configured with a numeric busy timeout. SQLite
/// cannot restore a custom busy callback after setting a timeout.
pub fn checkpoint_truncate_nowait(db: &Connection) -> Result<WalCheckpoint> {
    let millis: i32 = db.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    db.busy_timeout(Duration::ZERO)?;
    let result = checkpoint(db, CheckpointMode::Truncate);
    // rusqlite requires a millisecond count that fits a signed SQLite int.
    db.busy_timeout(Duration::from_millis(millis.max(0) as u64))?;
    if let Ok(row) = result
        && row.busy == 0
    {
        return Ok(row);
    }
    checkpoint(db, CheckpointMode::Passive)
}

#[cfg(test)]
mod tests;
