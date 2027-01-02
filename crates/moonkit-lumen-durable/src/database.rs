//! SQLite settings and the schema.
use {
    crate::{
        Error, Result,
        files::{self, Files},
        records,
        reset::Contents,
    },
    moonkit_sqlite::{Retry, WalRequest, WalStatus, enable_wal},
    rusqlite::{Connection, OpenFlags, Transaction, config::DbConfig},
    std::{io::Read, time::Duration},
};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const WAL_RETRY: Duration = Duration::from_millis(10);

/// "LUMN". Tells our databases from any other.
const APPLICATION_ID: i64 = 0x4c55_4d4e;

/// Each entry brings the schema from its index to the next version. Once one
/// is released, add another instead of editing it.
const MIGRATIONS: &[&str] = &[records::TABLES];

/// More than the statements there are, so that each is prepared once.
const CACHED_STATEMENTS: usize = 64;

pub(crate) const SCHEMA: i64 = MIGRATIONS.len() as i64;

pub(crate) fn open_writable(files: &Files) -> Result<Connection> {
    open(files, OpenFlags::SQLITE_OPEN_READ_WRITE)
}

pub(crate) fn open_read_only(files: &Files) -> Result<Connection> {
    open(files, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

fn open(files: &Files, access: OpenFlags) -> Result<Connection> {
    let flags = access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let connection = Connection::open_with_flags(&files.database, flags)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.set_prepared_statement_cache_capacity(CACHED_STATEMENTS);
    // SQLite would delete the log and its index when the last connection
    // closes, and a viewer would then have to create them again. It would also
    // checkpoint without reporting a failure.
    if !connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)? {
        return Err(Error::Setting {
            setting: "no_ckpt_on_close",
        });
    }
    Ok(connection)
}

/// Apply the writer's settings and read back the ones that matter. SQLite
/// ignores a setting it does not know or cannot change.
pub(crate) fn configure(connection: &Connection) -> Result<()> {
    let retry = Retry::fixed(BUSY_TIMEOUT, WAL_RETRY)?;
    match enable_wal(connection, WalRequest::Probe, retry)? {
        WalStatus::Enabled => {},
        WalStatus::Other(_) => {
            return Err(Error::Setting {
                setting: "journal_mode=WAL",
            });
        },
    }
    for (setting, name, value) in [
        ("synchronous=NORMAL", "synchronous", 1_i64),
        ("foreign_keys=ON", "foreign_keys", 1),
        // Plain fsync on macOS leaves data in the drive's cache. Elsewhere this
        // changes nothing.
        ("checkpoint_fullfsync=ON", "checkpoint_fullfsync", 1),
        // The writer runs checkpoints, since SQLite hides their failures.
        ("wal_autocheckpoint=0", "wal_autocheckpoint", 0),
    ] {
        // Some of these pragmas return a row and some do not.
        connection.pragma_update(None, name, value)?;
        let found: i64 = connection.pragma_query_value(None, name, |row| row.get(0))?;
        if found != value {
            return Err(Error::Setting { setting });
        }
    }
    Ok(())
}

/// Refuse a newer or foreign database before anything can change it. Leaves
/// whatever needs the log to tell to [`contents`].
pub(crate) fn refuse_unsupported(files: &Files) -> Result<()> {
    if files::length(&files.database)?.unwrap_or(0) == 0 {
        return Ok(());
    }
    if files::length(&files.rollback)?.unwrap_or(0) > 0 {
        // An interrupted switch to write-ahead logging, before any schema. The
        // file may be half written until SQLite rolls it back.
        return Ok(());
    }
    if files::length(&files.log)?.unwrap_or(0) > 0 || files::length(&files.shared_memory)?.is_some()
    {
        // The log may hold a newer version than the file. Both files exist, or
        // the log does and its index is rebuilt from it.
        return contents(&open_read_only(files)?, files).map(drop);
    }
    // SQLite would create both, even to read. Nobody else has the database
    // open without them, so reading the file directly disturbs no lock.
    let mut header = [0_u8; 100];
    files::options()
        .read(true)
        .open(&files.database)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(files::at(&files.database))?;
    let number = |offset: usize| {
        let mut bytes = [0_u8; 4];
        bytes.copy_from_slice(&header[offset..offset + 4]);
        i64::from(i32::from_be_bytes(bytes))
    };
    if !header.starts_with(b"SQLite format 3\0") {
        return Err(Error::ForeignDatabase {
            path: files.database.clone(),
        });
    }
    supported(number(60), number(68), files)
}

fn supported(version: i64, application: i64, files: &Files) -> Result<()> {
    let ours = match version {
        0 => application == 0,
        1.. => application == APPLICATION_ID,
        ..0 => false,
    };
    if !ours {
        return Err(Error::ForeignDatabase {
            path: files.database.clone(),
        });
    }
    if version > SCHEMA {
        return Err(Error::NewerSchema {
            found: version,
            supported: SCHEMA,
        });
    }
    Ok(())
}

/// What a database without any record is, or `None` if it has to be opened to
/// tell. Opening one creates files and can delete a log.
pub(crate) fn without_records(files: &Files) -> Result<Option<Contents>> {
    let log = files::length(&files.log)?.unwrap_or(0);
    Ok(match (files::length(&files.database)?, log) {
        (None, _) => Some(Contents::Absent),
        (Some(0), 0) => Some(Contents::Empty),
        // Once there is a log, the file is never empty again.
        (Some(0), 1..) => Some(Contents::Absent),
        (Some(1..), _) => None,
    })
}

/// What an open database holds.
pub(crate) fn contents(connection: &Connection, files: &Files) -> Result<Contents> {
    let number =
        |name| -> Result<i64> { Ok(connection.pragma_query_value(None, name, |row| row.get(0))?) };
    let version = number("user_version")?;
    supported(version, number("application_id")?, files)?;
    if version > 0 {
        return Ok(Contents::Session(
            records::session(connection)?.generation.reset(),
        ));
    }
    let tables: i64 =
        connection.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
    if tables > 0 {
        return Err(Error::ForeignDatabase {
            path: files.database.clone(),
        });
    }
    Ok(Contents::Empty)
}

/// Bring the schema up to date.
pub(crate) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == SCHEMA {
        return Ok(());
    }
    // `contents` refused any other number.
    let done = usize::try_from(version).unwrap_or_default();
    for migration in MIGRATIONS.iter().skip(done) {
        tx.execute_batch(migration)?;
    }
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", SCHEMA)?;
    Ok(())
}
