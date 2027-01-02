//! The records of a session and their tables.
//!
//! Each record is the JSON of its type in `moonkit-lumen`, beside the format
//! it was written in. Columns repeat only what keys and queries need. Where
//! the type has a header and a payload, the JSON is the header, and the
//! payload's bytes are stored as they are.
use {
    crate::{Error, Result, content},
    moonkit_lumen::durable::{
        Changes, Checkpoint, Conversation, ConversationId, Effect, EffectEvidence, EffectId, Entry,
        Head, JournalEntry, Kept, Payload, Receipt, Replay, Run, RunId, Session, SessionScope,
        Submission, SubmissionId, Target, View,
    },
    rusqlite::{Connection, OptionalExtension, Params, Row, Transaction, params},
    serde::{Serialize, de::DeserializeOwned},
    std::{collections::BTreeSet, path::Path},
};

/// Of the records, as opposed to the tables. Raise it when a saved form
/// changes, and keep reading the earlier ones.
const FORMAT: i64 = 1;

pub(crate) const TABLES: &str = "
    CREATE TABLE scope (
        id        INTEGER PRIMARY KEY CHECK (id = 1),
        profile   TEXT NOT NULL,
        workspace BLOB NOT NULL,
        session   TEXT NOT NULL
    ) STRICT;
    CREATE TABLE session (
        id     INTEGER PRIMARY KEY CHECK (id = 1),
        format INTEGER NOT NULL,
        record TEXT NOT NULL
    ) STRICT;
    CREATE TABLE conversations (
        id     TEXT PRIMARY KEY,
        format INTEGER NOT NULL,
        record TEXT NOT NULL
    ) STRICT;
    CREATE TABLE submissions (
        conversation TEXT NOT NULL REFERENCES conversations (id),
        id           TEXT NOT NULL,
        format       INTEGER NOT NULL,
        record       TEXT NOT NULL,
        PRIMARY KEY (conversation, id)
    ) STRICT;
    -- The content that each submission names, which must stay stored.
    CREATE TABLE contents (
        conversation TEXT NOT NULL,
        submission   TEXT NOT NULL,
        sha256       BLOB NOT NULL,
        PRIMARY KEY (conversation, submission, sha256),
        FOREIGN KEY (conversation, submission)
            REFERENCES submissions (conversation, id) ON DELETE CASCADE
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE receipts (
        conversation TEXT NOT NULL REFERENCES conversations (id),
        submission   TEXT NOT NULL,
        format       INTEGER NOT NULL,
        record       TEXT NOT NULL,
        PRIMARY KEY (conversation, submission)
    ) STRICT;
    CREATE TABLE runs (
        id           TEXT PRIMARY KEY,
        conversation TEXT NOT NULL REFERENCES conversations (id),
        format       INTEGER NOT NULL,
        record       TEXT NOT NULL
    ) STRICT;
    CREATE INDEX runs_by_conversation ON runs (conversation);
    CREATE TABLE checkpoints (
        run             TEXT PRIMARY KEY REFERENCES runs (id) ON DELETE CASCADE,
        format          INTEGER NOT NULL,
        record          TEXT NOT NULL,
        payload_version INTEGER NOT NULL,
        payload         BLOB NOT NULL
    ) STRICT;
    CREATE TABLE kept (
        run             TEXT NOT NULL REFERENCES runs (id) ON DELETE CASCADE,
        task            TEXT NOT NULL,
        format          INTEGER NOT NULL,
        record          TEXT NOT NULL,
        payload_version INTEGER NOT NULL,
        payload         BLOB NOT NULL,
        PRIMARY KEY (run, task)
    ) STRICT;
    CREATE TABLE entries (
        conversation    TEXT NOT NULL REFERENCES conversations (id),
        head            INTEGER NOT NULL,
        format          INTEGER NOT NULL,
        record          TEXT NOT NULL,
        payload_version INTEGER NOT NULL,
        payload         BLOB NOT NULL,
        PRIMARY KEY (conversation, head)
    ) STRICT;
    -- Neither of these refers to a run or conversation: both outlive them.
    CREATE TABLE effects (
        id     TEXT PRIMARY KEY,
        open   INTEGER NOT NULL CHECK (open IN (0, 1)),
        format INTEGER NOT NULL,
        record TEXT NOT NULL
    ) STRICT;
    -- Apart from the effect, since every commit reads all that are open.
    CREATE TABLE evidence (
        effect          TEXT PRIMARY KEY REFERENCES effects (id) ON DELETE CASCADE,
        payload_version INTEGER NOT NULL,
        payload         BLOB NOT NULL
    ) STRICT;
    CREATE TABLE journal (
        effect TEXT PRIMARY KEY,
        format INTEGER NOT NULL,
        record TEXT NOT NULL
    ) STRICT;
";

/// The saved form of a record: its format and JSON.
type Saved = (i64, String);

fn encode<T: Serialize>(table: &'static str, record: &T) -> Result<String> {
    serde_json::to_string(record).map_err(|source| Error::Encode { table, source })
}

fn decode<T: DeserializeOwned>(table: &'static str, (format, record): Saved) -> Result<T> {
    if format != FORMAT {
        return Err(Error::UnknownFormat {
            table,
            found: format,
        });
    }
    serde_json::from_str(&record).map_err(|error| Error::UnreadableRecord {
        table,
        line: error.line(),
        column: error.column(),
    })
}

fn saved(row: &Row<'_>) -> rusqlite::Result<Saved> {
    Ok((row.get(0)?, row.get(1)?))
}

/// A record that keeps its payload apart: its header's saved form first.
fn with_payload(row: &Row<'_>) -> rusqlite::Result<(Saved, Payload)> {
    let payload = Payload {
        version: row.get(2)?,
        bytes: row.get(3)?,
    };
    Ok((saved(row)?, payload))
}

fn one<T: DeserializeOwned>(
    db: &Connection,
    table: &'static str,
    sql: &str,
    key: impl Params,
) -> Result<Option<T>> {
    let found = db.prepare_cached(sql)?.query_row(key, saved).optional()?;
    found.map(|found| decode(table, found)).transpose()
}

fn all<T: DeserializeOwned>(
    db: &Connection,
    table: &'static str,
    sql: &str,
    key: impl Params,
) -> Result<Vec<T>> {
    let mut query = db.prepare_cached(sql)?;
    query
        .query_map(key, saved)?
        .map(|found| decode(table, found?))
        .collect()
}

pub(crate) fn session(db: &Connection) -> Result<Session> {
    one(
        db,
        "session",
        "SELECT format, record FROM session WHERE id = 1",
        [],
    )?
    .ok_or(Error::SessionMissing)
}

fn conversation(db: &Connection, id: &ConversationId) -> Result<Option<Conversation>> {
    one(
        db,
        "conversations",
        "SELECT format, record FROM conversations WHERE id = ?1",
        [id.as_str()],
    )
}

fn receipt(
    db: &Connection,
    conversation: &ConversationId,
    submission: &SubmissionId,
) -> Result<Option<Receipt>> {
    one(
        db,
        "receipts",
        "SELECT format, record FROM receipts WHERE conversation = ?1 AND submission = ?2",
        [conversation.as_str(), submission.as_str()],
    )
}

fn run(db: &Connection, id: &RunId) -> Result<Option<Run>> {
    one(
        db,
        "runs",
        "SELECT format, record FROM runs WHERE id = ?1",
        [id.as_str()],
    )
}

/// Load what `target` names. Call it in a transaction, so that all of it
/// comes from one commit.
pub(crate) fn load(db: &Connection, target: &Target, contents: &Path) -> Result<View> {
    let mut view = View {
        session: session(db)?,
        conversation: None,
        receipt: None,
        run: None,
        effects: all(
            db,
            "effects",
            "SELECT format, record FROM effects WHERE open = 1 ORDER BY id",
            [],
        )?,
        evidence: None,
        missing: Vec::new(),
    };
    match target {
        Target::Session => {},
        Target::Conversation(id) => view.conversation = conversation(db, id)?,
        Target::Submission {
            conversation: owner,
            submission,
            run: wanted,
            contents: needed,
        } => {
            view.conversation = conversation(db, owner)?;
            view.receipt = receipt(db, owner, submission)?;
            if let Some(id) = wanted {
                view.run = run(db, id)?;
            }
            for content in needed {
                if !content::is_stored(contents, *content)? {
                    view.missing.push(*content);
                }
            }
        },
        Target::Run(id) | Target::Effect { run: id, .. } => {
            if let Some(found) = run(db, id)? {
                view.conversation = conversation(db, &found.conversation)?;
                view.receipt = receipt(db, &found.conversation, &found.submission)?;
                view.run = Some(found);
            }
        },
    }
    if let Target::Effect { effect, .. } = target {
        view.evidence = evidence(db, effect)?;
    }
    Ok(view)
}

pub(crate) fn conversations(db: &Connection) -> Result<Vec<Conversation>> {
    all(
        db,
        "conversations",
        "SELECT format, record FROM conversations ORDER BY id",
        [],
    )
}

pub(crate) fn checkpoint(db: &Connection, run: &RunId) -> Result<Option<Checkpoint>> {
    let found = db
        .prepare_cached(
            "SELECT format, record, payload_version, payload FROM checkpoints WHERE run = ?1",
        )?
        .query_row([run.as_str()], with_payload)
        .optional()?;
    let Some((header, state)) = found else {
        return Ok(None);
    };
    let header = decode("checkpoints", header)?;
    Ok(Some(Checkpoint { header, state }))
}

pub(crate) fn kept(db: &Connection, run: &RunId) -> Result<Vec<Kept>> {
    db.prepare_cached("SELECT format, record, payload_version, payload FROM kept WHERE run = ?1")?
        .query_map([run.as_str()], with_payload)?
        .map(|found| {
            let (header, payload) = found?;
            let header = decode("kept", header)?;
            Ok(Kept { header, payload })
        })
        .collect()
}

/// Kept only while the effect is open.
pub(crate) fn evidence(db: &Connection, effect: &EffectId) -> Result<Option<Payload>> {
    let found = db
        .prepare_cached("SELECT payload_version, payload FROM evidence WHERE effect = ?1")?
        .query_row([effect.as_str()], |row| {
            Ok(Payload {
                version: row.get(0)?,
                bytes: row.get(1)?,
            })
        })
        .optional()?;
    Ok(found)
}

pub(crate) fn submission(
    db: &Connection,
    conversation: &ConversationId,
    id: &SubmissionId,
) -> Result<Option<Submission>> {
    one(
        db,
        "submissions",
        "SELECT format, record FROM submissions WHERE conversation = ?1 AND id = ?2",
        [conversation.as_str(), id.as_str()],
    )
}

pub(crate) fn entries(
    db: &Connection,
    conversation: &ConversationId,
    after: Head,
    limit: usize,
) -> Result<Vec<Entry>> {
    // No saved head is past what the column holds.
    let Ok(after) = i64::try_from(after.0) else {
        return Ok(Vec::new());
    };
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    db.prepare_cached(
        "SELECT format, record, payload_version, payload FROM entries
         WHERE conversation = ?1 AND head > ?2 ORDER BY head LIMIT ?3",
    )?
    .query_map(params![conversation.as_str(), after, limit], with_payload)?
    .map(|found| {
        let (header, history) = found?;
        let header = decode("entries", header)?;
        Ok(Entry { header, history })
    })
    .collect()
}

/// The digests of all content that a submission names.
pub(crate) fn named_contents(db: &Connection) -> Result<BTreeSet<[u8; 32]>> {
    let mut query = db.prepare("SELECT DISTINCT sha256 FROM contents")?;
    let digests = query.query_map([], |row| row.get(0))?;
    Ok(digests.collect::<rusqlite::Result<_>>()?)
}

/// Write every record of `changes`.
pub(crate) fn write(tx: &Transaction<'_>, changes: &Changes) -> Result<()> {
    let Changes {
        purge,
        forget,
        session,
        conversation,
        submission,
        receipt,
        run,
        checkpoint,
        kept,
        entries,
        effects,
        evidence,
    } = changes;
    if let Some(id) = purge {
        // Checkpoints and kept records go with their run, and named contents with their
        // submission.
        for sql in [
            "DELETE FROM entries WHERE conversation = ?1",
            "DELETE FROM receipts WHERE conversation = ?1",
            "DELETE FROM runs WHERE conversation = ?1",
            "DELETE FROM submissions WHERE conversation = ?1",
        ] {
            tx.execute(sql, [id.as_str()])?;
        }
    }
    if let Some(run) = forget {
        tx.prepare_cached("DELETE FROM kept WHERE run = ?1")?
            .execute([run.as_str()])?;
    }
    write_session(tx, session)?;
    if let Some(conversation) = conversation {
        tx.prepare_cached(
            "INSERT INTO conversations (id, format, record) VALUES (?1, ?2, ?3)
             ON CONFLICT DO UPDATE SET format = excluded.format, record = excluded.record",
        )?
        .execute(params![
            conversation.id.as_str(),
            FORMAT,
            encode("conversations", conversation)?
        ])?;
    }
    if let Some(submission) = submission {
        write_submission(tx, submission)?;
    }
    if let Some(receipt) = receipt {
        tx.prepare_cached(
            "INSERT INTO receipts (conversation, submission, format, record)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET format = excluded.format, record = excluded.record",
        )?
        .execute(params![
            receipt.conversation.as_str(),
            receipt.submission.as_str(),
            FORMAT,
            encode("receipts", receipt)?
        ])?;
    }
    if let Some(run) = run {
        tx.prepare_cached(
            "INSERT INTO runs (id, conversation, format, record) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET format = excluded.format, record = excluded.record",
        )?
        .execute(params![
            run.id.as_str(),
            run.conversation.as_str(),
            FORMAT,
            encode("runs", run)?
        ])?;
    }
    if let Some(checkpoint) = checkpoint {
        write_checkpoint(tx, checkpoint)?;
    }
    kept.iter().try_for_each(|kept| write_kept(tx, kept))?;
    entries.iter().try_for_each(|entry| add_entry(tx, entry))?;
    effects
        .iter()
        .try_for_each(|effect| write_effect(tx, effect))?;
    evidence
        .iter()
        .try_for_each(|evidence| add_evidence(tx, evidence))
}

pub(crate) fn write_session(tx: &Transaction<'_>, session: &Session) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO session (id, format, record) VALUES (1, ?1, ?2)
         ON CONFLICT DO UPDATE SET format = excluded.format, record = excluded.record",
    )?
    .execute(params![FORMAT, encode("session", session)?])?;
    Ok(())
}

