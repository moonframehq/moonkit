use moonkit_voice::{GATHER, LONGEST, SpeechChunks};

#[test]
fn the_first_sentence_goes_as_soon_as_it_ends() {
    let mut chunks = SpeechChunks::default();
    assert_eq!(chunks.next("Almost. Lint"), ["Almost."]);
    // The sentence may not be over at the end of the text.
    assert!(chunks.next("Almost. Lint passed").is_empty());
    assert_eq!(chunks.finish("Almost. Lint passed"), ["Lint passed"]);
}

#[test]
fn a_button_line_is_never_cut_at_its_labels_sentence_end() {
    let reply = "::button[Yes! Open it](https://x.test)";
    let mut chunks = SpeechChunks::default();
    assert!(chunks.next(reply).is_empty());
    assert_eq!(chunks.finish(reply), ["Yes! Open it"]);
    let reply = "Done. ::not a cut\n::button[Yes! Open it](https://x.test)\nNext. More";
    let mut chunks = SpeechChunks::default();
    let mut pieces = chunks.next(reply);
    pieces.extend(chunks.finish(reply));
    assert_eq!(pieces.concat().matches("Open it").count(), 1, "{pieces:?}");
    assert!(!pieces.concat().contains("]("), "{pieces:?}");
}

#[test]
fn later_pieces_gather_sentences_up_to_a_paragraph() {
    let mut chunks = SpeechChunks::default();
    let first = "Yes. ".to_owned();
    assert_eq!(chunks.next(&first), ["Yes."]);
    let short = first + "One thing. Two things. ";
    assert!(chunks.next(&short).is_empty());
    let paragraph = short + "Three.\n\nNext part";
    assert_eq!(chunks.next(&paragraph), ["One thing. Two things. Three."]);
    let long = paragraph + &" word word word.".repeat(20) + " ";
    let pieces = chunks.next(&long);
    assert_eq!(pieces.len(), 1);
    assert!(pieces[0].starts_with("Next part word"));
    assert!(pieces[0].chars().count() >= GATHER);
}

#[test]
fn numbers_and_versions_are_not_sentence_ends() {
    let mut chunks = SpeechChunks::default();
    assert!(chunks.next("Version 1.2 is out").is_empty());
    assert_eq!(chunks.next("Version 1.2 is out. Then"), [
        "Version 1.2 is out."
    ]);
}

#[test]
fn a_run_on_is_cut_at_a_space() {
    let mut chunks = SpeechChunks::default();
    assert_eq!(chunks.next("Hi. "), ["Hi."]);
    let pieces = chunks.next(&("Hi. ".to_owned() + &"word ".repeat(200)));
    assert!(!pieces.is_empty());
    assert!(
        pieces
            .iter()
            .all(|piece| piece.chars().count() <= LONGEST + 1 && !piece.ends_with("wor"))
    );
}

#[test]
fn replaced_text_starts_from_where_it_stands() {
    let mut chunks = SpeechChunks::default();
    assert_eq!(chunks.next("A long first sentence here. "), [
        "A long first sentence here."
    ]);
    // Shorter text than was taken: nothing is said twice or lost.
    assert!(chunks.next("Short").is_empty());
    assert!(chunks.finish("Short").is_empty());
}

#[test]
fn a_code_block_cut_at_a_blank_line_stays_unread() {
    let mut chunks = SpeechChunks::default();
    let answer = "Here is the fix. Read it in the chat.\n\n```swift\nlet a = 1.\n\nlet b = 2. \n```\n\nIt passes the tests. ";
    let mut pieces = chunks.next(answer);
    pieces.extend(chunks.finish(&(answer.to_owned() + "Done.")));
    let spoken = pieces.join(" ");
    assert!(!spoken.contains("let"));
    assert!(spoken.contains("Read it in the chat."));
    assert!(spoken.contains("It passes the tests."));
    assert!(spoken.ends_with("Done."));
}

