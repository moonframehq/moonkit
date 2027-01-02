//! Several runs on one log, each in a new process that has only the log. They
//! must behave like runs that get the whole conversation as messages.
use {
    super::{
        transcript::{kind, size},
        *,
    },
    moonkit_harness::{Past, portable_history, run_after, run_lazy_after},
};

#[derive(Clone)]
struct Model {
    name: &'static str,
    scope: Option<&'static str>,
    replies: Vec<Vec<E>>,
}

fn model(name: &'static str, replies: Vec<Vec<E>>) -> Model {
    Model {
        name,
        scope: Some(name),
        replies,
    }
}

impl Model {
    fn script(&self, replies: VecDeque<Vec<E>>) -> Arc<Script> {
        Arc::new(Script {
            name: self.name,
            scope: self.scope,
            replies: Mutex::new(replies),
            ..Script::default()
        })
    }
}

/// One run: what is new, and who answers.
#[derive(Clone)]
struct Prompt {
    messages: Vec<ChatMessage>,
    primary: Model,
    fallback: Model,
    prologue: fn(&mut Vec<ChatMessage>),
}

fn prompt(text: &str, primary: Model) -> Prompt {
    Prompt {
        messages: vec![ChatMessage::user(text)],
        primary,
        fallback: model("unused", vec![]),
        prologue: system_first,
    }
}

struct Worker {
    primary: Arc<Script>,
    fallback: Arc<Script>,
    host: Station,
}

impl Worker {
    fn new(prompt: &Prompt, saved: &Saved, stop_at: Option<usize>) -> Self {
        let mut host = Station::new(&Case::default(), VecDeque::new(), stop_at);
        host.prologue = prompt.prologue;
        *host.saved.lock().unwrap() = saved.clone();
        Self {
            primary: prompt.primary.script(prompt.primary.replies.clone().into()),
            fallback: prompt
                .fallback
                .script(prompt.fallback.replies.clone().into()),
            host,
        }
    }

    fn successor(self, prompt: &Prompt) -> Self {
        let rest = |script: &Script| std::mem::take(&mut *script.replies.lock().unwrap());
        let saved = self.host.saved.lock().unwrap().clone();
        Self {
            primary: prompt.primary.script(rest(&self.primary)),
            fallback: prompt.fallback.script(rest(&self.fallback)),
            ..Self::new(prompt, &saved, None)
        }
    }

    fn turn(&self, messages: Vec<ChatMessage>) -> Turn {
        let mut turn = turn(&self.primary);
        turn.fallbacks.push(self.fallback.clone());
        turn.messages = messages;
        turn
    }

    fn requests(&self) -> [Vec<Request>; 2] {
        [&self.primary, &self.fallback].map(|script| script.requests.lock().unwrap().clone())
    }
}

/// Only the log and its name survive a run.
#[derive(Default)]
struct Chat {
    saved: Saved,
    /// What a host without a log would supply next time.
    whole: Vec<ChatMessage>,
    /// What the last run handed over, for a host that outlives it.
    ended: Option<Transcript>,
    /// That copy lost the notes, which the log still has.
    stripped: bool,
}

struct Said {
    requests: [Vec<Request>; 2],
    /// The kinds of record this run added.
    added: Vec<&'static str>,
}

impl Said {
    /// Everything one destination was sent, as text.
    fn sent(&self, slot: usize) -> String {
        serde_json::to_string(&self.requests[slot]).unwrap()
    }
}

impl Chat {
    fn past(&self) -> Past {
        if self.saved.log.is_empty() {
            return Past::default();
        }
        let transcript = Transcript::from_slice(&self.saved.head).unwrap();
        Past::from_log(&transcript, &self.saved.log).unwrap()
    }

