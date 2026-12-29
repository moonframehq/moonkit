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
    let words: Vec<&str> = text.split_whitespace().collect();
    words
        .iter()
        .enumerate()
        .any(|(index, word)| assigned(word, words.get(index + 1..).unwrap_or_default()))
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

/// Whether `word` gives a credential's name a value, in it or in the words
/// `after` it, as `password: hunter22` and `PASSWORD = hunter22` do. A word
/// may hold several fields, as compact JSON and the query of an address do.
fn assigned(word: &str, after: &[&str]) -> bool {
    let next = |index: usize| after.get(index).copied().unwrap_or_default();
    let joined = word.match_indices(['=', ':']).any(|(at, mark)| {
        // The name is checked before the value is read: a word may be a long
        // run of separators, each with the rest of it as its value.
        let (name, value) = word.split_at(at);
        let value = value.get(mark.len()..).unwrap_or_default();
        // A quote or bracket that closes what holds the field is no value.
        if !named(name, mark == "=") {
            return false;
        }
        // Two quotes are a value that is empty, not one still to come. A
        // third opens a value that may start on the next line.
        let empty = ["\"\"", "''"].iter().any(|pair| {
            value
                .strip_prefix(pair)
                .is_some_and(|rest| !rest.starts_with(['"', '\'']))
        });
        let bare =
            !empty && value.chars().nth(SHORTEST - 1).is_none() && !value.contains(token_char);
        let value = if bare {
            next(0)
        } else {
            value
        };
        long(value)
    });
    if joined {
        return true;
    }
    // The separator stands apart. Code does that too, as in
    // `password = read_password()`, so more has to say it is a credential.
    let following = next(0);
    let Some(mark) = following.chars().next().filter(|c| matches!(c, '=' | ':')) else {
        return false;
    };
    let value = following.get(mark.len_utf8()..).unwrap_or_default();
    // `==` compares.
    if value.starts_with(mark) {
        return false;
    }
    let value = if value.is_empty() {
        next(1)
    } else {
        value
    };
    let quoted = value.starts_with(['"', '\'']);
    let setting = !word.contains(char::is_lowercase);
    let likely = quoted || mark == '=' && (setting || value.contains(|c: char| c.is_ascii_digit()));
    likely && named(word, mark == '=') && long(value)
}

/// Whether what stands before a separator ends with a credential's name. More
/// may come before the name in a setting, as in `db_password=` and
/// `DB_PASSWORD:`, but not in code: `has_api_key: bool`.
fn named(before: &str, equals: bool) -> bool {
    // The field starts after the last mark that separates fields.
    let name = before
        .rsplit(['{', '}', ',', ';', '&', '?', '=', ':'])
        .next()
        .unwrap_or_default();
    let setting = equals || !name.contains(char::is_lowercase);
    // Only a quote may stand between them: `(API_KEY): the key` is prose.
    let name = name
        .trim_start_matches(|c| !token_char(c))
        .trim_end_matches(['"', '\''])
        .to_lowercase();
    NAMES
        .iter()
        .any(|known| name == *known || setting && name.ends_with(known))
}

/// Whether `value` is long enough to be a credential. A quoted one, in one quote
/// or several, ends at the first quote no backslash escapes, so what follows an
/// empty one does not count. An unquoted one may hold any symbol.
fn long(value: &str) -> bool {
    let Some(quote @ ('"' | '\'')) = value.chars().next() else {
        // Only what closes or separates the field around it is left out.
        let value = value.trim_end_matches([',', ';', ')', ']', '}', '"', '\'']);
        return value.chars().nth(SHORTEST - 1).is_some();
    };
    let inside = value.trim_start_matches(quote);
    // Two quotes are an empty value when the field ends there.
    let ends = inside.is_empty() || inside.starts_with([',', ';', ')', ']', '}', '&']);
    if value.len() - inside.len() == 2 && ends {
        return false;
    }
    let mut chars = inside.chars();
    for _ in 0..SHORTEST {
        match chars.next() {
            None => return false,
            Some(c) if c == quote => return false,
            Some('\\') => {
                chars.next();
            },
            Some(_) => {},
        }
    }
    true
}
