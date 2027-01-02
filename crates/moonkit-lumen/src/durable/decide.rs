//! The rules. Each decision takes saved records and returns new ones, with
//! no clock, disk or runtime.

mod admission;
mod conversation;
mod model;
mod progress;
mod stop;
mod tool;

use super::{
    Addition, Changes, Commit, Conversation, ConversationState, Decision, Effect, Ending, Entry,
    EntryHeader, Generation, Head, Payload, Phase, Receipt, Rejection, Reply, Run, RunId, Session,
    SessionStatus, Transition, View,
};

type Result<T, E = Rejection> = std::result::Result<T, E>;

/// Decides `commit` against the records its
/// [`target`](Transition::target) names, all read in the transaction that
/// will write the answer.
///
/// A commit from another writer generation is refused before anything else.
pub fn decide(view: View, commit: Commit) -> Result<Decision> {
    let Commit {
        writer,
        at,
        transition,
    } = commit;
    if writer != view.session.generation {
        let current = view.session.generation;
        return Err(Rejection::StaleWriter { current });
    }
    if moves_forward(&transition) {
        ensure_open(&view.session)?;
    }
    match transition {
        Transition::CreateConversation { conversation } => conversation::create(view, conversation),
        Transition::DeleteConversation { conversation } => conversation::delete(view, conversation),
        Transition::DeleteAnswer { .. } => conversation::delete_answer(view),
        Transition::Hold { reason } => Ok(conversation::hold_session(view, reason, at)),
        Transition::Release => Ok(conversation::release(view)),
        Transition::Admit(admit) => admission::admit(view, *admit, at),
        Transition::BeginAttempt {
            run,
            head,
            destination,
            budget,
        } => model::begin(Active::forward(view, &run)?, head, destination, budget, at),
        Transition::RecordAttempt {
            run,
            attempt,
            outcome,
        } => model::record(Active::new(view, &run)?, attempt, outcome, at),
        Transition::ResolveAttempt {
            run,
            attempt,
            finding,
        } => model::resolve(Active::new(view, &run)?, attempt, finding),
        Transition::IntendTool { run, task, intent } => {
            tool::intend(Active::forward(view, &run)?, &task, intent, at)
        },
        Transition::RecordTool {
            run,
            effect,
            outcome,
        } => tool::record(Active::new(view, &run)?, &effect, outcome, at),
        Transition::DropRead { run, effect } => tool::drop_read(view, &run, &effect, at),
        Transition::RefuseTool { run, task, result } => {
            tool::refuse(Active::forward(view, &run)?, &task, result)
        },
        Transition::ResolveEffect {
            run,
            effect,
            finding,
            by,
        } => tool::resolve(view, &run, &effect, finding, by, at),
        Transition::Advance {
            run,
            head,
            state,
            added,
        } => progress::advance(Active::forward(view, &run)?, head, state, added),
        Transition::Park {
            run,
            head,
            wait,
            state,
        } => progress::park(Active::forward(view, &run)?, head, wait, state),
        Transition::Wake {
            run,
            head,
            cause,
            state,
        } => progress::wake(Active::forward(view, &run)?, head, &cause, state, at),
        Transition::Stop { run } => stop::stop(view, &run, at),
        Transition::ConfirmRun { run } => progress::confirm(Active::new(view, &run)?),
        Transition::Finish { run, ending } => {
            let active = match &ending {
                // It sends nothing, but it would overrule a Stop that the
                // reset lost.
                Ending::Completed { .. } => Active::forward(view, &run)?,
                Ending::Failed { .. } | Ending::Cancelled { .. } | Ending::Unreadable { .. } => {
                    Active::new(view, &run)?
                },
            };
            stop::finish(active, ending, at)
        },
    }
}

/// Whether a session held for review refuses this. Evidence about work that
/// already started, Stop, ending a run without an answer and the review itself
/// are always taken. Admission
/// checks for itself, because a repeated submission still gets its receipt.
fn moves_forward(transition: &Transition) -> bool {
    match transition {
        Transition::CreateConversation { .. }
        | Transition::BeginAttempt { .. }
        | Transition::IntendTool { .. }
        | Transition::Advance { .. }
        | Transition::Park { .. }
        | Transition::Wake { .. }
        | Transition::ConfirmRun { .. } => true,
        Transition::Finish { ending, .. } => match ending {
            Ending::Completed { .. } => true,
            Ending::Failed { .. } | Ending::Cancelled { .. } | Ending::Unreadable { .. } => false,
        },
        Transition::Admit(_)
        | Transition::DeleteConversation { .. }
        | Transition::RecordAttempt { .. }
        | Transition::ResolveAttempt { .. }
        | Transition::RecordTool { .. }
        | Transition::DropRead { .. }
        | Transition::RefuseTool { .. }
        | Transition::ResolveEffect { .. }
        | Transition::Stop { .. }
        | Transition::DeleteAnswer { .. }
        | Transition::Hold { .. }
        | Transition::Release => false,
    }
}

fn ensure_open(session: &Session) -> Result<()> {
    match session.status {
        SessionStatus::Open => Ok(()),
        SessionStatus::Held { reason, .. } => Err(Rejection::Held { reason }),
    }
}

