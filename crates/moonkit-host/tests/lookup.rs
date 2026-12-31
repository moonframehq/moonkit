#![allow(clippy::unwrap_used)] // Filesystem fixtures outside #[test] functions.

use std::{env, fs, path::PathBuf};

use moonkit_host::{Environment, Policy, is_executable};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("moonkit-host-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn install(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o100)).unwrap();
        }
        path
    }

    fn vars(&self, dirs: &[&str]) -> Environment {
        Environment {
            home: Some(self.0.clone()),
            path: Some(env::join_paths(dirs.iter().map(|p| self.0.join(p))).unwrap()),
            local_app_data: Some(self.0.join("Local")),
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn name_lookup_rejects_paths_and_directories() {
    let root = Tree::new("names");
    let file = root.install("folder/tool");
    assert!(is_executable(&file));
    assert!(!is_executable(&root.0));
    let search = root.vars(&[""]).exact(Policy::Moltis);
    for name in [
        "",
        ".",
        "..",
        "folder",
        "folder/tool",
        r"folder\tool",
        file.to_str().unwrap(),
    ] {
        assert_eq!(search.find(name), None);
    }
    assert_eq!(search.resolve(file.to_str().unwrap()), Some(file.clone()));
}

#[cfg(unix)]
#[test]
fn skips_non_executables_and_broken_links_and_keeps_first_working_spelling() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = Tree::new("links");
    let plain = root.install("first/tool");
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o644)).unwrap();
    symlink("absent", root.0.join("first/other")).unwrap();
    let tool = root.install("second/tool");
    let link = root.0.join("second/other");
    symlink(&tool, &link).unwrap();
    root.install(".local/bin/tool");
    let vars = root.vars(&["first", "second"]);
    for policy in [
        Policy::Moonframe,
        Policy::SheprdClient,
        Policy::SheprdAcp,
        Policy::Moltis,
    ] {
        let search = vars.search(policy);
        assert_eq!(search.find("tool"), Some(tool.clone()));
        assert_eq!(search.find("other"), Some(link.clone()));
        assert_eq!(search.resolve(plain.to_str().unwrap()), None);
    }
}

#[cfg(unix)]
#[test]
fn moonframe_expands_home_and_checks_candidates_before_directories() {
    let root = Tree::new("places");
    let other = root.install("first/other");
    let tool = root.install("second/tool");
    let vars = root.vars(&["first", "second"]);
    let search = vars.exact(Policy::Moonframe);
    assert_eq!(
        search.first(["missing", "tool", "other"]),
        Some(tool.clone())
    );
    assert_eq!(
        search.first(["./tool", "~/first/other"]),
        Some(other.clone())
    );
    assert_eq!(search.resolve(other.to_str().unwrap()), Some(other.clone()));
    assert_eq!(search.resolve("./tool"), None);
    assert_eq!(
        Environment::default()
            .exact(Policy::Moonframe)
            .resolve("~/first/other"),
        None
    );
    assert_eq!(
        vars.exact(Policy::SheprdAcp)
            .resolve(tool.to_str().unwrap()),
        None
    );
}

#[cfg(unix)]
#[test]
fn bare_service_path_finds_only_the_requested_shims() {
    let root = Tree::new("shims");
    let asdf = root.install(".asdf/shims/moonkit-test-tool");
    let nix = root.install(".nix-profile/bin/moonkit-test-tool");
    let mise = root.install(".local/share/mise/shims/moonkit-test-mise");
    let vars = root.vars(&["missing"]);
    assert_eq!(
        vars.search(Policy::Moonframe).find("moonkit-test-tool"),
        Some(nix)
    );
    for policy in [Policy::SheprdClient, Policy::SheprdAcp, Policy::Moltis] {
        let search = vars.search(policy);
        assert_eq!(search.find("moonkit-test-tool"), Some(asdf.clone()));
        assert_eq!(search.find("moonkit-test-mise"), Some(mise.clone()));
    }
}

#[cfg(unix)]
#[test]
fn standalone_preference_is_scoped_to_supplied_directories_and_program() {
    let root = Tree::new("standalone");
    let ide = root.install("ide/agy");
    let other = root.install("other/.local/bin/agy");
    let local = root.install(".local/bin/agy");
    let muse = root.install("ide/muse");
    root.install(".local/bin/muse");
    let vars = root.vars(&["ide", "other/.local/bin", ".local/bin"]);
    for policy in [Policy::SheprdAcp, Policy::SheprdClient] {
        assert_eq!(vars.exact(policy).find("agy"), Some(ide.clone()));
        assert_eq!(vars.exact(policy).resolve("agy"), Some(local.clone()));
        assert_eq!(
            root.vars(&["ide"]).exact(policy).resolve("agy"),
            Some(ide.clone())
        );
    }
    assert_eq!(
        vars.exact(Policy::Moonframe).resolve("agy"),
        Some(ide.clone())
    );
    let service = vars.exact(Policy::Moltis);
    assert_eq!(service.find("agy"), Some(other));
    assert_eq!(service.find("muse"), Some(muse));
    assert_eq!(
        root.vars(&["ide"]).exact(Policy::Moltis).resolve("agy"),
        Some(ide)
    );
}

#[cfg(windows)]
#[test]
fn windows_installer_folders_and_suffixes_are_caller_specific() {
    let root = Tree::new("windows");
    let vars = root.vars(&["bin"]);
    root.install("bin/agy.cmd");
    let agy = root.install("Local/agy/bin/agy.exe");
    let muse = root.install("Local/Programs/muse/muse.cmd");
    let omp = root.install("Local/omp/omp.exe");
    let sheprd = root.install("Local/Programs/Herdr UI/sheprd.exe");
    let acp = vars.search(Policy::SheprdAcp);
    assert_eq!(acp.resolve("agy"), Some(agy));
    assert_eq!(acp.find("muse"), Some(muse));
    assert_eq!(acp.find("omp"), Some(omp));
    assert_eq!(vars.search(Policy::SheprdClient).find("muse"), None);
    assert_eq!(
        vars.search(Policy::Moonframe).resolve("sheprd"),
        Some(sheprd)
    );
    let bare = root.install("bin/tool");
    assert_eq!(acp.find("tool"), None);
    for policy in [Policy::SheprdClient, Policy::Moltis] {
        assert_eq!(vars.search(policy).find("tool"), Some(bare.clone()));
    }
    let shim = root.install("bin/tool.cmd");
    assert_eq!(acp.find("tool.js"), Some(shim.clone()));
    assert_eq!(vars.search(Policy::Moltis).find("tool.js"), None);
    assert_eq!(vars.search(Policy::SheprdClient).find("tool"), Some(shim));
    let native = root.install("bin/tool.exe");
    assert_eq!(acp.find("tool"), Some(native));
}
