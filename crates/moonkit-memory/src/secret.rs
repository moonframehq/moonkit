//! Credentials in text.
//!
//! Text is read for four things: a private key, a token its service marks, a
//! password in an address, and a value given to a credential's name. The last
//! is read as `name separator value`, once for each separator.
//!
//! Every read after a separator is bounded, so the check takes time that
//! grows with the text, whatever the text holds.

/// How a token starts, as the services that give them out write it, and the
/// fewest characters that follow.
const TOKENS: &[(&str, usize)] = &[
    ("AIza", 30),
    ("eyJhbGciOi", 8),
    ("ghp_", 12),
    ("gho_", 12),
    ("ghs_", 12),
    ("ghu_", 12),
    ("github_pat_", 12),
    ("glpat-", 12),
    ("sk-", 12),
    ("sk_live_", 12),
    ("xoxb-", 10),
    ("xoxp-", 10),
];

/// How the id of an AWS key starts. Capitals and digits alone follow it, as
/// `asia-northeast1-docker` is a place.
const AWS: &[&str] = &["AKIA", "ASIA"];

/// The capitals and digits that follow one of [`AWS`].
const AWS_REST: usize = 16;

/// How the name of a setting that holds a credential ends, in lowercase and
/// with `_` for `-`.
const NAMES: &[&str] = &[
    "password",
    "passwd",
    "api_key",
    "apikey",
    "secret_key",
    "secretkey",
    "secret_access_key",
    "access_token",
    "accesstoken",
    "auth_token",
    "authtoken",
    "client_secret",
    "clientsecret",
    "_token",
    "_secret",
];

/// Values that are code or stand for one, in lowercase.
const NOT_VALUES: &[&str] = &[
    "bool",
    "change_me",
    "changeme",
    "false",
    "nil",
    "none",
    "null",
    "option",
    "optional",
    "pass",
    "read",
    "redacted",
    "required",
    "str",
    "string",
    "token",
    "true",
    "undefined",
    "write",
];

/// The fewest characters of a credential after its name.
const SHORTEST: usize = 4;

/// The fewest characters after `sk-` that make a token without a digit, as
/// words follow it too: `sk-learn-compatible`.
const WORDLESS: usize = 20;

/// The most characters of an unquoted value that are read.
const LONGEST: usize = 128;

/// Whether `text` seems to hold a credential: a private key, a token of a
/// service that marks them, a password in an address, or a value after a name
/// such as `DB_PASSWORD=`, `"api_key":` or `--password`.
///
/// Code and templates are not values: `password: String`, `$PASSWORD`,
/// `<your password>` and `read_password()`. Where the text may be code or
/// prose, as in `password = secret` or `password: see below`, an unquoted
/// value needs a digit or a symbol, or to end its line after a `:`. Ending
/// its line is not enough after words and a bare `secret:`, as in
/// `Grandma's secret: cinnamon`.
///
/// It is a backstop against keeping one by accident. A credential that looks
/// like any other text, or like code, goes unseen.
#[must_use]
pub fn has_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("-----begin") && lower.contains("private key") {
        return true;
    }
    text.split(|c| !name_char(c)).any(token)
        || in_address(text)
        || after_word(text)
        || assigned(text)
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

fn quote(c: char) -> bool {
    matches!(c, '"' | '\'' | '`')
}

/// Whether `piece`, made of name characters, starts with the id of an AWS key.
fn aws(piece: &str) -> bool {
    AWS.iter().any(|start| {
        piece
            .strip_prefix(start)
            .and_then(|rest| rest.get(..AWS_REST))
            .is_some_and(|id| {
                id.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            })
    })
}

/// Whether `piece`, made of name characters, is a token.
fn token(piece: &str) -> bool {
    if aws(piece) {
        return true;
    }
    TOKENS.iter().any(|(start, fewest)| {
        let Some((head, rest)) = piece.split_at_checked(start.len()) else {
            return false;
        };
        head.eq_ignore_ascii_case(start)
            && rest.len() >= *fewest
            && (*start != "sk-"
                || rest.len() >= WORDLESS
                || rest.contains(|c: char| c.is_ascii_digit()))
    })
}