fn write_checkpoint(tx: &Transaction<'_>, checkpoint: &Checkpoint) -> Result<()> {
    let Checkpoint { header, state } = checkpoint;
    tx.prepare_cached(
        "INSERT INTO checkpoints (run, format, record, payload_version, payload)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT DO UPDATE SET
             format = excluded.format, record = excluded.record,
             payload_version = excluded.payload_version, payload = excluded.payload",
    )?
    .execute(params![
        header.run.as_str(),
        FORMAT,
        encode("checkpoints", header)?,
        state.version,
        state.bytes
    ])?;
    Ok(())
}

fn write_kept(tx: &Transaction<'_>, kept: &Kept) -> Result<()> {
    let Kept { header, payload } = kept;
    tx.prepare_cached(
        "INSERT INTO kept (run, task, format, record, payload_version, payload)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT DO UPDATE SET
             format = excluded.format, record = excluded.record,
             payload_version = excluded.payload_version, payload = excluded.payload",
    )?
    .execute(params![
        header.run.as_str(),
        header.task.as_str(),
        FORMAT,
        encode("kept", header)?,
        payload.version,
        payload.bytes
    ])?;
    Ok(())
}

/// Fails if the log already has an entry there, which must never change.
fn add_entry(tx: &Transaction<'_>, entry: &Entry) -> Result<()> {
    let Entry { header, history } = entry;
    let head = i64::try_from(header.head.0).map_err(|_| Error::OutOfRange {
        column: "head",
        number: header.head.0,
    })?;
    tx.prepare_cached(
        "INSERT INTO entries (conversation, head, format, record, payload_version, payload)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        header.conversation.as_str(),
        head,
        FORMAT,
        encode("entries", header)?,
        history.version,
        history.bytes
    ])?;
    Ok(())
}

