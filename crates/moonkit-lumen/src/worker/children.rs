//! Only foreground children of an approved spawn call. The runner owns
//! execution and budgets. Here each activity has its own ACP stop handle.
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
};

use {
    crate::project::{ActivityKind, ActivityState},
    acp::v1 as wire,
    moonkit_harness::{Delegation, RunnerEvent, SubAgentOutcome},
    moonkit_llm::ToolCall,
    moonkit_provider_setup::CancellationToken,
    serde_json::Value,
};

use {
    super::{Duration, Host, out},
    crate::project::{Report, Tag},
};

pub(super) const SPAWN: &str = "spawn_agent";
const ALLOWED: &[&str] = &["list_files", "read_file", "search"];

pub(super) fn policy() -> Delegation {
    Delegation {
        allowed_tools: ALLOWED.iter().map(|s| s.to_string()).collect(),
        max_depth: 1,
        max_parallel: 2,
        max_children: 4,
        max_iterations: 8,
        max_tool_calls: 12,
        timeout: Duration::from_secs(120),
    }
}

pub(super) fn task(args: &Value) -> &str {
    args["task"].as_str().unwrap_or("Subagent")
}

struct Active {
    card: String,
    stop: CancellationToken,
    steps: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Children(Mutex<HashMap<String, Active>>);

impl Children {
    pub(super) fn stop(&self, card: &str) {
        if let Some(child) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|c| c.card == card)
        {
            child.stop.cancel();
        }
    }

    pub(super) async fn cancelled(&self, id: &str) {
        let stop = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .map(|child| child.stop.clone());
        if let Some(stop) = stop {
            stop.cancelled().await;
        }
    }

    pub(super) fn step(&self, id: &str, step: &str) {
        if let Some(child) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(id)
        {
            child.steps.insert(step.into());
        }
    }

    pub(super) fn parent(&self, step: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|c| c.steps.contains(step))
            .map(|c| c.card.clone())
    }

    pub(super) fn allowed(&self, call: &ToolCall) -> bool {
        let all = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(child) = all.values().find(|c| c.steps.contains(&call.id)) {
            return !child.stop.is_cancelled() && ALLOWED.contains(&call.name.as_str());
        }
        // Never treat a late namespaced request as a top-level grant.
        !call.id.starts_with("moonkit-child-")
    }

    pub(super) fn finish(&self, host: &Host<'_>) {
        let mut all = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, child) in all.drain() {
            child.stop.cancel();
            report(
                host,
                &child.card,
                Report::new(ActivityKind::Subagent, ActivityState::Killed),
            );
        }
    }

    pub(super) fn started(&self, host: &Host<'_>, id: &str, task: &str, model: &str) {
        let Some(card) = host.existing_card(id) else {
            return;
        };
        let mut all = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        all.insert(id.into(), Active {
            card: card.clone(),
            stop: CancellationToken::new(),
            steps: HashSet::new(),
        });
        let mut running = Report::stoppable(ActivityKind::Subagent);
        running.label = Some(task.into());
        running.detail = Some(format!("Running · {model}"));
        report(host, &card, running);
    }

    pub(super) fn ended(&self, host: &Host<'_>, id: &str, outcome: SubAgentOutcome, steps: usize) {
        let Some(child) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id)
        else {
            return;
        };
        let (state, label) = match outcome {
            SubAgentOutcome::Completed => (ActivityState::Finished, "Completed"),
            SubAgentOutcome::Cancelled => (ActivityState::Killed, "Stopped"),
            SubAgentOutcome::TimedOut => (ActivityState::Failed, "Timed out"),
            SubAgentOutcome::Failed => (ActivityState::Failed, "Failed"),
        };
        for step in child.steps {
            host.end(&step, false, "Child step interrupted");
        }
        let mut terminal = Report::new(ActivityKind::Subagent, state);
        terminal.detail = Some(format!("{label} · {steps} tool calls"));
        report(host, &child.card, terminal);
    }

    pub(super) fn event(&self, host: &Host<'_>, parent: &str, event: RunnerEvent) {
        use moonkit_harness::Host as _;
        #[allow(
            clippy::wildcard_enum_match_arm,
            reason = "Only tool calls may leave the child session"
        )]
        match &event {
            RunnerEvent::ToolCallStart { id, .. } | RunnerEvent::ToolCallRejected { id, .. } => {
                self.step(parent, id)
            },
            RunnerEvent::ToolCallEnd { .. } => {},
            // Private child text and reasoning never become parent deltas.
            // The runner accounts for child usage in the turn total.
            _ => return,
        }
        host.event(event);
    }
}

fn report(host: &Host<'_>, card: &str, report: Report) {
    let update = wire::ToolCallUpdate::new(card.to_owned(), wire::ToolCallUpdateFields::new())
        .meta(Tag::activity(report).meta());
    host.emit(out::update(
        host.id,
        wire::SessionUpdate::ToolCallUpdate(update),
    ));
}

#[cfg(test)]
mod tests;
