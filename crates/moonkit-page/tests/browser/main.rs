//! The scripts in a real browser: `just page-browser`, or
//! `MOONKIT_BROWSER=/path/to/chrome cargo test -p moonkit-page -- --ignored`.
//!
//! Each test's page runs the calls itself and writes their answers down, which
//! the browser prints with `--dump-dom`. The picker's take a real mouse, in
//! `picker.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod devtools;
mod picker;

use {
    moonkit_page::{Action, ElementId, Key, Outcome, Reader, Refusal, Snapshot, Value, scroll_by},
    std::{fs, path::PathBuf, process::Command},
};

/// Runs `scripts` in `html`, one after another, and gives each one's value.
fn run(name: &str, html: &str, scripts: &[&str]) -> Vec<String> {
    let browser = std::env::var_os("MOONKIT_BROWSER").expect("MOONKIT_BROWSER names a browser");
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&dir).unwrap();
    let mut page = format!(
        "<!doctype html><meta charset=utf-8><title>Test</title><body>{html}<script>\n\
         addEventListener('load', () => {{ const out = [];\n\
         // However long the browser takes to start.\n\
         Date.now = () => 0;\n"
    );
    for script in scripts {
        let script = serde_json::to_string(script).unwrap().replace("</", "<\\/");
        page.push_str(&format!("out.push(String((0, eval)({script})));\n"));
    }
    // As hex, so nothing in it is read as HTML.
    page.push_str(
        "const bytes = new TextEncoder().encode(JSON.stringify(out));\n\
         const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');\n\
         document.documentElement.setAttribute('data-out', hex); });</script>",
    );
    let file = dir.join("page.html");
    fs::write(&file, page).unwrap();
    let output = Command::new(browser)
        .args([
            "--headless",
            "--disable-gpu",
            "--no-sandbox",
            "--window-size=800,600",
            "--dump-dom",
        ])
        .arg(format!("--user-data-dir={}", dir.join("profile").display()))
        .arg(format!("file://{}", file.display()))
        .output()
        .unwrap();
    let dom = String::from_utf8_lossy(&output.stdout);
    let (_, rest) = dom
        .split_once("data-out=\"")
        .unwrap_or_else(|| panic!("no answer: {}", String::from_utf8_lossy(&output.stderr)));
    let (hex, _) = rest.split_once('"').unwrap();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    serde_json::from_slice(&bytes).unwrap()
}

fn id(text: &str) -> ElementId {
    text.parse().unwrap()
}

fn fill(text: &str) -> Action {
    Action::Fill {
        text: text.to_owned(),
    }
}

/// Reads the page, does each action, then runs `check`.
fn act(
    name: &str,
    html: &str,
    actions: &[(&str, Action)],
    check: &str,
) -> (Snapshot, Vec<Outcome>, String) {
    let mut reader = Reader::default();
    let read = reader.read();
    let calls: Vec<_> = actions
        .iter()
        .map(|(on, action)| action.on(&reader, id(on)))
        .collect();
    let mut scripts = vec![read.script()];
    scripts.extend(calls.iter().map(moonkit_page::Call::script));
    scripts.push(check);
    let mut answers = run(name, html, &scripts).into_iter();
    let snapshot = answers.next().unwrap();
    let checked = answers.next_back().unwrap();
    let outcomes = answers.collect::<Vec<_>>();
    let snapshot = read.read(&snapshot).unwrap();
    let outcomes = calls
        .into_iter()
        .zip(&outcomes)
        .map(|(call, answer)| call.read(answer).unwrap())
        .collect();
    (snapshot, outcomes, checked)
}

fn done(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Done(_))
}

