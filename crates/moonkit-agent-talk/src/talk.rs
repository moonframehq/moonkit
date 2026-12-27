use {
    crate::{Address, Agent, AgentId, Event, Kind, Message, MessageId, Party, Shared, Words},
    moonkit_time::UnixMillis,
    serde::{Deserialize, Serialize},
    std::collections::{BTreeMap, HashMap, HashSet, VecDeque},
};

/// A chat's first prompt this soon after another started it is its brief, and
/// words sent and got within it are the same words.
const SOON: u64 = 2 * 60 * 1000;

/// All that was heard, in any order and from any number of logs.
#[derive(Clone, Debug, Default)]
pub struct Talk {
    agents: BTreeMap<AgentId, Agent>,
    messages: Vec<Message<Address>>,
    heard: HashSet<MessageId>,
    found: HashMap<Address, AgentId>,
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
    /// Takes what a log or the app tells. A message heard before is dropped,
    /// so a log may be read again.
    pub fn push(&mut self, event: Event) {
        match event {
            Event::Agent(agent) => match self.agents.get_mut(&agent.id) {
                Some(known) => known.learn(agent),
                None => {
                    self.agents.insert(agent.id.clone(), agent);
                },
            },
            Event::Message(message) => {
                if self.heard.insert(message.id.clone()) {
                    self.messages.push(message);
                }
            },
            Event::Found { address, agent } => {
                self.found.insert(address, agent);
            },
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
            briefs: HashMap::new(),
        };
        let mut twice = known.names(&messages);
        let briefs = known.started(&messages);
        // A brief is told with the start it belongs to.
        twice.extend(briefs.values().map(|brief| &brief.id));
        let messages = messages
            .into_iter()
            .filter(|message| !twice.contains(&message.id))
            .map(|message| Message {
                id: message.id.clone(),
                at: message.at,
                from: known.party(&message.from),
                to: known.party(&message.to),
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
    found: HashMap<Address, AgentId>,
    briefs: HashMap<&'a str, AgentId>,
}

impl<'a> Known<'a> {
    fn agent(&self, address: &Address) -> Option<AgentId> {
        if let Address::Agent(id) = address {
            return Some(id.clone());
        }
        let found = self.talk.found.get(address);
        if let Some(id) = found.or_else(|| self.found.get(address)) {
            return Some(id.clone());
        }
        match address {
            Address::Brief(line) => self.briefs.get(line.as_str()).cloned(),
            Address::User
            | Address::Agent(_)
            | Address::Call(_)
            | Address::Path { .. }
            | Address::Name(_)
            | Address::Folder(_)
            | Address::Pane(_)
            | Address::Shared(_) => None,
        }
    }

    fn party(&self, address: &Address) -> Party {
        if let Some(id) = self.agent(address) {
            return Party::Agent(id);
        }
        match address {
            Address::User => Party::User,
            Address::Agent(id) => Party::Agent(id.clone()),
            Address::Shared(shared) => Party::Shared(Shared::clone(shared)),
            Address::Call(_) => Party::Unknown("sub-agent".to_owned()),
            Address::Path { path: name, .. }
            | Address::Name(name)
            | Address::Folder(name)
            | Address::Pane(name)
            | Address::Brief(name) => Party::Unknown(name.clone()),
        }
    }

    /// Two sessions on one computer each log a message between them, and each
    /// calls the other by a name. The two together say who both are. Returns
    /// the second of each, which is not another message.
    fn names(&mut self, messages: &[&'a Message<Address>]) -> HashSet<&'a MessageId> {
        let mut twice = HashSet::new();
        let named = |address: &Address| matches!(address, Address::Name(_));
        let between = |message: &&&'a Message<Address>| message.kind == Kind::Message;
        let mut sent: HashMap<&Words, Sent<'a>> = HashMap::new();
        for message in messages
            .iter()
            .filter(between)
            .filter(|sent| named(&sent.to) && !named(&sent.from))
        {
            sent.entry(&message.words).or_default().push(message);
        }
        for got in messages
            .iter()
            .filter(between)
            .filter(|got| named(&got.from) && !named(&got.to))
        {
            let Some(sent) = sent.get_mut(&got.words).and_then(|sent| sent.twin(got)) else {
                continue;
            };
            twice.insert(&got.id);
            for (name, agent) in [(&got.from, &sent.from), (&sent.to, &got.to)] {
                if let Address::Agent(agent) = agent {
                    self.found.insert(name.clone(), agent.clone());
                }
            }
        }
        twice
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
                self.found.insert(start.to.clone(), agent.clone());
            }
            let Some(agent) = self.agent(&start.to) else {
                continue;
            };
            let brief = prompts.get(&agent).copied();
            let Some(brief) = brief.filter(|brief| brief.at.0.abs_diff(start.at.0) <= SOON) else {
                continue;
            };
            if let Some(line) = brief.words.first_line() {
                self.briefs.insert(line, agent);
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

/// Messages of the same words sent to a name, in order of time. Each is looked
/// at a fixed number of times, however many say the same.
#[derive(Default)]
struct Sent<'a> {
    messages: Vec<&'a Message<Address>>,
    /// For each run of messages from one sender, where the next run begins.
    runs: VecDeque<usize>,
    /// The first that is not too old for what was got last.
    next: usize,
}

impl<'a> Sent<'a> {
    fn push(&mut self, message: &'a Message<Address>) {
        let last = self.messages.last();
        if last.is_some_and(|last| last.from != message.from) {
            self.runs.push_back(self.messages.len());
        }
        self.messages.push(message);
    }

    /// The first sent soon before or after `got` by another than who got it.
    /// Ask in order of time.
    fn twin(&mut self, got: &Message<Address>) -> Option<&'a Message<Address>> {
        let earliest = got.at.0.saturating_sub_unsigned(SOON);
        while self.messages.get(self.next)?.at.0 < earliest {
            self.next += 1;
            if self.runs.front() == Some(&self.next) {
                self.runs.pop_front();
            }
        }
        let mut sent = *self.messages.get(self.next)?;
        if sent.from == got.to {
            sent = *self.messages.get(*self.runs.front()?)?;
        }
        (sent.at.0 <= got.at.0.saturating_add_unsigned(SOON)).then_some(sent)
    }
}
