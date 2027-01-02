//! How much a store has to write for a run, counted by the store in memory.
//! Real stores write more, but grow the same way.

use {
    super::{
        finished,
        outside::{NOW, Place, Reply, driver, prompt, results},
    },
    crate::durable::{
        EffectState, Payload, Replay, Transition,
        conformance::{
            Failure,
            script::{Script, body, id, intend, record, success},
        },
        submit,
        tests::Memory,
    },
    moonkit_llm::ChatMessage,
    std::sync::atomic::Ordering,
};

const RESULT: usize = 4_000;

/// Calls one tool in each of `ROUNDS` responses.
fn rounds<const ROUNDS: usize>(_: usize, messages: &[ChatMessage]) -> Reply {
    let asked = messages
        .iter()
        .rposition(|m| matches!(m, ChatMessage::User { .. }));
    let own = messages
        .get(asked.unwrap_or_default()..)
        .unwrap_or_default();
    match results(own) {
        done if done < ROUNDS => {
            let id: &str = format!("r{}", results(messages)).leak();
            Reply::Calls(vec![(id, "edit")].leak())
        },
        _ => Reply::Text("done"),
    }
}

/// What every prompt of one conversation wrote.
async fn written(
    prompts: usize,
    model: super::outside::Model,
    result: usize,
) -> Result<Vec<u64>, Failure> {
    let fixture = Memory::default();
    let (place, session) = Place::new(&fixture, "session", model).await?;
    place.outside.result_bytes.store(result, Ordering::Relaxed);
    let mut written = Vec::new();
    let mut before = 0;
    for number in 0..prompts {
        let run = match number {
            0 => "one".to_owned(),
            _ => format!("run-{number}"),
        };
        if number > 0 {
            let submission = prompt(&session, &run, body("next"))?;
            submit(&session, submission, id(&run)?, NOW).await?;
        }
        let mut host = place.host(&run)?;
        host.change_turn = |turn| {
            turn.limits.max_iterations = 1_000;
            turn.limits.loop_detector_window = 0;
        };
        finished(&driver::<Memory>(&session, &run)?.drive(&host).await?)?;
        let now = fixture.0.bytes_written(&place.scope).ok_or("no session")?;
        written.push(now - before);
        before = now;
    }
    Ok(written)
}

async fn of_one(model: super::outside::Model) -> Result<u64, Failure> {
    let written = written(1, model, RESULT).await?;
    Ok(written.into_iter().sum())
}

#[tokio::test]
async fn a_late_round_writes_no_more_than_an_early_one() {
    let early = of_one(rounds::<20>).await.unwrap() - of_one(rounds::<10>).await.unwrap();
    let late = of_one(rounds::<210>).await.unwrap() - of_one(rounds::<200>).await.unwrap();
    let (early, late) = (early / 10, late / 10);
    eprintln!("bytes per round with a result of {RESULT}: {early}, later {late}");
    // Only numbers and ids may get longer.
    assert!(late <= early + early / 20, "{early} became {late}");
}

/// A result is written when its call ends and once more in the log.
#[tokio::test]
async fn results_of_one_batch_are_not_written_for_each_other() {
    const CALLS: u64 = 8;
    fn batch(_: usize, messages: &[ChatMessage]) -> Reply {
        const IDS: [(&str, &str); CALLS as usize] = [
            ("a", "edit"),
            ("b", "edit"),
            ("c", "edit"),
            ("d", "edit"),
            ("e", "edit"),
            ("f", "edit"),
            ("g", "edit"),
            ("h", "edit"),
        ];
        match results(messages) {
            0 => Reply::Calls(&IDS),
            _ => Reply::Text("done"),
        }
    }
    let small = written(1, batch, 1_000).await.unwrap()[0];
    let large = written(1, batch, 21_000).await.unwrap()[0];
    let times = (large - small) as f64 / (20_000 * CALLS) as f64;
    eprintln!("each result is written {times:.2} times");
    assert!(times < 2.1, "{times}");
}

#[tokio::test]
async fn a_late_prompt_writes_no_more_than_an_early_one() {
    let written = written(40, rounds::<1>, RESULT).await.unwrap();
    let (early, late) = (written[1], written[39]);
    eprintln!("bytes per prompt with a result of {RESULT}: {early}, later {late}");
    assert!(late <= early + early / 20, "{early} became {late}");
}

/// Every commit reads the open actions, so neither may grow with arguments.
#[test]
fn arguments_are_written_once() {
    const ARGUMENTS: usize = 100_000;
    let mut script = Script::with_batch(Memory::default(), "one", &["a"]).unwrap();
    let mut transition = intend("one", "a", "e1", Replay::Never).unwrap();
    let Transition::IntendTool { intent, .. } = &mut transition else {
        unreachable!("it is an intent");
    };
    intent.evidence = Payload::new(1, "x".repeat(ARGUMENTS));
    let written = |script: &Script<Memory>| script.fixture.0.bytes_written(&script.scope).unwrap();
    let before = written(&script);
    script.commit(transition).unwrap();
    let intended = written(&script);
    script
        .commit(record("one", "e1", success(EffectState::Completed)).unwrap())
        .unwrap();
    let settled = written(&script);
    let (intended, settled) = (intended - before, settled - intended);
    assert!(intended < ARGUMENTS as u64 + 5_000, "{intended}");
    assert!(settled < 5_000, "{settled}");
}
