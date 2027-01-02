use {
    moonkit_lumen::durable::{CommitError, InvalidId, OpenError},
    std::{io, path::PathBuf},
};

/// Why a session could not be opened, read or written.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("could not use {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The path has no file name to put the session's other files beside.
    #[error("{} does not name a database file", path.display())]
    InvalidPath { path: PathBuf },
    /// A symlink, a hard link, another user's file or one others can access.
    /// Outside Unix only symlinks are noticed.
    #[error("{} is not a private file or directory owned by this user", path.display())]
    NotPrivate { path: PathBuf },
    /// Another writer holds the session.
    #[error("another writer holds {}", path.display())]
    WriterActive { path: PathBuf },
    /// A newer program wrote the database. Nothing was changed.
    #[error("the database has schema {found}; this program reads up to {supported}")]
    NewerSchema { found: i64, supported: i64 },
    /// The file is not one of this crate's databases. Nothing was changed.
    #[error("{} is not a Lumen session database", path.display())]
    ForeignDatabase { path: PathBuf },
    /// The database belongs to another profile, workspace or session.
    #[error("{} holds another session", path.display())]
    WrongScope { path: PathBuf },
    /// A file that a viewer may not create is missing. Opening the session
    /// for writing restores it.
    #[error("{} is missing; a writer must open the session first", path.display())]
    NotSetUp { path: PathBuf },
    #[error("the session database failed")]
    Database(#[source] moonkit_sqlite::Error),
    /// SQLite did not accept a setting that durability depends on.
    #[error("SQLite did not accept {setting}")]
    Setting { setting: &'static str },
    /// A record is damaged, or no longer satisfies its type. Carries only the
    /// position. The decoder's own message can quote private text.
    #[error("a record in {table} cannot be read at line {line}, column {column}")]
    UnreadableRecord {
        table: &'static str,
        line: usize,
        column: usize,
    },
    #[error("the journal names an action that cannot be one")]
    InvalidEffect(#[from] InvalidId),
    /// A newer program wrote the record.
    #[error("a record in {table} has the unknown format {found}")]
    UnknownFormat { table: &'static str, found: i64 },
    /// The session has no record of itself.
    #[error("the session's own record is missing")]
    SessionMissing,
    #[error("could not encode a record for {table}")]
    Encode {
        table: &'static str,
        #[source]
        source: serde_json::Error,
    },
    /// A number does not fit the database.
    #[error("the {column} {number} does not fit the database")]
    OutOfRange { column: &'static str, number: u64 },
    #[error("could not encode the reset marker")]
    Marker(#[source] serde_json::Error),
    /// An earlier commit or sync failed, so what reached the disk is unknown.
    /// Drop the writer and open the session again.
    #[error("an earlier write failed; open the session again")]
    WriterFailed,
    /// A viewer kept part of the log in use, so it could not be emptied.
    #[error("the write-ahead log could not be emptied")]
    CheckpointIncomplete,
    #[error("could not read this machine's boot ID")]
    BootUnreadable(#[source] io::Error),
    /// This platform has no boot ID that this crate can read.
    #[error("this platform has no readable boot ID")]
    BootUnsupported,
    #[error("the boot ID is not valid")]
    InvalidBootId,
}

impl From<moonkit_sqlite::Error> for Error {
    fn from(error: moonkit_sqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error.into())
    }
}

impl From<Error> for OpenError<Error> {
    fn from(error: Error) -> Self {
        Self::Storage(error)
    }
}

impl From<Error> for CommitError<Error> {
    fn from(error: Error) -> Self {
        Self::Storage(error)
    }
}

/// The result of an operation on a session's files.
pub type Result<T, E = Error> = std::result::Result<T, E>;