/// Whether `name` is that of a setting that holds a credential.
fn credential(name: &str) -> bool {
    // Every known end is shorter than this, so a long name costs no more.
    let tail = name.len().saturating_sub(24);
    let Some(tail) = name.get(tail..) else {
        return false;
    };
    let tail = tail.to_ascii_lowercase().replace('-', "_");
    tail == "secret" || NAMES.iter().any(|known| tail.ends_with(known))
}

/// Whether an address holds a password, as `postgres://user:pass@host` does.
fn in_address(text: &str) -> bool {
    text.split("://").skip(1).any(|rest| {
        let end = |c: char| c.is_whitespace() || quote(c) || matches!(c, '/' | '?' | '#');
        let authority = rest.split(end).next().unwrap_or_default();
        authority
            .rsplit_once('@')
            .and_then(|(user, _)| user.split_once(':'))
            // A backslash is that of a pattern that matches addresses.
            .is_some_and(|(_, password)| !password.contains('\\') && literal(password))
    })
}

/// Whether a word says that the next one is a credential: `--password` and
/// `Bearer` do.
fn after_word(text: &str) -> bool {
    text.lines().any(|line| {
        let mut words = line.split_whitespace().peekable();
        while let Some(word) = words.next() {
            let Some(next) = words.peek() else {
                return false;
            };
            let flag = word
                .trim_start_matches(quote)
                .strip_prefix("--")
                .is_some_and(credential);
            let bearer = word
                .trim_start_matches(quote)
                .eq_ignore_ascii_case("bearer");
            let value = bare(next);
            let digit = value.chars().any(|c| c.is_ascii_digit());
            if flag
                && !next.starts_with('-')
                && (digit || next.starts_with(quote))
                && literal(value)
            {
                return true;
            }
            if bearer && digit && value.len() >= 16 && literal(value) {
                return true;
            }
        }
        false
    })
}

/// What a name and its separator are part of.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `PASSWORD=`, as a shell or a `.env` file sets one. Its value is never
    /// code.
    Variable,
    /// `password=`, which code writes too.
    Setting,
    /// `password:`, of YAML, JSON, prose or code.
    Field,
    /// `secret:` after other words, as in `Grandma's secret: cinnamon`.
    Prose,
    /// `password =`, `:=` or `=>`, which is code or prose.
    Code,
}

/// Whether some separator gives a credential's name a value.
fn assigned(text: &str) -> bool {
    let mut from = 0;
    while let Some(found) = text.get(from..).and_then(|rest| rest.find(['=', ':'])) {
        let at = from + found;
        let (before, rest) = text.split_at(at);
        // `==` compares and `::` is a path. Only here is a whole run measured,
        // as all of it is skipped.
        if rest.starts_with("==") || rest.starts_with("::") {
            from = at + rest.len() - rest.trim_start_matches(['=', ':']).len();
            continue;
        }
        let mark = [":=", "=>", "=", ":"]
            .into_iter()
            .find(|mark| rest.starts_with(mark))
            .unwrap_or("=");
        from = at + mark.len();
        let Some((lead, name)) = name_before(before) else {
            continue;
        };
        // In a setting, the value is one whatever it looks like. Elsewhere it
        // may be code or prose.
        let tight = before.ends_with(|c: char| !c.is_whitespace());
        let capitals = !name.contains(char::is_lowercase);
        let kind = match mark {
            "=" if capitals => Kind::Variable,
            "=" if tight => Kind::Setting,
            ":" if !capitals && name.eq_ignore_ascii_case("secret") && follows_words(lead) => {
                Kind::Prose
            },
            ":" => Kind::Field,
            _ => Kind::Code,
        };
        let after = rest.get(mark.len()..).unwrap_or_default();
        if gives(after, name, kind) {
            return true;
        }
    }
    false
}

/// Whether the line that `lead` ends in has a word already.
fn follows_words(lead: &str) -> bool {
    lead.chars()
        .rev()
        .take_while(|&c| c != '\n')
        .any(char::is_alphanumeric)
}

/// The credential's name that `before` ends with, after what leads to it. Only
/// space and a quote may follow it: `(API_KEY): the key` is prose.
fn name_before(before: &str) -> Option<(&str, &str)> {
    let before = before.trim_end_matches([' ', '\t']);
    let before = before.strip_suffix(quote).unwrap_or(before);
    // As in JSON that is itself in a string.
    let before = before.strip_suffix('\\').unwrap_or(before);
    let start = before.trim_end_matches(name_char).len();
    before
        .split_at_checked(start)
        .filter(|(_, name)| credential(name))
}

