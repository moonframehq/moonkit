#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::HashSet;

use moonkit_agents::{Agent, Catalog, Command, Entry, Input, Method, Programs};

fn command(program: &'static str, args: &'static [&'static str]) -> Command {
    Command { program, args }
}

#[test]
fn sheprd_picker_matches_protocol_order_labels_and_candidates() {
    let rows = Catalog::Sheprd
        .entries()
        .map(|e| {
            (
                e.agent().name(),
                e.display_name(),
                e.candidates().collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(rows, [
        ("antigravity", "Antigravity", vec![command("agy", &["acp"])]),
        ("claude", "Claude", vec![
            command("claude-agent-acp", &[]),
            command("npx", &[
                "-y",
                "@agentclientprotocol/claude-agent-acp@0.115.0"
            ])
        ]),
        ("codex", "Codex", vec![
            command("codex-acp", &[]),
            command("npx", &["-y", "@agentclientprotocol/codex-acp@2.13.0"])
        ]),
        ("copilot", "Copilot", vec![command("copilot", &["--acp"])]),
        ("gemini", "Gemini", vec![command("gemini", &["--acp"])]),
        ("kimi", "Kimi Code", vec![command("kimi", &["acp"])]),
        ("muse", "Muse Code", vec![command("muse", &["acp"])]),
        ("omp", "OMP", vec![command("omp", &["acp"])]),
        ("opencode", "OpenCode", vec![command("opencode", &["acp"])]),
        ("pi", "Pi", vec![
            command("pi-acp", &[]),
            command("npx", &["-y", "pi-acp@0.0.35"])
        ]),
    ]);
    for entry in Catalog::Sheprd.entries() {
        let Programs::Any(names) = entry.programs() else {
            panic!()
        };
        let direct = entry.candidates().next().unwrap();
        assert!(names.contains(&direct.program));
        assert!(!names.contains(&"npx"));
        assert_eq!(&names[1..], entry.native_programs());
        assert_eq!(entry.version_program(), Some(entry.agent().program()));
    }
    assert_eq!(
        Catalog::Sheprd.entry(Agent::Pi).unwrap().native_programs(),
        ["pi", "pi-bolt", "pig"]
    );
}

#[test]
fn moltis_management_order_matches_gateway_defaults_and_named_transports() {
    let mut kinds = HashSet::new();
    let rows = Catalog::Moltis
        .entries()
        .map(|e| {
            let a = e.agent();
            for &kind in a.moltis_kinds() {
                assert!(kinds.insert(kind));
                assert_eq!(Agent::for_moltis_kind(kind), Some(a));
            }
            let Programs::All(names) = e.programs() else {
                panic!()
            };
            assert_eq!(
                names.first().copied(),
                e.candidates().next().map(|c| c.program)
            );
            assert_eq!(names.last().copied(), Some(a.program()));
            assert_eq!(e.native_programs().is_empty(), a.moltis_kinds().len() == 1);
            assert_eq!(e.version_program(), e.unix_recipe().map(|_| a.program()));
            (
                a.name(),
                e.display_name(),
                e.candidates().collect::<Vec<_>>(),
                a.moltis_kinds().to_vec(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(rows, [
        ("codex", "Codex", vec![command("codex-acp", &[])], vec![
            "acp-codex",
            "codex"
        ]),
        (
            "claude",
            "Claude",
            vec![command("claude-agent-acp", &[])],
            vec!["acp-claude", "claude-code"]
        ),
        (
            "antigravity",
            "Antigravity",
            vec![command("agy", &["acp"])],
            vec!["acp-antigravity"]
        ),
        (
            "copilot",
            "GitHub Copilot",
            vec![command("copilot", &["--acp"])],
            vec!["acp-copilot"]
        ),
        (
            "gemini",
            "Gemini",
            vec![command("gemini", &["--experimental-acp"])],
            vec!["acp-gemini"]
        ),
        ("kimi", "Kimi", vec![command("kimi", &["acp"])], vec![
            "acp-kimi"
        ]),
        ("muse", "Muse Code", vec![command("muse", &["acp"])], vec![
            "acp-muse"
        ]),
        ("omp", "OMP", vec![command("omp", &["acp"])], vec![
            "acp-omp"
        ]),
        (
            "opencode",
            "OpenCode",
            vec![command("opencode", &["acp"])],
            vec!["acp-opencode", "opencode"]
        ),
        ("pi", "Pi", vec![command("pi-acp", &[])], vec![
            "acp-pi", "pi-agent"
        ]),
        (
            "augment",
            "Augment",
            vec![command("auggie", &["--acp"])],
            vec!["acp-augment"]
        ),
        ("kiro", "Kiro", vec![command("kiro-cli", &["acp"])], vec![
            "acp-kiro"
        ]),
        (
            "openclaw",
            "OpenClaw",
            vec![command("openclaw", &["acp"])],
            vec!["acp-openclaw"]
        ),
        (
            "openhands",
            "OpenHands",
            vec![command("openhands", &["acp"])],
            vec!["acp-openhands"]
        ),
        (
            "minimax-code",
            "MiniMax Code",
            vec![command("mcode", &["acp"])],
            vec!["acp-minimax-code"]
        ),
        (
            "stakpak",
            "Stakpak",
            vec![command("stakpak", &["acp"])],
            vec!["acp-stakpak"]
        ),
        (
            "fast-agent",
            "fast-agent",
            vec![command("fast-agent-acp", &[])],
            vec!["acp-fast-agent"]
        ),
    ]);
    assert!(kinds.contains("acp-omp"));
    assert_eq!(Agent::for_moltis_kind("acp"), None);
    assert_eq!(Agent::for_moltis_kind("claude"), None);
}

#[test]
fn wire_ids_are_strict_even_when_an_alias_is_known() {
    for entry in Catalog::Moltis.entries() {
        let a = entry.agent();
        assert_eq!(a.name().parse::<Agent>(), Ok(a));
        let json = format!(r#""{a}""#);
        assert_eq!(serde_json::to_string(&a).unwrap(), json);
        assert_eq!(serde_json::from_str::<Agent>(&json).unwrap(), a);
        assert!(entry.aliases().is_empty());
    }
    assert!(Catalog::Sheprd.lookup("augment").is_none());
    assert!(Catalog::Sheprd.entry(Agent::FastAgent).is_none());
    for id in [
        "",
        "../claude",
        "claude\0",
        "CLAUDE",
        "codex ",
        "claude-code",
        "acp-claude",
        "pig",
        "agy",
        "codex;sh",
    ] {
        assert!(id.parse::<Agent>().is_err());
        assert!(serde_json::from_str::<Agent>(&serde_json::to_string(id).unwrap()).is_err());
        assert!(Catalog::Sheprd.lookup(id).is_none());
    }
}

#[test]
fn updater_labels_and_terminal_reporters_keep_separate_alias_sets() {
    for e in Catalog::Sheprd.entries() {
        for key in [e.agent().name(), e.display_name()]
            .into_iter()
            .chain(e.aliases().iter().copied())
        {
            assert_eq!(
                Agent::sheprd_identity(&format!(" {} ", key.to_ascii_uppercase())),
                Some(e.agent())
            );
        }
    }
    for (id, aliases) in [
        ("antigravity", "agy antigravity_cli antigravity-cli"),
        ("claude", "claude-code claude_code"),
        ("codex", "codex-cli codex_cli"),
        ("gemini", "gemini-cli gemini_cli"),
        ("kimi", "kimi-cli kimi_cli"),
    ] {
        for alias in aliases.split_whitespace() {
            assert_eq!(Agent::sheprd_identity(alias), Some(id.parse().unwrap()));
        }
    }
    assert_eq!(Agent::sheprd_identity("Claude Code"), Some(Agent::Claude));
    assert_eq!(Agent::sheprd_identity("GitHub Copilot"), None);
    for (name, agent) in [
        ("GHCS", Agent::Copilot),
        ("github-copilot", Agent::Copilot),
        ("opencode2", Agent::Opencode),
        ("open-code", Agent::Opencode),
        ("kimi-code", Agent::Kimi),
        ("pi-bolt", Agent::Pi),
        ("pig", Agent::Pi),
    ] {
        assert_eq!(Agent::sheprd_reporter(name), Some(agent));
        assert_eq!(Agent::sheprd_identity(name), None);
    }
    assert_eq!(Agent::sheprd_reporter("omp"), Some(Agent::Omp));
    assert_eq!(Agent::sheprd_reporter("gemini-cli"), None);
    assert_eq!(Agent::sheprd_identity("acp"), None);
}

#[test]
fn login_methods_match_each_catalog_without_expanding_gemini_access() {
    use Method::{ApiKey, Device, OAuth};

    let multi = ApiKey(&["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"]);
    let gemini_key = ApiKey(&["GEMINI_API_KEY"]);
    for catalog in [Catalog::Sheprd, Catalog::Moltis] {
        let gemini = match catalog {
            Catalog::Sheprd => vec![OAuth(command("gemini", &[]), Input::Code), gemini_key],
            Catalog::Moltis => vec![gemini_key],
        };
        let expected = [
            ("antigravity", vec![OAuth(
                command("agy", &["acp", "--login"]),
                Input::None,
            )]),
            ("claude", vec![
                OAuth(command("claude", &["auth", "login"]), Input::Code),
                ApiKey(&["ANTHROPIC_API_KEY"]),
            ]),
            ("codex", vec![
                Device(command("codex", &["login", "--device-auth"])),
                ApiKey(&["OPENAI_API_KEY"]),
            ]),
            ("copilot", vec![
                Device(command("copilot", &["login"])),
                ApiKey(&["GITHUB_TOKEN"]),
            ]),
            ("gemini", gemini),
            ("kimi", vec![
                Device(command("kimi", &["login"])),
                ApiKey(&["KIMI_API_KEY"]),
            ]),
            ("muse", vec![
                OAuth(command("muse", &["login"]), Input::Code),
                ApiKey(&["MUSE_API_KEY"]),
            ]),
            ("omp", vec![multi]),
            ("opencode", vec![
                multi,
                OAuth(command("opencode", &["auth", "login"]), Input::Code),
            ]),
            ("pi", vec![multi]),
        ];
        assert_eq!(
            catalog
                .entries()
                .filter(|e| !e.methods().is_empty())
                .count(),
            expected.len()
        );
        for (id, methods) in expected {
            let actual = catalog.lookup(id).unwrap().methods();
            assert_eq!(actual, methods, "{catalog:?} {id}");
            for &method in actual {
                let wire_id = match method {
                    ApiKey(_) => "api_key",
                    Device(_) => "device_auth",
                    OAuth(..) => "oauth",
                    _ => panic!("new method needs parity coverage"),
                };
                assert_eq!(method.id(), wire_id);
            }
        }
    }
    assert_eq!(
        Catalog::Moltis
            .entries()
            .filter_map(Entry::membership)
            .collect::<Vec<_>>(),
        [
            "ChatGPT Plus/Pro",
            "Claude Pro/Max",
            "Google AI Pro/Ultra",
            "GitHub Copilot",
            "Kimi",
            "Muse"
        ]
    );
}

#[test]
fn interactive_hints_do_not_change_management_commands() {
    for (id, local, host) in [
        ("omp", "omp login", "omp login"),
        ("claude", "/login", "claude auth login"),
        ("codex", "codex login`", "codex login --device-auth"),
        ("copilot", "GH_HOST", "copilot login"),
    ] {
        assert!(
            Catalog::Sheprd
                .lookup(id)
                .unwrap()
                .login_hint()
                .contains(local)
        );
        assert!(
            Catalog::Moltis
                .lookup(id)
                .unwrap()
                .login_hint()
                .contains(host)
        );
    }
    let manual = Catalog::Moltis.lookup("openclaw").unwrap();
    assert!(manual.login_hint().contains("openclaw onboard"));
    assert!(manual.methods().is_empty());
}
