//! Apple Silicon inference via the installed MLX-LM Python package. A single
//! isolated process owns the weights. Requests never appear in its argv.
use {
    crate::{
        Backend, Error, LocalLlmConfig, Result,
        provider::{Request, Worker},
    },
    moonkit_llm::{Error as Failure, StreamEvent, Usage},
    moonkit_providers::local::ChatTemplateStreamFilter,
    std::{
        path::{Path, PathBuf},
        process::Stdio,
        time::Duration,
    },
    tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
        process::{Child, ChildStdin, ChildStdout, Command},
        sync::{mpsc, oneshot},
    },
};

// Package the worker with the executable. Probe the very same imports and
// call signatures used by inference, without opening any weights.
const SCRIPT: &str = include_str!("mlx.py");

fn python(path: &Path, script: &str) -> Command {
    let mut cmd = Command::new(path);
    cmd.args(["-I", "-B", "-u", "-c", script])
        .env_clear()
        .env("HF_HUB_OFFLINE", "1")
        .env("TRANSFORMERS_OFFLINE", "1")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

pub(crate) async fn interpreter(explicit: Option<&Path>) -> Result<PathBuf> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Err(Error::BackendUnavailable(Backend::Mlx));
    }
    let defaults = [
        "/opt/homebrew/opt/mlx-lm/libexec/bin/python",
        "/opt/homebrew/bin/python3",
        "/usr/local/bin/python3",
        "/usr/bin/python3",
    ];
    let candidates = explicit.into_iter().chain(
        defaults
            .iter()
            .filter(|_| explicit.is_none())
            .map(Path::new),
    );
    for path in candidates {
        let mut cmd = python(path, SCRIPT);
        cmd.arg("--probe");
        if let Ok(Ok(status)) = tokio::time::timeout(Duration::from_secs(15), cmd.status()).await
            && status.success()
        {
            return Ok(path.to_owned());
        }
    }
    Err(Error::BackendUnavailable(Backend::Mlx))
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame {
    Ready {
        bytes: u64,
        context: u32,
    },
    Delta {
        text: String,
    },
    Done {
        input_tokens: u32,
        output_tokens: u32,
    },
    Interrupted,
    Limit,
    Overflow,
}

struct Process {
    child: Child,
    input: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Process {
    async fn launch(mut cmd: Command, config: &LocalLlmConfig) -> Result<(Self, u32, u64)> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdin.take().ok_or(Error::WorkerStopped)?;
        let output = child.stdout.take().ok_or(Error::WorkerStopped)?;
        let mut process = Self {
            child,
            input,
            lines: BufReader::new(output).lines(),
        };
        let path = config.model_path.to_str().ok_or(Error::InvalidConfig)?;
        process
            .write(serde_json::json!({"path":path,"context":config.context_window()}))
            .await?;
        let Frame::Ready { bytes, context } = process.frame().await? else {
            return Err(Error::WorkerStopped);
        };
        if context == 0 || bytes == 0 || context > config.context_window() {
            return Err(Error::InvalidConfig);
        }
        Ok((process, context, bytes))
    }

    async fn frame(&mut self) -> Result<Frame> {
        let line = self.lines.next_line().await?.ok_or(Error::WorkerStopped)?;
        serde_json::from_str(&line).map_err(|e| Error::Load(Box::new(e)))
    }

    async fn write(&mut self, value: serde_json::Value) -> Result<()> {
        let mut line = value.to_string();
        line.push('\n');
        self.input.write_all(line.as_bytes()).await?;
        Ok(())
    }

    async fn generate(
        &mut self,
        config: &LocalLlmConfig,
        request: &Request,
    ) -> moonkit_llm::Result<Usage> {
        debug_assert!(request.tools.is_empty());
        let prompt = config
            .prompt(&request.messages)
            .map_err(|_| Failure::InvalidRequest("unsupported local input".into()))?;
        self.write(serde_json::json!({"prompt":prompt,"temperature":config.temperature,"max_tokens":config.max_tokens}))
            .await.map_err(|_|Failure::Unavailable)?;
        let mut filter = ChatTemplateStreamFilter::new();
        loop {
            match self.frame().await.map_err(|_| Failure::UnexpectedEof)? {
                Frame::Delta { text } => {
                    let (text, stop) = filter.push(&text);
                    send(request, text).await?;
                    let answer: &[u8] =
                        if stop || request.generation == crate::provider::Generation::Probe {
                            b"stop\n"
                        } else {
                            b"continue\n"
                        };
                    self.input
                        .write_all(answer)
                        .await
                        .map_err(|_| Failure::Unavailable)?;
                },
                Frame::Done {
                    input_tokens,
                    output_tokens,
                } => {
                    send(request, filter.finish()).await?;
                    return Ok(Usage {
                        input_tokens,
                        output_tokens,
                        ..Usage::default()
                    });
                },
                Frame::Interrupted => return Err(Failure::ContextLengthInterrupted),
                Frame::Limit => {
                    return Err(Failure::Protocol("local generation limit reached".into()));
                },
                Frame::Overflow => return Err(Failure::ContextLengthExceeded),
                Frame::Ready { .. } => return Err(Failure::UnexpectedEof),
            }
        }
    }

    fn worker(mut self, config: LocalLlmConfig) -> Worker {
        let (requests, mut rx) = mpsc::channel::<Request>(1);
        let (stop, stopped) = oneshot::channel();
        tokio::spawn(async move {
            loop {
                let request = tokio::select! {
                    _=self.child.wait()=>break,
                    next=rx.recv()=>match next{Some(request)=>request,None=>break},
                };
                if request.tx.is_closed() {
                    continue;
                }
                let result = tokio::select! {
                    biased;
                    ()=request.tx.closed()=>Err(Failure::Cancelled),
                    result=self.generate(&config,&request)=>result,
                };
                // A cancelled generation may be mid-prefill with no output
                // to acknowledge. Revoke the handle and kill the process.
                let stop = matches!(
                    result,
                    Err(Failure::Cancelled | Failure::UnexpectedEof | Failure::Unavailable)
                );
                if stop {
                    rx.close();
                }
                request.finish(result);
                if stop {
                    break;
                }
            }
            rx.close();
            let _ = self.child.kill().await;
            let _ = stop.send(());
        });
        Worker { requests, stopped }
    }
}

async fn send(request: &Request, text: String) -> moonkit_llm::Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    request
        .tx
        .send(StreamEvent::Delta(text))
        .await
        .map_err(|_| Failure::Cancelled)
}

pub(crate) async fn start(config: LocalLlmConfig) -> Result<(Worker, u32, u64)> {
    let executable = interpreter(config.mlx_python.as_deref()).await?;
    let cmd = python(&executable, SCRIPT);
    let (process, context, bytes) = Process::launch(cmd, &config).await?;
    Ok((process.worker(config), context, bytes))
}

#[cfg(all(test, unix))]
mod tests;
