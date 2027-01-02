//! Full snapshots replace the file atomically. Reuse an unchanged history
//! prefix when saving consecutive tool checkpoints or preference changes.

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
        self.history = history.into();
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
mod tests;
