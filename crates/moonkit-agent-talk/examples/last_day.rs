//! What your agents said to each other in the last 24 hours, from the logs on
//! this computer. Nothing is written or sent.
//!
//! ```sh
//! cargo run --release -p moonkit-agent-talk --example last_day
//! cargo run --release -p moonkit-agent-talk --example last_day -- --words
//! ```
//!
//! It prints counts alone, or with `--words` each message too. `--days 7` looks
//! further back.

use {
    moonkit_agent_talk::{
        App, Event, Kind, Pace, Party, Reader, Replay, Shared, Talk, Transcript, UnixMillis, Words,
    },
    std::{
        collections::BTreeMap,
        env, fs,
        io::{self, BufRead as _, BufReader},
        path::{Path, PathBuf},
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    },
};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let words = args.iter().any(|arg| arg == "--words");
    let days = args.iter().position(|arg| arg == "--days");
    let days = days.and_then(|at| args.get(at + 1)?.parse().ok());
    let span = DAY * days.unwrap_or(1);
    let since = SystemTime::now() - span;
    let Some(home) = env::home_dir() else {
        return Err(io::Error::other("no home folder"));
    };

    let started = Instant::now();
    let mut talk = Talk::default();
    let (mut logs, mut bytes, mut unread) = (0, 0, 0);
    let places = [
        (App::Claude, home.join(".claude/projects")),
        (App::Codex, home.join(".codex/sessions")),
    ];
    for (app, folder) in places {
        for path in changed(&folder, since) {
            let mut reader = Reader::new(app);
            bytes += read(&path, &mut reader, &mut talk)?;
            logs += 1;
            unread += reader.unread();
        }
    }
    let took = started.elapsed();

    let from = UnixMillis(millis(since));
    let started = Instant::now();
    let mut transcript = talk.transcript();
    let sorted = started.elapsed();
    transcript.messages.retain(|message| message.at >= from);
    println!(
        "{logs} logs, {} MB, read in {took:.1?}, sorted in {sorted:.1?}",
        bytes / 1_000_000
    );
    println!("{unread} lines not understood\n");
    counts(&transcript);
    let replay = Replay::new(
        &transcript,
        from..=UnixMillis(millis(SystemTime::now())),
        Pace::default(),
    );
    println!("\nA replay plays {:.0?}", replay.length());
    if words {
        println!();
        messages(&transcript);
    }
    Ok(())
}

/// The logs under `folder` written to since `since`.
fn changed(folder: &Path, since: SystemTime) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let (path, Ok(about)) = (entry.path(), entry.metadata()) else {
            continue;
        };
        if about.is_dir() {
            found.extend(changed(&path, since));
        } else if path.extension().is_some_and(|kind| kind == "jsonl")
            && about.modified().is_ok_and(|at| at >= since)
        {
            found.push(path);
        }
    }
    found
}

fn read(path: &Path, reader: &mut Reader, talk: &mut Talk) -> io::Result<usize> {
    let mut file = BufReader::with_capacity(256 << 10, fs::File::open(path)?);
    let (mut line, mut bytes) = (Vec::new(), 0);
    while file.read_until(b'\n', &mut line)? > 0 {
        bytes += line.len();
        talk.extend(reader.line(&line).into_iter().filter(told));
        line.clear();
    }
    Ok(bytes)
}

/// Where an app would leave a message out, or hide secrets with
/// `Event::redact`.
fn told(_: &Event) -> bool {
    true
}

/// `text` with nothing a terminal would obey, or that changes the order it is
/// read in.
fn harmless(text: &str) -> String {
    let obeyed = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.replace(obeyed, "\u{fffd}")
}

fn millis(time: SystemTime) -> i64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

fn counts(transcript: &Transcript) {
    let mut kinds: BTreeMap<_, (usize, usize)> = BTreeMap::new();
    let mut unknown = 0;
    for message in &transcript.messages {
        let key = (message.kind.group(), format!("{:?}", message.kind));
        let (count, sealed) = kinds.entry(key).or_default();
        *count += 1;
        *sealed += usize::from(message.words == Words::Sealed);
        unknown += usize::from(
            [&message.from, &message.to]
                .iter()
                .any(|party| matches!(party, Party::Unknown(_) | Party::Call(_))),
        );
    }
    for ((group, kind), (count, sealed)) in &kinds {
        let note = match sealed {
            0 => String::new(),
            sealed => format!("  ({sealed} encrypted)"),
        };
        println!("{:<9}{kind:<22}{count:>6}{note}", format!("{group:?}"));
    }
    println!(
        "\n{} messages, {unknown} with someone unknown",
        transcript.messages.len()
    );
}

fn messages(transcript: &Transcript) {
    let name = |party: &Party| match party {
        Party::User => "You".to_owned(),
        Party::Agent(id) => {
            let agent = transcript.agents.iter().find(|agent| agent.id == *id);
            let name = agent.and_then(|agent| agent.name.clone());
            // The start of an id is its time: many share it.
            name.unwrap_or_else(|| {
                id.0.chars()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .iter()
                    .rev()
                    .collect()
            })
        },
        Party::Shared(Shared::Board(name)) => format!("board {name}"),
        Party::Shared(Shared::Memory) => "memory".to_owned(),
        Party::Shared(Shared::Locks) => "locks".to_owned(),
        Party::Call(_) => "sub-agent?".to_owned(),
        Party::Unknown(name) => format!("{name}?"),
        other @ (Party::Shared(_) | _) => format!("{other:?}"),
    };
    for message in &transcript.messages {
        let words = match &message.words {
            Words::Said(excerpt) => excerpt.text.replace('\n', " "),
            Words::Sealed => "(encrypted)".to_owned(),
            Words::Silent => String::new(),
        };
        let seconds = message.at.as_secs().rem_euclid(24 * 60 * 60);
        let to = if message.kind == Kind::Woken {
            String::new()
        } else {
            format!(" -> {}", name(&message.to))
        };
        let line = format!(
            "{:02}:{:02} UTC  {:?}  {}{to}: {}",
            seconds / 3600,
            seconds % 3600 / 60,
            message.kind,
            name(&message.from),
            words.chars().take(110).collect::<String>(),
        );
        println!("{}", harmless(&line));
    }
}