    async fn say(&mut self, prompt: Prompt) -> Said {
        let worker = Worker::new(&prompt, &self.saved, None);
        let turn = worker.turn(prompt.messages.clone());
        let past = match self.ended.take() {
            Some(ended) => Past::from_log(&ended, &self.saved.log).unwrap(),
            None => self.past(),
        };
        let result = run_after(turn, &worker.host, past).await.unwrap();
        self.ended = worker.host.ended.lock().unwrap().take();
        let requests = worker.requests();
        let saved = worker.host.saved.lock().unwrap().clone();
        let transcript = Transcript::from_slice(&saved.head).unwrap();
        assert_eq!(transcript.history(&saved.log).unwrap(), result.messages);

        let steps = worker.host.states.lock().unwrap().len();
        for stop in 0..steps {
            let first = Worker::new(&prompt, &self.saved, Some(stop));
            let turn = first.turn(prompt.messages.clone());
            run_after(turn, &first.host, self.past()).await.unwrap_err();
            let mut joined = first.requests();
            let second = first.successor(&prompt);
            let state = second.host.saved.lock().unwrap().load().unwrap();
            let rest = resume(second.turn(vec![]), &second.host, state)
                .await
                .unwrap();
            for (joined, rest) in joined.iter_mut().zip(second.requests()) {
                joined.extend(rest);
            }
            assert_eq!(joined, requests, "stopped at {stop}");
            assert_eq!(rest.messages, result.messages, "stopped at {stop}");
            assert_eq!(second.host.saved.lock().unwrap().log, saved.log);
        }

        let added = saved.log[self.saved.log.len()..].iter().map(kind).collect();
        self.saved = saved;
        self.whole = result.messages;
        Said { requests, added }
    }

    /// [Self::say], and the same with the conversation supplied whole. That
    /// one is made portable first if `portable`.
    async fn say_as_whole(&mut self, prompt: Prompt, portable: bool) -> Said {
        let worker = Worker::new(&prompt, &Saved::default(), None);
        let mut whole = self.whole.clone();
        if portable {
            portable_history(&mut whole);
            worker.host.strip_notes(&mut whole);
        }
        whole.extend(prompt.messages.clone());
        let result = run(worker.turn(whole), &worker.host).await.unwrap();
        let said = self.say(prompt).await;
        assert_eq!(said.requests, worker.requests());
        // The host's own copy keeps its notes. Only requests lack them.
        let mut kept = self.whole.clone();
        let mut messages = result.messages;
        self.stripped |= portable;
        if self.stripped {
            worker.host.strip_notes(&mut kept);
            worker.host.strip_notes(&mut messages);
        }
        assert_eq!(kept, messages);
        self.whole = kept;
        said
    }
}

/// A call with everything that only its own destination may see.
fn private(id: &str) -> Vec<E> {
    let mut events = vec![E::ReasoningDelta(format!("thought-{id}"))];
    events.extend(invoke(id));
    if let Some(E::ToolCallStart { metadata, .. }) = events.get_mut(1) {
        *metadata = json!({"signature":format!("signed-{id}")})
            .as_object()
            .cloned();
    }
    events
}

fn quota(times: usize) -> Vec<Vec<E>> {
    vec![vec![E::Error(ModelError::QuotaExceeded)]; times]
}

#[track_caller]
fn shows(text: &str, shown: &[&str], hidden: &[&str]) {
    for part in shown {
        assert!(text.contains(part), "lacks {part}");
    }
    for part in hidden {
        assert!(!text.contains(part), "shows {part}");
    }
}

#[tokio::test]
async fn a_prompt_costs_only_what_it_adds() {
    let mut chat = Chat::default();
    let first = prompt(
        "one [note]",
        model("a", vec![private("same"), text("done")]),
    );
    let said = chat.say_as_whole(first, false).await;
    assert_eq!(said.added, [
        "Run", "Message", "Message", "Message", "Message", "Message"
    ]);
    // An ID is only used up within its run.
    for round in 0..3 {
        let next = prompt("again", model("a", vec![private("same"), text("done")]));
        let said = chat.say_as_whole(next, false).await;
        assert_eq!(
            said.added,
            ["Run", "Message", "Message", "Message", "Message"],
            "{round}"
        );
        shows(
            &said.sent(0),
            &["thought-same", "signed-same", "[note]"],
            &[],
        );
    }
}

