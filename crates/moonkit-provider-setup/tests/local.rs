#![allow(clippy::unwrap_used)]
use {
    moonkit_provider_setup::local::*,
    std::{num::NonZeroU64, path::Path},
};

#[test]
fn old_single_model_is_preserved_and_replaced_on_custom_import() {
    let mut config: LocalLlmConfig =
        serde_json::from_str(r#"{"model_id":"custom-model","gpu_layers":5}"#).unwrap();
    assert_eq!(config.models[0].gpu_layers, 5);
    assert_eq!(config.models[0].backend(), Backend::Gguf);
    let first = LocalModelEntry::custom_gguf("owner/Model", "group/my first.gguf").unwrap();
    assert_eq!(
        first.gguf_url().unwrap().unwrap().as_str(),
        "https://huggingface.co/owner/Model/resolve/main/group/my%20first.gguf"
    );
    assert_eq!(
        first.model_path(Path::new("cache")).unwrap(),
        Path::new("cache/custom/owner/Model/group/my first.gguf")
    );
    assert_eq!(config.add_model(first.clone()), ["custom-model"]);
    let second = LocalModelEntry::custom_gguf("owner/Model", "second.gguf").unwrap();
    assert_ne!(first.id(), second.id());
    assert!(config.add_model(second).is_empty());
    let saved = serde_json::to_string(&config).unwrap();
    assert_eq!(
        serde_json::from_str::<LocalLlmConfig>(&saved).unwrap(),
        config
    );
    assert!(config.remove_model(first.id()));
    assert!(!config.remove_model(first.id()));
}

#[test]
fn cache_traversal_is_rejected_at_creation_and_import() {
    for file in [
        "",
        "../x.gguf",
        "/tmp/x.gguf",
        "x/../y.gguf",
        "x//y.gguf",
        r"C:\x.gguf",
        "Com1.gguf",
        "foo/aux.bin.gguf",
        "test.py",
    ] {
        assert!(LocalModelEntry::custom_gguf("owner/repo", file).is_err());
    }
    assert!(LocalModelEntry::custom_mlx("../repo").is_err());
    assert!(
        serde_json::from_str::<LocalModelEntry>(
            r#"{"model_id":"a","hf_repo":"owner/repo","hf_filename":"../x"}"#
        )
        .is_err()
    );
}

#[test]
fn explicit_never_unload_wins_over_global_timeout() {
    let mut entry = LocalModelEntry::custom_mlx("owner/repo").unwrap();
    let last = NonZeroU64::new(15).unwrap();
    assert_eq!(entry.unload_after(Some(30), last), Some(45));
    entry.idle_timeout_secs = Some(0);
    assert_eq!(entry.unload_after(Some(30), last), None);
    let models = [
        ("tiny", Backend::Gguf, 4),
        ("small", Backend::Gguf, 8),
        ("large", Backend::Gguf, 32),
        ("mlx", Backend::Mlx, 8),
    ];
    assert_eq!(
        MemoryTier::for_ram_gb(12).suggested(Backend::Gguf, models),
        Some("small")
    );
    assert_eq!(download_progress_percent(4, None), None);
    assert_eq!(download_progress_percent(5, Some(4)), Some(100.0));
    let url = search_url(Backend::Mlx, "hello&limit=3", 7).unwrap();
    assert!(
        url.as_str()
            .contains("search=hello%26limit%3D3&author=mlx-community")
    );
}
