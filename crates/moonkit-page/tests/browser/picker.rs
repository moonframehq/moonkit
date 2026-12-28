//! What a person picks with a real mouse.

use {
    super::devtools::Browser,
    moonkit_page::{
        Anchor,
        picker::{self, Mode, Report},
    },
};

/// A page with the picker on, which keeps what it posts in `posted`.
fn picking(name: &str, html: &str) -> Browser {
    let mut browser = Browser::open(name, html);
    browser.run("window.posted = []; window.ipc = { postMessage: (m) => posted.push(m) }; 0");
    browser.run(&format!("{}; 0", picker::start([])));
    browser
}

/// What a click there reports, last.
fn pick(browser: &mut Browser, x: u32, y: u32) -> Anchor {
    browser.click(x, y);
    let message = browser.run("posted.pop()");
    let Some(Report::Picked { anchor, shot }) = Report::parse(&message) else {
        panic!("not a pick: {message:.300}");
    };
    assert!(shot.is_some());
    anchor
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
    let mut browser = picking("selectors", "<button>Go</button>");
    for id in ids {
        let id = serde_json::to_string(id).unwrap();
        browser.run(&format!("document.querySelector('button').id = {id}"));
        let Anchor::Element(on) = pick(&mut browser, 15, 15) else {
            panic!("{id}: not an element");
        };
        assert!(on.selector().contains('#'), "{id} is used: {on:?}");
        let selector = serde_json::to_string(on.selector()).unwrap();
        let found = browser.run(&format!("document.querySelector({selector}).id"));
        assert_eq!(serde_json::to_string(&found).unwrap(), id);
    }
}

#[test]
#[ignore = "needs a browser"]
fn a_pick_leaves_no_trace() {
    let html = "<button id=go onclick=\"document.title = 'clicked'\">Go</button>";
    let mut browser = picking("picks", html);
    let anchor = pick(&mut browser, 15, 15);
    assert!(matches!(anchor, Anchor::Element(on) if on.selector() == "#go"));
    browser.run(picker::stop());
    assert_eq!(
        browser.run("document.title + document.documentElement.children.length"),
        "Test2",
        "the page was not clicked, and only head and body are left"
    );
}

#[test]
#[ignore = "needs a browser"]
fn a_pick_with_an_emoji_where_it_is_cut_is_reported() {
    // The text is cut at 400 UTF-16 units and the HTML at 2000, each in the
    // middle of an emoji.
    let html = "<button style='width:99px;height:100px;overflow:hidden'></button>\
        <script>document.querySelector('button').textContent = 'x'.repeat(399) + '\\u{1f525}'.repeat(2000)</script>";
    let mut browser = picking("emoji-pick", html);
    let anchor = pick(&mut browser, 15, 15);
    let Anchor::Element(on) = anchor else {
        panic!("not an element");
    };
    assert!(on.text().ends_with('\u{2026}') && on.html().ends_with('\u{2026}'));
}

#[test]
#[ignore = "needs a browser"]
fn a_page_cannot_pick_for_the_person() {
    let mut browser = picking("forged", "<button id=go>Go</button>");
    let forge = "(() => {
        const at = { bubbles: true, cancelable: true, clientX: 15, clientY: 15 };
        for (const n of ['mousemove', 'mousedown', 'mouseup', 'click']) go.dispatchEvent(new MouseEvent(n, at));
        go.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        return posted.length; })()";
    assert_eq!(browser.run(forge), "0");
    pick(&mut browser, 15, 15);
}

