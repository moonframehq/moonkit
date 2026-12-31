//! Queries, run by the SQLite they are written for.

#![allow(clippy::unwrap_used)] // Helpers outside #[test] functions.

use {
    moonkit_memory::{Keywords, Query},
    rusqlite::Connection,
};

fn notes(texts: &[&str]) -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE VIRTUAL TABLE notes USING fts5(text)")
        .unwrap();
    for text in texts {
        db.execute("INSERT INTO notes (text) VALUES (?1)", [text])
            .unwrap();
    }
    db
}

fn matching(db: &Connection, expression: &str) -> Vec<String> {
    let mut select = db
        .prepare("SELECT text FROM notes WHERE notes MATCH ?1 ORDER BY rowid")
        .unwrap();
    let rows = select.query_map([expression], |row| row.get(0)).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

/// As an app searches: each expression until one finds something.
fn search(db: &Connection, text: &str) -> Vec<String> {
    let Some(query) = Query::new(text) else {
        return Vec::new();
    };
    query
        .tries()
        .map(|expression| matching(db, &expression))
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

#[test]
fn every_word_must_match_before_any_word_will() {
    let db = notes(&["Snapshot tests need a short TMPDIR", "Snapshot fixtures"]);
    assert_eq!(search(&db, "snap tmpdir"), [
        "Snapshot tests need a short TMPDIR"
    ]);
    assert_eq!(search(&db, "tmpdir fixtures").len(), 2);
}

#[test]
fn a_question_finds_a_note_that_lacks_some_of_its_words() {
    let db = notes(&["The user prefers a dark theme", "Lunch is at noon"]);
    assert_eq!(search(&db, "what theme do they prefer?"), [
        "The user prefers a dark theme"
    ]);
}

#[test]
fn punctuation_inside_a_word_does_not_hide_a_note() {
    for text in [
        "cargo-nextest",
        "37.759",
        "src/main.rs",
        "RUST_LOG",
        "a@b.c",
    ] {
        let db = notes(&[&format!("see {text} here"), "nothing"]);
        assert_eq!(search(&db, text).len(), 1, "{text}");
    }
}

#[test]
fn an_underscore_keeps_its_words_together() {
    let db = notes(&["set rust_log", "a log of rust"]);
    assert_eq!(search(&db, "rust_log"), ["set rust_log"]);
}

#[test]
fn an_accent_of_its_own_stays_in_its_word() {
    let db = notes(&["send the résumé"]);
    assert_eq!(search(&db, "re\u{301}sume\u{301}").len(), 1);
}

#[test]
fn search_syntax_is_only_text() {
    let db = notes(&["Use NEAR quotes carefully"]);
    for text in [
        "\"unbalanced",
        "NEAR(a b)",
        "a OR AND",
        "col:text",
        "-x",
        "^y",
        "{z}",
        "a\0b",
        "_ near",
    ] {
        // It must not be an error; what it finds is beside the point.
        search(&db, text);
    }
    assert_eq!(search(&db, "_ near").len(), 1);
}

#[test]
fn a_symbol_the_index_leaves_out_does_not_loosen_a_search() {
    let db = notes(&["likes tea", "likes coffee"]);
    // Rust counts these as letters, and FTS5 does not.
    for text in ["likes tea \u{1f170}", "\u{24d0} likes tea"] {
        assert_eq!(search(&db, text), ["likes tea"], "{text}");
    }
}

#[test]
fn text_without_a_word_is_no_query() {
    for text in ["", "  !! ", "___", "*", "\u{301}"] {
        assert_eq!(Query::new(text), None, "{text:?}");
    }
}

#[test]
fn one_word_is_searched_for_once() {
    assert_eq!(Query::new("quic").unwrap().tries().count(), 1);
    assert_eq!(Query::new("quic relay").unwrap().tries().count(), 2);
}

#[test]
fn keywords_leave_out_short_common_and_repeated_words() {
    let keywords = Keywords::new("Fix the CI: the CI fails on a Mac, fix it").unwrap();
    assert_eq!(keywords.iter().collect::<Vec<_>>(), ["fix", "fails", "mac"]);
    assert_eq!(keywords.query().any(), r#""fix"* OR "fails"* OR "mac"*"#);
    assert_eq!(Keywords::new("and the it of"), None);
}

#[test]
fn a_note_bears_on_a_prompt_by_two_of_its_keywords() {
    let prompt = "The snapshot tests are failing again, look at the TMPDIR handling?";
    let keywords = Keywords::new(prompt).unwrap();
    assert!(keywords.bear(["flaky", "Snapshot tests need a short TMPDIR"]));
    // Over its fields together.
    assert!(keywords.bear(["snapshot", "a short tmpdir"]));
    assert!(!keywords.bear(["Snapshot of the sidebar"]));
}

#[test]
fn a_note_the_search_finds_by_two_keywords_bears_on_the_prompt() {
    for (prompt, note) in [
        ("rust log", "Set RUST_LOG=debug"),
        ("rust_log debug", "Set RUST_LOG=debug"),
        ("resume template", "The R\u{e9}sum\u{e9} template"),
        ("r\u{e9}sum\u{e9} template", "the resume template"),
        (
            "re\u{301}sume\u{301} template",
            "the r\u{e9}sum\u{e9} template",
        ),
    ] {
        let db = notes(&[note]);
        let keywords = Keywords::new(prompt).unwrap();
        assert_eq!(matching(&db, &keywords.query().any()), [note], "{prompt}");
        assert!(keywords.bear([note]), "{prompt}");
    }
}

#[test]
fn a_keyword_joined_by_an_underscore_needs_its_words_side_by_side() {
    let keywords = Keywords::new("rust_log").unwrap();
    assert!(!keywords.bear(["a log of rust"]));
    assert!(!keywords.bear(["rust", "log"]));
}

#[test]
fn accents_do_not_make_two_keywords_of_one() {
    let keywords = Keywords::new("r\u{e9}sum\u{e9} resume").unwrap();
    assert_eq!(keywords.iter().count(), 1);
}

#[test]
fn a_word_of_a_note_counts_for_one_keyword() {
    for (prompt, note) in [
        ("log the logs", "read the logs, then the logs"),
        ("rust_log rust", "set rust_log"),
    ] {
        assert!(!Keywords::new(prompt).unwrap().bear([note]), "{prompt}");
    }
    // The first place of one keyword may be the only place of another.
    let keywords = Keywords::new("alpha_beta betamax").unwrap();
    assert!(keywords.bear(["alpha betamax alpha beta"]));
    let keywords = Keywords::new("log logs").unwrap();
    assert!(keywords.bear(["logs of the logger"]));
}

#[test]
fn a_prompt_of_one_keyword_needs_only_that_one() {
    let keywords = Keywords::new("what about quic?").unwrap();
    assert!(keywords.bear(["The relay speaks QUIC"]));
    assert!(!keywords.bear(["The relay speaks HTTP"]));
}
