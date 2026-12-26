use {
    crate::{Approval, Kind, Party, Transcript},
    moonkit_time::UnixMillis,
};

/// How a [`Transcript`] stands at one time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    /// How many messages were said by then: the first so many.
    pub said: usize,
    /// What was asked and not answered yet, oldest first.
    pub waits: Vec<Wait>,
}

/// One party waits for another, which therefore has something to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wait {
    pub who: Party,
    pub on: Party,
    pub since: UnixMillis,
}

impl Moment {
    /// Whether anyone waits on `party`.
    pub fn works(&self, party: &Party) -> bool {
        self.waits.iter().any(|wait| wait.on == *party)
    }
}

impl Transcript {
    /// How things stood at `at`. Something asked is waited for until it is
    /// answered, fails or is stopped.
    #[must_use]
    pub fn moment(&self, at: UnixMillis) -> Moment {
        let said = self.messages.partition_point(|message| message.at <= at);
        let mut waits: Vec<Wait> = Vec::new();
        for message in &self.messages[..said] {
            let (from, to) = (&message.from, &message.to);
            match message.kind {
                Kind::Prompt
                | Kind::Task
                | Kind::Question
                | Kind::Start
                | Kind::Plan(Approval::Asked)
                | Kind::Permission(Approval::Asked) => {
                    // Asked again, it is the first asking that counts.
                    if !waits.iter().any(|wait| wait.who == *from && wait.on == *to) {
                        waits.push(Wait {
                            who: from.clone(),
                            on: to.clone(),
                            since: message.at,
                        });
                    }
                    // A person who writes has also read what they were asked.
                    if message.kind == Kind::Prompt {
                        waits.retain(|wait| wait.who != *to || wait.on != Party::User);
                    }
                },
                Kind::Reply
                | Kind::Answer
                | Kind::Failure
                | Kind::Report
                | Kind::Plan(Approval::Given | Approval::Refused)
                | Kind::Permission(Approval::Given | Approval::Refused) => {
                    waits.retain(|wait| wait.who != *to || wait.on != *from);
                },
                // Whoever is stopped owes nothing more, and waits for no one.
                Kind::Stop => {
                    waits.retain(|wait| wait.on != *to && wait.who != *to);
                    // A sub-agent that says so of itself.
                    waits.retain(|wait| wait.who != *to || wait.on != *from);
                },
                Kind::Message | Kind::Typed | Kind::Continued | Kind::Shared(_) | Kind::Woken => {},
            }
        }
        Moment { said, waits }
    }
}
