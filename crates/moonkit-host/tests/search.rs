use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

use moonkit_host::{Environment, Error, Policy};

#[test]
fn joining_never_introduces_a_working_directory_entry() {
    let missing = Environment::default().exact(Policy::Moonframe);
    assert!(missing.directories().is_empty());
    assert!(matches!(missing.join(), Err(Error::EmptySearchPath)));

    let explicit = Environment {
        path: Some(OsString::new()),
        ..Environment::default()
    }
    .exact(Policy::Moonframe);
    assert_eq!(explicit.directories(), &[PathBuf::new()]);
    assert_eq!(explicit.join().unwrap(), OsString::new());
}

#[test]
fn environment_distinguishes_empty_path_from_missing_home() {
    let vars = Environment::from_env(|key| match key {
        "HOME" | "PATH" => Some(OsString::new()),
        "USERPROFILE" => Some("/profile".into()),
        "LOCALAPPDATA" => Some("/local".into()),
        _ => None,
    });
    assert_eq!(vars.home, cfg!(windows).then(|| PathBuf::from("/profile")));
    assert_eq!(
        vars.local_app_data,
        cfg!(windows).then(|| PathBuf::from("/local"))
    );
    assert_eq!(vars.exact(Policy::Moonframe).directories(), &[
        PathBuf::new()
    ]);
    assert_eq!(Environment::from_env(|_| None), Environment::default());
    let both = Environment::from_env(|key| Some(key.into()));
    assert_eq!(both.home, Some("HOME".into()));
}

#[test]
fn defaults_match_each_callers_order_with_and_without_an_inherited_path_or_home() {
    let home = Path::new("/user");
    let paths = [
        None,
        Some("".into()),
        Some("/shell".into()),
        Some(
            env::join_paths([
                "",
                "/shell",
                "/shell",
                "/user/.cargo/bin",
                "/usr/local/bin",
                "",
            ])
            .unwrap(),
        ),
    ];
    for policy in [
        Policy::Moonframe,
        Policy::SheprdClient,
        Policy::SheprdAcp,
        Policy::Moltis,
    ] {
        for path in &paths {
            for user in [None, Some(home)] {
                let vars = Environment {
                    path: path.clone(),
                    home: user.map(Path::to_owned),
                    ..Environment::default()
                };
                let mut expected: Vec<_> = path.iter().flat_map(env::split_paths).collect();
                if policy == Policy::Moltis {
                    expected.retain(|p| !p.as_os_str().is_empty());
                }
                let mut defaults = Vec::new();
                if let Some(base) = user {
                    let dirs: &[&str] = if policy == Policy::Moonframe {
                        &[
                            ".local/bin",
                            ".cargo/bin",
                            ".bun/bin",
                            ".npm-global/bin",
                            ".opencode/bin",
                            ".volta/bin",
                            ".claude/local",
                            ".local/share/mise/shims",
                            ".nix-profile/bin",
                        ]
                    } else {
                        &[
                            ".local/bin",
                            ".cargo/bin",
                            ".bun/bin",
                            ".npm-global/bin",
                            ".opencode/bin",
                            ".volta/bin",
                            ".local/share/mise/shims",
                            ".asdf/shims",
                        ]
                    };
                    defaults.extend(dirs.iter().map(|dir| base.join(dir)));
                    if cfg!(windows) && policy == Policy::SheprdAcp {
                        defaults.push(base.join("AppData").join("Local").join("agy").join("bin"));
                    }
                }
                if cfg!(unix) {
                    defaults.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
                    if policy == Policy::Moonframe {
                        defaults
                            .extend(["/run/current-system/sw/bin", "/usr/bin"].map(PathBuf::from));
                    }
                }
                for entry in defaults {
                    if policy != Policy::Moltis || !expected.contains(&entry) {
                        expected.push(entry);
                    }
                }
                let search = vars.search(policy);
                assert_eq!(search.directories(), expected, "{policy:?} {vars:?}");
                if expected.is_empty() {
                    assert!(matches!(search.join(), Err(Error::EmptySearchPath)));
                    continue;
                }
                assert_eq!(search.join().unwrap(), env::join_paths(expected).unwrap());
            }
        }
    }
}

#[test]
fn updater_alone_merges_login_first_and_removes_all_duplicates_and_empty_entries() {
    let login = env::join_paths(["/login", "/both", "", "/login"]).unwrap();
    let vars = Environment {
        path: Some(
            env::join_paths(["/process", "/both", "/h/.local/bin", "", "/process"]).unwrap(),
        ),
        home: Some("/h".into()),
        ..Environment::default()
    };
    let search = vars.sheprd_update(Some(&login));
    let dirs = search.directories();
    assert_eq!(
        dirs[..5],
        [
            "/login",
            "/both",
            "/process",
            "/h/.local/bin",
            "/h/.cargo/bin"
        ]
        .map(PathBuf::from)
    );
    assert!(
        dirs.iter()
            .enumerate()
            .all(|(i, dir)| !dir.as_os_str().is_empty() && !dirs[..i].contains(dir))
    );
}

#[cfg(unix)]
#[test]
fn non_unicode_paths_round_trip_and_a_separator_in_home_is_reported() {
    use std::os::unix::ffi::OsStringExt;
    let mut vars = Environment::from_env(|_| Some(OsString::from_vec(vec![b'/', 0xff])));
    let search = vars.search(Policy::Moonframe);
    assert_eq!(
        env::split_paths(&search.join().unwrap()).collect::<Vec<_>>(),
        search.directories()
    );
    vars.home = Some("/cannot:encode".into());
    assert!(matches!(
        vars.search(Policy::Moltis).join(),
        Err(Error::Join(_))
    ));
}
