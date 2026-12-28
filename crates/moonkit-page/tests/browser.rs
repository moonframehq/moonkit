//! The scripts in a real browser: `just page-browser`, or
//! `MOONKIT_BROWSER=/path/to/chrome cargo test -p moonkit-page -- --ignored`.
//!
//! Each test's page runs the calls itself and writes their answers down, which
//! the browser prints with `--dump-dom`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use {
    moonkit_page::{
        Action, ElementId, Key, Outcome, Reader, Refusal, Snapshot, Value, picker, scroll_by,
    },
    std::{fs, path::PathBuf, process::Command},
};

/// Runs `scripts` in `html`, one after another, and gives each one's value.
fn run(name: &str, html: &str, scripts: &[&str]) -> Vec<String> {
    let browser = std::env::var_os("MOONKIT_BROWSER").expect("MOONKIT_BROWSER names a browser");
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&dir).unwrap();
    let mut page = format!(
        "<!doctype html><meta charset=utf-8><title>Test</title><body>{html}<script>\n\
         addEventListener('load', () => {{ const out = [];\n"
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
    let read = Reader::default().read();
    let calls: Vec<_> = actions
        .iter()
        .map(|(on, action)| action.on(id(on)))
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
fn a_picked_selector_finds_its_element() {
    let ids = [
        "go",
        "1st",
        "-",
        ":r1:",
        "a\u{a0}b",
        "a  b ",
        "\u{e9}t\u{e9}",
        "x\u{200b}\u{1f525}",
        "a\\\"b",
    ];
    let pick = "(() => { const b = document.body.firstElementChild; b.id = ID; posted.length = 0;
        const at = { bubbles: true, cancelable: true, clientX: 15, clientY: 15 };
        for (const n of ['mousedown', 'mouseup', 'click']) b.dispatchEvent(new MouseEvent(n, at)); return posted[0]; })()";
    let start = format!(
        "window.posted = []; window.ipc = {{ postMessage: (m) => posted.push(m) }}; {}",
        picker::start([])
    );
    let picks = ids.map(|id| {
        let id = serde_json::to_string(id).unwrap();
        let found = "((m) => m && document.querySelector(JSON.parse(m).target.selector) === document.body.firstElementChild ? m : 'lost: ' + m)";
        format!("{found}({})", pick.replace("ID", &id))
    });
    let mut scripts = vec![start.as_str()];
    scripts.extend(picks.iter().map(String::as_str));
    for (id, answer) in ids
        .iter()
        .zip(&run("selectors", "<button>Go</button>", &scripts)[1..])
    {
        assert!(picker::Report::parse(answer).is_some(), "{id:?}: {answer}");
        assert!(answer.contains('#'), "{id:?} is used: {answer}");
    }
}

#[test]
#[ignore = "needs a browser"]
fn picks_scrolls_and_leaves_no_trace() {
    let html = "<button id=go onclick=\"document.title = 'clicked'\">Go</button><div style=height:3000px></div>";
    let start = format!(
        "window.posted = []; window.ipc = {{ postMessage: (m) => posted.push(m) }}; {}",
        picker::start([])
    );
    let press = "(() => { const r = go.getBoundingClientRect(); const at = { bubbles: true, cancelable: true, clientX: r.x + 5, clientY: r.y + 5 }; \
                 for (const n of ['mousedown', 'mouseup', 'click']) go.dispatchEvent(new MouseEvent(n, at)); return posted[0]; })()";
    let scroll = scroll_by(0, 250);
    let answers = run("picks", html, &[
        &start,
        press,
        picker::stop(),
        scroll.script(),
        "document.title + document.documentElement.children.length",
    ]);
    let Some(picker::Report::Picked { anchor, shot }) = picker::Report::parse(&answers[1]) else {
        panic!("not a pick: {}", answers[1]);
    };
    assert!(shot.is_some());
    assert!(matches!(anchor, moonkit_page::Anchor::Element { selector, .. } if selector == "#go"));
    assert_eq!(scroll.read(&answers[3]).unwrap().y(), 250.);
    assert_eq!(
        answers[4], "Test2",
        "the page was not clicked, and only head and body are left"
    );
}
