//! Active time stands still only while every started call that has not
//! settled waits for an approval. Time moves only when a test says so.
use super::*;

struct Desk {
    now: Mutex<Instant>,
    timers: Mutex<Vec<(Instant, oneshot::Sender<()>)>>,
    gates: Mutex<HashMap<String, oneshot::Receiver<()>>>,
    recorded: bool,
    active: Mutex<Vec<(String, u64)>>,
    disk: Mutex<Disk>,
}

impl Desk {
    fn new(recorded: bool) -> Self {
        Self {
            now: Mutex::new(Instant::now()),
            timers: Mutex::default(),
            gates: Mutex::default(),
            recorded,
            active: Mutex::default(),
            disk: Mutex::default(),
        }
    }

    /// `approve ID` or `execute ID` waits until this is sent.
    fn hold(&self, step: &str) -> oneshot::Sender<()> {
        let (release, gate) = oneshot::channel();
        self.gates.lock().unwrap().insert(step.into(), gate);
        release
    }

    async fn pass(&self, step: &str, id: &str) {
        let gate = self.gates.lock().unwrap().remove(&format!("{step} {id}"));
        if let Some(gate) = gate {
            gate.await.unwrap();
        }
    }

    fn advance(&self, seconds: u64) {
        let mut now = self.now.lock().unwrap();
        *now += Duration::from_secs(seconds);
        let due: Vec<_> = self
            .timers
            .lock()
            .unwrap()
            .extract_if(.., |(at, _)| *at <= *now)
            .collect();
        drop(now);
        for (_, timer) in due {
            let _ = timer.send(());
        }
    }

    fn waiting_timers(&self) -> usize {
        let mut timers = self.timers.lock().unwrap();
        timers.retain(|(_, timer)| !timer.is_canceled());
        timers.len()
    }
}

#[async_trait]
impl RunRecorder for Desk {
    async fn record(&self, state: &RunState<'_>) -> Result<()> {
        self.disk.lock().unwrap().saved.store(state)
    }

    async fn tool_settled(&self, settled: &SettledTool<'_>) -> Result<()> {
        let bytes = settled.to_vec()?;
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        self.disk.lock().unwrap().settled.push(bytes);
        let active = saved["spent"]["active"]["secs"].as_u64().unwrap();
        let id = settled.call().id.clone();
        self.active.lock().unwrap().push((id, active));
        Ok(())
    }
}

#[async_trait]
impl Host for Desk {
    fn event(&self, _: RunnerEvent) {}

    fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }

    async fn sleep(&self, delay: Duration) {
        let (fire, timer) = oneshot::channel();
        self.timers.lock().unwrap().push((self.now() + delay, fire));
        timer.await.unwrap();
    }

    fn run_recorder(&self) -> Option<&dyn RunRecorder> {
        self.recorded.then_some(self)
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.pass("approve", &call.id).await;
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.pass("execute", &call.id).await;
        ToolOutcome::Success(json!(1))
    }
}

fn input(script: &Arc<Script>) -> Turn {
    let mut turn = turn(script);
    turn.limits.timeout = Some(Duration::from_secs(10));
    turn
}

