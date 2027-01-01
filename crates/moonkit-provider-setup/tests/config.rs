#![allow(clippy::unwrap_used)]
use {
    moonkit_llm::{ProviderEntry, ProvidersConfig},
    moonkit_provider_setup::*,
    secrecy08::{ExposeSecret, Secret},
    std::collections::HashMap,
};

#[test]
fn rejects_unsafe_api_roots_and_completion_paths() {
    for bad in [
        "",
        "api.example.com",
        "https://user@host",
        "https://host?key=private",
        "https://host/#secret",
        "http://example.com",
        "ftp://localhost",
        "http://localhost.evil",
        "https://host/v1/Responses",
        "https://host/CHAT/completions/",
    ] {
        assert!(normalize_base_url(bad).is_err());
    }
    for good in [
        "http://localhost:11434",
        "http://[::1]:8080/v1",
        "http://127.0.0.1:1234/v1",
    ] {
        assert_eq!(normalize_base_url(good).unwrap(), good);
    }
    assert_eq!(
        normalize_base_url(" HTTPS://API.EXAMPLE.COM:443/v1/ ").unwrap(),
        "https://api.example.com/v1"
    );
}

#[test]
fn custom_ids_deduplicate_only_the_same_normalized_roots() {
    let mut config = ProvidersConfig::default();
    let base = "https://api.Example.com/v1";
    let id = custom_provider_name(base, &config).unwrap();
    assert_eq!(id, "custom-example-com");
    config.providers.insert(id.clone(), ProviderEntry {
        base_url: Some(base.into()),
        ..Default::default()
    });
    assert_eq!(
        custom_provider_name("https://api.example.com/v1/", &config).unwrap(),
        id
    );
    assert_eq!(
        custom_provider_name("https://api.example.com/v2", &config).unwrap(),
        "custom-example-com-2"
    );
}

#[test]
fn catalog_keeps_offered_order_and_normalizes_aliases() {
    let config = ProvidersConfig {
        offered: [
            "local",
            "ZHIPU_CODE",
            "zai-code",
            "alibaba",
            "deepinfra",
            "google",
        ]
        .map(str::to_owned)
        .into(),
        ..Default::default()
    };
    assert_eq!(
        offered_providers(&config)
            .iter()
            .map(|p| p.name)
            .collect::<Vec<_>>(),
        [
            "local-llm",
            "zai-code",
            "alibaba-coding",
            "deepinfra",
            "gemini"
        ]
    );
    for provider in known_providers() {
        assert_eq!(known_provider(provider.name), Some(provider));
        if let Some(root) = provider.api_root() {
            assert_eq!(normalize_base_url(root).unwrap(), root);
        }
    }
}

#[test]
fn legacy_keys_and_model_preferences_are_imported_without_serializing_secrets() {
    let saved: HashMap<String, ProviderConfig> = serde_json::from_str(
        r#"{
        "openai":{"apiKey":"test-key","model":"openai::fixture@reasoning-high"},
        "other":{"apiKey":"ignored","baseUrl":"https://other.example/v1","models":["hidden"]}
    }"#,
    )
    .unwrap();
    let mut base = ProvidersConfig::default();
    base.providers.entry("openai".into()).or_default().models =
        vec!["configured".into(), "fixture".into()];
    base.providers.entry("other".into()).or_default().base_url =
        Some("https://new.example/v1".into());
    let merged = config_with_saved_keys(&base, &saved, &["llama".into()]).unwrap();
    assert_eq!(merged.get("openai").unwrap().models, [
        "fixture",
        "configured"
    ]);
    assert_eq!(
        merged
            .get("openai")
            .unwrap()
            .api_key
            .as_ref()
            .unwrap()
            .expose_secret(),
        "test-key"
    );
    assert!(merged.get("other").unwrap().api_key.is_none());
    assert!(merged.get("other").unwrap().models.is_empty());
    assert_eq!(merged.get("local-llm").unwrap().models, ["llama"]);
    assert!(!serde_json::to_string(&merged).unwrap().contains("test-key"));
}

#[derive(Default)]
struct Host {
    saved: bool,
    env: HashMap<&'static str, &'static str>,
}
impl CredentialHost for Host {
    fn key(&self, instance: &str, base: &str) -> Result<Option<Secret<String>>> {
        Ok(
            (self.saved && instance == "work" && base == "https://api.openai.com/v1")
                .then(|| Secret::new("stored".into())),
        )
    }

    fn environment(&self, name: &str) -> Option<Secret<String>> {
        self.env.get(name).map(|value| Secret::new((*value).into()))
    }
}