#[test]
#[ignore = "needs a browser"]
fn reads_what_can_be_used() {
    let html = r#"
        <h1>Join</h1>
        <label>Email <input value="a@b.example"></label>
        <input type=password value=hunter2 aria-label=Password>
        <input autocomplete="section-x cc-number" value=4111 placeholder=Card>
        <input type=checkbox id=t checked><label for=t>Terms</label>
        <select aria-label=Expiry autocomplete=cc-exp-month><option>01<option selected>12 December</select>
        <select aria-label=Size><option>Small<option selected>Large</select>
        <button disabled>Send</button>
        <button style="display:none">Hidden</button>
        <div inert><button>Inert</button></div>
        <a href="/help"><img alt="Help" width=20 height=20></a>
        <div id=host></div>
        <button style="position:absolute;top:3000px">Far</button>
        <script>host.attachShadow({mode:'open'}).innerHTML = '<button>In shadow</button>'</script>"#;
    let (snapshot, ..) = act("reads", html, &[], "0");
    let lines: Vec<String> = snapshot.elements.iter().map(ToString::to_string).collect();
    assert_eq!(lines, [
        r#"[s1e1] textbox "Email" = "a@b.example""#,
        r#"[s1e2] textbox "Password" = (hidden)"#,
        r#"[s1e3] textbox "Card" = (hidden)"#,
        r#"[s1e4] checkbox "Terms", on"#,
        r#"[s1e5] combobox "Expiry" = (hidden)"#,
        r#"[s1e6] combobox "Size" = "Large""#,
        r#"[s1e7] button "Send", disabled"#,
        r#"[s1e8] link "Help""#,
        r#"[s1e9] button "In shadow""#,
        r#"[s1e10] button "Far", out of view"#,
    ]);
    assert!(snapshot.text.starts_with("Join\n"));
    let all = format!("{snapshot}{snapshot:?}");
    assert!(!all.contains("hunter2") && !all.contains("4111"));
    assert_eq!(snapshot.elements[1].value, Some(Value::Secret));
}

#[test]
#[ignore = "needs a browser"]
fn clicks_only_what_a_person_could() {
    let html = r#"
        <button onclick="this.dataset.hit = 1" id=a>A</button>
        <button onclick="this.dataset.hit = 1" id=b style="position:absolute;top:3000px">B</button>
        <button onclick="this.dataset.hit = 1" id=c style="position:absolute;top:200px">C</button>
        <button id=d disabled>D</button>
        <button id=e onclick="this.remove()">E</button>
        <input id=f value=mine style="position:absolute;top:205px;left:40px">
        <div style="position:absolute;top:190px;width:300px;height:60px;background:red">Cookies</div>"#;
    let click = Action::Click;
    let steps = [
        ("s1e1", click.clone()),
        ("s1e3", click.clone()),
        ("s1e4", click.clone()),
        ("s1e2", click.clone()),
        ("s1e5", click.clone()),
        ("s1e5", click.clone()),
        ("s1e9", click.clone()),
        ("s2e1", click),
        ("s1e6", fill("other")),
        ("s1e6", Action::Press { key: Key::Enter }),
        ("s1e6", Action::Locate),
    ];
    let check = "[a, b, c].map((one) => one.dataset.hit || 0).join() + f.value";
    let (_, outcomes, hit) = act("clicks", html, &steps, check);
    let by = "div Cookies".to_owned();
    let stale = Outcome::Refused(Refusal::Stale);
    assert!(done(&outcomes[0]));
    let covered = Outcome::Refused(Refusal::Covered { by });
    assert_eq!(outcomes[1], covered);
    assert_eq!(outcomes[2], Outcome::Refused(Refusal::Disabled));
    assert!(done(&outcomes[3]), "scrolled to it");
    assert!(done(&outcomes[4]));
    assert_eq!(outcomes[5..8], [stale.clone(), stale.clone(), stale]);
    assert!(outcomes[8..].iter().all(|outcome| *outcome == covered));
    assert_eq!(hit, "1,1,0mine");
}