/// Whether what follows a separator is a credential. A quoted one may start on
/// a later line, an unquoted one may not.
fn gives(after: &str, name: &str, kind: Kind) -> bool {
    let setting = matches!(kind, Kind::Variable | Kind::Setting);
    let same_line = after.trim_start_matches([' ', '\t']);
    let later = same_line.trim_start();
    let escaped = later
        .strip_prefix('\\')
        .filter(|rest| rest.starts_with(quote));
    let later = escaped.unwrap_or(later);
    if later.starts_with(quote) {
        return quoted(later, setting, name);
    }
    if same_line.starts_with(['\r', '\n']) {
        return false;
    }
    let after_at = |at: usize| same_line.get(at + 1..).and_then(|rest| rest.chars().next());
    // A comma before a quote starts the next field of an object, and a quote
    // before a closer ends a string that holds the whole field.
    let ends = |(at, c): (usize, char)| match c {
        ',' => after_at(at).is_some_and(quote),
        '`' => true,
        '"' | '\'' => matches!(after_at(at), Some(')' | ',' | ']' | '}')),
        _ => c.is_whitespace(),
    };
    let end = same_line
        .char_indices()
        .take(LONGEST)
        .find(|&found| ends(found))
        .map(|(at, _)| at);
    let cut = || {
        same_line
            .char_indices()
            .nth(LONGEST)
            .map_or(same_line.len(), |(at, _)| at)
    };
    let (word, rest) = same_line.split_at(end.unwrap_or_else(cut));
    let value = bare(word);
    let given = match kind {
        Kind::Variable => filled(value),
        Kind::Setting | Kind::Field | Kind::Prose | Kind::Code => literal(value),
    };
    if !given {
        return false;
    }
    if setting {
        return true;
    }
    // A statement, as `has_password = !disabled;` is.
    if word.ends_with(';') {
        return false;
    }
    let marked = value
        .chars()
        .any(|c| c.is_ascii_digit() || !(c.is_alphabetic() || in_word(c)));
    // As a line of YAML does, and a sentence or a line of code does not.
    let ends_line = || {
        let rest = rest.trim_start_matches([' ', '\t']);
        word == value
            && !value.ends_with('.')
            && (rest.is_empty() || rest.starts_with(['\r', '\n']))
    };
    marked || kind == Kind::Field && ends_line()
}

/// Whether `c` may be in a word or a name beside letters, as in `don't`.
fn in_word(c: char) -> bool {
    matches!(c, '_' | '.' | '-' | '\'' | '\u{2019}')
}

/// Whether the quoted value at the start of `value` is a credential. It may be
/// in one quote or several, and ends at the first no backslash escapes.
fn quoted(value: &str, setting: bool, name: &str) -> bool {
    let Some(mark) = value.chars().next() else {
        return false;
    };
    let inside = value.trim_start_matches(mark);
    let quotes = value.len() - inside.len();
    // Two quotes are an empty value when the field ends there.
    let ends = |c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '}' | '&');
    if quotes == 2 && (inside.is_empty() || inside.starts_with(ends)) {
        return false;
    }
    // One before a space may close a string that holds the name, as in
    // `grep "TOKEN=" file`, or open a value that starts with one. It is a value
    // when a second quote ends a single word.
    if quotes == 1 && inside.starts_with([' ', '\t']) {
        let end = inside
            .char_indices()
            .take(LONGEST)
            .find(|&(_, c)| c == mark);
        let held = end.and_then(|(end, _)| inside.get(..end)).map(str::trim);
        return held.is_some_and(|held| filled(held) && !held.contains(char::is_whitespace));
    }
    // Three open a value that may start on a later line.
    let inside = if quotes > 2 {
        inside.trim_start()
    } else {
        inside
    };
    // Outside a setting, words without a digit may be what a program shows, as
    // `enterPassword: "Enter password"` is. Not after a bare name such as
    // `password`, unless they are in another script.
    let held = inside.split(mark).next().unwrap_or_default().trim_end();
    let words = held.contains(' ') && !held.contains(|c: char| c.is_ascii_digit());
    let other_script = !held.is_empty() && !held.contains(|c: char| c.is_ascii());
    let exact = NAMES.contains(&name.to_ascii_lowercase().replace('-', "_").as_str());
    if !setting && (other_script || words && (!exact || !held.is_ascii())) {
        return false;
    }
    // A value that is itself such a name says which setting, as in
    // `accessToken = "access_token"`.
    let held = inside.split(mark).next().unwrap_or_default();
    let own = held.to_ascii_lowercase();
    if placeholder(held) || NAMES.contains(&own.as_str()) && own != "password" {
        return false;
    }
    let mut chars = inside.chars();
    for _ in 0..SHORTEST {
        match chars.next() {
            None => return false,
            Some(c) if c == mark => return false,
            Some('\\') => {
                chars.next();
            },
            Some(_) => {},
        }
    }
    true
}

