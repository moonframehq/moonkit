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