#[test]
#[ignore = "needs a browser"]
fn fills_as_a_person_types() {
    // As React does, the page hides the value it set itself: only a change
    // through the prototype's setter is heard as new.
    let html = r#"
        <form onsubmit="event.preventDefault(); this.dataset.sent = name_.value">
          <input id=name_><button>Send</button></form>
        <select id=size><option value=s>Small<option value=l>Large</select>
        <div id=rich contenteditable>old</div>
        <input readonly value=fixed>
        <script>
          let last = name_.value; const heard = [];
          const own = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
          Object.defineProperty(name_, 'value', { get() { return own.get.call(this); }, set(v) { last = v; own.set.call(this, v); } });
          name_.addEventListener('input', () => { if (name_.value !== last) heard.push(name_.value); });
          size.addEventListener('change', () => heard.push(size.value));
          rich.addEventListener('input', () => heard.push(rich.innerText));
        </script>"#;
    let steps = [
        ("s1e1", fill("Ada \"<b>\"")),
        ("s1e1", Action::Press { key: Key::Enter }),
        ("s1e3", fill("Large")),
        ("s1e3", fill("Huge")),
        ("s1e4", fill("new")),
        ("s1e5", fill("other")),
        ("s1e2", fill("other")),
    ];
    let check = "JSON.stringify([heard, document.forms[0].dataset.sent])";
    let (_, outcomes, heard) = act("fills", html, &steps, check);
    assert!([0, 1, 2, 4].iter().all(|at| done(&outcomes[*at])));
    assert_eq!(outcomes[3], Outcome::Refused(Refusal::NoSuchOption));
    assert_eq!(outcomes[5], Outcome::Refused(Refusal::NotEditable));
    assert_eq!(outcomes[6], Outcome::Refused(Refusal::NotEditable));
    assert_eq!(heard, r#"[["Ada \"<b>\"","l","new"],"Ada \"<b>\""]"#);
}

#[test]
#[ignore = "needs a browser"]
fn reads_the_text_in_shadow_roots() {
    let html = r#"<p>Outside</p><div id=a></div><div style="display:none"><div id=b></div></div>
        <div id=c><i>Slotted</i></div>
        <div id=e style="visibility:hidden"></div>
        <script>
          const fill = (host, html) => { host.attachShadow({ mode: 'open' }).innerHTML = html; };
          fill(a, '<style>p { color: red }</style>Loose<h2>Plans</h2><p hidden>Not shown</p><div id=d></div>');
          fill(a.shadowRoot.querySelector('#d'), '<div style="display:contents"><p>Deep</p></div>');
          fill(b, '<p>Not drawn</p>');
          fill(e, 'Not seen<div style="display:contents">Not seen<b style="visibility:visible">Shown again</b></div>');
          fill(c, '<p>Around <slot></slot></p>');
        </script>"#;
    let (snapshot, ..) = act("shadows", html, &[], "0");
    for shown in [
        "Outside",
        "Loose",
        "Plans",
        "Deep",
        "Around",
        "Slotted",
        "Shown again",
    ] {
        assert_eq!(
            snapshot.text.matches(shown).count(),
            1,
            "{shown}: {}",
            snapshot.text
        );
    }
    for hidden in ["Not", "color"] {
        assert!(
            !snapshot.text.contains(hidden),
            "{hidden}: {}",
            snapshot.text
        );
    }
}

#[test]
#[ignore = "needs a browser"]
fn an_emoji_where_text_is_cut_does_not_lose_the_answer() {
    // The page's text is cut at 8000 UTF-16 units, a name at 400, and what
    // covers an element at 80: each falls in the middle of an emoji here.
    let html = r#"<style>body { margin: 0 }</style><p id=long></p><button id=named>Named</button>
        <button id=under style="position:absolute;top:0;left:0">Under</button>
        <div id=over style="position:absolute;top:0;left:0;width:790px;height:300px;overflow:hidden"></div>
        <script>
          named.setAttribute('aria-label', 'n'.repeat(399) + '\u{1f525}');
          over.textContent = 'o'.repeat(79) + '\u{1f525}';
          long.textContent = 'x'.repeat(7999) + '\u{1f525}';
          document.title = 'Lone \ud83d half';
        </script>"#;
    // The browser prints nothing of a page that still holds half an emoji.
    let clear = "document.title = ''";
    let (snapshot, outcomes, _) = act("emoji", html, &[("s1e2", Action::Locate)], clear);
    assert_eq!(snapshot.title, "Lone half");
    assert!(snapshot.text.starts_with("xxx"));
    assert!(snapshot.elements[0].name.starts_with("nnn"));
    let by = format!("div {}\u{2026}", "o".repeat(79));
    assert_eq!(outcomes[0], Outcome::Refused(Refusal::Covered { by }));
}

#[test]
#[ignore = "needs a browser"]
fn enter_presses_the_button_it_is_on() {
    let html = r#"
        <form id=one>
          <input type=submit value=Delete><input type=submit value=Save>
          <input type=button value=Preview><input aria-label=Name></form>
        <button form=two>Linked</button>
        <form id=two><input aria-label=Other><input type=submit value=Later></form>
        <form id=three><input aria-label=Third><input type=image alt=Go width=20 height=20><button>Last</button></form>
        <script>
          const heard = [];
          document.addEventListener('click', (e) => heard.push(e.target.value || e.target.alt || e.target.innerText));
          document.addEventListener('submit', (e) => { e.preventDefault(); heard.push('sent ' + e.target.id); });
        </script>"#;
    let enter = Action::Press { key: Key::Enter };
    let steps = ["s1e2", "s1e3", "s1e4", "s1e6", "s1e8"].map(|on| (on, enter.clone()));
    let (_, outcomes, heard) = act("enter", html, &steps, "JSON.stringify(heard)");
    assert!(outcomes.iter().all(done), "{outcomes:?}");
    assert_eq!(
        heard,
        r#"["Save","sent one","Preview","Delete","sent one","Linked","sent two","Go","sent three"]"#
    );
}

#[test]
#[ignore = "needs a browser"]
fn scrolls_to_what_a_panel_or_a_header_hides() {
    let html = r#"<style>body { margin: 0 }</style>
        <div style="position:fixed;top:0;left:0;width:100%;height:60px;background:red">Header</div>
        <div style="height:300px"></div>
        <button onclick="this.dataset.hit = 1" id=under>Under the header</button>
        <div style="height:150px;width:300px;overflow:auto">
          <div style="height:400px"></div><button onclick="this.dataset.hit = 1" id=item>Item</button></div>
        <div style="height:3000px"></div>
        <script>scrollTo(0, 290)</script>"#;
    let steps = [("s1e2", Action::Click), ("s1e1", Action::Locate)];
    let check = "scrollTo(0, 290); [item.dataset.hit, under.getBoundingClientRect().top].join()";
    let (_, outcomes, hit) = act("panels", html, &steps, check);
    assert!(outcomes.iter().all(done), "{outcomes:?}");
    assert_eq!(hit, "1,10", "the header is over it where the page was");

    let (_, outcomes, hit) = act(
        "header",
        html,
        &[("s1e1", Action::Click)],
        "under.dataset.hit",
    );
    assert!(outcomes.iter().all(done), "{outcomes:?}");
    assert_eq!(hit, "1");
}

#[test]
#[ignore = "needs a browser"]
fn a_field_keeps_what_it_holds_when_it_does_not_take_the_text() {
    let html = r#"
        <input type=number value=5><input type=date value=2026-01-02>
        <input type=color value=#112233><input type=range value=30>
        <script>
          const heard = [];
          document.addEventListener('input', (e) => heard.push(e.target.type));
        </script>"#;
    let steps = [
        ("s1e1", fill("1,000")),
        ("s1e2", fill("Jan 3 2026")),
        ("s1e3", fill("reddish")),
        ("s1e4", fill("200")),
    ];
    let check = "JSON.stringify([Array.from(document.querySelectorAll('input'), (one) => one.value), heard])";
    let (_, outcomes, held) = act("refused-values", html, &steps, check);
    let invalid = Outcome::Refused(Refusal::InvalidValue);
    assert!(
        outcomes.iter().all(|outcome| *outcome == invalid),
        "{outcomes:?}"
    );
    assert_eq!(held, r##"[["5","2026-01-02","#112233","30"],[]]"##);

    let steps = [
        ("s1e1", fill("1000")),
        ("s1e2", fill("")),
        ("s1e3", fill("#AABBCC")),
        ("s1e4", fill("40")),
    ];
    let (_, outcomes, held) = act("taken-values", html, &steps, check);
    assert!(outcomes.iter().all(done), "{outcomes:?}");
    assert_eq!(
        held,
        r##"[["1000","","#aabbcc","40"],["number","date","color","range"]]"##
    );
}

#[test]
#[ignore = "needs a browser"]
fn scrolls_by_what_it_is_told() {
    let scroll = scroll_by(0, 250);
    let answers = run("scrolls", "<div style=height:3000px></div>", &[
        scroll.script()
    ]);
    assert_eq!(scroll.read(&answers[0]).unwrap().y(), 250.);
}

#[test]
#[ignore = "needs a browser"]
fn a_secret_stays_one_when_the_page_shows_it() {
    let html = r#"
        <input type=password autocomplete=off value=hunter2 id=field aria-label=Mine>
        <button onclick="field.type = 'text'">Show</button>
        <input name=cardNumber value=4111><label>Security code <input value=987></label>
        <input id=otp value=123456><input aria-label="API key" value=sk-1>
        <b id=by>Card number</b><input aria-labelledby="none by" value=4222>
        <input aria-label="Discard notes" value=plain>"#;
    let mut reader = Reader::default();
    let first = reader.read();
    let show = Action::Click.on(&reader, id("s1e2"));
    let second = reader.read();
    let answers = run("shown-secret", html, &[
        first.script(),
        show.script(),
        "field.type",
        second.script(),
    ]);
    assert_eq!(answers[2], "text", "the page shows it");
    let snapshot = second.read(&answers[3]).unwrap();
    let values: Vec<_> = snapshot
        .elements
        .iter()
        .filter_map(|element| element.value.clone())
        .collect();
    let mut expected = vec![Value::Secret; 6];
    expected.push(Value::Shown("plain".to_owned()));
    assert_eq!(values, expected);
}

#[test]
#[ignore = "needs a browser"]
fn a_frame_in_a_button_does_not_get_its_click() {
    let html = r#"
        <button aria-label=Continue style="width:200px;height:100px;padding:0">
          <iframe srcdoc="<button>Authorize</button>" style="width:200px;height:100px;border:0"></iframe></button>
        <button aria-label=Fine style="width:200px;height:100px"><b>Fine</b></button>"#;
    let steps = [
        ("s1e1", Action::Locate),
        ("s1e1", Action::Click),
        ("s1e2", Action::Locate),
    ];
    let (_, outcomes, _) = act("frames", html, &steps, "0");
    let by = "iframe".to_owned();
    let covered = Outcome::Refused(Refusal::Covered { by });
    assert_eq!(outcomes[..2], [covered.clone(), covered]);
    assert!(done(&outcomes[2]));
}

#[test]
#[ignore = "needs a browser"]
fn a_page_cannot_pass_for_the_one_that_was_read() {
    let mut reader = Reader::default();
    let _ = reader.read();
    let fill = fill("private").on(&reader, id("s1e1"));
    // It can guess the number, and what a reader of its own would say.
    let other = Reader::default().read();
    let fake = "window.__moonkitPage = { snapshot: 1, elements: [field] }; 0";
    let answers = run("fakes", "<input id=field>", &[
        fake,
        fill.script(),
        other.script(),
        fill.script(),
        "field.value",
    ]);
    let stale = r#"{"refused":{"why":"stale"}}"#;
    assert_eq!(answers[1], stale);
    assert_eq!(answers[3], stale, "nor is another reader's snapshot");
    assert_eq!(answers[4], "");
}

#[test]
#[ignore = "needs a browser"]
fn an_action_nobody_waits_for_any_more_is_not_done() {
    let mut reader = Reader::default();
    let read = reader.read();
    let click = Action::Click.on(&reader, id("s1e1"));
    let html = "<button onclick='window.paid = (window.paid || 0) + 1'>Pay</button>";
    let answers = run("late", html, &[
        read.script(),
        click.script(),
        "Date.now = () => 8e15; 0",
        click.script(),
        "window.paid",
    ]);
    assert!(answers[1].contains("done"), "{}", answers[1]);
    assert_eq!(answers[3], r#"{"refused":{"why":"too_late"}}"#);
    assert_eq!(answers[4], "1");
}

#[test]
#[ignore = "needs a browser"]
fn an_action_the_page_holds_up_past_its_time_is_not_done() {
    let html = "<button>Pay</button><input aria-label=Name><select aria-label=Size>\
                <option>S<option>L</select><div contenteditable aria-label=Note>old</div>\
                <form onsubmit='window.sent = true; return false'><input aria-label=Card></form>";
    // A page without a window hears no focus of its own.
    let busy = "const hold = () => { Date.now = () => 8e15; }; \
                HTMLElement.prototype.focus = hold; \
                for (const kind of ['mousedown', 'keydown']) document.addEventListener(kind, hold); \
                document.addEventListener('click', () => { window.paid = true; }); 0";
    let mut reader = Reader::default();
    let read = reader.read();
    let actions = [
        ("s1e1", Action::Click),
        ("s1e2", fill("Ada")),
        ("s1e3", fill("L")),
        ("s1e4", fill("new")),
        ("s1e5", Action::Press { key: Key::Enter }),
    ]
    .map(|(element, action)| action.on(&reader, id(element)));
    let mut scripts = vec![read.script(), busy];
    for action in &actions {
        scripts.extend(["Date.now = () => 0; 0", action.script()]);
    }
    scripts.push(
        "[window.paid, window.sent, document.querySelector('input').value, \
         document.querySelector('select').value, \
         document.querySelector('[contenteditable]').textContent].join()",
    );
    let answers = run("held", html, &scripts);
    for at in 0..actions.len() {
        assert_eq!(
            answers[3 + 2 * at],
            r#"{"refused":{"why":"too_late"}}"#,
            "{at}"
        );
    }
    assert_eq!(answers.last().unwrap(), ",,,S,old");
}

#[test]
#[ignore = "needs a browser"]
fn a_page_cannot_hide_behind_the_names_it_gives() {
    let names = |names: &str| -> String {
        names
            .split(' ')
            .map(|name| format!("<input type=hidden name={name}>"))
            .collect()
    };
    // The document answers with these by name.
    let document: String = "body title querySelectorAll scrollingElement documentElement \
                            elementFromPoint getElementById"
        .split(' ')
        .map(|name| format!("<img name={name}>"))
        .collect();
    let form = names(
        "matches type shadowRoot getAttribute localName isContentEditable labels title alt \
         placeholder querySelector closest checkVisibility getBoundingClientRect innerText \
         parentElement parentNode getRootNode getClientRects childNodes contains nodeType host \
         isConnected scrollIntoView dispatchEvent focus requestSubmit",
    );
    let html = format!(
        "{document}<form tabindex=0 onclick='window.clicked = true' \
         onsubmit='window.sent = true; return false'>It costs 900 \
         <input aria-label=Name>{form}</form>"
    );
    let (snapshot, outcomes, checked) = act(
        "clobbers",
        &html,
        &[
            ("s1e1", Action::Click),
            ("s1e2", fill("Ada")),
            ("s1e2", Action::Press { key: Key::Enter }),
        ],
        "[window.clicked, window.sent, document.querySelector.call(document, '[aria-label]').value].join()",
    );
    assert_eq!(snapshot.title, "Test");
    assert!(snapshot.text.contains("It costs 900"), "{}", snapshot.text);
    let lines: Vec<String> = snapshot.elements.iter().map(ToString::to_string).collect();
    assert_eq!(lines, [
        r#"[s1e1] form "It costs 900""#,
        r#"[s1e2] textbox "Name""#
    ]);
    assert!(outcomes.iter().all(done), "{outcomes:?}");
    assert_eq!(checked, "true,true,Ada");
}

#[test]
#[ignore = "needs a browser"]
fn long_text_says_it_was_cut() {
    // Cleaning takes the double spaces, so what is left is under the limit.
    let html = "<pre id=long></pre><div id=host></div><input id=field aria-label=Long>
        <script>
          long.textContent = 'word  '.repeat(4000);
          field.value = 'x'.repeat(500);
        </script>";
    let (snapshot, ..) = act("long", html, &[], "0");
    assert!(snapshot.text.chars().count() < 8000);
    assert!(snapshot.text.ends_with('\u{2026}'));
    assert!(
        matches!(&snapshot.elements[0].value, Some(Value::Shown(text)) if text.ends_with('\u{2026}'))
    );

    // Text that just fills the limit, and more in a shadow root.
    let html = "<pre id=long></pre><div id=host></div>
        <script>
          long.textContent = 'x'.repeat(8000);
          host.attachShadow({ mode: 'open' }).innerHTML = '<p>More</p>';
        </script>";
    let (snapshot, ..) = act("long-shadow", html, &[], "0");
    assert!(snapshot.text.ends_with("x\u{2026}"));

    let (snapshot, ..) = act("short", "<p>All of it</p>", &[], "0");
    assert_eq!(snapshot.text, "All of it");
}

#[test]
#[ignore = "needs a browser"]
fn a_link_that_wraps_is_clicked_on_one_of_its_lines() {
    let html = r##"<p style="width:300px;font:16px/20px monospace;margin:0">aaaaaaaaaaaaaaaaaaaaaaaa
        <a href="#x" onclick="this.dataset.hit = 1" id=wraps>link go</a> bbbb</p>"##;
    let steps = [("s1e1", Action::Locate), ("s1e1", Action::Click)];
    let check = "[wraps.getClientRects().length, wraps.dataset.hit].join()";
    let (_, outcomes, hit) = act("wraps", html, &steps, check);
    assert!(outcomes.iter().all(done), "{outcomes:?}");
    assert_eq!(hit, "2,1");
    let Outcome::Done(rect) = &outcomes[0] else {
        panic!("not found");
    };
    assert!(rect.height() < 30., "one line, whose middle is the link");
}

#[test]
#[ignore = "needs a browser"]
fn a_list_picks_the_option_that_was_named() {
    let html =
        "<select id=list><option value=x>One<option value=x>Two<option value=y>Three</select>";
    let (_, outcomes, picked) = act(
        "same-value",
        html,
        &[("s1e1", fill("Two"))],
        "list.selectedOptions[0].label",
    );
    assert!(done(&outcomes[0]));
    assert_eq!(picked, "Two");
}

#[test]
#[ignore = "needs a browser"]
fn what_is_in_closed_details_cannot_be_used() {
    let html = "<details><summary>More</summary><button>Inside</button></details>
        <details open id=open><summary>Less</summary><button>Shown</button></details>";
    let mut reader = Reader::default();
    let read = reader.read();
    let click = Action::Click.on(&reader, id("s1e3"));
    let close = "document.getElementById('open').open = false";
    let answers = run("details", html, &[read.script(), close, click.script()]);
    let names: Vec<_> = read
        .read(&answers[0])
        .unwrap()
        .elements
        .into_iter()
        .map(|element| element.name)
        .collect();
    assert_eq!(names, ["More", "Less", "Shown"]);
    let click = click.read(&answers[2]).unwrap();
    assert_eq!(click, Outcome::Refused(Refusal::Hidden), "closed since");
}

#[test]
#[ignore = "needs a browser"]
fn a_list_is_named_without_its_options() {
    let html = "<label>Size <select><option>Small<option>Large</select> of shirt</label>
        <label>Sign in with <span><select><option>Password<option>Email</select></span></label>
        <label>Color <b hidden>Old name</b><i style='visibility:hidden'>Older</i><select><option>Red</select></label>
        <label for=month style='display:none'>Card number</label><select id=month><option>4111</select>";
    let (snapshot, ..) = act("list-name", html, &[], "0");
    let lines: Vec<String> = snapshot.elements.iter().map(ToString::to_string).collect();
    assert_eq!(lines, [
        r#"[s1e1] combobox "Size of shirt" = "Small""#,
        r#"[s1e2] combobox "Sign in with" = "Password""#,
        r#"[s1e3] combobox "Color" = "Red""#,
        r#"[s1e4] combobox "Card number" = (hidden)"#,
    ]);
}

#[test]
#[ignore = "needs a browser"]
fn a_very_tall_page_is_read() {
    let html = "<div style=height:15000000px></div><button>End</button>";
    let (snapshot, ..) = act("tall", html, &[], "0");
    assert!(snapshot.size.height() > 15_000_000.);
    assert_eq!(snapshot.elements[0].name, "End");
}
