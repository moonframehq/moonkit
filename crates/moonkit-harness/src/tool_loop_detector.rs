//! Loop detector for repeated identical tool-call failures (issue #658).
//!
//! Tracks a short ring buffer of recent tool-call outcomes and fires an
//! escalating intervention when the model gets stuck calling the same tool
//! with the same arguments (or producing the same error) repeatedly.
//!
//! Two escalation stages:
//! 1. **Nudge** — inject a directive system/user message telling the model
//!    to stop, explain what it was trying to do, and respond in text.
//! 2. **Tool stripping** — on the very next iteration, pass an empty tool
//!    schema list to the LLM so it *physically* cannot emit another tool call.
//!
//! A successful tool call resets both the ring buffer and the escalation
//! stage.

use std::collections::VecDeque;

use {
    serde::{Deserialize, Serialize},
    serde_json::Value,
};

/// Fingerprint of a single tool-call outcome used for loop detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallFingerprint {
    pub tool_name: String,
    /// Hash of the tool error string, `None` when the tool returned a
    /// logical failure without an error message.
    pub error_hash: Option<u64>,
    /// Bounded evidence permitted by the persistence hook.
    pub error_text: Option<String>,
    /// Raw arguments (kept for formatting the intervention message).
    pub arguments: Value,
}

impl ToolCallFingerprint {
    /// Create a fingerprint for a **failed** tool call.
    ///
    /// `error` may be `None` when the tool returned `{success: false}` but
    /// no `error` field — the call is still treated as a failure by the
    /// detector so it contributes to the reflex-loop window.
    #[must_use]
    pub fn failure(
        tool_name: &str,
        arguments: &Value,
        error: Option<&str>,
        display_limit: usize,
    ) -> Self {
        Self {
            tool_name: tool_name.to_string(),
            error_hash: error.map(hash_str),
            error_text: error
                .filter(|_| display_limit > 0)
                .map(|text| moonkit_llm::sanitize_tool_result(text, display_limit.min(2048))),
            arguments: arguments.clone(),
        }
    }
}

/// Escalation stages for the loop detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum InterventionStage {
    /// No intervention active.
    #[default]
    None,
    /// Stage 1 fired: a directive nudge has been injected; the next iteration
    /// still passes the normal tool schemas.
    Nudged,
    /// Stage 2 fired: the next iteration will pass an empty tool list, forcing
    /// a text response. After that one forced-text turn the state returns to
    /// [`InterventionStage::None`].
    StripTools,
}

/// Result of recording a new fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopDetectorAction {
    /// No intervention — continue normally.
    None,
    /// Stage 1: inject a directive intervention message for the next LLM call.
    InjectNudge,
    /// Stage 2: strip tool schemas on the next LLM call.
    StripTools,
}

/// Rolling loop detector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolLoopDetector {
    recent: VecDeque<ToolCallFingerprint>,
    window: usize,
    strip_on_second_fire: bool,
    stage: InterventionStage,
    /// Whether the stage-1 nudge has already been surfaced to the runner for
    /// the current intervention cycle. Cleared on a hard reset (success or
    /// `clear_strip_tools`).
    nudge_delivered: bool,
}

impl ToolLoopDetector {
    /// Create a new detector with the given window size. `window == 0`
    /// disables detection entirely.
    #[must_use]
    pub fn new(window: usize, strip_on_second_fire: bool) -> Self {
        Self {
            recent: VecDeque::new(),
            window,
            strip_on_second_fire,
            stage: InterventionStage::None,
            nudge_delivered: false,
        }
    }

    #[must_use]
    pub fn stage(&self) -> InterventionStage {
        self.stage
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.window > 0
    }

    /// Reset state after a successful tool call.
    pub fn reset(&mut self) {
        self.recent.clear();
        self.stage = InterventionStage::None;
        self.nudge_delivered = false;
    }

    /// Record a tool-call outcome and compute the next action.
    ///
    /// Returns:
    /// - `None` when no intervention should fire.
    /// - `InjectNudge` on the first fire (stage 1).
    /// - `StripTools` on the second consecutive fire, if enabled.
    pub fn record(&mut self, fp: ToolCallFingerprint) -> LoopDetectorAction {
        if self.window == 0 {
            return LoopDetectorAction::None;
        }

        self.recent.push_back(fp);
        while self.recent.len() > self.window {
            self.recent.pop_front();
        }

        if self.recent.len() < self.window {
            return LoopDetectorAction::None;
        }

        // All entries are failures (we only push failures past the success reset above).
        // Check for identity: same tool + (same args OR same error).
        if !self.all_match() {
            return LoopDetectorAction::None;
        }

        match self.stage {
            InterventionStage::None => {
                self.stage = InterventionStage::Nudged;
                LoopDetectorAction::InjectNudge
            },
            InterventionStage::Nudged if self.strip_on_second_fire => {
                self.stage = InterventionStage::StripTools;
                LoopDetectorAction::StripTools
            },
            InterventionStage::Nudged | InterventionStage::StripTools => {
                // Already escalated — don't re-fire.
                LoopDetectorAction::None
            },
        }
    }

    /// Called by the runner once the post-strip iteration has run. Fully
    /// resets the detector so the next window starts fresh.
    ///
    /// Clearing only the stage but not the ring buffer would leave the deque
    /// still full of `window` matching failures. A single new identical
    /// failure after tools are restored would immediately re-fire stage 2
    /// (`stage: Nudged` + `strip_on_second_fire: true`), oscillating between
    /// strip-tools and normal turns until `max_iterations` — giving the model
    /// almost no runway after the first escalation cycle. Treat the forced
    /// text turn as a hard reset of the detector state.
    pub fn clear_strip_tools(&mut self) {
        if self.stage == InterventionStage::StripTools {
            self.stage = InterventionStage::None;
            self.recent.clear();
            self.nudge_delivered = false;
        }
    }

