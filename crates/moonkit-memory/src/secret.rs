//! Credentials in text.

/// How a token starts, as the services that give them out write it, and the
/// fewest characters that follow.
const TOKENS: &[(&str, usize)] = &[
    ("AIza", 30),
    ("AKIA", 16),
    ("eyJhbGciOi", 8),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghs_", 20),
    ("ghu_", 20),
    ("github_pat_", 20),
    ("glpat-", 16),
    ("sk-", 20),
    ("sk_live_", 12),
    ("xoxb-", 10),
    ("xoxp-", 10),
];

/// How the name of a setting that holds a credential ends.
const NAMES: &[&str] = &[
    "password",
    "passwd",
    "api_key",
    "apikey",
    "secret_key",
    "access_token",
    "auth_token",
    "client_secret",
];

/// The fewest characters of a credential after its name.
const SHORTEST: usize = 4;

/// Whether `text` seems to hold a credential: a private key, a token of a
/// service that marks them, or a value after a name such as `DB_PASSWORD=`.
///
/// It is a backstop against keeping one by accident. A credential that looks
/// like any other text goes unseen.
#[must_use]
pub fn has_secret(text: &str) -> bool {
    let lower = text.to_lowercase();
    if lower.contains("-----begin") && lower.contains("private key") {
        return true;
    }
    if text.split(|c| !token_char(c)).any(token) {
        return true;
    }
    let mut words = text.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if assigned(word, words.peek().copied()) {
            return true;
        }
    }
    false
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// Whether `piece`, made of token characters, is a token.
fn token(piece: &str) -> bool {
    TOKENS.iter().any(|(start, fewest)| {
        piece.len() >= start.len() + fewest
            && piece
                .get(..start.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(start))
    })
}

/// Whether `word` gives a credential's name a value, which is `next` in
/// `password: hunter22`. More may come before the name in a setting, as in
/// `db_password=` and `DB_PASSWORD:`, but not in code: `has_api_key: bool`.
fn assigned(word: &str, next: Option<&str>) -> bool {
    let word = word.trim_matches(|c| !token_char(c) && !matches!(c, '=' | ':'));
    let Some((name, value)) = word.split_once(['=', ':']) else {
        return false;
    };
    let setting = word[name.len()..].starts_with('=') || !name.contains(char::is_lowercase);
    // Only a quote may stand between them: `(API_KEY): the key` is prose.
    let name = name
        .trim_start_matches(|c| !token_char(c))
        .trim_end_matches(['"', '\''])
        .to_lowercase();
    let known = |known: &&str| name == **known || setting && name.ends_with(*known);
    if !NAMES.iter().any(known) {
        return false;
    }
    let value = if value.is_empty() {
        next.unwrap_or_default()
    } else {
        value
    };
    value.trim_matches(['"', '\'']).chars().count() >= SHORTEST
}
