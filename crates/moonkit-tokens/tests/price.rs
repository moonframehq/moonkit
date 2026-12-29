//! What a model's tokens cost, and which family a name belongs to.

use moonkit_tokens::{Speed, Tokens, families, family, price};

fn input(model: &str) -> Option<f64> {
    price(model).map(|price| price.input)
}

#[test]
fn the_longest_known_name_a_model_starts_with_is_its_family() {
    assert_eq!(input("claude-opus-5-5"), Some(4.));
    assert_eq!(input("claude-opus-5"), Some(5.));
    assert_eq!(input("claude-opus-4-1-20250805"), Some(15.));
    assert_eq!(input("claude-sonnet-4-5-20250929"), Some(3.));
    assert_eq!(input("us.anthropic.claude-haiku-5-5"), Some(0.1));
    assert_eq!(input("anthropic/claude-opus-5-5[1m]"), Some(4.));
    assert_eq!(input("gpt-5-codex"), Some(1.25));
    assert_eq!(input("gpt-5.6-luna"), Some(0.2));
    assert_eq!(input("gpt-6-luna"), Some(0.1));
    assert_eq!(input("gemini-4-neon"), Some(3.));
    assert_eq!(family("claude-opus-5-5-20261001"), Some("claude-opus-5-5"));
}

#[test]
fn a_model_nobody_priced_is_unknown_rather_than_guessed() {
    for model in ["gpt-6-solar", "qwen3-coder", ""] {
        assert_eq!(price(model), None, "{model}");
        assert_eq!(family(model), None, "{model}");
    }
}

#[test]
fn a_newer_version_does_not_take_an_older_ones_price() {
    for model in [
        "claude-opus-5-9",
        "claude-opus-5.9",
        "claude-opus-5-10-20270101",
        "claude-opus-5-5-1",
        "claude-sonnet-4-9[1m]",
        "gpt-5.4",
        "gpt-5.4-codex",
        "gemini-2.5-pro-2",
    ] {
        assert_eq!(family(model), None, "{model}");
    }
}

#[test]
fn a_variant_does_not_take_the_price_of_the_model_it_is_named_after() {
    for model in [
        "gpt-4o-mini",
        "gpt-4o-mini-2024-07-18",
        "gpt-4.1-nano",
        "gpt-5-pro",
        "gpt-5-codex-mini",
        "o3-mini",
        "o3-pro-2025-06-10",
        "gemini-2.5-flash-lite",
        "gemini-2.5-flash-preview-tts",
        "claude-opus-5-5-fast",
    ] {
        assert_eq!(family(model), None, "{model}");
    }
}

#[test]
fn a_date_or_a_revision_after_the_name_is_the_same_model() {
    for (model, name) in [
        ("claude-opus-4-20250514", "claude-opus-4"),
        ("claude-opus-4-0", "claude-opus-4"),
        ("claude-opus-4@20250514", "claude-opus-4"),
        (
            "us.anthropic.claude-opus-4-1-20250805-v1:0",
            "claude-opus-4-1",
        ),
        ("claude-opus-5-6[1m]", "claude-opus-5-6"),
        ("gpt-5-2025-08-07", "gpt-5"),
        ("gpt-4o-2024-08-06", "gpt-4o"),
        ("gemini-2.5-pro-06-05", "gemini-2.5-pro"),
        ("gemini-2.5-pro-exp-03-25", "gemini-2.5-pro"),
        ("gemini-2.5-flash-preview-09-2025", "gemini-2.5-flash"),
        ("gemini-2.5-flash-001", "gemini-2.5-flash"),
        ("gemini-3.1-pro-preview", "gemini-3.1-pro"),
        ("gpt-5-chat-latest", "gpt-5-chat"),
        ("claude-opus-5-5@default", "claude-opus-5-5"),
        ("claude-sonnet-4-5-thinking", "claude-sonnet-4-5"),
    ] {
        assert_eq!(family(model), Some(name), "{model}");
    }
}

#[test]
fn a_claude_version_reads_with_a_dot_or_a_dash() {
    for (dot, name) in [
        ("claude-opus-5.5", "claude-opus-5-5"),
        ("anthropic/claude-fable-5.2", "claude-fable-5-2"),
        ("claude-sonnet-4.6", "claude-sonnet-4-6"),
    ] {
        assert_eq!(family(dot), Some(name), "{dot}");
    }
}

/// From Anthropic's pricing page on 2026-12-28.
#[test]
fn the_latest_claude_models_have_their_own_prices() {
    for (model, input, output, cache_read, fast) in [
        ("claude-fable-5-2", 8., 40., 0.2, Some(2.)),
        ("claude-mythos-5-2", 8., 40., 0.2, Some(2.)),
        ("claude-opus-5-6", 4., 20., 0.2, Some(2.)),
        ("claude-opus-5-5", 4., 20., 0.2, Some(2.)),
        ("claude-sonnet-5-6", 2., 10., 0.1, None),
        ("claude-sonnet-5-5", 2., 10., 0.1, None),
    ] {
        let price = price(model).unwrap();
        let listed = (price.input, price.output, price.cache_read, price.fast);
        assert_eq!(listed, (input, output, cache_read, fast), "{model}");
    }
}

#[test]
fn every_family_finds_itself() {
    for name in families() {
        assert_eq!(family(name), Some(name));
    }
}

#[test]
fn fast_mode_multiplies_and_cache_types_are_priced_apart() {
    let price = price("claude-opus-5-5").unwrap();
    let tokens = Tokens {
        input: 1_000_000,
        cache_write_5m: 1_000_000,
        cache_write_1h: 1_000_000,
        cache_read: 1_000_000,
        output: 1_000_000,
        reasoning: 0,
    };
    let standard = price.cost(&tokens, Speed::Standard);
    assert_eq!(standard.input, 4.);
    assert_eq!(standard.cache_write, 5. + 8.);
    assert!((standard.cache_read - 0.2).abs() < 1e-9);
    assert_eq!(standard.output, 20.);
    let fast = price.cost(&tokens, Speed::Fast);
    assert!((fast.total() - 2. * standard.total()).abs() < 1e-9);
    assert!((price.cache_savings(&tokens, Speed::Standard) - 3.8).abs() < 1e-9);
}
