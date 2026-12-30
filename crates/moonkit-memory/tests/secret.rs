//! What is taken for a credential, and what is not.

use moonkit_memory::{Unsafe, check, has_secret};

#[test]
fn secrets_are_refused() {
    // Split, so that no scanner takes them for real ones.
    for (start, rest) in [
        // Keys and marked tokens.
        ("-----BEGIN OPENSSH ", "PRIVATE KEY----- b3BlbnNz"),
        ("token is ghp", "_abcdefghijklmnopqrstuvwxyz0123"),
        ("https://ghp", "_abcdefghijklmnopqrstuvwxyz0123@github.com"),
        ("export OPENAI=sk", "-proj-abcdefghijklmnopqrstuvwx"),
        ("maps AIz", "aSyA0123456789abcdefghijklmnopqrstu"),
        ("jwt eyJhbGci", "OiJIUzI1NiJ9.e30.x"),
        ("stripe sk_li", "ve_0123456789abcdef"),
        ("aws AKI", "AABCDEFGHIJKLMNOP"),
        ("aws ASI", "AABCDEFGHIJKLMNOP"),
        // Settings.
        ("PASS", "WORD=hunter22"),
        ("PASS", "WORD=correct.horse"),
        ("DB_PASS", "WORD=hunter22"),
        ("DB_PASS", "WORD: hunter22"),
        ("PASS", "WORD = hunter22"),
        ("PASS", "WORD =hunter22"),
        ("DB_PASS", "WORD = correcthorse"),
        ("AWS_SECRET_ACCESS", "_KEY=wJalrXUtnFEMI/K7MDENG"),
        ("GITHUB_TO", "KEN=abcd1234"),
        ("SEC", "RET=abcd1234"),
        ("pass", "word=hunter22"),
        ("pass", "word=ab,cdefgh"),
        ("pass", "word=!@#$%^"),
        ("pass", "word=p\u{e4}ssw\u{f6}rd"),
        ("pass", "word = hunter22"),
        ("pass", "word := hunter22"),
        ("api_", "key: 'abcd1234'"),
        ("x-api-", "key: abcd1234"),
        // Capitals are never code.
        ("PASS", "WORD=MyStrongPassword"),
        ("PASS", "WORD=Summer(2024)"),
        ("PASS", "WORD=abc<1234"),
        ("PASS", "WORD=$Tr0ub4dor&3"),
        ("PASS", "WORD=$P@ssw0rd"),
        ("PASS", "WORD=$winter-Xk9!q72Lm"),
        ("PASS", "WORD=$SUMMER2024-Xk9!q7"),
        ("PASS", "WORD=\"$USER:hunter22\""),
        ("pass", "word=MyStrongPassword"),
        ("pass", "word: \"correct horse battery\""),
        ("db_pass", "word: \"s3cret pass\""),
        ("PASS", "WORD=\" hunter22\""),
        ("pass", "word: ' hunter22 '"),
        // YAML.
        ("pass", "word: Ab1!@#$%"),
        ("pass", "word: correcthorse"),
        ("db_pass", "word: hunter22"),
        ("db_pass", "word: correcthorse\nhost: db"),
        // A bare secret is prose only after other words on its line.
        ("sec", "ret: correcthorse"),
        ("  - sec", "ret: correcthorse"),
        ("host: db\nsec", "ret: correcthorse\nport: 1"),
        ("the sec", "ret: hunter22"),
        ("SEC", "RET: correcthorse"),
        ("client_sec", "ret: correcthorse"),
        // Quoted.
        ("PASS", "WORD=\"correct horse battery\""),
        ("pass", r#"word = "correcthorse""#),
        ("pass", r#"word := "hunter22""#),
        ("pass", r#"word="a\"bcdefgh""#),
        ("pass", r#"word="""hunter22""""#),
        ("pass", r#"word=""hunter22"""#),
        ("PASS", "WORD = '''hunter22'''"),
        ("PASS", "WORD=\"\"\"\nhunter22\n\"\"\""),
        ("PASS", "WORD = \"\"\"\nhunter22\n\"\"\""),
        ("pass", "word=''' hunter22 '''"),
        // JSON.
        (r#"{"pass"#, r#"word":"hunter22"}"#),
        (r#""pass"#, r#"word" : "hunter22""#),
        (r#""db_pass"#, r#"word": "hunter22""#),
        (r#"{"user":"bob","pass"#, r#"word":"hunter22"}"#),
        (r#"{"a":1,"api_"#, r#"key":"abcd1234","b":2}"#),
        (r#"{"pass"#, r#"word":"a\"bcdefgh"}"#),
        (r#"{\"pass"#, r#"word\":\"hunter22\"}"#),
        (r#"{"access"#, r#"Token": "abcd1234"}"#),
        // Addresses, flags and headers.
        ("https://x.test/?user=bob&pass", "word=hunter22"),
        ("postgres://admin:hunt", "er22@db.test/app"),
        ("mysql --pass", "word hunter22 -h db"),
        ("Authorization: Bear", "er abc123def456ghi789"),
    ] {
        let text = format!("{start}{rest}");
        assert!(has_secret(&text), "{text}");
        assert_eq!(check(&text, &[]), Err(Unsafe::Secret), "{text}");
    }
}

#[test]
fn code_templates_and_prose_are_not_secrets() {
    for text in [
        "sk-learn",
        "ghp_short",
        "akimbo",
        "Deploys to asia-northeast1-docker.pkg.dev/shop",
        "GCP bucket asia-southeast1-backups",
        "ASIA-PACIFIC-PARTNERSHIPS",
        "Works on Asia-Pacific-partnerships",
        "-----BEGIN CERTIFICATE-----",
        // Nothing, or too little, is given.
        "password=",
        "PASSWORD = x",
        "DB_PASSWORD=\nDB_HOST=localhost",
        "password:\n  see the vault",
        r#"password="""#,
        r#"password=""&user=bob"#,
        r#"password="" disables password login"#,
        "PASSWORD='' disables password login",
        r#"password = "" disables password login"#,
        r#"password: "" disables password login"#,
        r#"{"password":"","user":"bob"}"#,
        r#"{"user":"bob","password":""}"#,
        // Code.
        "has_api_key: bool,",
        r#"{"has_password":false,"name":"bob"}"#,
        "struct Login { password: String }",
        "    password: String,\n    token: u32,",
        "password: None,",
        "password: Option<String>,",
        "password: SecretString",
        "fn login(password: &str)",
        "let password = read_password()?;",
        "password=read_password()",
        "password: hash(input),",
        "let password = input;",
        "password = correcthorse",
        "Login { password: password, api_key: config.api_key }",
        "connect(user=user, password=password)",
        "password: process.env.DB_PASSWORD,",
        "if password == expected {}",
        "if password != expected {}",
        "Password::new(value)",
        // Templates.
        "PASSWORD=$DB_PASSWORD",
        "API_KEY=${API_KEY}",
        "PASSWORD=$DB_PASSWORD-suffix",
        r#"PASSWORD="$DB_PASSWORD/suffix""#,
        "$password = $env:DB_PASSWORD",
        "PASSWORD=$env:DB_PASSWORD",
        "password=<your password>",
        r#"password: "{{ vault.db }}""#,
        r#"api_key = "<your key>""#,
        "PASSWORD=********",
        "GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}",
        "postgres://user:password@localhost/app",
        "postgres://app:${DB_PASSWORD}@db/app",
        "curl -H 'Authorization: Bearer $TOKEN'",
        "Authorization: Bearer <token>",
        r#"echo "VERCEL_TOKEN=" >> "$GITHUB_ENV""#,
        r#"grep -q "^GITHUB_TOKEN=" .env"#,
        r#"export TRELLO_TOKEN="your-token""#,
        r##"# app_token = "xapp-...""##,
        r#""webhook_secret": "[REDACTED]""#,
        r"BOOTSTRAP_SECRET='\(bootstrapSecret)'",
        "https://user:pass@api.example.com",
        "`secret = true` makes a password field",
        "|value: &str, secret: bool| {",
        r#"enterPassword: "Enter password","#,
        "apiKey: \"API \u{91d1}\u{9470}\",",
        "invalidPassword: \"\u{5bc6}\u{78bc}\u{7121}\u{6548}\",",
        "  id-token: write",
        r#""eos_token": "<|im_end|>","#,
        r#"const API_KEY: &str = "api_key";"#,
        "courier_auth_token: CHANGE_ME",
        r#"fs::write(path, "SECRET=1").unwrap();"#,
        "let has_password = !config.auth.disabled;",
        "dict(os.environ, SCHEDULER_TOKEN=token)",
        r"sed 's|https://[^:]*:\([^@]*\)@.*|\1|'",
        // Prose.
        "password: stored in Keychain",
        "Grandma's secret: cinnamon",
        "The secret: don't stir it",
        "Favourite game is Secret: Hitler",
        "Gemini tests (GEMINI_API_KEY): system prompt",
        "use the --password flag",
        "Bearer authentication is used",
    ] {
        assert!(!has_secret(text), "{text}");
    }
}

#[test]
fn a_long_run_of_separators_is_checked_in_one_pass() {
    // Reading the rest of the text at each one would take minutes.
    for part in [
        ":",
        "=",
        "=)",
        "a:",
        ":=",
        "=:",
        "=>",
        "\"=",
        "password=",
        "password:x;",
        "secret:x ",
        "secret: correct ",
        "-secret:",
        "password: ",
        "://",
        "--password ",
    ] {
        let text = part.repeat((1 << 20) / part.len());
        let _ = has_secret(&text);
    }
}

#[test]
fn a_short_token_is_refused_but_words_after_sk_are_not() {
    // Split, so that no scanner takes them for real ones.
    for (start, rest) in [
        ("sk", "-abc1efghijkl"),
        ("ghp", "_abc1efghijkl"),
        ("glpat", "-abc1efghijkl"),
    ] {
        let text = format!("{start}{rest}");
        assert!(has_secret(&text), "{text}");
    }
    assert!(!has_secret("sk-learn-compatible"));
}
