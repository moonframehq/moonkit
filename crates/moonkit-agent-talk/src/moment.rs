use {
    crate::{Approval, Kind, Party, Transcript},
    moonkit_time::UnixMillis,
    std::collections::{HashMap, HashSet, hash_map::Entry},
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
    /// answered, fails or is stopped. A chat another started is done with what
    /// it was started for once it replies, whether or not it reports back.
    #[must_use]
    pub fn moment(&self, at: UnixMillis) -> Moment {
        let said = self.messages.partition_point(|message| message.at <= at);
        let mut waits = Waits::default();
        for message in &self.messages[..said] {
            let (from, to) = (&message.from, &message.to);
            match message.kind {
                Kind::Prompt
                | Kind::Task
                | Kind::Question
                | Kind::Start
                | Kind::Plan(Approval::Asked)
                | Kind::Permission(Approval::Asked) => {
                    waits.asked(from, to, message.at);
                    if message.kind == Kind::Start {
                        waits.started.entry(to).or_default().push(from);
                    }
                    // A person who writes has also read what they were asked.
                    if message.kind == Kind::Prompt {
                        waits.answered(to, &Party::User);
                    }
                },
                Kind::Reply => {
                    waits.answered(to, from);
                    for starter in waits.started.remove(from).unwrap_or_default() {
                        waits.answered(starter, from);
                    }
                },
                Kind::Answer
                | Kind::Failure
                | Kind::Report
                | Kind::Plan(Approval::Given | Approval::Refused)
                | Kind::Permission(Approval::Given | Approval::Refused) => {
                    waits.answered(to, from);
                },
                // A sub-agent tells the one that started it that it was stopped.
                Kind::Stop if self.started(to, from) => waits.stopped(from),
                Kind::Stop => waits.stopped(to),
                Kind::Message | Kind::Typed | Kind::Continued | Kind::Shared(_) | Kind::Woken => {},
            }
        }
        Moment {
            said,
            waits: waits.in_order(),
        }
    }

    /// Whether `parent` started `helper`.
    fn started(&self, parent: &Party, helper: &Party) -> bool {
        let (Party::Agent(parent), Party::Agent(helper)) = (parent, helper) else {
            return false;
        };
        let agent = self.agents.binary_search_by(|agent| agent.id.cmp(helper));
        agent.is_ok_and(|at| self.agents[at].parent.as_ref() == Some(parent))
    }
}

/// Who waits on whom, found from either side: a long log may leave many
/// waiting.
#[derive(Default)]
struct Waits<'a> {
    /// By who waits and on whom: which wait it is, counted up, and since when.
    since: HashMap<(&'a Party, &'a Party), (usize, UnixMillis)>,
    /// Both sides of each wait, by either.
    of: HashMap<&'a Party, HashSet<(&'a Party, &'a Party)>>,
    asked: usize,
    /// Who started a chat that has not replied yet.
    started: HashMap<&'a Party, Vec<&'a Party>>,
}

impl<'a> Waits<'a> {
    /// Asked again, it is the first asking that counts.
    fn asked(&mut self, who: &'a Party, on: &'a Party, at: UnixMillis) {
        let Entry::Vacant(wait) = self.since.entry((who, on)) else {
            return;
        };
        wait.insert((self.asked, at));
        self.asked += 1;
        for party in [who, on] {
            self.of.entry(party).or_default().insert((who, on));
        }
    }

    fn answered(&mut self, who: &'a Party, on: &'a Party) {
        if self.since.remove(&(who, on)).is_none() {
            return;
        }
        for party in [who, on] {
            if let Some(waits) = self.of.get_mut(party) {
                waits.remove(&(who, on));
            }
        }
    }

    /// Whoever is stopped owes nothing more, and waits for no one.
    fn stopped(&mut self, party: &'a Party) {
        for (who, on) in self.of.remove(party).unwrap_or_default() {
            self.answered(who, on);
        }
    }

    fn in_order(self) -> Vec<Wait> {
        let mut waits: Vec<_> = self.since.into_iter().collect();
        waits.sort_unstable_by_key(|(_, (asked, _))| *asked);
        let waits = waits.into_iter().map(|((who, on), (_, since))| Wait {
            who: who.clone(),
            on: on.clone(),
            since,
        });
        waits.collect()
    }
}