#[test]
fn explicit_store_provider_and_generic_keys_are_checked_in_order_and_scoped() {
    let mut host = Host {
        saved: true,
        env: HashMap::from([
            ("OPENAI_API_KEY", "specific"),
            ("MOLTIS_PROVIDER", "OpenAI"),
            ("PROVIDER", "Gemini"),
            ("MOLTIS_API_KEY", "primary"),
            ("API_KEY", "secondary"),
        ]),
    };
    let mut entry = ProviderEntry {
        api_key: Some(Secret::new("explicit".into())),
        ..Default::default()
    };
    let source = |entry: &ProviderEntry, host: &Host| {
        resolve_api_key("work", "openai", entry, host)
            .unwrap()
            .unwrap()
            .0
    };
    assert_eq!(source(&entry, &host), KeySource::Config);
    entry.api_key = None;
    assert_eq!(source(&entry, &host), KeySource::Store);
    host.saved = false;
    assert_eq!(
        source(&entry, &host),
        KeySource::Environment("OPENAI_API_KEY")
    );
    host.env.remove("OPENAI_API_KEY");
    assert_eq!(source(&entry, &host), KeySource::GenericEnvironment {
        selector: "MOLTIS_PROVIDER",
        key: "MOLTIS_API_KEY"
    });
    entry.base_url = Some("https://different.example/v1".into());
    assert!(
        resolve_api_key("work", "openai", &entry, &host)
            .unwrap()
            .is_none()
    );
}

#[test]
fn visibility_distinguishes_user_disabled_support_retest_and_provider_instance() {
    use moonkit_providers::DiscoveredModel;
    let mut disabled: DisabledModelsStore =
        serde_json::from_str(r#"{"disabled":["a::hidden"]}"#).unwrap();
    let entry = ProviderEntry {
        models: vec!["manual".into()],
        ..Default::default()
    };
    let models = model_candidates(
        "custom",
        &entry,
        [
            "old",
            "manual",
            "hidden",
            "untested",
            "chat",
            "a::hidden",
            "vendor::chat",
        ]
        .map(|id| {
            DiscoveredModel::new(id, id)
                .with_created_at(matches!(id, "manual" | "old").then_some(10))
        })
        .into(),
    );
    let info = UnsupportedModelInfo {
        detail: "not found".into(),
        provider: Some("a".into()),
        updated_at_ms: 42,
    };
    assert!(disabled.mark_unsupported("a::chat@reasoning-high", info.clone()));
    assert!(!disabled.mark_unsupported("a::chat", info));
    let visible = |store: &DisabledModelsStore, instance: &str| {
        store
            .visible_models(instance, &entry, models.clone(), Some(20))
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(visible(&disabled, "a"), ["manual", "untested"]);
    assert_eq!(visible(&disabled, "b"), [
        "manual", "hidden", "untested", "chat"
    ]);
    assert!(disabled.clear_unsupported("a::chat@reasoning-low"));
    assert!(disabled.enable("a::hidden"));
    assert_eq!(visible(&disabled, "a"), visible(&disabled, "b"));
}

#[test]
fn detection_reports_only_authorized_source_hints_and_preserves_offer_order() {
    struct Hints;
    impl CredentialHost for Hints {
        fn key(&self, _: &str, _: &str) -> Result<Option<Secret<String>>> {
            Ok(None)
        }

        fn has_oauth(&self, kind: &str) -> Result<bool> {
            Ok(kind == "kimi-code")
        }

        fn has_codex_import(&self) -> Result<bool> {
            Ok(true)
        }

        fn environment(&self, key: &str) -> Option<Secret<String>> {
            (key == "KIMI_API_KEY").then(|| Secret::new("fixture-value".into()))
        }
    }
    let config = ProvidersConfig {
        offered: vec!["kimi-code".into(), "openai-codex".into()],
        ..Default::default()
    };
    let hints = detect_provider_sources(&config, &Hints).unwrap();
    assert!(!format!("{hints:?}").contains("fixture-value"));
    assert_eq!(hints.iter().map(|hint| hint.source).collect::<Vec<_>>(), [
        CredentialSource::ApiKey(KeySource::Environment("KIMI_API_KEY")),
        CredentialSource::OAuth,
        CredentialSource::CodexCli,
    ]);
}

#[test]
fn reasoning_choices_round_trip_the_shared_levels_and_preserve_picker_priority() {
    use {
        moonkit_llm::ReasoningEffort,
        moonkit_providers::{ModelCapabilities, ModelInfo, split_reasoning_suffix},
    };
    let mut capabilities = ModelCapabilities::infer("fixture");
    capabilities.reasoning = true;
    let base = ModelInfo {
        id: "work::fixture".into(),
        provider: "work".into(),
        display_name: "Fixture".into(),
        created_at: None,
        recommended: true,
        capabilities,
    };
    let mut models = with_reasoning_variants([base]);
    assert_eq!(
        models
            .iter()
            .filter_map(|model| split_reasoning_suffix(&model.id).1)
            .collect::<Vec<_>>(),
        ReasoningEffort::ALL
    );
    prioritize_models(&mut models, &[
        "work::fixture@reasoning-high".into(),
        "fixture".into(),
    ]);
    assert_eq!(models[0].id, "work::fixture@reasoning-high");
    assert!(!models[0].recommended);
    assert!(models[1].recommended);
}