fn pair() -> Vec<E> {
    calls(&[
        ("asks", "double", r#"{"value":1}"#),
        ("works", "double", r#"{"value":2}"#),
    ])
}

#[tokio::test]
async fn an_approval_counts_while_another_call_works_and_not_after() {
    let script = Script::new("a", [pair()]);
    let desk = Desk::new(true);
    let approve = desk.hold("approve asks");
    let work = desk.hold("execute works");
    let _never = desk.hold("execute asks");
    let mut task = Box::pin(run(input(&script), &desk));
    assert!(poll!(&mut task).is_pending());
    desk.advance(4);
    assert!(poll!(&mut task).is_pending());
    work.send(()).unwrap();
    assert!(poll!(&mut task).is_pending());
    assert_eq!(*desk.active.lock().unwrap(), [("works".into(), 4)]);

    // Only the person is awaited now, for an hour, and then no timer runs.
    desk.advance(3600);
    assert!(poll!(&mut task).is_pending());
    assert_eq!(desk.waiting_timers(), 0);
    desk.advance(3600);
    approve.send(()).unwrap();
    assert!(poll!(&mut task).is_pending());
    assert_eq!(desk.waiting_timers(), 1);

    desk.advance(5);
    assert!(poll!(&mut task).is_pending());
    desk.advance(1);
    let std::task::Poll::Ready(result) = poll!(&mut task) else {
        unreachable!("ten active seconds passed")
    };
    assert!(matches!(result, Err(Error::Timeout)));
}

#[tokio::test]
async fn a_queued_call_does_not_keep_the_clock_running() {
    let script = Script::new("a", [pair(), finish()]);
    let desk = Desk::new(true);
    let approve = desk.hold("approve asks");
    let mut turn = input(&script);
    turn.limits.max_parallel_tools = 1;
    let mut task = Box::pin(run(turn, &desk));
    assert!(poll!(&mut task).is_pending());
    desk.advance(3600);
    assert!(poll!(&mut task).is_pending());
    approve.send(()).unwrap();
    assert!(task.await.is_ok());
    assert_eq!(*desk.active.lock().unwrap(), [
        ("asks".into(), 0),
        ("works".into(), 0)
    ]);
}

#[tokio::test]
async fn two_overlapping_approvals_pause_until_the_first_answer() {
    let script = Script::new("a", [pair()]);
    let desk = Desk::new(true);
    let first = desk.hold("approve asks");
    let _second = desk.hold("approve works");
    let _never = desk.hold("execute asks");
    let mut task = Box::pin(run(input(&script), &desk));
    assert!(poll!(&mut task).is_pending());
    desk.advance(60);
    assert!(poll!(&mut task).is_pending());
    first.send(()).unwrap();
    assert!(poll!(&mut task).is_pending());
    // The second still waits, but the first one works.
    desk.advance(10);
    let std::task::Poll::Ready(result) = poll!(&mut task) else {
        unreachable!("ten active seconds passed")
    };
    assert!(matches!(result, Err(Error::Timeout)));
}

#[tokio::test]
async fn without_a_recorder_the_timeout_still_includes_approvals() {
    let script = Script::new("a", [pair()]);
    let desk = Desk::new(false);
    let _never = desk.hold("approve asks");
    let mut task = Box::pin(run(input(&script), &desk));
    assert!(poll!(&mut task).is_pending());
    desk.advance(10);
    let std::task::Poll::Ready(result) = poll!(&mut task) else {
        unreachable!("ten seconds passed")
    };
    assert!(matches!(result, Err(Error::Timeout)));
}

#[tokio::test]
async fn time_used_inside_a_batch_is_kept_when_it_resumes() {
    let script = Script::new("a", [pair()]);
    let desk = Desk::new(true);
    let work = desk.hold("execute works");
    let _never = desk.hold("execute asks");
    {
        let mut task = Box::pin(run(input(&script), &desk));
        assert!(poll!(&mut task).is_pending());
        desk.advance(4);
        work.send(()).unwrap();
        assert!(poll!(&mut task).is_pending());
    }
    let state = desk.disk.lock().unwrap().partial();
    assert_eq!(state.active_time(), Duration::from_secs(4));

    let desk = Desk::new(true);
    let _never = desk.hold("execute asks");
    let mut task = Box::pin(resume(empty(&script), &desk, state));
    assert!(poll!(&mut task).is_pending());
    desk.advance(5);
    assert!(poll!(&mut task).is_pending());
    desk.advance(1);
    let std::task::Poll::Ready(result) = poll!(&mut task) else {
        unreachable!("ten active seconds passed over both processes")
    };
    assert!(matches!(result, Err(Error::Timeout)));
}