#[test]
#[ignore = "needs a browser"]
fn the_html_of_a_pick_has_no_secrets() {
    let html = r#"<style>body { margin: 0 }</style>
        <form id=pay style="height:300px;padding-top:100px">
          <input type=hidden name=_t value=SECRET-hidden data-was=SECRET-data>
          <input type=password value=SECRET-password id=shown>
          <input name=cardnumber value=SECRET-card>
          <textarea aria-label="Recovery phrase">SECRET-phrase</textarea>
          <script>var state = "SECRET-script"</script>
          <template><input value=SECRET-template></template>
          <input name=city value=Paris>
        </form>"#;
    let mut browser = picking("secret-pick", html);
    browser.run("shown.type = 'text'");
    let Anchor::Element(on) = pick(&mut browser, 400, 50) else {
        panic!("not an element");
    };
    let (text, html) = (on.text(), on.html());
    assert_eq!(on.selector(), "#pay");
    assert!(
        !html.contains("SECRET") && !text.contains("SECRET"),
        "{html}"
    );
    assert!(
        html.contains("Paris") && html.contains("cardnumber"),
        "{html}"
    );
    assert_eq!(
        browser.run("shown.value + document.querySelector('[name=_t]').value"),
        "SECRET-passwordSECRET-hidden",
        "the page keeps them"
    );
    let on_field = browser.run("const r = document.querySelector('textarea').getBoundingClientRect(); JSON.stringify([r.x + 9, r.y + 9].map(Math.round))");
    let (x, y) = serde_json::from_str(&on_field).unwrap();
    let anchor = pick(&mut browser, x, y);
    assert!(!format!("{anchor:?}").contains("SECRET"), "{anchor:?}");
}

#[test]
#[ignore = "needs a browser"]
fn a_long_quote_says_it_was_cut() {
    let html = "<style>body { margin: 0 }</style><p id=long></p>
        <script>long.textContent = 'word '.repeat(300)</script>";
    let mut browser = picking("long-quote", html);
    browser.run("getSelection().selectAllChildren(long); getSelection().modify('extend', 'forward', 'character'); 0");
    // A release over the text, as at the end of a drag: a press would clear it.
    browser.release(15, 25);
    let Some(Report::Picked { anchor, .. }) = Report::parse(&browser.run("posted.pop()")) else {
        panic!("not a pick");
    };
    let Anchor::Selection(on) = anchor else {
        panic!("not a selection");
    };
    assert!(on.quote().ends_with('\u{2026}'), "{on:?}");
}

#[test]
#[ignore = "needs a browser"]
fn the_html_of_the_whole_page_has_no_tokens() {
    let html = r#"<meta name=csrf-token content=SECRET-meta><p>Short</p>
        <iframe srcdoc="SECRET-frame" height=20></iframe>"#;
    let mut browser = picking("whole-page", html);
    browser.run("document.head.append(document.querySelector('meta')); 0");
    let Anchor::Element(on) = pick(&mut browser, 400, 400) else {
        panic!("not an element");
    };
    assert_eq!(on.tag(), "html", "below the body is the page itself");
    assert!(on.html().contains("csrf-token") && on.html().contains("<iframe"));
    assert!(!on.html().contains("SECRET"), "{on:?}");
}

#[test]
#[ignore = "needs a browser"]
fn a_quote_is_picked_once() {
    let html = "<style>body { margin: 0; font: 20px monospace }</style><p style='margin:0'>Some words to quote</p>
        <button id=go style='user-select:none;width:200px;height:50px'>Go</button>";
    let mut browser = picking("quote-once", html);
    browser.drag((2, 12), (110, 12));
    let Some(Report::Picked { anchor, .. }) = Report::parse(&browser.run("posted.pop()")) else {
        panic!("not a pick");
    };
    assert!(matches!(anchor, Anchor::Selection(_)), "{anchor:?}");
    let next = pick(&mut browser, 100, 50);
    assert!(
        matches!(&next, Anchor::Element(on) if on.selector() == "#go"),
        "{next:?}"
    );
}

#[test]
#[ignore = "needs a browser"]
fn every_script_answers_with_a_string() {
    let mut browser = Browser::open("answers", "<p>Hi</p>");
    let start = picker::start([]);
    let on = [
        start.as_str(),
        picker::mode(Mode::Region),
        picker::mode(Mode::Pick),
        picker::reveal(),
        picker::stop(),
        // Nothing is on any more.
        picker::reveal(),
        picker::stop(),
    ];
    for script in on {
        assert_eq!(browser.run(&format!("({script}) === ''")), "true");
    }
}
