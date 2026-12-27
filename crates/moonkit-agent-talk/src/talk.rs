use {
    crate::{
        Address, Agent, AgentId, Event, Kind, Message, MessageId, Party, Shared,
        message::start,
        pairs::{Pairs, SOON},
    },
    moonkit_time::UnixMillis,
    serde::{Deserialize, Serialize},
    std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::Entry},
};

/// All that was heard, in any order and from any number of logs.
#[derive(Clone, Debug, Default)]
pub struct Talk {
    agents: BTreeMap<AgentId, Agent>,
    messages: Vec<Message<Address>>,
    /// Where each message is in `messages`.
    heard: HashMap<MessageId, usize>,
    found: HashMap<Address, AgentId>,
    /// Whose a name was and when, by messages both sides logged.
    names: BTreeSet<(String, UnixMillis, AgentId)>,
}

/// Who there is and what was said, each message in order of time and between
/// parties that are known as well as they can be.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// In order of their ids.
    pub agents: Vec<Agent>,
    pub messages: Vec<Message>,
}

impl Talk {
    /// Takes what a log or the app tells. A message heard before counts once,
    /// so a log may be read again. Heard from both who sent it and who got it,
    /// it says who both are. Only the start of long words and names is kept:
    /// hide secrets in an event first, with [`Event::redact`].
    pub fn push(&mut self, event: Event) {
        match event {
            Event::Agent(mut agent) => {
                agent.name = agent.name.map(|name| start(&name).0.to_owned());
                match self.agents.get_mut(&agent.id) {
                    Some(known) => known.learn(agent),
                    None => {
                        self.agents.insert(agent.id.clone(), agent);
                    },
                }
            },
            Event::Message(message) => match self.heard.entry(message.id.clone()) {
                Entry::Occupied(at) => {
                    let at = *at.get();
                    self.meet(at, message);
                },
                Entry::Vacant(new) => {
                    new.insert(self.messages.len());
                    self.messages.push(Message {
                        from: message.from.shortened(),
                        to: message.to.shortened(),
                        words: message.words.shortened(),
                        ..message
                    });
                },
            },
            Event::Found { address, agent } => {
                self.found.insert(address.shortened(), agent);
            },
        }
    }

    /// Adds what `other`, the same message out of another log, says of who the
    /// one at `at` is between.
    fn meet(&mut self, at: usize, other: Message<Address>) {
        let Some(known) = self.messages.get_mut(at) else {
            return;
        };
        known.at = known.at.min(other.at);
        for (known_as, other) in [(&mut known.from, other.from), (&mut known.to, other.to)] {
            let (name, agent) = match (&*known_as, other) {
                (Address::Name(name), Address::Agent(agent)) => (name.clone(), agent),
                (Address::Agent(agent), Address::Name(name)) => (name, agent.clone()),
                _ => continue,
            };
            self.names.insert((name, known.at, agent.clone()));
            *known_as = Address::Agent(agent);
        }
    }

    /// What is known by now. It looks at every message, so call it once after
    /// a batch of lines and not for each.
    #[must_use]
    pub fn transcript(&self) -> Transcript {
        let mut messages: Vec<&Message<Address>> = self.messages.iter().collect();
        messages.sort_by_key(|message| message.at);
        let mut known = Known {
            talk: self,
            found: HashMap::new(),
        };
        let pairs = Pairs::new(&messages);
        known.names(&pairs);
        let briefs = known.started(&messages);
        let mut twice = pairs.twice;
        // A brief is told with the start it belongs to.
        twice.extend(briefs.values().map(|brief| &brief.id));
        let messages = messages
            .into_iter()
            .filter(|message| !twice.contains(&message.id))
            .map(|message| Message {
                id: message.id.clone(),
                at: message.at,
                from: known.party(&message.from, message.at),
                to: match pairs.got_by.get(&message.id) {
                    Some(agent) => Party::Agent(AgentId::clone(agent)),
                    None => known.party(&message.to, message.at),
                },
                kind: message.kind,
                words: briefs
                    .get(&message.id)
                    .copied()
                    .unwrap_or(message)
                    .words
                    .clone(),
            })
            .collect();
        Transcript {
            agents: self.agents.values().cloned().collect(),
            messages,
        }
    }
}

impl Extend<Event> for Talk {
    fn extend<I: IntoIterator<Item = Event>>(&mut self, events: I) {
        for event in events {
            self.push(event);
        }
    }
}