/// A run that is not over, with the records that must agree with it.
struct Active {
    session: Session,
    conversation: Conversation,
    /// The conversation's head, which the run's own may differ from.
    head: Head,
    log: Option<Payload>,
    receipt: Receipt,
    run: Run,
    effects: Vec<Effect>,
}

impl Active {
    fn new(view: View, id: &RunId) -> Result<Self> {
        let run = view.run.ok_or(Rejection::UnknownRun)?;
        if let Phase::Finished { terminal, .. } = run.phase {
            return Err(Rejection::RunFinished { terminal });
        }
        let (Some(conversation), Some(receipt)) = (view.conversation, view.receipt) else {
            return Err(Rejection::RecordsDisagree);
        };
        let ConversationState::Live { head, active, log } = &conversation.state else {
            return Err(Rejection::RecordsDisagree);
        };
        if run.id != *id || receipt.run != *id || active.as_ref() != Some(id) {
            return Err(Rejection::RecordsDisagree);
        }
        Ok(Self {
            session: view.session,
            head: *head,
            log: log.clone(),
            conversation,
            receipt,
            run,
            effects: view.effects,
        })
    }

    /// For a step that takes the run further. After a reset its records may
    /// have lost the same step, or a Stop, so a person decides for each run.
    /// A stopped run is left to say so itself.
    fn forward(view: View, id: &RunId) -> Result<Self> {
        let active = Self::new(view, id)?;
        let stopped = matches!(active.run.phase, Phase::Cancelling { .. });
        if active.run.confirmed_under != active.writer().reset() && !stopped {
            return Err(Rejection::RunUnconfirmed { run: id.clone() });
        }
        Ok(active)
    }

    fn writer(&self) -> Generation {
        self.session.generation
    }

    /// The caller, the run's last checkpoint and the conversation must all
    /// agree on the history so far.
    fn ensure_head(&self, expected: Head) -> Result<()> {
        for seen in [expected, self.run.head] {
            if seen != self.head {
                return Err(Rejection::HeadChanged {
                    expected: seen,
                    actual: self.head,
                });
            }
        }
        Ok(())
    }

    /// Nothing is dispatched while an earlier action of the session, from
    /// any run, may have run.
    fn ensure_no_barrier(&self) -> Result<()> {
        let blocking = self.effects.iter().filter(|e| e.blocks(self.writer()));
        let effects = blocking.map(|e| e.id.clone()).collect::<Vec<_>>();
        if effects.is_empty() {
            return Ok(());
        }
        Err(Rejection::EffectsUnresolved { effects })
    }

    /// Why the run's phase does not allow a step.
    fn wrong_phase(&self) -> Rejection {
        match &self.run.phase {
            Phase::Cancelling { .. } => Rejection::Cancelling,
            Phase::Ready
            | Phase::Requesting(_)
            | Phase::Responded(_)
            | Phase::Parked { .. }
            | Phase::Finished { .. } => Rejection::WrongPhase {
                found: self.run.phase.kind(),
            },
        }
    }

    /// Writes the run and nothing else of its own.
    fn save(self) -> Changes {
        Changes {
            run: Some(self.run),
            ..changes(self.session)
        }
    }

    /// Puts `added` at the end of the log, and returns its entries to write.
    /// The conversation then has to be written too.
    fn append(&mut self, added: Option<Addition>) -> Result<Vec<Entry>> {
        let Some(Addition {
            head,
            entries,
            log,
            mut steering,
        }) = added
        else {
            return Ok(Vec::new());
        };
        self.ensure_head(head)?;
        if entries.is_empty() && !steering.is_empty() {
            return Err(Rejection::RecordsDisagree);
        }
        let entries = entries.into_iter().enumerate().map(|(index, history)| {
            let header = EntryHeader {
                conversation: self.run.conversation.clone(),
                head: head.after(index).after(1),
                run: self.run.id.clone(),
                steering: std::mem::take(&mut steering),
            };
            Entry { header, history }
        });
        let entries = entries.collect::<Vec<_>>();
        self.head = head.after(entries.len());
        self.run.head = self.head;
        self.log = Some(log);
        Ok(entries)
    }

    /// The run, if its batch ends here and something may be kept about it.
    fn forget(&mut self) -> Option<RunId> {
        let batch = tool::batch(&mut self.run)?;
        (!batch.tasks().is_empty()).then(|| self.run.id.clone())
    }

    /// Writes the run and its conversation, after the log or the slot changed.
    fn save_at(mut self, active: Option<RunId>) -> Changes {
        self.conversation.state = ConversationState::Live {
            head: self.head,
            active,
            log: self.log,
        };
        Changes {
            conversation: Some(self.conversation),
            run: Some(self.run),
            ..changes(self.session)
        }
    }
}

/// Changes with only the session's next commit number.
fn changes(mut session: Session) -> Changes {
    session.commits = session.commits.saturating_add(1);
    Changes {
        purge: None,
        forget: None,
        session,
        conversation: None,
        submission: None,
        receipt: None,
        run: None,
        checkpoint: None,
        kept: Vec::new(),
        entries: Vec::new(),
        effects: Vec::new(),
        evidence: None,
    }
}

fn write(reply: Reply, changes: Changes) -> Decision {
    Decision {
        reply,
        changes: Some(Box::new(changes)),
    }
}

fn unchanged(reply: Reply) -> Decision {
    Decision {
        reply,
        changes: None,
    }
}
