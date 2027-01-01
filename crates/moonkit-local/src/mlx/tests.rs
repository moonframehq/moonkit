use {super::*, moonkit_llm::ChatMessage, std::num::NonZeroU64};

/// Supply synthetic token responses to the real worker script without
/// installing MLX, using a network connection or reading actual weights.
const MODULES: &str = r#"
import os, sys
from types import SimpleNamespace as N
assert sys.flags.isolated and sys.flags.dont_write_bytecode
assert os.environ["HF_HUB_OFFLINE"] == os.environ["TRANSFORMERS_OFFLINE"] == "1"
assert "PYTHONPATH" not in os.environ
def load(path, tokenizer_config, trust_remote_code):
    assert not trust_remote_code
    assert not tokenizer_config["trust_remote_code"]
    tokenizer=N(bos_token=None, encode=lambda prompt, **kw: list(prompt))
    return N(parameters=lambda: [("p", N(nbytes=32))]), tokenizer

def stream_generate(model, tokenizer, prompt, max_tokens, sampler):
    assert 'sample "1"\nnext' in ''.join(prompt)
    for text in ["Hi ", "🌱<|im_", "end|>hidden", "must not appear"]:
        yield N(text=text, prompt_tokens=len(prompt), generation_tokens=3, finish_reason=None)

sys.modules["mlx_lm"]=N(load=load,stream_generate=stream_generate)
sys.modules["mlx_lm.sample_utils"]=N(make_sampler=lambda temp:temp)
sys.modules["mlx.utils"]=N(tree_flatten=lambda params:params)
"#;

fn config(dir: &Path) -> std::io::Result<LocalLlmConfig> {
    std::fs::write(
        dir.join("config.json"),
        r#"{"max_position_embeddings":512}"#,
    )?;
    std::fs::write(dir.join("test.safetensors"), [])?;
    Ok(LocalLlmConfig::new("fixture", dir, Backend::Mlx))
}

#[tokio::test]
async fn actual_script_roundtrips_quotes_and_stops_across_frames() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path()).unwrap();
    let script = format!("{MODULES}\n{SCRIPT}");
    let cmd = python(Path::new("python3"), &script);
    let (process, context, bytes) = Process::launch(cmd, &config).await.unwrap();
    assert_eq!((context, bytes), (512, 32));
    let worker = process.worker(config);
    let model = crate::LocalLlmProvider::from_worker(
        "fixture".into(),
        Backend::Mlx,
        worker,
        context,
        bytes,
        crate::provider::Clock::new(|| NonZeroU64::MIN),
    );
    use moonkit_llm::LlmProvider;
    for _ in 0..2 {
        let response = model
            .complete(&[ChatMessage::user("sample \"1\"\nnext")], &[])
            .await
            .unwrap();
        assert_eq!(response.text.as_deref(), Some("Hi 🌱"));
        assert_eq!(response.usage.output_tokens, 3);
    }
    assert!(matches!(
        model
            .complete(&[ChatMessage::user("z".repeat(513))], &[])
            .await,
        Err(Failure::ContextLengthExceeded)
    ));
    assert!(model.unload().await);
}

#[tokio::test]
async fn cancelled_generation_terminates_the_stalled_child() {
    use {futures_util::StreamExt, moonkit_llm::LlmProvider};
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path()).unwrap();
    let script = r#"
input()
print('{"type":"ready","bytes":32,"context":512}')
input()
print('{"type":"delta","text":"started"}')
input()
input()
"#;
    let (process, context, bytes) = Process::launch(python(Path::new("python3"), script), &config)
        .await
        .unwrap();
    let worker = process.worker(config);
    let closed = worker.requests.clone();
    let model = crate::LocalLlmProvider::from_worker(
        "fixture".into(),
        Backend::Mlx,
        worker,
        context,
        bytes,
        crate::provider::Clock::new(|| NonZeroU64::MIN),
    );
    let mut stream = model.stream(vec![ChatMessage::user("hi")]);
    assert!(matches!(stream.next().await, Some(StreamEvent::Delta(_))));
    drop(stream);
    closed.closed().await;
    assert!(!model.is_loaded());
    assert!(model.unload().await);
}

#[tokio::test]
async fn nested_context_and_exhaustion_are_distinct_from_rejected_prompts() {
    use moonkit_llm::LlmProvider;
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path()).unwrap();
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"max_position_embeddings":4096,"text_config":{"max_position_embeddings":128}}"#,
    )
    .unwrap();
    let override_generator = r#"
def stream_generate(model, tokenizer, prompt, max_tokens, sampler):
    assert max_tokens == 128 - len(prompt)
    yield N(text="partial", finish_reason="length")
sys.modules["mlx_lm"].stream_generate = stream_generate
"#;
    let script = format!("{MODULES}\n{override_generator}\n{SCRIPT}");
    let (process, context, bytes) = Process::launch(python(Path::new("python3"), &script), &config)
        .await
        .unwrap();
    assert_eq!(context, 128);
    let model = crate::LocalLlmProvider::from_worker(
        "fixture".into(),
        Backend::Mlx,
        process.worker(config),
        context,
        bytes,
        crate::provider::Clock::new(|| NonZeroU64::MIN),
    );
    assert!(matches!(
        model.complete(&[ChatMessage::user("short")], &[]).await,
        Err(Failure::ContextLengthInterrupted)
    ));
    assert!(matches!(
        model
            .complete(&[ChatMessage::user("z".repeat(128))], &[])
            .await,
        Err(Failure::ContextLengthExceeded)
    ));
    assert!(model.unload().await);
}

#[tokio::test]
async fn packaged_probe_checks_the_same_isolated_worker_without_loading_weights() {
    let empty = tempfile::tempdir().unwrap();
    for (suffix, available) in [
        ("", true),
        ("sys.modules['mlx.utils']=None", false),
        (
            "sys.modules['mlx_lm'].load=lambda path, **kwargs: None",
            false,
        ),
        (
            "sys.modules['mlx_lm'].stream_generate=lambda model, tokenizer: None",
            false,
        ),
    ] {
        let script = format!("{MODULES}\n{suffix}\n{SCRIPT}");
        let status = python(Path::new("python3"), &script)
            .current_dir(empty.path())
            .arg("--probe")
            .status()
            .await
            .unwrap();
        assert_eq!(status.success(), available, "{suffix}");
    }
    assert!(empty.path().read_dir().unwrap().next().is_none());
}

#[tokio::test]
async fn probe_finishes_generation_before_reusing_the_worker() {
    use moonkit_llm::LlmProvider;
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path()).unwrap();
    let script = r#"
input()
print('{"type":"ready","bytes":32,"context":512}')
for expected in ["stop", "continue"]:
    input()
    print('{"type":"delta","text":"answer"}')
    assert input() == expected
    print('{"type":"done","input_tokens":2,"output_tokens":1}')
input()
"#;
    let (process, context, bytes) = Process::launch(python(Path::new("python3"), script), &config)
        .await
        .unwrap();
    let model = crate::LocalLlmProvider::from_worker(
        "fixture".into(),
        Backend::Mlx,
        process.worker(config),
        context,
        bytes,
        crate::provider::Clock::new(|| NonZeroU64::MIN),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        let messages = [ChatMessage::user("hi")];
        let (probe, answer) =
            tokio::join!(biased; model.check_availability(),model.complete(&messages,&[]));
        probe.unwrap();
        assert_eq!(answer.unwrap().text.as_deref(), Some("answer"));
        assert!(model.is_loaded());
        assert!(model.unload().await);
    })
    .await
    .unwrap();
}