/// Who the addresses are, some of it worked out from the messages.
struct Known<'a> {
    talk: &'a Talk,
    /// Whose each address was and since when, in order of time: a name, a
    /// folder or a brief may be used again by another chat.
    found: HashMap<Address, Vec<(UnixMillis, AgentId)>>,
}

impl<'a> Known<'a> {
    /// Whose `address` was at `at`, or was first after it.
    fn agent(&self, address: &Address, at: UnixMillis) -> Option<AgentId> {
        if let Address::Agent(id) = address {
            return Some(id.clone());
        }
        if let Some(id) = self.talk.found.get(address) {
            return Some(id.clone());
        }
        let found = self.found.get(address)?;
        let next = found.partition_point(|(since, _)| *since <= at);
        let (_, id) = found.get(next.saturating_sub(1))?;
        Some(id.clone())
    }

    fn party(&self, address: &Address, at: UnixMillis) -> Party {
        if let Some(id) = self.agent(address, at) {
            return Party::Agent(id);
        }
        match address {
            Address::User => Party::User,
            Address::Agent(id) => Party::Agent(id.clone()),
            Address::Shared(shared) => Party::Shared(match shared {
                Shared::Board(name) => Shared::Board(start(name).0.to_owned()),
                Shared::Memory | Shared::Locks => shared.clone(),
            }),
            Address::Call(id) => Party::Call(id.clone()),
            Address::Path { path: name, .. }
            | Address::Name(name)
            | Address::Folder(name)
            | Address::Pane(name)
            | Address::Brief(name) => Party::Unknown(start(name).0.to_owned()),
        }
    }

    fn learn(&mut self, address: Address, at: UnixMillis, agent: &AgentId) {
        let found = self.found.entry(address).or_default();
        found.push((at, agent.clone()));
    }

    /// Learns whose the names are that sessions call each other by.
    fn names(&mut self, pairs: &Pairs<'_>) {
        for (name, at, agent) in &self.talk.names {
            self.learn(Address::Name(name.clone()), *at, agent);
        }
        for (name, message, agent) in &pairs.names {
            self.learn(Address::clone(name), message.at, agent);
        }
        for found in self.found.values_mut() {
            found.sort_unstable();
        }
    }

    /// Finds the chats that others started, by the folder made for each, and
    /// for each start the prompt that is its brief.
    fn started(
        &mut self,
        messages: &[&'a Message<Address>],
    ) -> HashMap<&'a MessageId, &'a Message<Address>> {
        let began = self.began();
        let mut prompts: HashMap<&AgentId, &'a Message<Address>> = HashMap::new();
        for message in messages.iter().filter(|said| said.kind == Kind::Prompt) {
            if let Address::Agent(agent) = &message.to {
                prompts.entry(agent).or_insert(message);
            }
        }
        let mut briefs = HashMap::new();
        for start in messages.iter().filter(|start| start.kind == Kind::Start) {
            if let Address::Folder(folder) = &start.to
                && let Some(agent) = began
                    .get(folder.as_str())
                    .and_then(|began| first_since(began, start.at))
            {
                self.learn(start.to.clone(), start.at, agent);
            }
            let Some(agent) = self.agent(&start.to, start.at) else {
                continue;
            };
            let brief = prompts.get(&agent).copied();
            let Some(brief) = brief.filter(|brief| brief.at.0.abs_diff(start.at.0) <= SOON) else {
                continue;
            };
            if let Some(line) = brief.words.first_line() {
                self.learn(Address::Brief(line.to_owned()), start.at, &agent);
            }
            briefs.insert(&start.id, brief);
        }
        briefs
    }

    /// The chats that began in each folder, and when, the first first.
    fn began(&self) -> HashMap<&'a str, Vec<(UnixMillis, &'a AgentId)>> {
        let mut began: HashMap<&str, Vec<_>> = HashMap::new();
        for agent in self.talk.agents.values() {
            if let (None, Some(folder), Some(since)) = (&agent.parent, &agent.folder, agent.since) {
                began.entry(folder).or_default().push((since, &agent.id));
            }
        }
        for chats in began.values_mut() {
            chats.sort_unstable();
        }
        began
    }
}

/// The first of the chats in a folder to begin once it was made.
fn first_since<'a>(began: &[(UnixMillis, &'a AgentId)], made: UnixMillis) -> Option<&'a AgentId> {
    let earliest = made.0.saturating_sub_unsigned(SOON);
    let first = began.partition_point(|(since, _)| since.0 < earliest);
    let (since, agent) = began.get(first)?;
    (since.0 <= made.0.saturating_add_unsigned(SOON)).then_some(*agent)
}