    /// Compute the action the runner should apply at the end of a batch based
    /// on the detector's current state, and advance the internal bookkeeping
    /// so the same action is not returned twice.
    ///
    /// This is the **authoritative** way for the runner to decide whether to
    /// intervene. It sidesteps two edge cases that per-call [`Self::record`]
    /// return values hit when a batch contains a mix of outcomes:
    ///
    /// 1. **False intervention after a trailing success in the same batch.**
    ///    `[fail, fail, success]` used to leave `pending_intervention` set
    ///    from the fail that pushed the window full, even though the trailing
    ///    success already called [`Self::reset`]. Deriving the action from
    ///    the post-batch `stage` returns `None` in this case.
    ///
    /// 2. **Stage-skip when both escalations fire within one batch.**
    ///    `[fail, fail, fail]` (from a window of 3) used to return
    ///    `InjectNudge` on call 3 and `StripTools` on call 4 — the runner
    ///    would apply only the last one and the nudge was never delivered,
    ///    robbing the model of its chance to recover via plain text. If the
    ///    state is `StripTools` but the nudge has not yet been delivered,
    ///    demote the stage back to `Nudged` and return `InjectNudge` so the
    ///    nudge lands first; strip-tools will fire on the next batch if the
    ///    pattern repeats.
    pub fn consume_pending_action(&mut self) -> LoopDetectorAction {
        match self.stage {
            InterventionStage::None => LoopDetectorAction::None,
            InterventionStage::Nudged => {
                if self.nudge_delivered {
                    LoopDetectorAction::None
                } else {
                    self.nudge_delivered = true;
                    LoopDetectorAction::InjectNudge
                }
            },
            InterventionStage::StripTools => {
                if self.nudge_delivered {
                    LoopDetectorAction::StripTools
                } else {
                    // Stage-skip guard — see doc comment above.
                    self.stage = InterventionStage::Nudged;
                    self.nudge_delivered = true;
                    LoopDetectorAction::InjectNudge
                }
            },
        }
    }

    /// Borrow the failure window in execution order.
    #[must_use]
    pub fn window(&self) -> &VecDeque<ToolCallFingerprint> {
        &self.recent
    }

    fn all_match(&self) -> bool {
        let Some(first) = self.recent.front() else {
            return false;
        };
        let all_same_tool = self.recent.iter().all(|fp| fp.tool_name == first.tool_name);
        if !all_same_tool {
            return false;
        }
        let all_same_args = self.recent.iter().all(|fp| fp.arguments == first.arguments);
        let all_same_error = first.error_hash.is_some()
            && self
                .recent
                .iter()
                .all(|fp| fp.error_hash == first.error_hash);
        all_same_args || all_same_error
    }
}

/// Build the stage-1 nudge intervention message from the current window.
#[must_use]
pub fn format_intervention_message(window: &VecDeque<ToolCallFingerprint>) -> String {
    let mut msg = String::from("SYSTEM INTERVENTION — LOOP DETECTED\n\nYour last ");
    msg.push_str(&window.len().to_string());
    msg.push_str(" tool calls were:\n");
    let tool_name = window
        .front()
        .map_or("this tool", |fp| fp.tool_name.as_str());
    let tool_name = &tool_name[..tool_name.floor_char_boundary(128)];
    for (i, fp) in window.iter().enumerate() {
        let args = moonkit_llm::sanitize_tool_result(&fp.arguments.to_string(), 2048);
        let err = fp.error_text.as_deref().unwrap_or("(no error)");
        let line = format!("  {}. {tool_name}({args}) → error: {err}\n", i + 1);
        if msg.len() + line.len() > 8192 {
            msg.push_str("  (additional failures omitted)\n");
            break;
        }
        msg.push_str(&line);
    }

    msg.push_str(
        "\nThese failures share arguments or an error. Retrying with the same arguments will fail \
         again.\n\nOn your next turn:\n",
    );
    msg.push_str(&format!(
        "1. Do NOT call `{tool_name}` or any other tool.\n"
    ));
    msg.push_str("2. Do NOT repeat this call pattern.\n");
    msg.push_str("3. Respond to the user in plain text.\n");
    msg.push_str("4. Explain what you were trying to accomplish.\n");
    msg.push_str("5. If you do not know what arguments to use, ask the user for clarification.\n");
    msg.push_str("\nThe user is waiting for a text response.");
    msg
}

/// Stage-2 reinforcement message used when the runner strips tool schemas for
/// the next iteration. Kept short because the model is forced into text mode
/// regardless.
///
/// Returns `String` (not `&'static str`) so callers can treat it uniformly
/// with [`format_intervention_message`].
#[must_use]
pub fn format_strip_tools_message() -> String {
    "SYSTEM INTERVENTION — TOOLS DISABLED FOR THIS TURN\n\nYou have been caught in a reflex \
     retry loop. Tools are disabled for this single turn. Respond to the user in plain text: \
     explain what you were trying to do, and ask for clarification if needed."
        .to_string()
}

// FNV-1a. A saved run compares these across processes and builds, and the
// standard library may change its default hasher in any release.
fn hash_str(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