#[tokio::test]
async fn another_destination_sees_nothing_hidden_and_the_first_one_still_does() {
    let mut chat = Chat::default();
    let first = prompt(
        "one [note]",
        model("a", vec![private("call_a"), text("done")]),
    );
    chat.say_as_whole(first, false).await;
    let second = prompt(
        "two [note]",
        model("b", vec![private("call_b"), text("done")]),
    );
    let said = chat.say_as_whole(second, true).await;
    let sent = said.sent(0);
    shows(&sent, &["thought-call_b", "two [note]"], &[
        "thought-call_a",
        "signed-call_a",
        "call_a",
        "one [note]",
    ]);
    // Nothing was written again for it.
    assert_eq!(said.added.len(), 5);

    let said = chat
        .say(prompt("three", model("a", vec![text("done")])))
        .await;
    shows(
        &said.sent(0),
        &["thought-call_a", "signed-call_a", "one [note]", "two "],
        &["thought-call_b", "signed-call_b", "call_b", "two [note]"],
    );
}

#[tokio::test]
async fn the_same_name_is_not_enough_to_see_what_is_hidden() {
    for (old, new) in [
        (None, None),
        (Some("one"), Some("other")),
        (Some("a"), None),
    ] {
        let mut chat = Chat::default();
        let mut first = prompt(
            "one [note]",
            model("a", vec![private("call_a"), text("done")]),
        );
        first.primary.scope = old;
        chat.say_as_whole(first, false).await;
        let mut next = prompt("two", model("a", vec![text("done")]));
        next.primary.scope = new;
        let said = chat.say_as_whole(next, true).await;
        shows(&said.sent(0), &[], &[
            "thought-call_a",
            "signed-call_a",
            "[note]",
        ]);
    }
}

#[tokio::test]
async fn a_slot_number_means_nothing_to_the_next_run() {
    let mut chat = Chat::default();
    let mut first = prompt(
        "one [note]",
        model("a", [vec![private("call_a")], quota(3)].concat()),
    );
    first.fallback = model("b", vec![private("call_b"), text("done")]);
    let said = chat.say(first).await;
    // Within its own run a fallback gets the prompt as the host wrote it.
    shows(&said.sent(1), &["one [note]"], &["thought-call_a"]);

    let mut second = prompt("two [note]", model("a", quota(3)));
    second.fallback = model("c", vec![private("call_c"), text("done")]);
    let said = chat.say(second).await;
    shows(&said.sent(0), &["thought-call_a", "one [note]"], &[
        "thought-call_b",
    ]);
    shows(&said.sent(1), &["thought-call_c", "one ", "two [note]"], &[
        "thought-call_a",
        "signed-call_a",
        "thought-call_b",
        "signed-call_b",
        "one [note]",
    ]);

    // The old fallback, now first, finds its own part and no other.
    let said = chat
        .say(prompt("three", model("b", vec![text("done")])))
        .await;
    shows(&said.sent(0), &["thought-call_b", "signed-call_b"], &[
        "thought-call_a",
        "thought-call_c",
        "[note]",
    ]);
}

#[tokio::test]
async fn a_fallback_replaced_while_parked_owns_what_it_answers() {
    let mut chat = Chat::default();
    let mut first = prompt("one", model("a", quota(3)));
    first.fallback = model("b", vec![private("call_b"), text("done")]);
    chat.say(first).await;

    let mut second = prompt(
        "two",
        model("a", [vec![private("call_a")], quota(3)].concat()),
    );
    second.fallback = model("b", vec![]);
    let worker = Worker::new(&second, &chat.saved, Some(1));
    let turn = worker.turn(second.messages.clone());
    run_after(turn, &worker.host, chat.past())
        .await
        .unwrap_err();
    // The fallback that owns part of the first run is gone. That is no
    // reason to refuse, since it has no part in this one.
    second.fallback = model("c", vec![private("call_c"), text("done")]);
    let mut worker = worker.successor(&second);
    worker.fallback = second
        .fallback
        .script(second.fallback.replies.clone().into());
    let state = worker.host.saved.lock().unwrap().load().unwrap();
    resume(worker.turn(vec![]), &worker.host, state)
        .await
        .unwrap();
    let sent = serde_json::to_string(&worker.requests()[1]).unwrap();
    shows(&sent, &["thought-call_c"], &[
        "thought-call_a",
        "thought-call_b",
    ]);
    chat.saved = worker.host.saved.lock().unwrap().clone();
    assert!(
        chat.saved
            .log
            .iter()
            .any(|bytes| kind(bytes) == "Destinations")
    );

    for (name, shown) in [("b", "thought-call_b"), ("c", "thought-call_c")] {
        let mut copy = Chat {
            saved: chat.saved.clone(),
            ..Chat::default()
        };
        let said = copy
            .say(prompt("three", model(name, vec![text("done")])))
            .await;
        let all = ["thought-call_a", "thought-call_b", "thought-call_c"];
        let hidden: Vec<_> = all.into_iter().filter(|part| *part != shown).collect();
        shows(&said.sent(0), &[shown], &hidden);
    }
}

