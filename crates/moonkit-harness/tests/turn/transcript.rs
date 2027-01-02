//! What each save adds to the log, and which logs a state accepts.
use super::*;

async fn whole(case: &Case) -> Process {
    let process = Process::first(case, None);
    process.run(case).await.unwrap();
    process
}

pub fn kind(bytes: &Arc<[u8]>) -> &'static str {
    let entry: Value = serde_json::from_slice(bytes).unwrap();
    let kinds = [
        "Run",
        "Edit",
        "Destinations",
        "Message",
        "Dropped",
        "Summary",
    ];
    let found = kinds.into_iter().find(|kind| entry.get(kind).is_some());
    found.unwrap()
}

pub fn size(log: &[Arc<[u8]>]) -> usize {
    log.iter().map(|bytes| bytes.len()).sum()
}

/// The kinds of record each save added. The last ones came with the answer.
fn kinds(process: &Process) -> Vec<Vec<&'static str>> {
    let mut ends: Vec<_> = process
        .host
        .states
        .lock()
        .unwrap()
        .iter()
        .map(|saved| saved.log.len())
        .collect();
    let log = process.host.saved.lock().unwrap().log.clone();
    ends.push(log.len());
    let mut from = 0;
    ends.into_iter()
        .map(|end| {
            log[std::mem::replace(&mut from, end)..end]
                .iter()
                .map(kind)
                .collect()
        })
        .collect()
}

const M: &str = "Message";

#[tokio::test]
async fn a_save_adds_what_the_round_added() {
    let process = whole(&Case {
        replies: vec![invoke("one"), invoke("two"), answer()],
        steer: vec![vec!["be brief".into()], vec![]],
        ..Case::default()
    })
    .await;
    assert_eq!(kinds(&process), [
        vec!["Run", M, M],
        // The assistant, its result and the guidance.
        vec![M, M, M],
        vec![],
        vec![M, M],
        vec![M],
    ]);
}

fn eventful() -> Case {
    let full = || vec![E::Error(ModelError::ContextLengthExceeded)];
    Case {
        provider: "vision",
        replies: vec![
            invoke("image1"),
            full(),
            invoke("plain"),
            invoke("image2"),
            full(),
            invoke("last"),
            full(),
            text("done"),
        ],
        ..Case::default()
    }
}

#[tokio::test]
async fn images_and_summaries_replace_each_other_between_saves() {
    let trace = survives_every_boundary(eventful()).await;
    assert!(trace.answer.is_ok());
    let process = whole(&eventful()).await;
    assert_eq!(kinds(&process), [
        vec!["Run", M, M],
        vec![M, M, M],
        // The summary was made for the request that led to this response.
        vec!["Summary"],
        vec![M, M],
        vec![],
        vec!["Dropped", M, M, M],
        vec!["Summary"],
        vec![M, M],
        vec![M, "Summary"],
    ]);
}

