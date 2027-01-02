use super::*;

fn workspace(dir: &Dir, name: &str, args: &Value) -> io::Result<Value> {
    dispatch(dir, name, args, || Ok(()))
}

#[test]
fn workspace_edit_requires_a_unique_match_and_cannot_overwrite_on_create() -> io::Result<()> {
    let (_temp, dir) = fixture()?;
    let create = json!({"path":"note","content":"one one"});
    workspace(&dir, "write_file", &create)?;
    assert!(workspace(&dir, "write_file", &create).is_err());
    assert!(
        workspace(
            &dir,
            "edit_file",
            &json!({"path":"note","old":"one","new":"two"})
        )
        .is_err()
    );
    workspace(
        &dir,
        "edit_file",
        &json!({"path":"note","old":"one one","new":"two"}),
    )?;
    assert_eq!(
        workspace(&dir, "read_file", &json!({"path":"note"}))?,
        "two"
    );
    assert_eq!(
        workspace(&dir, "list_files", &json!({"path":"."}))?,
        json!(["note"])
    );
    assert!(
        workspace(&dir, "search", &json!({"path":".","query":"two"}))?
            .as_str()
            .is_some_and(|text| text.contains("note:1:two"))
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn workspace_rejects_parent_paths_and_symlink_escape() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace_dir = temp.path().join("workspace");
    std::fs::create_dir(&workspace_dir)?;
    let outside = temp.path().join("outside");
    std::fs::write(&outside, "outside")?;
    std::os::unix::fs::symlink(temp.path(), workspace_dir.join("escape"))?;
    let dir = files::open_root(&workspace_dir)?;
    for path in ["../outside", "escape/outside"] {
        assert!(workspace(&dir, "read_file", &json!({"path":path})).is_err());
        assert!(
            workspace(
                &dir,
                "edit_file",
                &json!({"path":path,"old":"outside","new":"changed"})
            )
            .is_err()
        );
    }
    assert!(
        workspace(
            &dir,
            "write_file",
            &json!({"path":"escape/new","content":"write"})
        )
        .is_err()
    );
    assert_eq!(std::fs::read_to_string(outside)?, "outside");
    assert!(!temp.path().join("new").exists());
    Ok(())
}

fn fixture() -> io::Result<(tempfile::TempDir, Dir)> {
    let temp = tempfile::tempdir()?;
    let dir = files::open_root(temp.path())?;
    Ok((temp, dir))
}

#[test]
fn tool_kinds_and_review_use_the_advertised_operation() -> io::Result<()> {
    let schemas = schemas();
    for (name, kind) in [
        ("glob", ToolKind::Search),
        ("grep", ToolKind::Search),
        ("multi_edit", ToolKind::Edit),
        ("run_command", ToolKind::Execute),
    ] {
        assert_eq!(describe(name, &json!({})).1, kind);
        let schema = schemas
            .iter()
            .find(|s| s["function"]["name"] == name)
            .ok_or_else(invalid)?;
        assert_eq!(
            schema["function"]["parameters"]["additionalProperties"],
            false
        );
        if name == "run_command" {
            assert_eq!(schema["function"]["description"], shell::description());
            let title = describe(name, &json!({"command":"pwd"})).0;
            assert!(title.contains(shell::description()) && title.contains("pwd"));
        }
    }
    let args = json!({"path":"a.txt","edits":[
        {"old":"before\r\n","new":"after\n","replace_all":true},
        {"old":"after","new":""}
    ]});
    let Some(wire::ToolCallContent::Diff(review)) = diff("multi_edit", &args) else {
        panic!("missing MultiEdit review");
    };
    assert_eq!(review.path, Path::new("a.txt"));
    assert_eq!(
        review.old_text.as_deref(),
        Some("1. all matches: \"before\\r\\n\"\n2. one match: \"after\"")
    );
    assert_eq!(
        review.new_text,
        "1. all matches: \"after\\n\"\n2. one match: \"\""
    );
    Ok(())
}

#[test]
fn multi_edit_is_sequential_and_preserves_exact_newlines() -> io::Result<()> {
    let (_temp, dir) = fixture()?;
    dir.write("note", "red red\r\nblue")?;
    let args = json!({"file_path":"note","edits":[
        {"old_string":"red","new_string":"gold","replace_all":true},
        {"old":"gold gold","new":"yellow","replace_all":null}
    ]});
    let result = workspace(&dir, "multi_edit", &args)?;
    assert_eq!(result["replacements_per_edit"], json!([2, 1]));
    assert_eq!(result["edits_applied"], 2);
    assert_eq!(dir.read_to_string("note")?, "yellow\r\nblue");
    Ok(())
}

#[test]
fn late_failure_oversize_or_ambiguous_arguments_leave_no_partial_files() -> io::Result<()> {
    let (_temp, dir) = fixture()?;
    let original = "a".repeat(2048);
    dir.write("note", &original)?;
    for second in [
        json!({"old":"missing","new":"no"}),
        json!({"old":"b","new":"ambiguous"}),
        json!({"old":"","new":"no","replace_all":true}),
        json!({"old":"b","new":"x".repeat(1024),"replace_all":true}),
        json!({"old":"b","new":"\u{0}","replace_all":true}),
        json!({"old":"b","old_string":"b","new":"no","replace_all":true}),
        json!({"old":"b","new":"no","replace_all":"true"}),
    ] {
        let args = json!({"path":"note","edits":[{"old":"a","new":"b","replace_all":true},second]});
        assert!(workspace(&dir, "multi_edit", &args).is_err());
        assert_eq!(dir.read_to_string("note")?, original);
        assert_eq!(dir.entries()?.count(), 1);
    }
    for args in [
        json!({"path":"note","edits":[]}),
        json!({"path":"note","file_path":"other","edits":[{"old":"a","new":"b","replace_all":true}]}),
        json!({"path":"note","edits":vec![json!({"old":"a","new":"b"});edit::MAX_EDITS+1]}),
    ] {
        assert!(workspace(&dir, "multi_edit", &args).is_err());
        assert!(diff("multi_edit", &args).is_none());
    }
    assert!(
        workspace(
            &dir,
            "write_file",
            &json!({"path":"note","content":"replacement"})
        )
        .is_err()
    );
    assert_eq!(dir.read_to_string("note")?, original);
    assert_eq!(dir.entries()?.count(), 1);
    Ok(())
}

#[test]
fn ranges_are_one_based_bounded_and_utf8_safe() -> io::Result<()> {
    let (_temp, dir) = fixture()?;
    dir.write(
        "note",
        format!("first\r\nβeta\r\n{}\nend", "文".repeat(LIMIT)),
    )?;
    let read = |args| workspace(&dir, "read_file", &args);
    assert!(read(json!({"path":"note"})).is_err());
    let middle = read(json!({"path":"note","offset":2,"limit":1}))?;
    assert_eq!(middle["content"], "βeta\r\n");
    assert_eq!(middle["lines_read"], 1);
    assert_eq!(middle["truncated"], true);
    let clipped = read(json!({"path":"note","offset":3}))?;
    assert_eq!(clipped["line_clipped"], true);
    assert_eq!(clipped["truncated"], true);
    assert!(
        clipped["content"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= LIMIT)
    );
    let last = read(json!({"path":"note","offset":4}))?;
    assert_eq!(last["content"], "end");
    assert_eq!(last["truncated"], false);
    assert_eq!(read(json!({"path":"note","offset":5}))?["content"], "");
    for bad in [json!(0), json!(-1), json!("1"), json!(1.5), json!(u64::MAX)] {
        assert!(read(json!({"path":"note","offset":bad})).is_err());
        assert!(read(json!({"path":"note","limit":bad})).is_err());
    }
    dir.create("large")?.set_len(files::MAX_FILE as u64 + 1)?;
    assert!(read(json!({"path":"large","limit":1})).is_err());
    Ok(())
}

#[test]
fn binary_content_is_never_returned_or_edited() -> io::Result<()> {
    let (_temp, dir) = fixture()?;
    for bytes in [b"match\n\0".as_slice(), b"match\n\xff"] {
        dir.write("file", bytes)?;
        assert!(workspace(&dir, "read_file", &json!({"path":"file","limit":1})).is_err());
        assert!(
            workspace(
                &dir,
                "edit_file",
                &json!({"path":"file","old":"match","new":"changed"})
            )
            .is_err()
        );
        assert_eq!(dir.read("file")?, bytes);
        assert_eq!(
            workspace(&dir, "grep", &json!({"pattern":"match"}))?["files"],
            json!([])
        );
        assert_eq!(
            workspace(&dir, "search", &json!({"path":".","query":"match"}))?,
            ""
        );
    }
    Ok(())
}

#[test]
fn searches_inherit_workspace_ignore_rules_and_page_results() -> io::Result<()> {
    let (_temp, dir) = fixture()?;
    dir.create_dir("src")?;
    dir.write(".gitignore", "src/hidden.rs\n*.tmp\n")?;
    dir.write("src/.ignore", "private*\n!private_ok.rs\n")?;
    for name in [
        "one.rs",
        "private_ok.rs",
        "hidden.rs",
        "private.rs",
        "secret.tmp",
        "two.txt",
    ] {
        dir.write(format!("src/{name}"), "before\nFn blue blue\nafter\n")?;
    }
    let result = workspace(&dir, "glob", &json!({"path":"src","pattern":"**/*.rs"}))?;
    let mut paths: Vec<_> = result["paths"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    paths.sort_unstable();
    let first = Path::new("src").join("one.rs");
    let second = Path::new("src").join("private_ok.rs");
    assert_eq!(json!(paths), json!([first, second]));
    let result = workspace(
        &dir,
        "grep",
        &json!({"pattern":"^fn\\s+blue","path":".","type":"rust","-i":true}),
    )?;
    assert_eq!(result["files"], json!(paths));
    let result = workspace(
        &dir,
        "grep",
        &json!({"pattern":"blue","glob":"**/*.rs","output_mode":"count","head_limit":1}),
    )?;
    assert_eq!(result["counts"], json!([{"path":first,"count":2}]));
    assert_eq!(result["truncated"], true);
    let result = workspace(
        &dir,
        "grep",
        &json!({"pattern":"blue","glob":"**/*.rs","output_mode":"content","offset":1,"-n":true,"context":1}),
    )?;
    assert_eq!(
        result["matches"],
        json!([{"path":second,"line":2,"match":"Fn blue blue","block":["1:before","2:Fn blue blue","3:after"]}])
    );
    assert_eq!(result["truncated"], false);
    let multiline = workspace(
        &dir,
        "grep",
        &json!({"pattern":"before.Fn","multiline":true,"path":"src/one.rs"}),
    )?;
    assert_eq!(multiline["files"], json!([first]));
    Ok(())
}

#[test]
fn malformed_filters_fail_and_long_results_signal_truncation() -> io::Result<()> {
    let (_temp, dir) = fixture()?;
    for args in [
        json!({"pattern":"["}),
        json!({"pattern":"a","output_mode":"all"}),
        json!({"pattern":"a","-i":"true"}),
        json!({"pattern":"a","offset":-1}),
        json!({"pattern":"a","context":1000}),
        json!({"pattern":"a","head_limit":0}),
    ] {
        assert!(workspace(&dir, "grep", &args).is_err());
    }
    assert!(workspace(&dir, "glob", &json!({"pattern":"["})).is_err());
    dir.write("long", "word.文\n".repeat(LIMIT))?;
    let literal = workspace(&dir, "search", &json!({"path":".","query":"word."}))?;
    assert!(
        literal
            .as_str()
            .is_some_and(|text| text.ends_with("[search limit reached]") && text.len() <= LIMIT)
    );
    let matches = workspace(
        &dir,
        "grep",
        &json!({"pattern":"word","output_mode":"content"}),
    )?;
    assert_eq!(matches["truncated"], true);
    assert!(matches.to_string().len() <= LIMIT);
    Ok(())
}

#[test]
fn all_path_tools_reject_parent_absolute_and_protected_names() -> io::Result<()> {
    let (tmp, dir) = fixture()?;
    dir.create_dir(".git")?;
    dir.write(".git/config", "protected")?;
    dir.write(".env", "protected")?;
    for path in ["../a", "/etc", "sub/../../a", ".git/config", ".env", "a\nb"] {
        for name in [
            "read_file",
            "list_files",
            "write_file",
            "edit_file",
            "multi_edit",
            "glob",
            "grep",
            "search",
        ] {
            let args = json!({"path":path,"pattern":"protected","query":"protected","content":"new",
                "old":"protected","new":"new","edits":[{"old":"protected","new":"new"}]});
            assert!(
                workspace(&dir, name, &args).is_err(),
                "{name} accepted {path:?}"
            );
        }
    }
    assert_eq!(
        workspace(&dir, "grep", &json!({"pattern":"protected"}))?["files"],
        json!([])
    );
    assert_eq!(dir.read_to_string(".git/config")?, "protected");
    assert_eq!(dir.read_to_string(".env")?, "protected");
    assert!(!tmp.path().join("a\nb").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn internal_links_special_files_and_unsafe_rules_are_never_followed() -> io::Result<()> {
    use std::os::unix::{fs::symlink, net::UnixListener};
    let (tmp, dir) = fixture()?;
    dir.create_dir("inner")?;
    dir.write("inner/file", "real")?;
    symlink("inner", tmp.path().join("alias"))?;
    symlink("inner/file", tmp.path().join("link"))?;
    dir.write("hard", "hard link")?;
    dir.hard_link("hard", &dir, "alias2")?;
    let _socket = UnixListener::bind(tmp.path().join("socket"))?;
    for path in ["alias/file", "link", "alias2", "socket"] {
        for name in ["read_file", "edit_file", "write_file", "multi_edit", "grep"] {
            let args = json!({"path":path,"old":"real","new":"changed","content":"changed","pattern":"real","edits":[{"old":"real","new":"changed"}]});
            assert!(
                workspace(&dir, name, &args).is_err(),
                "{name} accepted {path}"
            );
        }
    }
    assert!(
        workspace(
            &dir,
            "write_file",
            &json!({"path":"alias/new","content":"changed"})
        )
        .is_err()
    );
    assert!(!tmp.path().join("inner/new").exists());
    assert_eq!(dir.read_to_string("inner/file")?, "real");
    assert_eq!(
        workspace(&dir, "glob", &json!({"pattern":"**/*"}))?["paths"],
        json!(["inner/file"])
    );
    symlink("inner/file", tmp.path().join(".gitignore"))?;
    assert!(workspace(&dir, "glob", &json!({"pattern":"*"})).is_err());
    assert!(workspace(&dir, "grep", &json!({"pattern":"real"})).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn edits_require_write_access_and_preserve_executable_bits() -> io::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let (tmp, dir) = fixture()?;
    dir.write("script", "run")?;
    let path = tmp.path().join("script");
    let args = json!({"path":"script","edits":[{"old":"run","new":"stop"}]});
    for mode in [0o000, 0o444, 0o4755] {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        assert_eq!(
            workspace(&dir, "multi_edit", &args).map_err(|error| error.kind()),
            Err(io::ErrorKind::PermissionDenied)
        );
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o750))?;
    let lock = fs::File::open(&path)?;
    lock.try_lock()?;
    assert!(workspace(&dir, "multi_edit", &args).is_err());
    drop(lock);
    assert_eq!(dir.read_to_string("script")?, "run");
    workspace(&dir, "multi_edit", &args)?;
    assert_eq!(dir.read_to_string("script")?, "stop");
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o750);
    Ok(())
}

#[test]
fn cancellation_at_publication_discards_the_staged_result() -> io::Result<()> {
    let (_tmp, dir) = fixture()?;
    dir.write("original", "one")?;
    for (tool, args) in [
        ("write_file", json!({"path":"created","content":"new"})),
        (
            "multi_edit",
            json!({"path":"original","edits":[{"old":"one","new":"two"}]}),
        ),
    ] {
        let result = dispatch(&dir, tool, &args, || Err(io::ErrorKind::Interrupted.into()));
        assert_eq!(
            result.map_err(|error| error.kind()),
            Err(io::ErrorKind::Interrupted)
        );
        assert_eq!(dir.read_to_string("original")?, "one");
        assert_eq!(dir.entries()?.count(), 1);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn unsyncable_parent_keeps_published_changes_uncertain() -> io::Result<()> {
    use rustix::fs::{Mode, OFlags, open};

    let (tmp, dir) = fixture()?;
    // O_PATH permits relative link/rename but rejects fsync. This exercises
    // the real publication path without injecting errors into other tests.
    let parent = Dir::from(open(
        tmp.path(),
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    for (tool, args, expected) in [
        ("write_file", json!({"path":"file","content":"a"}), "a"),
        ("edit_file", json!({"path":"file","old":"a","new":"b"}), "b"),
        (
            "multi_edit",
            json!({"path":"file","edits":[{"old":"b","new":"c"}]}),
            "c",
        ),
    ] {
        let result = workspace(&parent, tool, &args);
        assert_eq!(dir.read_to_string("file")?, expected);
        assert_eq!(dir.entries()?.count(), 1);
        assert!(
            matches!(result, Err(e) if e.get_ref().is_some_and(|cause| cause.is::<Uncertain>()))
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn canonical_workspace_replaced_with_a_symlink_is_rejected() -> io::Result<()> {
    let (tmp, dir) = fixture()?;
    dir.create_dir("actual")?;
    std::os::unix::fs::symlink("actual", tmp.path().join("alias"))?;
    assert!(files::open_root(&tmp.path().join("alias")).is_err());
    files::open_root(&tmp.path().join("actual"))?;
    Ok(())
}

#[test]
fn long_grep_lines_retain_the_hit_and_mark_the_clipped_row() -> io::Result<()> {
    let (_tmp, dir) = fixture()?;
    dir.create_dir("src")?;
    dir.write(
        "src/long.rs",
        format!("{}needle{}", "文".repeat(LIMIT), "β".repeat(LIMIT)),
    )?;
    let args = json!({"path":"./src","glob":"long.rs","pattern":"needle","output_mode":"content"});
    let result = workspace(&dir, "grep", &args)?;
    assert_eq!(result["truncated"], true);
    assert_eq!(result["matches"][0]["truncated"], true);
    assert!(
        result["matches"][0]["match"]
            .as_str()
            .is_some_and(|excerpt| excerpt.contains("needle"))
    );
    assert!(result.to_string().len() <= LIMIT);
    Ok(())
}

#[test]
fn directory_syntax_cannot_write_a_file_with_a_similar_name() -> io::Result<()> {
    let (_tmp, dir) = fixture()?;
    for path in ["target/", "target/."] {
        assert!(workspace(&dir, "write_file", &json!({"path":path,"content":"no"})).is_err());
    }
    assert_eq!(dir.entries()?.count(), 0);
    Ok(())
}

#[test]
fn a_second_editor_cannot_publish_between_comparison_and_rename() -> io::Result<()> {
    let (_temp, dir) = fixture()?;
    dir.write("note", "original")?;
    let edit = |new: &str| json!({"path":"note","old":"original","new":new});
    dispatch(&dir, "edit_file", &edit("first"), || {
        assert!(workspace(&dir, "edit_file", &edit("second")).is_err());
        Ok(())
    })?;
    assert_eq!(dir.read_to_string("note")?, "first");
    Ok(())
}
