use {
    super::support::*,
    crate::{Error, files},
    moonkit_lumen::durable::{OpenError, Store, StoreReader, StoreWriter, Target},
    rusqlite::{Connection, config::DbConfig},
    std::{
        collections::BTreeMap,
        fs,
        path::{Path, PathBuf},
    },
};

/// Every file below with its contents, except SQLite's index of the log, in
/// which readers register themselves, and the lock, which Windows keeps others
/// from reading. Only without a handle open: see the crate's documentation.
fn snapshot(directory: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(snapshot(&path));
            found.insert(path, None);
            continue;
        }
        let name = path.to_string_lossy().into_owned();
        let skip = name.ends_with("-shm") || name.ends_with(".lock");
        let contents = (!skip).then(|| fs::read(&path).unwrap());
        found.insert(path, contents);
    }
    found
}

fn storage(result: Result<impl Sized, OpenError<Error>>) -> Error {
    let error = result.err().unwrap();
    let OpenError::Storage(error) = error else {
        panic!("{error:?}");
    };
    error
}

#[test]
fn a_view_changes_and_creates_nothing() {
    for prepare in [Sandbox::crashed, Sandbox::closed] {
        for now in ['a', 'b'] {
            let sandbox = prepare();
            let before = snapshot(sandbox.root.path());
            let viewer = sandbox.on(now).view(&scope("one"), NOW).unwrap();
            viewer.load(&Target::Run(id("run"))).unwrap();
            viewer.conversations().unwrap();
            viewer.checkpoint(&id("run")).unwrap().unwrap();
            drop(viewer);
            assert_eq!(snapshot(sandbox.root.path()), before);
        }
    }
}

#[test]
fn looking_for_a_session_that_never_was_creates_nothing() {
    let sandbox = Sandbox::new();
    assert!(matches!(
        sandbox.store.view(&scope("one"), NOW),
        Err(OpenError::Unknown)
    ));
    assert!(matches!(sandbox.try_open('a'), Err(OpenError::Unknown)));
    assert_eq!(snapshot(sandbox.root.path()).len(), 0);
}

#[test]
fn a_view_without_the_log_fails_instead_of_creating_it() {
    let sandbox = Sandbox::closed();
    fs::remove_file(sandbox.files().log).unwrap();
    let before = snapshot(sandbox.root.path());
    let view = sandbox.store.view(&scope("one"), NOW);
    assert!(matches!(storage(view), Error::NotSetUp { .. }));
    assert_eq!(snapshot(sandbox.root.path()), before);
    sandbox.open('a').close().unwrap();
    sandbox.store.view(&scope("one"), NOW).unwrap();
}

#[test]
fn a_newer_schema_is_refused_without_touching_any_file() {
    // First with the version in the log, then in the database file alone.
    for in_log in [true, false] {
        let sandbox = Sandbox::closed();
        let files = sandbox.files();
        let db = Connection::open(&files.database).unwrap();
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, in_log)
            .unwrap();
        db.pragma_update(None, "user_version", 1000).unwrap();
        db.close().unwrap();
        assert_eq!(files.log.exists(), in_log);
        let before = snapshot(sandbox.root.path());
        // After a restart too, which would otherwise record a loss.
        for now in ['a', 'b'] {
            let error = storage(sandbox.try_open(now));
            assert!(matches!(error, Error::NewerSchema { found: 1000, .. }));
            assert_eq!(snapshot(sandbox.root.path()), before);
        }
    }
}

#[test]
fn another_programs_database_is_refused_unchanged() {
    for sql in [
        "CREATE TABLE theirs (id INTEGER)",
        "CREATE TABLE theirs (id INTEGER); PRAGMA user_version = 1",
    ] {
        let sandbox = Sandbox::closed();
        let files = sandbox.files();
        for path in [&files.log, &files.shared_memory, &files.marker] {
            fs::remove_file(path).unwrap();
        }
        // Into the same file, which is private.
        fs::write(&files.database, "").unwrap();
        Connection::open(&files.database)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let before = fs::read(&files.database).unwrap();
        assert!(matches!(
            storage(sandbox.try_open('a')),
            Error::ForeignDatabase { .. }
        ));
        assert_eq!(fs::read(&files.database).unwrap(), before);
    }
}