#[tokio::test]
async fn one_log_serves_every_earlier_step() {
    let process = whole(&eventful()).await;
    let log = process.host.saved.lock().unwrap().log.clone();
    let states = process.host.states.lock().unwrap();
    for saved in states.iter() {
        let state = saved.load().unwrap();
        let name = Transcript::from_slice(&state.transcript().to_vec().unwrap()).unwrap();
        assert!(name.changes().is_empty() && state.transcript().changes().is_empty());
        let end = usize::try_from(name.entries()).unwrap();
        assert_eq!(
            name.history(&log[..end]).unwrap(),
            name.history(&saved.log).unwrap()
        );
    }
    // The first image is in the history of its step, and gone from the last.
    let shows = |saved: &Saved| {
        let history = saved.load().unwrap().transcript().history(&saved.log);
        serde_json::to_string(&history.unwrap())
            .unwrap()
            .contains(r#""data":"image1""#)
    };
    assert!(shows(&states[1]));
    assert!(!shows(states.last().unwrap()));
}

#[tokio::test]
async fn omitted_images_are_logged_once_and_never_saved_again() {
    let size = 8 * 1024 * 1024;
    let process = whole(&Case {
        provider: "vision",
        replies: vec![invoke("one"), invoke("two"), answer()],
        setup: |turn| {
            let old = ContentPart::Image {
                media_type: "image/png".into(),
                data: "x".repeat(8 * 1024 * 1024),
            };
            turn.messages
                .insert(0, ChatMessage::user_multimodal(vec![old]));
        },
        ..Case::default()
    })
    .await;
    let saved = process.host.saved.lock().unwrap();
    let large = |bytes: &&Arc<[u8]>| bytes.len() > size;
    assert_eq!(saved.log.iter().filter(large).count(), 1);
    let states = process.host.states.lock().unwrap();
    assert!(states.iter().all(|saved| saved.step.len() < 10_000));
    let last = states.last().unwrap();
    reads_back_whole(last);
    // No image can be taken from the same place twice.
    let mut state = last.json();
    let place = state["trimmed"][0].clone();
    state["trimmed"] = json!([place, place]);
    let error = last.with(&state).load().unwrap_err();
    assert_eq!(error, StateError::Inconsistent);
}

#[tokio::test]
async fn a_state_refuses_every_log_but_its_own() {
    let case = eventful();
    let process = whole(&case).await;
    let states = process.host.states.lock().unwrap().clone();
    let refused = |step: &Saved, log: Vec<Arc<[u8]>>| {
        let error = RunState::from_step(&step.step, &log).unwrap_err();
        assert_eq!(error, StateError::TranscriptMismatch);
        let state = step.load().unwrap();
        let error = state.transcript().history(&log).unwrap_err();
        assert_eq!(error, StateError::TranscriptMismatch);
    };
    let (earlier, later) = (&states[1], &states[3]);
    refused(earlier, later.log.clone());
    refused(later, earlier.log.clone());
    refused(later, Vec::new());

    let mut swapped = later.log.clone();
    swapped.swap(0, 1);
    refused(later, swapped);
    let mut altered = later.log.clone();
    let text = str::from_utf8(&altered[2]).unwrap().replace("21", "22");
    altered[2] = text.as_bytes().into();
    assert_ne!(altered, later.log);
    refused(later, altered);

    // As long as its own, from a run that began differently.
    let other = whole(&Case {
        setup: |turn| turn.messages = vec![ChatMessage::user("something else")],
        ..eventful()
    })
    .await;
    let other = other.host.states.lock().unwrap()[3].log.clone();
    assert_eq!(other.len(), later.log.len());
    refused(later, other);
}

#[tokio::test]
async fn the_cost_of_a_round_does_not_depend_on_those_before() {
    let replies = |rounds: usize| {
        let calls =
            (0..rounds).map(|round| one(&format!("call{round:04}"), "double", r#"{"value":1}"#));
        calls.chain([text("done")]).collect()
    };
    let process = whole(&Case {
        replies: replies(120),
        setup: |turn| turn.limits.max_iterations = 200,
        ..Case::default()
    })
    .await;
    let states = process.host.states.lock().unwrap();
    let cost = |round: usize| {
        let [batch, after] = [&states[2 * round], &states[2 * round + 1]];
        let added = &after.log[batch.log.len()..];
        batch.step.len() + after.step.len() + size(added)
    };
    // Counters get longer digits, and the digest varies as a list of them.
    assert!(
        cost(119).abs_diff(cost(19)) < 150,
        "{} {}",
        cost(19),
        cost(119)
    );
}

#[tokio::test]
async fn an_id_from_before_the_run_may_be_used_again() {
    let trace = survives_every_boundary(Case {
        replies: vec![invoke("same"), answer()],
        setup: |turn| {
            let earlier = [
                ChatMessage::assistant_with_tools(None, vec![ToolCall {
                    id: "same".into(),
                    name: "double".into(),
                    arguments: json!({"value":1}),
                    argument_diagnostic: None,
                    metadata: None,
                }]),
                ChatMessage::tool("same", "2"),
            ];
            turn.messages.splice(0..0, earlier);
        },
        ..Case::default()
    })
    .await;
    assert!(trace.answer.is_ok());
    assert_eq!(trace.executions.len(), 1);
}

#[tokio::test]
async fn a_fallback_that_answers_first_does_not_own_what_came_before() {
    let trace = survives_every_boundary(Case {
        replies: vec![vec![E::Error(ModelError::QuotaExceeded)]; 2],
        backup: vec![invoke("call"), text("done")],
        setup: |turn| {
            turn.messages.insert(0, ChatMessage::Assistant {
                content: Some("hello".into()),
                tool_calls: vec![],
                reasoning: Some("for the primary only".into()),
            });
        },
        ..Case::default()
    })
    .await;
    let history = messages(&trace);
    let text = serde_json::to_string(&history).unwrap();
    assert!(text.contains("hello") && !text.contains("for the primary only"));
}
