use super::*;

#[test]
fn a_line_has_no_breaks_controls_or_hidden_characters() {
    assert_eq!(
        line(" a\n\tb\u{1b}[31m\u{202e}c\u{e0041} ", 50),
        "a b [31mc"
    );
    assert_eq!(line("\n\u{200b}", 50), "");
}

#[test]
fn characters_that_show_nothing_carry_no_message() {
    for c in "\u{ad}\u{34f}\u{3164}\u{206a}\u{fe01}\u{e0101}\u{e0041}".chars() {
        assert_eq!(line(&format!("a{c}b"), 50), "ab", "{:x}", u32::from(c));
        assert_eq!(raw(&format!("a{c}b")), "ab", "{:x}", u32::from(c));
    }
    assert_eq!(
        line("a\u{200c}\u{200d}\u{200d}b\u{fe0f}\u{fe0e}\u{fe0f}", 50),
        "a\u{200c}b\u{fe0f}"
    );
    assert_eq!(raw("a\u{2028}b"), "ab");
    // Nor with something dropped, or a space, between them.
    let apart = "a\u{200c}\u{2028}\u{200d}\u{7f}\u{200c}\u{ad}\u{200d}b";
    assert_eq!(raw(apart), "a\u{200c}b");
    assert_eq!(line(apart, 50), "a\u{200c} b");
}

#[test]
fn emoji_and_joined_letters_stay_whole() {
    for whole in [
        "\u{2764}\u{fe0f}\u{200d}\u{1f525}",
        "\u{645}\u{6cc}\u{200c}\u{62e}",
    ] {
        assert_eq!(line(whole, 50), whole);
    }
}

#[test]
fn a_cut_never_splits_a_character() {
    assert_eq!(line("abcd", 4), "abcd");
    assert_eq!(line("abcde", 4), "abcd\u{2026}");
    assert_eq!(line("ae\u{301}", 2), "a\u{2026}");
}

#[test]
fn lines_keep_their_breaks() {
    assert_eq!(
        lines("One\n\n  Two  words\r\nThree", 100),
        "One\nTwo words\nThree"
    );
}