fn write_submission(tx: &Transaction<'_>, submission: &Submission) -> Result<()> {
    let key = (submission.conversation().as_str(), submission.id().as_str());
    tx.prepare_cached(
        "INSERT INTO submissions (conversation, id, format, record) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT DO UPDATE SET format = excluded.format, record = excluded.record",
    )?
    .execute(params![
        key.0,
        key.1,
        FORMAT,
        encode("submissions", submission)?
    ])?;
    tx.prepare_cached("DELETE FROM contents WHERE conversation = ?1 AND submission = ?2")?
        .execute(key)?;
    let mut name = tx.prepare_cached(
        "INSERT OR IGNORE INTO contents (conversation, submission, sha256) VALUES (?1, ?2, ?3)",
    )?;
    for content in submission.contents() {
        name.execute(params![key.0, key.1, content.sha256()])?;
    }
    Ok(())
}

fn add_evidence(tx: &Transaction<'_>, evidence: &EffectEvidence) -> Result<()> {
    let EffectEvidence { effect, payload } = evidence;
    tx.prepare_cached(
        "INSERT INTO evidence (effect, payload_version, payload) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![effect.as_str(), payload.version, payload.bytes])?;
    Ok(())
}

/// Write an effect, and its journal entry if it needs one. A closed effect is
/// of no more use, except to show that its journal entry was settled.
pub(crate) fn write_effect(tx: &Transaction<'_>, effect: &Effect) -> Result<()> {
    if !effect.is_open() && effect.replay == Replay::Allowed {
        tx.prepare_cached("DELETE FROM effects WHERE id = ?1")?
            .execute([effect.id.as_str()])?;
        return Ok(());
    }
    tx.prepare_cached(
        "INSERT INTO effects (id, open, format, record) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT DO UPDATE SET
             open = excluded.open, format = excluded.format, record = excluded.record",
    )?
    .execute(params![
        effect.id.as_str(),
        effect.is_open(),
        FORMAT,
        encode("effects", effect)?
    ])?;
    if !effect.is_open() {
        tx.prepare_cached("DELETE FROM evidence WHERE effect = ?1")?
            .execute([effect.id.as_str()])?;
    }
    if effect.needs_journal() {
        tx.prepare_cached(
            "INSERT INTO journal (effect, format, record) VALUES (?1, ?2, ?3)
             ON CONFLICT DO NOTHING",
        )?
        .execute(params![
            effect.id.as_str(),
            FORMAT,
            encode("journal", &JournalEntry::from(effect))?
        ])?;
    }
    Ok(())
}

/// Journaled actions that have no effect record.
pub(crate) fn unrecorded_actions(db: &Connection) -> Result<Vec<JournalEntry>> {
    all(
        db,
        "journal",
        "SELECT format, record FROM journal
         WHERE effect NOT IN (SELECT id FROM effects) ORDER BY effect",
        [],
    )
}

/// Journal entries whose effect is settled.
pub(crate) fn settled_actions(db: &Connection) -> Result<Vec<EffectId>> {
    let mut query = db
        .prepare("SELECT effect FROM journal JOIN effects ON effects.id = effect WHERE open = 0")?;
    let ids = query.query_map([], |row| row.get::<_, String>(0))?;
    ids.map(|id| Ok(id?.parse()?)).collect()
}

/// Remove settled entries along with the effects that showed it.
pub(crate) fn remove_settled(tx: &Transaction<'_>, settled: &[EffectId]) -> Result<()> {
    for sql in [
        "DELETE FROM journal WHERE effect = ?1",
        "DELETE FROM effects WHERE id = ?1 AND open = 0",
    ] {
        let mut delete = tx.prepare_cached(sql)?;
        for id in settled {
            delete.execute([id.as_str()])?;
        }
    }
    Ok(())
}

pub(crate) fn write_scope(tx: &Transaction<'_>, scope: &SessionScope) -> Result<()> {
    tx.execute(
        "INSERT INTO scope (id, profile, workspace, session) VALUES (1, ?1, ?2, ?3)",
        params![
            scope.profile(),
            path_bytes(scope.workspace()),
            scope.session().as_str()
        ],
    )?;
    Ok(())
}

pub(crate) fn has_scope(db: &Connection, scope: &SessionScope) -> Result<bool> {
    let found: Option<(String, Vec<u8>, String)> = db
        .query_row(
            "SELECT profile, workspace, session FROM scope WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    Ok(found.is_some_and(|(profile, workspace, session)| {
        profile == scope.profile()
            && workspace == path_bytes(scope.workspace())
            && session == scope.session().as_str()
    }))
}

/// A path's exact bytes, which need not be UTF-8.
#[cfg(unix)]
pub(crate) fn path_bytes(path: &Path) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec()
}

#[cfg(windows)]
pub(crate) fn path_bytes(path: &Path) -> Vec<u8> {
    std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str())
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_vec()
}
