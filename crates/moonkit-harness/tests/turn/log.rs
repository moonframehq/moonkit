//! What a driver keeps of a recorded run: one state, and a log it only ever
//! appends to. Nothing else may be needed to go on.
use {
    super::*,
    moonkit_harness::{RunState, StateError, Transcript},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Saved {
    pub step: Vec<u8>,
    pub log: Vec<Arc<[u8]>>,
    /// Names the log without a state.
    pub head: Vec<u8>,
}

impl Saved {
    pub fn store(&mut self, state: &RunState<'_>) -> Result<()> {
        self.step = state.to_step()?;
        self.append(state.transcript());
        Ok(())
    }

    pub fn append(&mut self, transcript: &Transcript) {
        // A test that resumes on an empty disk has no use for the rest.
        let starts = transcript.entries() == transcript.changes().len() as u64;
        if self.log.is_empty() && !starts {
            return;
        }
        for record in transcript.changes() {
            assert_eq!(record.index(), self.log.len() as u64);
            self.log.push(record.bytes().into());
        }
        assert_eq!(transcript.entries(), self.log.len() as u64);
        self.head = transcript.to_vec().unwrap();
    }

    pub fn load(&self) -> Result<RunState<'static>, StateError> {
        RunState::from_step(&self.step, &self.log)
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.step).unwrap()
    }

    /// The same log with an altered state.
    pub fn with(&self, state: &Value) -> Self {
        Self {
            step: state.to_string().into(),
            log: self.log.clone(),
            head: self.head.clone(),
        }
    }
}
