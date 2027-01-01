use crate::local::response_parser::*;

// ── JSON Parser Tests ────────────────────────────────────────────────────

#[test]
fn test_json_parser_valid() {
    let parser = JsonResponseParser;
    let raw = r#"{"text": "Hello world!", "input_tokens": 10, "output_tokens": 3}"#;
    let result = parser.parse(raw);

    assert_eq!(result.text, "Hello world!");
    assert_eq!(result.input_tokens, Some(10));
    assert_eq!(result.output_tokens, Some(3));
}

#[test]
fn test_json_parser_missing_tokens() {
    let parser = JsonResponseParser;
    let raw = r#"{"text": "Hello"}"#;
    let result = parser.parse(raw);

    assert_eq!(result.text, "Hello");
    assert_eq!(result.input_tokens, None);
    assert_eq!(result.output_tokens, None);
}

#[test]
fn test_json_parser_invalid_json_fallback() {
    let parser = JsonResponseParser;
    let raw = "Not valid JSON";
    let result = parser.parse(raw);

    assert_eq!(result.text, "Not valid JSON");
    assert_eq!(result.input_tokens, None);
    assert_eq!(result.output_tokens, None);
}

// ── MLX CLI Parser Tests ─────────────────────────────────────────────────

#[test]
fn test_mlx_cli_parser_full_output() {
    let parser = MlxCliResponseParser;
    let raw = r#"==========
I'd be happy to help you with a joke.

Here's one:

What do you call a fake noodle?

An impasta!

I hope you find it amusing!
==========
Prompt: 449 tokens, 1635.874 tokens-per-sec
Generation: 36 tokens, 453.661 tokens-per-sec
Peak memory: 1.138 GB
"#;
    let result = parser.parse(raw);

    assert!(result.text.starts_with("I'd be happy"));
    assert!(result.text.contains("An impasta!"));
    assert!(result.text.ends_with("amusing!"));
    assert_eq!(result.input_tokens, Some(449));
    assert_eq!(result.output_tokens, Some(36));
}

#[test]
fn test_mlx_cli_parser_simple() {
    let parser = MlxCliResponseParser;
    let raw = "==========\nHello world!\n==========\nPrompt: 10 tokens, 100.0 tokens-per-sec\nGeneration: 2 tokens, 50.0 tokens-per-sec\n";
    let result = parser.parse(raw);

    assert_eq!(result.text, "Hello world!");
    assert_eq!(result.input_tokens, Some(10));
    assert_eq!(result.output_tokens, Some(2));
}

#[test]
fn test_mlx_cli_parser_no_stats() {
    let parser = MlxCliResponseParser;
    let raw = "==========\nHello!\n==========\n";
    let result = parser.parse(raw);

    assert_eq!(result.text, "Hello!");
    assert_eq!(result.input_tokens, None);
    assert_eq!(result.output_tokens, None);
}

#[test]
fn test_mlx_cli_parser_unexpected_format() {
    let parser = MlxCliResponseParser;
    let raw = "Some unexpected output format";
    let result = parser.parse(raw);

    // Should return empty text, no tokens
    assert!(result.text.is_empty());
    assert_eq!(result.input_tokens, None);
    assert_eq!(result.output_tokens, None);
}

// ── Passthrough Parser Tests ─────────────────────────────────────────────

#[test]
fn test_passthrough_parser() {
    let parser = PassthroughParser;
    let raw = "Whatever\nraw\noutput";
    let result = parser.parse(raw);

    assert_eq!(result.text, raw);
    assert_eq!(result.input_tokens, None);
    assert_eq!(result.output_tokens, None);
}

// ── Parser Name Tests ────────────────────────────────────────────────────

#[test]
fn test_parser_names() {
    assert_eq!(JsonResponseParser.name(), "json");
    assert_eq!(MlxCliResponseParser.name(), "mlx-cli");
    assert_eq!(PassthroughParser.name(), "passthrough");
}
