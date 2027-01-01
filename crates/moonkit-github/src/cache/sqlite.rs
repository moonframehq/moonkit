use {
    crate::{
        Cache, Error, Result, Store,
        cache::{Entry, MAX_BYTES, MAX_PULLS},
        store::private_options,
    },
    rusqlite::{Connection, Transaction, TransactionBehavior, types::ValueRef},
    std::{
        path::Path,
        sync::{Mutex, PoisonError},
    },
};

/// Each store owns one connection. Independent instances opening the same
/// path coordinate through SQLite.
pub struct SqliteStore(Mutex<Database>);

struct Database {
    connection: Connection,
    /// SQLite changes data_version when a different connection commits.
    loaded: Option<(i64, Cache)>,
}

impl SqliteStore {
    /// Creates a private database in an existing app-owned directory.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        // SQLite interprets :memory: and file: URIs specially. Both opens
        // must name the same literal file, even if the process changes cwd.
        let path = std::path::absolute(path)?;
        // Closing any ordinary descriptor for an existing SQLite inode can
        // drop this process's POSIX locks, including on other connections.
        match private_options().create_new(true).open(&path) {
            Ok(_) => {},
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {},
            Err(e) => return Err(e.into()),
        }
        Self::new(Connection::open(path)?)
    }

    /// A standalone, transient SQLite database.
    pub fn in_memory() -> Result<Self> {
        Self::new(Connection::open_in_memory()?)
    }

    /// Use an app-configured connection. Slot zero holds schema, quota and
    /// generation metadata. Each pull has a separate row, so refreshing
    /// it doesn't rewrite other pull requests and their descriptions.
    pub fn new(connection: Connection) -> Result<Self> {
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS moonkit_github (
                slot INTEGER PRIMARY KEY CHECK (slot >= 0),
                data BLOB NOT NULL
            );",
        )?;
        Ok(Self(Mutex::new(Database {
            connection,
            loaded: None,
        })))
    }
}

// Selecting the BLOB itself can allocate its full length inside SQLite.
// Preflight the entire transaction snapshot before projecting any payload.
fn check_slots(tx: &Transaction<'_>) -> Result<()> {
    let mut query = tx.prepare(
        "SELECT slot, CASE WHEN typeof(data) = 'blob' THEN length(data) END
         FROM moonkit_github ORDER BY slot",
    )?;
    let mut rows = query.query([])?;
    let mut remaining = MAX_BYTES;
    let mut expected = 0;
    while let Some(row) = rows.next()? {
        let slot: i64 = row.get(0)?;
        if slot > MAX_PULLS as i64 || slot != expected {
            return Err(Error::Invalid("database slot"));
        }
        expected += 1;
        let length = row
            .get::<_, Option<u32>>(1)?
            .ok_or(Error::Invalid("database blob"))?;
        remaining = remaining
            .checked_sub(length as usize)
            .ok_or(Error::Capacity)?;
    }
    Ok(())
}

fn load(tx: &Transaction<'_>) -> Result<Cache> {
    check_slots(tx)?;
    let mut query = tx.prepare("SELECT slot, data FROM moonkit_github ORDER BY slot")?;
    let mut rows = query.query([])?;
    let mut cache = Cache::default();
    while let Some(row) = rows.next()? {
        let ValueRef::Blob(bytes) = row.get_ref(1)? else {
            return Err(Error::Invalid("database blob"));
        };
        if row.get::<_, i64>(0)? == 0 {
            cache = Cache::decode(bytes)?;
            if !cache.entries.is_empty() {
                return Err(Error::Invalid("database metadata"));
            }
            continue;
        }
        cache.entries.push(serde_json::from_slice::<Entry>(bytes)?);
    }
    cache.validate()?;
    Ok(cache)
}

fn save(conn: &Connection, old: &Cache, next: &Cache) -> Result<()> {
    let mut upsert = conn.prepare(
        "INSERT INTO moonkit_github (slot, data) VALUES (?, ?)
        ON CONFLICT(slot) DO UPDATE SET data = excluded.data",
    )?;
    if old.entries.is_empty() || old.generation != next.generation || old.limits != next.limits {
        let meta = Cache {
            generation: next.generation,
            limits: next.limits.clone(),
            entries: Vec::new(),
        };
        upsert.execute((0, meta.encode()?))?;
    }
    for (i, entry) in next.entries.iter().enumerate() {
        if old.entries.get(i) != Some(entry) {
            upsert.execute((i as i64 + 1, serde_json::to_vec(entry)?))?;
        }
    }
    if next.entries.len() < old.entries.len() {
        conn.execute("DELETE FROM moonkit_github WHERE slot > ?", [
            next.entries.len() as i64,
        ])?;
    }
    Ok(())
}

impl Store for SqliteStore {
    type Error = Error;

    fn transaction<T>(&self, change: impl FnOnce(&mut Cache) -> Result<T>) -> Result<T> {
        let mut db = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Database { connection, loaded } = &mut *db;
        // Reserve the write before reading, so two processes can't both
        // observe an expired lease and then both claim it.
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA data_version", [], |row| row.get(0))?;
        let original = match loaded.take() {
            Some((known, cache)) if known == version => cache,
            _ => load(&tx)?,
        };
        let mut next = original.clone();
        let result = change(&mut next)?;
        if original != next {
            save(&tx, &original, &next)?;
        }
        tx.commit()?;
        *loaded = Some((version, next));
        Ok(result)
    }
}