#[test]
fn a_table_arriving_in_pieces_is_never_read() {
    let mut chunks = SpeechChunks::default();
    let answer = "Results.\n\n| Check | State |\n|---|---|\n| Lint | Pass |\n\nAll good. ";
    let mut pieces = chunks.next(answer);
    pieces.extend(chunks.finish(answer));
    assert_eq!(pieces, ["Results.", "All good."]);
}

#[test]
fn link_words_are_the_apps_own() {
    let mut chunks = SpeechChunks::default().with_link_words("the link in the chat");
    assert_eq!(chunks.finish("Open https://x.y now."), [
        "Open the link in the chat now."
    ]);
}

#[test]
fn a_sentence_end_inside_a_link_is_not_a_cut() {
    let mut chunks = SpeechChunks::default();
    let answer = "See [Hello. World](https://x.test/a. b) now. Then more";
    assert_eq!(chunks.next(answer), ["See Hello. World now."]);
    assert_eq!(chunks.finish(answer), ["Then more"]);
}

#[test]
fn a_sentence_end_inside_a_table_cell_is_not_a_cut() {
    let answer =
        "Results. | Check | Note |\n|---|---|\n| Lint | Done. Fine. |\n| Tests | Ok. |\nAll good. ";
    let mut chunks = SpeechChunks::default();
    let mut pieces = Vec::new();
    // Arriving a character at a time, as a stream does.
    for end in answer.char_indices().map(|(at, _)| at) {
        pieces.extend(chunks.next(&answer[..end]));
    }
    pieces.extend(chunks.finish(answer));
    let spoken = pieces.join(" ");
    assert!(!spoken.contains('|'), "{pieces:?}");
    assert!(!spoken.contains("Fine"), "{pieces:?}");
    assert!(spoken.ends_with("All good."), "{pieces:?}");
}

#[test]
fn a_line_with_a_pipe_that_is_no_table_is_still_cut_at_its_sentences() {
    let mut chunks = SpeechChunks::default();
    assert_eq!(chunks.next("Use a | b. Next sentence. "), ["Use a | b."]);
    // A row that never ends is cut like any run-on, short enough to speak.
    let mut chunks = SpeechChunks::default();
    let endless = "| ".to_owned() + &"cell ".repeat(2000);
    let mut pieces = chunks.next(&endless);
    pieces.extend(chunks.finish(&endless));
    assert!(
        pieces.iter().all(|piece| piece.len() <= LONGEST + 1),
        "{}",
        pieces.len()
    );
}

#[test]
fn a_table_without_leading_pipes_is_still_left_out() {
    let mut chunks = SpeechChunks::default();
    let answer = "Results.\n\nName | State\n---|---\nLint | Done. Fine.\n\nAll good. ";
    let mut pieces = Vec::new();
    for end in answer.char_indices().map(|(at, _)| at) {
        pieces.extend(chunks.next(&answer[..end]));
    }
    pieces.extend(chunks.finish(answer));
    let spoken = pieces.join(" ");
    assert!(spoken.starts_with("Results."), "{pieces:?}");
    assert!(
        !spoken.contains("Fine") && !spoken.contains('|'),
        "{pieces:?}"
    );
    assert!(spoken.ends_with("All good."), "{pieces:?}");
}

#[test]
fn a_multilingual_table_longer_than_two_chunks_stays_silent_at_every_split() {
    let mut answer = String::from("Prêt.\n| 項目 | Note |\n|---|---|\n");
    for i in 0..32 {
        answer.push_str(&format!("| {i} | Résultat. Encore ? Très bien ! 🦀 |\n"));
    }
    answer.push_str("Voilà.");
    assert!(answer.chars().count() > 2 * LONGEST);
    let mut chunks = SpeechChunks::default();
    let mut pieces = vec![];
    for (end, _) in answer.char_indices() {
        pieces.extend(chunks.next(&answer[..end]));
    }
    pieces.extend(chunks.finish(&answer));
    assert_eq!(pieces, ["Prêt.", "Voilà."]);
    assert_eq!(SpeechChunks::default().finish(&answer), pieces);
}

