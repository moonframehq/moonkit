#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::HashSet;

use moonkit_agents::{
    Adapter, Agent, Arch, Binary, Catalog, Layout, Libc, Package, Recipe, Target,
};

#[test]
fn every_pinned_artifact_matches_the_unix_recipes() {
    let mut seen = HashSet::new();
    for row in include_str!("pins.txt").lines() {
        let [program, os, arch, sha, url]: [&str; 5] = row
            .split_whitespace()
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let binary = match program {
            "agy" => Binary::Antigravity,
            "claude" => Binary::Claude,
            "codex" => Binary::Codex,
            "npm" => Binary::Node,
            "opencode" => Binary::Opencode,
            "uv" => Binary::Uv,
            _ => panic!("unexpected program {program}"),
        };
        assert_eq!(binary.program(), program);
        assert!(seen.insert((program, os, arch)));
        let target = Target::from_uname(os, arch, Libc::Glibc).unwrap();
        let file = binary.download(target).unwrap();
        assert_eq!(file.url, url);
        assert!(url.contains(file.version));
        assert_eq!(file.sha256, sha);
        assert_eq!(sha.len(), 64);
        assert!(sha.bytes().all(|b| b.is_ascii_hexdigit()));
        let layout = match program {
            "agy" => Layout::TarMember("antigravity".into()),
            "claude" => Layout::Executable,
            "codex" => Layout::TarMember(
                url.rsplit('/')
                    .next()
                    .unwrap()
                    .strip_suffix(".tar.gz")
                    .unwrap()
                    .into(),
            ),
            "npm" => Layout::TarPrefix,
            "opencode" if os == "Linux" => Layout::TarMember("opencode".into()),
            "opencode" => Layout::ZipMember("opencode"),
            "uv" => Layout::TarBin,
            _ => panic!("unexpected program {program}"),
        };
        assert_eq!(file.layout, layout);
        let musl = Target::from_uname(os, arch, Libc::Musl).unwrap();
        if os == "Linux" && program == "agy" {
            assert_eq!(binary.download(musl), None);
        } else {
            assert_eq!(binary.download(musl), Some(file));
        }
    }
    assert_eq!(seen.len(), 22);
}

#[test]
fn uname_aliases_are_exact_and_unknown_targets_never_guess() {
    for (arch, names) in [
        (Arch::X64, ["amd64", "x86_64"]),
        (Arch::Arm64, ["arm64", "aarch64"]),
    ] {
        for name in names {
            assert_eq!(
                Target::from_uname("Linux", name, Libc::Glibc),
                Some(Target::Linux(arch, Libc::Glibc))
            );
            assert_eq!(
                Target::from_uname("Darwin", name, Libc::Musl),
                Some(Target::Darwin(arch))
            );
        }
        assert_eq!(Binary::Node.download(Target::Darwin(arch)), None);
    }
    for (os, arch) in [
        ("Linux", "x64"),
        ("Darwin", "i386"),
        ("FreeBSD", "amd64"),
        ("linux", "arm64"),
    ] {
        assert_eq!(Target::from_uname(os, arch, Libc::Glibc), None);
    }
}

fn package(pin: Package) -> String {
    format!("{}@{}", pin.name, pin.version)
}

fn describe(recipe: Recipe) -> String {
    match recipe {
        Recipe::Npm { npm, packages } => format!(
            "{npm:?} {}",
            packages
                .iter()
                .copied()
                .map(package)
                .collect::<Vec<_>>()
                .join(" ")
        ),
        Recipe::Native { binary, adapter } => {
            let suffix = match adapter {
                Some(Adapter::Required(p)) => format!(" require {}", package(p)),
                Some(Adapter::BestEffort(p)) => format!(" optional {}", package(p)),
                None => String::new(),
            };
            format!("{}{suffix}", binary.program())
        },
        Recipe::UvTool { python, package } => {
            format!("uv {python} {}=={}", package.name, package.version)
        },
        _ => panic!("new recipe needs parity coverage"),
    }
}

#[test]
fn offers_prerequisites_and_package_groups_match_each_consumer() {
    use Agent::{Antigravity, Claude, Codex, Copilot, Gemini, Kimi, Opencode, Pi};
    assert_eq!(moonkit_agents::Npm::INSTALL_ARGS, [
        "install",
        "--ignore-scripts",
        "-g"
    ]);
    let sheprd = Catalog::Sheprd;
    let moltis = Catalog::Moltis;
    let unix = |catalog: Catalog| {
        catalog
            .entries()
            .filter_map(|e| Some((e.agent(), describe(e.unix_recipe()?))))
            .collect::<Vec<_>>()
    };
    let windows = |catalog: Catalog| {
        catalog
            .entries()
            .filter_map(|e| Some((e.agent(), describe(e.windows_recipe()?))))
            .collect::<Vec<_>>()
    };
    assert_eq!(unix(sheprd), [
        (Antigravity, "agy".into()),
        (
            Claude,
            "claude optional @agentclientprotocol/claude-agent-acp@0.115.0".into()
        ),
        (
            Codex,
            "codex optional @agentclientprotocol/codex-acp@2.13.0".into()
        ),
        (Copilot, "BootstrapLocal @github/copilot@1.0.121".into()),
        (Gemini, "BootstrapLocal @google/gemini-cli@0.72.0".into()),
        (Kimi, "uv 3.12 kimi-cli==1.52.0".into()),
        (Opencode, "opencode".into()),
        (
            Pi,
            "BootstrapLocal @mariozechner/pi-coding-agent@0.73.1 pi-acp@0.0.35".into()
        ),
    ]);
    assert_eq!(unix(moltis), [
        (
            Codex,
            "Local @openai/codex@0.174.0 @agentclientprotocol/codex-acp@2.13.0".into()
        ),
        (
            Claude,
            "claude require @agentclientprotocol/claude-agent-acp@0.115.0".into()
        ),
        (Copilot, "Local @github/copilot@1.0.121".into()),
        (Gemini, "Local @google/gemini-cli@0.72.0".into()),
        (Kimi, "uv 3.12 kimi-cli==1.52.0".into()),
        (Opencode, "opencode".into()),
        (
            Pi,
            "Local @mariozechner/pi-coding-agent@0.73.1 pi-acp@0.0.35".into()
        ),
    ]);
    assert_eq!(windows(sheprd), [
        (
            Codex,
            "System @openai/codex@0.174.0 @agentclientprotocol/codex-acp@2.13.0".into()
        ),
        (Copilot, "System @github/copilot@1.0.121".into()),
        (Gemini, "System @google/gemini-cli@0.72.0".into()),
        (Opencode, "System opencode-ai@1.19.6".into()),
        (
            Pi,
            "System @mariozechner/pi-coding-agent@0.73.1 pi-acp@0.0.35".into()
        ),
    ]);
    assert!(windows(moltis).is_empty());
}
