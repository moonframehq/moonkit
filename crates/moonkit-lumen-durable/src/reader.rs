use {
    crate::{
        BootId, Error, Result, content,
        database::{self},
        files::{self, Files},
        marker::Found,
        records,
        reset::{Contents, Past, classify},
    },
    moonkit_lumen::durable::{
        Checkpoint, Content, Continuity, Conversation, ConversationId, EffectId, Entry, Head, Kept,
        OpenError, Payload, RunId, SessionScope, StoreReader, Submission, SubmissionId, Target,
        UnixMillis, View,
    },
    rusqlite::Connection,
    std::{io::Read, path::Path},
};

/// A look at a session. It takes no writer lock, never writes the marker or
/// the database, and creates no file. Every call blocks, but never on the
/// writer's commits.
pub struct SqliteReader {
    connection: Connection,
    files: Files,
    boot: Option<BootId>,
    at: UnixMillis,
}

impl SqliteReader {
    pub(crate) fn open(
        path: &Path,
        scope: &SessionScope,
        boot: Option<&BootId>,
        at: UnixMillis,
    ) -> Result<Self, OpenError<Error>> {
        let Some(files) = Files::existing(path)? else {
            return Err(OpenError::Unknown);
        };
        let connection = match database::without_records(&files)? {
            Some(contents) => return Err(missing(contents, &files, boot)?),
            None => {
                // SQLite creates these two itself, even for a read-only
                // connection. A writer never deletes them.
                for path in [&files.log, &files.shared_memory] {
                    if files::length(path)?.is_none() {
                        return Err(Error::NotSetUp { path: path.clone() }.into());
                    }
                }
                database::open_read_only(&files)?
            },
        };
        match database::contents(&connection, &files)? {
            contents @ (Contents::Absent | Contents::Empty) => {
                return Err(missing(contents, &files, boot)?);
            },
            Contents::Session(_) => {},
        }
        if !records::has_scope(&connection, scope)? {
            return Err(Error::WrongScope {
                path: files.database,
            }
            .into());
        }
        Ok(Self {
            connection,
            files,
            boot: boot.cloned(),
            at,
        })
    }

    /// Read from one commit.
    fn read<T>(&self, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        // Dropping it ends the read. There is nothing to roll back.
        read(&*self.connection.unchecked_transaction()?)
    }
}

/// Why there is nothing to look at.
fn missing(contents: Contents, files: &Files, boot: Option<&BootId>) -> Result<OpenError<Error>> {
    Ok(match classify(contents, &Found::read(files)?, boot) {
        Past::New => OpenError::Unknown,
        Past::Lost { .. } | Past::Session(_) => OpenError::Lost,
    })
}

impl StoreReader for SqliteReader {
    type Error = Error;

    fn load(&self, target: &Target) -> Result<View> {
        let mut view = self.read(|db| records::load(db, target, &self.files.content))?;
        // A writer commits a loss before it replaces the marker. Reading in
        // the same order can only err towards reporting one.
        let contents = Contents::Session(view.session.generation.reset());
        let past = classify(contents, &Found::read(&self.files)?, self.boot.as_ref());
        let continuity = match past {
            Past::Session(continuity) => continuity,
            Past::New => Continuity::MayHaveLostCommits { marker: None },
            Past::Lost { marker } => Continuity::MayHaveLostCommits { marker },
        };
        view.session = view.session.viewed(continuity, self.at);
        Ok(view)
    }

    fn conversations(&self) -> Result<Vec<Conversation>> {
        records::conversations(&self.connection)
    }

    fn checkpoint(&self, run: &RunId) -> Result<Option<Checkpoint>> {
        records::checkpoint(&self.connection, run)
    }

    fn kept(&self, run: &RunId) -> Result<Vec<Kept>> {
        records::kept(&self.connection, run)
    }

    fn evidence(&self, effect: &EffectId) -> Result<Option<Payload>> {
        records::evidence(&self.connection, effect)
    }

    fn submission(
        &self,
        conversation: &ConversationId,
        submission: &SubmissionId,
    ) -> Result<Option<Submission>> {
        records::submission(&self.connection, conversation, submission)
    }

    fn entries(
        &self,
        conversation: &ConversationId,
        after: Head,
        limit: usize,
    ) -> Result<Vec<Entry>> {
        records::entries(&self.connection, conversation, after, limit)
    }

    fn content(&self, content: Content) -> Result<Option<Box<dyn Read + Send>>> {
        content::read(&self.files.content, content)
    }
}

#[cfg(test)]
impl SqliteReader {
    /// Keep a read open, as a long query would.
    pub(crate) fn begin_reading(&self) -> rusqlite::Transaction<'_> {
        let reading = self.connection.unchecked_transaction().unwrap();
        records::session(&reading).unwrap();
        reading
    }

    /// Fail instead of waiting for anything.
    pub(crate) fn stop_waiting(&self) {
        self.connection
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
    }
}