/// `word` without what closes or separates the field around it.
fn bare(word: &str) -> &str {
    let word = word.trim_start_matches(quote);
    word.trim_end_matches(|c| quote(c) || matches!(c, ',' | ';' | ')' | ']' | '}'))
}

/// Whether the unquoted `value` is given: long enough, and nothing that
/// stands for another.
fn filled(value: &str) -> bool {
    value.chars().nth(SHORTEST - 1).is_some()
        && !placeholder(value)
        && !NOT_VALUES.contains(&keyword(value).as_str())
}

/// `value` as a keyword or a name is compared.
fn keyword(value: &str) -> String {
    value.trim_end_matches(['?', '.', '|']).to_ascii_lowercase()
}

/// Whether the unquoted or unwrapped `value` is a credential where it could be
/// code.
fn literal(value: &str) -> bool {
    if !filled(value) || value.starts_with('&') {
        return false;
    }
    // A call, a generic type, an index or a path.
    let path =
        value.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    let named = value.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
    if named
        && ["(", "<", "[", "::", "!("]
            .iter()
            .any(|s| path.starts_with(s))
    {
        return false;
    }
    // A variable named after what it holds, as `user.password`, or such a
    // type, as `SecretString`.
    let word = keyword(value);
    let variable = value.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && !value.contains(|c: char| c.is_ascii_digit())
        && (word.ends_with("password") || credential(&word));
    !(variable || word.ends_with("string"))
}

/// Whether what follows a `$` names a variable: a whole name, PowerShell's
/// `env:NAME`, or a name in one case before a suffix or a path of lowercase
/// words, as in `$DB_PASSWORD-suffix`. A password such as `$Tr0ub4dor&3` or
/// `$winter-Xk9!` is none of these.
fn variable(after: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if !after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        return false;
    }
    let rest = after.trim_start_matches(part);
    if rest.is_empty() {
        return true;
    }
    let name = after.strip_suffix(rest).unwrap_or_default();
    if let Some(scoped) = rest.strip_prefix(':') {
        return name.eq_ignore_ascii_case("env") && scoped.chars().all(part);
    }
    let one_case = !name.contains(|c: char| c.is_ascii_lowercase())
        || name.chars().all(|c| c.is_ascii_lowercase() || c == '_');
    let words = |c: char| c.is_ascii_lowercase() || matches!(c, '-' | '/' | '.' | '_');
    name.len() > 1 && one_case && rest.starts_with(['-', '/', '.']) && rest.chars().all(words)
}

/// Whether `value` stands for one that is filled in elsewhere, or hides it.
fn placeholder(value: &str) -> bool {
    let start = value.get(..9).unwrap_or(value).to_ascii_lowercase();
    if start.starts_with("your-") || start.starts_with("your_") || start == "[redacted" {
        return true;
    }
    if value.ends_with("...") || value.ends_with('…') {
        return true;
    }
    let mut chars = value.chars();
    match (chars.next(), chars.next()) {
        (Some('$'), Some('{' | '(')) => true,
        (Some('$'), Some(_)) => value.get(1..).is_some_and(variable),
        (Some('<'), Some(c)) => c.is_ascii_alphabetic() || c == '|',
        (Some('{'), Some(c)) => c == '{' || c.is_ascii_alphabetic(),
        (Some('%'), Some(c)) => c.is_ascii_alphabetic(),
        // As Swift fills in a string.
        (Some('\\'), Some('(')) => true,
        (Some(first @ ('*' | '.' | 'x' | '•')), _) => {
            value.chars().take(SHORTEST).all(|c| c == first)
        },
        _ => value.starts_with('…'),
    }
}
