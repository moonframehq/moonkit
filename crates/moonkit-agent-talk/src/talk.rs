use {
    crate::{Address, Agent, AgentId, Event, Kind, Message, MessageId, Party, Shared},
    serde::{Deserialize, Serialize},
    std::collections::{BTreeMap, HashMap, HashSet},
};

/// A chat's first prompt this soon after another started it is its brief, and
/// words sent and got within it are the same words.
const SOON: i64 = 2 * 60 * 1000;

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
        for got in messages
            .iter()
            .filter(between)
            .filter(|got| named(&got.from))
        {
            let sent = messages.iter().filter(between).find(|sent| {
                named(&sent.to)
                    && sent.words == got.words
                    && sent.from != got.to
                    && (sent.at.0 - got.at.0).abs() <= SOON
                    && !twice.contains(&sent.id)
            });
            let Some(sent) = sent else {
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
        let mut briefs = HashMap::new();
        for start in messages.iter().filter(|start| start.kind == Kind::Start) {
            if let Address::Folder(folder) = &start.to
                && let Some(agent) = self.first_in(folder, start.at.0)
            {
                self.found.insert(start.to.clone(), agent);
            }
            let Some(agent) = self.agent(&start.to) else {
                continue;
            };
            let brief = messages.iter().find(|message| {
                message.kind == Kind::Prompt
                    && matches!(&message.to, Address::Agent(id) if *id == agent)
            });
            let Some(brief) = brief.filter(|brief| (brief.at.0 - start.at.0).abs() <= SOON) else {
                continue;
            };
            if let Some(line) = brief.words.first_line() {
                self.briefs.insert(line, agent);
            }
            briefs.insert(&start.id, *brief);
        }
        briefs
    }

    /// The first agent to begin in `folder` once it was made.
    fn first_in(&self, folder: &str, made: i64) -> Option<AgentId> {
        let agents = self.talk.agents.values();
        agents
            .filter(|agent| agent.parent.is_none() && agent.folder.as_deref() == Some(folder))
            .filter_map(|agent| Some((agent.since?.0, &agent.id)))
            .filter(|(since, _)| (made - SOON..=made + SOON).contains(since))
            .min()
            .map(|(_, id)| id.clone())
    }
}
