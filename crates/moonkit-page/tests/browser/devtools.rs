//! A browser with a real mouse, driven over its debugging pipe: what a script
//! makes up is not trusted as a person's input is.

use {
    serde_json::{Value, json},
    std::{
        fs,
        io::{BufRead, BufReader, Write},
        path::PathBuf,
        process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    },
};

pub struct Browser {
    child: Child,
    to: ChildStdin,
    from: BufReader<ChildStdout>,
    session: Option<String>,
    last: u64,
}

impl Browser {
    /// Opens a page with `html` in its body.
    pub fn open(name: &str, html: &str) -> Self {
        let browser = std::env::var_os("MOONKIT_BROWSER").expect("MOONKIT_BROWSER names a browser");
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("page.html");
        let page = format!("<!doctype html><meta charset=utf-8><title>Test</title><body>{html}");
        fs::write(&file, page).unwrap();
        // The browser reads commands from descriptor 3 and answers on 4.
        let mut child = Command::new("sh")
            .args(["-c", "exec \"$@\" 3<&0 4>&1 1>&2", "sh"])
            .arg(browser)
            .args([
                "--headless",
                "--disable-gpu",
                "--no-sandbox",
                "--window-size=800,600",
                "--remote-debugging-pipe",
            ])
            .arg(format!("--user-data-dir={}", dir.join("profile").display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let to = child.stdin.take().unwrap();
        let from = BufReader::new(child.stdout.take().unwrap());
        let mut browser = Self {
            child,
            to,
            from,
            session: None,
            last: 0,
        };
        let target = browser.send("Target.createTarget", json!({ "url": "about:blank" }));
        let attached = browser.send(
            "Target.attachToTarget",
            json!({ "targetId": target["targetId"], "flatten": true }),
        );
        browser.session = attached["sessionId"].as_str().map(str::to_owned);
        browser.send("Page.enable", json!({}));
        let url = format!("file://{}", file.display());
        browser.send("Page.navigate", json!({ "url": url }));
        browser.until(|message| message["method"] == "Page.loadEventFired");
        browser
    }

    /// What `script` answers, as text.
    pub fn run(&mut self, script: &str) -> String {
        let answer = self.send("Runtime.evaluate", json!({ "expression": script }));
        assert!(answer.get("exceptionDetails").is_none(), "{answer}");
        let value = &answer["result"]["value"];
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned)
    }

    /// A person's click there.
    pub fn click(&mut self, x: u32, y: u32) {
        self.mouse("mouseMoved", "none", x, y);
        self.mouse("mousePressed", "left", x, y);
        self.release(x, y);
    }

    /// A person's drag, which selects text.
    pub fn drag(&mut self, from: (u32, u32), to: (u32, u32)) {
        self.mouse("mouseMoved", "none", from.0, from.1);
        self.mouse("mousePressed", "left", from.0, from.1);
        self.mouse("mouseMoved", "left", to.0, to.1);
        self.release(to.0, to.1);
    }

    /// Lets the button go there.
    pub fn release(&mut self, x: u32, y: u32) {
        self.mouse("mouseReleased", "left", x, y);
    }

    fn mouse(&mut self, kind: &str, button: &str, x: u32, y: u32) {
        self.send(
            "Input.dispatchMouseEvent",
            json!({ "type": kind, "x": x, "y": y, "button": button, "clickCount": 1 }),
        );
    }

    fn send(&mut self, method: &str, params: Value) -> Value {
        self.last += 1;
        let id = self.last;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = &self.session {
            message["sessionId"] = json!(session);
        }
        self.to
            .write_all(format!("{message}\0").as_bytes())
            .unwrap();
        self.to.flush().unwrap();
        let answer = self.until(|message| message["id"] == id);
        assert!(answer.get("error").is_none(), "{method}: {answer}");
        answer["result"].clone()
    }

    fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        loop {
            let mut bytes = Vec::new();
            self.from.read_until(0, &mut bytes).unwrap();
            assert_eq!(bytes.pop(), Some(0), "the browser closed");
            let message: Value = serde_json::from_slice(&bytes).unwrap();
            if wanted(&message) {
                return message;
            }
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