fn pictures(count: usize) -> ChatMessage {
    let image = |n: usize| ContentPart::Image {
        media_type: "image/png".into(),
        data: format!("picture{n}"),
    };
    ChatMessage::user_multimodal((0..count).map(image).collect())
}

#[tokio::test]
async fn images_and_summaries_stay_within_their_run() {
    let full = || vec![E::Error(ModelError::ContextLengthExceeded)];
    let replies = || {
        vec![
            invoke("image1"),
            full(),
            invoke("plain"),
            invoke("image2"),
            full(),
            text("done"),
        ]
    };
    let mut chat = Chat::default();
    let first = prompt("look", model("vision", replies()));
    chat.say_as_whole(first, false).await;
    // The last image of the first run stays, and its summary does not.
    let mut second = prompt("look", model("vision", replies()));
    second.messages = vec![pictures(13)];
    let said = chat.say_as_whole(second, false).await;
    assert!(said.sent(0).contains(r#""data":"image2""#));
    // Older images give way to those of the next prompt, and come back.
    let mut third = prompt("look", model("vision", vec![invoke("plain"), text("done")]));
    third.messages = vec![pictures(15)];
    let said = chat.say_as_whole(third, false).await;
    assert!(said.sent(0).contains("Earlier image omitted"));
    let history = serde_json::to_string(&chat.whole).unwrap();
    assert!(!history.contains("Earlier image omitted"));
    assert_eq!(history.matches(r#""data":"image2""#).count(), 2);
}

#[tokio::test]
async fn host_changes_are_logged_as_small_edits() {
    let replies = || vec![invoke("one"), invoke("two"), text("done")];
    let mut chat = Chat::default();
    chat.say_as_whole(prompt("first", model("a", replies())), false)
        .await;
    chat.say_as_whole(prompt("second", model("a", replies())), false)
        .await;
    let long = chat.whole.len();

    let mut next = prompt("third", model("a", vec![text("done")]));
    next.prologue = |messages| {
        messages[0] = ChatMessage::system("new rules");
        messages.remove(3);
        messages.remove(2);
        messages.insert(5, ChatMessage::user("in between"));
        let last = messages.len() - 1;
        messages.insert(last, ChatMessage::user("just before"));
    };
    let said = chat.say_as_whole(next, false).await;
    assert_eq!(chat.whole.len(), long + 2);
    assert_eq!(said.added, [
        "Run", "Edit", "Edit", "Edit", "Edit", "Message", "Message"
    ]);

    // The prompt itself, and everything before it.
    for prologue in [
        (|messages| {
            let last = messages.len() - 1;
            messages[last] = ChatMessage::user("rewritten");
        }) as fn(&mut Vec<ChatMessage>),
        |messages| {
            messages.pop();
        },
        |messages| {
            messages.drain(..messages.len() - 1);
        },
        Vec::clear,
    ] {
        let mut next = prompt("fourth", model("a", vec![text("done")]));
        next.prologue = prologue;
        chat.say_as_whole(next, false).await;
    }
}

#[tokio::test]
async fn an_edit_moves_the_line_between_the_past_and_the_prompt() {
    for prologue in [
        (|messages| {
            messages.remove(0);
        }) as fn(&mut Vec<ChatMessage>),
        |messages| messages.insert(0, ChatMessage::user("before all")),
    ] {
        let mut chat = Chat::default();
        let mut first = prompt("one", model("a", vec![text("done")]));
        first.messages.push(ChatMessage::user("more [note]"));
        chat.say(first).await;
        let last = prompt("old [note]", model("a", vec![text("done")]));
        chat.say(last).await;
        let calls = vec![private("call_a")];
        let mut next = prompt("two [note]", model("a", [calls, quota(3)].concat()));
        next.fallback = model("c", vec![invoke("call_c"), text("done")]);
        next.prologue = prologue;
        let said = chat.say(next).await;
        shows(&said.sent(1), &["two [note]", "old "], &[
            "old [note]",
            "more [note]",
        ]);
    }
}

#[tokio::test]
async fn a_host_may_change_calls_of_another_destination() {
    for prologue in [
        (|messages| messages[0] = ChatMessage::system("new rules")) as fn(&mut Vec<ChatMessage>),
        |messages| {
            if let ChatMessage::Assistant { content, .. } = &mut messages[2] {
                *content = Some("edited".into());
            }
        },
    ] {
        let mut chat = Chat::default();
        let replies = || vec![private("call_a"), private("other"), text("done")];
        let first = prompt("one [note]", model("a", replies()));
        chat.say_as_whole(first, false).await;
        let mut next = prompt("two", model("b", vec![private("call_b"), text("done")]));
        next.prologue = prologue;
        let said = chat.say_as_whole(next, true).await;
        shows(&said.sent(0), &[], &["thought-call_a", "[note]"]);
        assert_eq!(said.added.iter().filter(|kind| **kind == "Edit").count(), 1);
        // Calls and results still match for the one who made them.
        let last = prompt("three", model("b", vec![text("done")]));
        chat.say_as_whole(last, false).await;
    }
}

#[tokio::test]
async fn a_lazy_run_continues_a_log_too() {
    let mut chat = Chat::default();
    chat.say(prompt(
        "one",
        model("a", vec![private("call"), text("done")]),
    ))
    .await;
    let next = prompt(
        "two",
        model("a", vec![
            one("show", "tool_search", r#"{"name":"double"}"#),
            invoke("call"),
            text("done"),
        ]),
    );
    let worker = Worker::new(&next, &chat.saved, None);
    let mut catalog = ToolCatalog::default();
    catalog.register_public(json!({"name":"double"})).unwrap();
    let mut turn = worker.turn(next.messages.clone());
    turn.tools.clear();
    let result = run_lazy_after(
        turn,
        &worker.host,
        &catalog,
        ToolAudience::Trusted,
        chat.past(),
    )
    .await
    .unwrap();
    assert_eq!(result.messages[..chat.whole.len()], chat.whole);
    let [requests, _] = worker.requests();
    let tools: Vec<_> = requests.iter().map(|(_, tools)| tools.len()).collect();
    assert_eq!(tools, [1, 2, 2]);
}

#[tokio::test]
async fn time_spent_before_the_first_state_counts() {
    let chat = Chat::default();
    for (seconds, ends) in [(4, false), (20, true)] {
        let next = prompt("one", model("a", vec![invoke("call"), text("done")]));
        let worker = Worker::new(&next, &chat.saved, None);
        let mut turn = worker.turn(next.messages.clone());
        turn.limits.timeout = Some(Duration::from_secs(20));
        let mut past = Past::default();
        past.spend(Duration::from_secs(1));
        past.spend(Duration::from_secs(seconds - 1));
        let result = run_after(turn, &worker.host, past).await;
        if ends {
            assert!(matches!(result, Err(Error::Timeout)));
            assert!(worker.requests().iter().all(Vec::is_empty));
            assert_eq!(*worker.host.starts.lock().unwrap(), 0);
            continue;
        }
        let states = worker.host.states.lock().unwrap();
        let state = states[0].load().unwrap();
        assert_eq!(state.active_time(), Duration::from_secs(4));
    }
}

#[tokio::test]
async fn a_late_prompt_costs_what_an_early_one_did() {
    let mut chat = Chat::default();
    let mut past = Past::default();
    let mut sizes = Vec::new();
    for round in 0..30 {
        let before = size(&chat.saved.log);
        let next = prompt("again", model("a", vec![private("call"), text("done")]));
        let worker = Worker::new(&next, &chat.saved, None);
        let turn = worker.turn(next.messages.clone());
        run_after(turn, &worker.host, past).await.unwrap();
        chat.saved = worker.host.saved.lock().unwrap().clone();
        let ended = worker.host.ended.lock().unwrap().take().unwrap();
        past = Past::from_log(&ended, &chat.saved.log).unwrap();
        sizes.push(size(&chat.saved.log) - before);
        let states = worker.host.states.lock().unwrap();
        assert!(
            states.iter().all(|saved| saved.step.len() < 3_000),
            "{round}"
        );
    }
    assert!(sizes[1..].iter().all(|size| *size == sizes[1]), "{sizes:?}");
}