fn streamed(answer: &str) -> String {
    let mut chunks = SpeechChunks::default();
    let mut pieces = Vec::new();
    for (end, _) in answer.char_indices() {
        pieces.extend(chunks.next(&answer[..end]));
    }
    pieces.extend(chunks.finish(answer));
    pieces.join(" ")
}

#[test]
fn forced_cuts_keep_markdown_labels_and_hide_targets() {
    let words = "word ".repeat(125);
    let path = "private/".repeat(100);
    for (answer, expected) in [
        (
            format!("[{words}](guide.md) Done."),
            format!("{} Done.", words.trim_end()),
        ),
        (format!("[guide]({path}). Next."), "guide. Next.".to_owned()),
        (
            format!("See ![図. One]({path}guide.md) Done."),
            "See 図. One Done.".to_owned(),
        ),
        (
            format!("[short label](guide.md) {words}Done."),
            format!("short label {words}Done."),
        ),
        (
            format!("[{}](guide.md) Done.", "é".repeat(LONGEST)),
            format!("{} Done.", "é".repeat(LONGEST)),
        ),
    ] {
        assert_eq!(streamed(&answer), expected);
        assert_eq!(SpeechChunks::default().finish(&answer).join(" "), expected);
    }
}

#[test]
fn forced_cuts_never_read_a_url_suffix() {
    let path = "x".repeat(LONGEST * 2);
    for scheme in ["http://", "https://"] {
        for prefix in ["See ".to_owned(), String::new(), "a".repeat(LONGEST - 3)] {
            let answer = format!("{prefix}{scheme}example.org/{path}?private=secret Next.");
            let expected = format!("{prefix}a link Next.");
            assert_eq!(SpeechChunks::default().finish(&answer).join(" "), expected);
            assert_eq!(streamed(&answer), expected);
        }
    }
}

#[test]
fn forced_cuts_keep_opening_and_closing_fences_intact() {
    for len in LONGEST - 5..=LONGEST + 1 {
        let word = "é".repeat(len);
        for answer in [
            format!("{word}\n```rust\nsecret\n```\nRead me."),
            format!("```\n{word}\n```\n{word}\nRead me."),
        ] {
            // A word longer than LONGEST may span two spoken pieces.
            for spoken in [
                SpeechChunks::default().finish(&answer).join(" "),
                streamed(&answer),
            ] {
                assert!(spoken.ends_with(" Read me."), "{len}: {spoken}");
                assert_eq!(spoken.trim_end_matches(" Read me.").replace(' ', ""), word);
            }
        }
    }
}

#[test]
fn a_replaced_prefix_determines_whether_speech_is_inside_a_fence() {
    for prefix in ["", "hello"] {
        let mut chunks = SpeechChunks::default();
        assert!(chunks.next("```\n\n").is_empty());
        assert!(chunks.next(prefix).is_empty());
        assert_eq!(chunks.finish(&format!("{prefix}Now read this.")), [
            "Now read this."
        ]);
    }
    let mut chunks = SpeechChunks::default();
    assert_eq!(chunks.next("Yes\n\n"), ["Yes"]);
    assert_eq!(chunks.finish("```\n\nsecret\n```\nReady."), ["Ready."]);
}

#[test]
fn ordered_list_markers_do_not_end_sentences() {
    for answer in [
        "1. First\n2. Second",
        "  12. First\n  13. Second",
        "> 1. First\n> 2. Second",
    ] {
        assert_eq!(streamed(answer), "First Second");
        assert_eq!(SpeechChunks::default().finish(answer), ["First Second"]);
    }
    let long = format!("1. https://example.org/{}", "x".repeat(LONGEST));
    assert_eq!(streamed(&long), "a link");
    assert_eq!(SpeechChunks::default().next("1. Version 2. Next"), [
        "Version 2."
    ]);
    assert_eq!(SpeechChunks::default().next("Version 2. Next"), [
        "Version 2."
    ]);
}
