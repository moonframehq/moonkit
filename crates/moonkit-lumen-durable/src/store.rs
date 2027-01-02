use {
    crate::{BootId, Error, Result, SqliteReader, SqliteWriter, content, disk::Disk, records},
    moonkit_lumen::durable::{Content, OpenError, SessionScope, Store, UnixMillis},
    std::path::PathBuf,
};

const DATABASE: &str = "session.db";

/// Keeps each session in a directory of its own below one private root.
pub struct SqliteStore {
    root: PathBuf,
    boot: Option<BootId>,
}

impl SqliteStore {
    /// Creates nothing yet. `root` is created private when missing, and
    /// refused when others can access it. It must be on a local file system.
    /// Windows does not check access, so there keep it in the user's profile.
    ///
    /// Pass [`BootId::current`]'s value, or `None` if it cannot be read, which
    /// holds every session that was not closed in order.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, boot: Option<BootId>) -> Self {
        Self {
            root: root.into(),
            boot,
        }
    }

    /// Where a session's database goes. The digest keeps any name out of the
    /// path, and the lengths keep one field from running into the next.
    pub(crate) fn path(&self, scope: &SessionScope) -> PathBuf {
        let mut named = b"moonkit-lumen-durable scope v1".to_vec();
        let workspace = records::path_bytes(scope.workspace());
        for field in [
            scope.profile().as_bytes(),
            &workspace,
            scope.session().as_str().as_bytes(),
        ] {
            named.extend((field.len() as u64).to_le_bytes());
            named.extend(field);
        }
        let directory = content::name(Content::of(&named).sha256());
        self.root.join(directory).join(DATABASE)
    }

    pub(crate) fn create_on(
        &self,
        scope: &SessionScope,
        disk: Disk,
    ) -> Result<SqliteWriter, OpenError<Error>> {
        SqliteWriter::create(&self.path(scope), scope, self.boot.as_ref(), disk)
    }

    pub(crate) fn open_on(
        &self,
        scope: &SessionScope,
        at: UnixMillis,
        disk: Disk,
    ) -> Result<SqliteWriter, OpenError<Error>> {
        SqliteWriter::open(&self.path(scope), scope, self.boot.as_ref(), at, disk)
    }
}

impl Store for SqliteStore {
    type Error = Error;
    type Reader = SqliteReader;
    type Writer = SqliteWriter;

    fn create(&self, scope: &SessionScope) -> Result<SqliteWriter, OpenError<Error>> {
        self.create_on(scope, Disk::default())
    }

    fn open(&self, scope: &SessionScope, at: UnixMillis) -> Result<SqliteWriter, OpenError<Error>> {
        self.open_on(scope, at, Disk::default())
    }

    fn view(&self, scope: &SessionScope, at: UnixMillis) -> Result<SqliteReader, OpenError<Error>> {
        SqliteReader::open(&self.path(scope), scope, self.boot.as_ref(), at)
    }
}