/// Each helper checks what it opened, since a link can appear after the checks
/// by name.
#[cfg(any(unix, windows))]
#[test]
fn a_linked_file_is_neither_opened_nor_locked_nor_synced() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink as symlink_file;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file;

    let root = tempfile::TempDir::new().unwrap();
    let aside = root.path().join("aside");
    let link = root.path().join("link");
    drop(files::create(&aside).unwrap());
    assert!(files::open(&aside).unwrap().is_some());
    if let Err(error) = symlink_file(&aside, &link) {
        // Windows lets only administrators and developers make one.
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        assert!(cfg!(windows) && error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD));
        return;
    }
    assert!(files::open(&link).is_err());
    assert!(files::Lock::acquire(&link).is_err());
    assert!(files::sync_file(&link).is_err());
}

#[cfg(unix)]
mod private {
    use {
        super::*,
        crate::files::Files,
        std::os::unix::fs::{PermissionsExt, symlink},
    };

    fn each(files: &Files) -> [PathBuf; 5] {
        [
            files.database.clone(),
            files.log.clone(),
            files.shared_memory.clone(),
            files.lock.clone(),
            files.marker.clone(),
        ]
    }

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn everything_is_created_for_the_user_alone() {
        let sandbox = Sandbox::crashed();
        let sessions = sandbox.root.path().join("sessions");
        let mut paths: Vec<PathBuf> = snapshot(&sessions).into_keys().collect();
        paths.push(sessions);
        // The root, the session, its five files, the content and its one file.
        assert_eq!(paths.len(), 9);
        for path in paths {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let expected = if path.is_dir() {
                0o700
            } else {
                0o600
            };
            assert_eq!(mode, expected, "{}", path.display());
        }
    }

    #[test]
    fn links_and_shared_files_are_refused() {
        type Damage = fn(&Path, &Path);
        let damages: [Damage; 3] = [
            |file, aside| {
                fs::rename(file, aside).unwrap();
                symlink(aside, file).unwrap();
            },
            |file, aside| fs::hard_link(file, aside).unwrap(),
            |file, _| set_mode(file, 0o640),
        ];
        for damage in damages {
            for index in 0..5 {
                let sandbox = Sandbox::closed();
                let path = &each(&sandbox.files())[index];
                damage(path, &sandbox.root.path().join("aside"));
                for error in [
                    storage(sandbox.try_open('a')),
                    storage(sandbox.store.view(&scope("one"), NOW)),
                ] {
                    assert!(matches!(error, Error::NotPrivate { .. }), "{error:?}");
                }
            }
        }
    }

    #[test]
    fn linked_content_is_refused() {
        let sandbox = Sandbox::closed();
        let content = moonkit_lumen::durable::Content::of(ATTACHED);
        let stored = sandbox
            .files()
            .content
            .join(crate::content::name(content.sha256()));
        let aside = sandbox.root.path().join("aside");
        fs::rename(&stored, &aside).unwrap();
        symlink(&aside, &stored).unwrap();
        let viewer = sandbox.store.view(&scope("one"), NOW).unwrap();
        assert!(viewer.content(content).is_err());
    }

    #[test]
    fn a_linked_or_shared_directory_is_refused() {
        let sandbox = Sandbox::closed();
        let directory = sandbox.files().directory;
        set_mode(&directory, 0o755);
        let error = storage(sandbox.try_open('a'));
        assert!(matches!(error, Error::NotPrivate { .. }));
        set_mode(&directory, 0o700);
        let aside = sandbox.root.path().join("aside");
        fs::rename(&directory, &aside).unwrap();
        symlink(&aside, &directory).unwrap();
        let error = storage(sandbox.try_open('a'));
        assert!(matches!(error, Error::NotPrivate { .. }));
    }

    #[test]
    fn a_link_above_the_root_is_followed() {
        let sandbox = Sandbox::new();
        let real = tempfile::TempDir::new().unwrap();
        let link = sandbox.root.path().join("home");
        symlink(real.path(), &link).unwrap();
        let store = crate::SqliteStore::new(link.join("sessions"), None);
        store.create(&scope("one")).unwrap();
        assert!(real.path().join("sessions").exists());
    }
}
