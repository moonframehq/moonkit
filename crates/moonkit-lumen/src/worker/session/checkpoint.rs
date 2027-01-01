//! Reuse JSON for an unchanged history prefix. The disk format stays a
//! complete, independently readable and atomically replaced State.

use std::io::{self, BufWriter, Write};

use super::{ChatMessage, State};

const LIMIT: usize = 256 * 1024;

#[derive(Clone, Default)]
pub(super) struct Prefix {
    messages: usize,
    bytes: Vec<u8>,
}

impl State {
    // Clone just the routing header without copying retained messages.
    pub(in crate::worker) fn header(&mut self) -> Self {
        let history = std::mem::take(&mut self.history);
        let encoded = std::mem::take(&mut self.encoded);
        let next = self.clone();
        self.history = history;
        self.encoded = encoded;
        next
    }

    pub(in crate::worker) fn replace_history(
        &mut self,
        history: Vec<ChatMessage>,
        previous: &mut Self,
    ) {
        // Compare every typed field, including hidden reasoning and tool
        // metadata. Compaction, editing or sanitizing can change old messages.
        self.encoded = if previous.encoded.messages > 0
            && previous.encoded.messages == previous.history.len()
            && history.starts_with(&previous.history)
        {
            std::mem::take(&mut previous.encoded)
        } else {
            Prefix::default()
        };
        self.history = history;
    }

    pub(super) fn write_checkpoint(&mut self, file: &mut std::fs::File) -> io::Result<()> {
        let history = std::mem::take(&mut self.history);
        let header = serde_json::to_vec(&self);
        self.history = history;
        let header = header?;
        let mut prefix = std::mem::take(&mut self.encoded);
        // Fall back to plain serde if the schema ever moves history.
        if !header.ends_with(br#""history":[]}"#) {
            let mut writer = BufWriter::new(file);
            serde_json::to_writer(&mut writer, self)?;
            return writer.flush();
        }
        let mut writer = BufWriter::with_capacity(LIMIT, file);
        let start = header.len() - 2;
        writer.write_all(&header[..start])?;
        writer.write_all(&prefix.bytes)?;
        for (i, message) in self.history.iter().enumerate().skip(prefix.messages) {
            if i != 0 {
                writer.write_all(b",")?;
            }
            serde_json::to_writer(&mut writer, message)?;
        }
        // Only retain the bytes when the whole history fit in the buffer.
        // Large attachments stream directly to the staged file as before.
        if writer.get_ref().metadata()?.len() == 0 {
            let tail = &writer.buffer()[start + prefix.bytes.len()..];
            // Clamp geometric growth even if the previous capacity was
            // just above half the limit.
            if prefix.bytes.capacity() > LIMIT / 2 {
                prefix.bytes.reserve_exact(tail.len());
            }
            prefix.bytes.extend_from_slice(tail);
            prefix.messages = self.history.len();
            self.encoded = prefix;
        }
        writer.write_all(b"]}")?;
        writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        moonkit_llm::{ContentPart, ToolCall},
        serde_json::json,
        std::io::{Read, Seek},
    };

    fn state() -> anyhow::Result<State> {
        Ok(serde_json::from_value(json!({
            "cwd": "/work", "version": 1, "history": [ChatMessage::system("instructions")]
        }))?)
    }

    fn verify(state: &mut State) -> anyhow::Result<()> {
        let mut file = tempfile::tempfile()?;
        state.write_checkpoint(&mut file)?;
        file.rewind()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        assert_eq!(bytes, serde_json::to_vec(state)?);
        let resumed: State = serde_json::from_slice(&bytes)?;
        assert_eq!(resumed.history, state.history);
        assert!(resumed.encoded.bytes.is_empty());
        Ok(())
    }

    fn append(previous: &mut State, messages: Vec<ChatMessage>) -> State {
        let mut next = previous.header();
        next.replace_history(messages, previous);
        next
    }

    #[test]
    fn only_exact_history_survives_reuse_and_headers_always_change() -> anyhow::Result<()> {
        let mut old = state()?;
        old.history
            .push(ChatMessage::user("a quote \" and a newline\n🪐"));
        old.history
            .push(ChatMessage::assistant_with_tools(None, vec![ToolCall {
                id: "call-1".into(),
                name: "read_file".into(),
                arguments: json!({"path":"abc"}),
                argument_diagnostic: None,
                metadata: Some(serde_json::from_value(
                    json!({"thought_signature":"private"}),
                )?),
            }]));
        old.history.push(ChatMessage::tool("call-1", "result"));
        old.interrupted = true;
        verify(&mut old)?;
        let mut messages = old.history.clone();
        messages.push(ChatMessage::assistant("reply"));
        let mut next = append(&mut old, messages);
        next.checkpoint = Some("changed".to_owned());
        next.interrupted = false;
        assert_eq!(next.encoded.messages, old.history.len());
        verify(&mut next)?;
        next.title = Some("new title".to_owned());
        verify(&mut next)?;

        // A cancelled save must leave the old checkpoint fully writable.
        verify(&mut old)?;
        let mut sanitized = next.history.clone();
        let ChatMessage::Assistant { tool_calls, .. } = &mut sanitized[2] else {
            anyhow::bail!("missing assistant");
        };
        tool_calls[0].metadata = None;
        let mut changed = append(&mut next, sanitized);
        assert!(changed.encoded.bytes.is_empty());
        verify(&mut changed)?;
        let mut compacted = append(&mut changed, vec![ChatMessage::system("summary")]);
        assert!(compacted.encoded.bytes.is_empty());
        verify(&mut compacted)?;
        Ok(())
    }

    #[test]
    fn large_attachments_stream_without_retaining_a_second_copy() -> anyhow::Result<()> {
        let mut old = state()?;
        verify(&mut old)?;
        let mut messages = old.history.clone();
        messages.push(ChatMessage::user_multimodal(vec![
            ContentPart::Image {
                media_type: "image/png".into(),
                data: "a".repeat(LIMIT * 2),
            },
            ContentPart::Text("after the image".into()),
        ]));
        let mut large = append(&mut old, messages);
        verify(&mut large)?;
        assert!(large.encoded.bytes.is_empty());
        verify(&mut large)?;
        Ok(())
    }

    #[test]
    #[ignore = "local timing comparison, no timing threshold"]
    fn compare_growing_history_writes() -> anyhow::Result<()> {
        use std::time::{Duration, Instant};
        let mut old = state()?;
        let mut full = Duration::ZERO;
        let mut incremental = Duration::ZERO;
        for i in 0..100 {
            let mut messages = old.history.clone();
            messages.push(ChatMessage::user(format!("question {i}")));
            messages.push(ChatMessage::assistant(format!(
                "answer {i} {}",
                "example ".repeat(128)
            )));
            let mut plain = tempfile::tempfile()?;
            let mut cached = tempfile::tempfile()?;
            let mut next = old.header();
            let start = Instant::now();
            next.replace_history(messages, &mut old);
            next.write_checkpoint(&mut cached)?;
            incremental += start.elapsed();
            let start = Instant::now();
            let mut writer = BufWriter::new(&mut plain);
            serde_json::to_writer(&mut writer, &next)?;
            writer.flush()?;
            full += start.elapsed();
            drop(writer);
            assert_eq!(plain.metadata()?.len(), cached.metadata()?.len());
            old = next;
        }
        eprintln!("100 growing history writes, full {full:?}, incremental {incremental:?}");
        Ok(())
    }
}
