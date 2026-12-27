//! Which message one session logged as sent is which another logged as got.

use {
    crate::{Address, AgentId, Kind, Message, MessageId, Words},
    std::collections::{BTreeMap, HashMap, HashSet, VecDeque},
};

/// Words sent and got within this many milliseconds are the same words.
pub(crate) const SOON: u64 = 2 * 60 * 1000;

#[derive(Default)]
pub(crate) struct Pairs<'a> {
    /// The messages got that were also logged as sent.
    pub(crate) twice: HashSet<&'a MessageId>,
    /// Who got each message sent.
    pub(crate) got_by: HashMap<&'a MessageId, &'a AgentId>,
    /// A name, a message that used it, and whose it is.
    pub(crate) names: Vec<(&'a Address, &'a Message<Address>, &'a AgentId)>,
}

impl<'a> Pairs<'a> {
    /// Pairs `messages`, which are in order of time. One that two agents may
    /// have sent is left alone: a wrong sender is worse than an unknown one.
    pub(crate) fn new(messages: &[&'a Message<Address>]) -> Self {
        let mut pairs = Self::default();
        pairs.by_id(messages);
        pairs.by_words(messages);
        pairs
    }

    /// Pairs the copies that share an id. Who sent a message picked its id, and
    /// may have used that of another: only one copy sent and one got, of the
    /// same words, are the same message.
    fn by_id(&mut self, messages: &[&'a Message<Address>]) {
        let mut copies: HashMap<(&str, &Words), Vec<&'a Message<Address>>> = HashMap::new();
        for message in messages.iter().filter(|said| said.kind == Kind::Message) {
            if let Some(id) = message.id.shared() {
                copies
                    .entry((id, &message.words))
                    .or_default()
                    .push(message);
            }
        }
        for copies in copies.into_values() {
            let [one, other] = copies[..] else {
                continue;
            };
            for (sent, got) in [(one, other), (other, one)] {
                if let (Address::Agent(from), Address::Name(_)) = (&sent.from, &sent.to)
                    && let (Address::Name(_), Address::Agent(by)) = (&got.from, &got.to)
                    && from != by
                {
                    self.pair(sent, from, got, by);
                    self.names.push((&sent.to, sent, by));
                }
            }
        }
    }

    fn pair(
        &mut self,
        sent: &'a Message<Address>,
        from: &'a AgentId,
        got: &'a Message<Address>,
        by: &'a AgentId,
    ) {
        self.twice.insert(&got.id);
        self.got_by.insert(&sent.id, by);
        self.names.push((&got.from, got, from));
    }

    /// Pairs those of older logs, which share no id.
    fn by_words(&mut self, messages: &[&'a Message<Address>]) {
        let mut sent: HashMap<&Words, Sent<'a>> = HashMap::new();
        let mut got = Vec::new();
        for message in messages
            .iter()
            .filter(|said| said.kind == Kind::Message && said.id.shared().is_none())
        {
            match (&message.from, &message.to) {
                (Address::Agent(from), Address::Name(_)) => {
                    let sent = sent.entry(&message.words).or_default();
                    sent.all.push((from, message));
                },
                (Address::Name(_), Address::Agent(to)) => got.push((*message, to)),
                _ => {},
            }
        }
        for (got, by) in got {
            let Some(twin) = sent.get_mut(&got.words).and_then(|sent| sent.twin(got, by)) else {
                continue;
            };
            self.pair(twin.sent, twin.from, got, by);
            if twin.one_name {
                self.names.push((&twin.sent.to, twin.sent, by));
            }
        }
    }
}

struct Twin<'a> {
    sent: &'a Message<Address>,
    from: &'a AgentId,
    /// Whether its sender said the same to no other name, so that who got it
    /// is sure to be who that name is.
    one_name: bool,
}

/// Messages of the same words sent to a name, in order of time. Each comes and
/// goes once, however many say the same.
#[derive(Default)]
struct Sent<'a> {
    all: Vec<(&'a AgentId, &'a Message<Address>)>,
    /// The first that is too new for what was got last.
    new: usize,
    /// The first that is not too old for it.
    old: usize,
    /// Those between, not paired yet, by who sent them.
    waiting: BTreeMap<&'a AgentId, Waiting<'a>>,
}

#[derive(Default)]
struct Waiting<'a> {
    messages: VecDeque<&'a Message<Address>>,
    /// How many of them each name was sent.
    names: HashMap<&'a Address, usize>,
}

impl<'a> Sent<'a> {
    /// What was sent soon before or after `got`, if only one other agent can
    /// have sent it. Ask in order of time.
    fn twin(&mut self, got: &Message<Address>, by: &AgentId) -> Option<Twin<'a>> {
        let latest = got.at.0.saturating_add_unsigned(SOON);
        while let Some((from, sent)) = self
            .all
            .get(self.new)
            .filter(|(_, sent)| sent.at.0 <= latest)
        {
            self.waiting.entry(from).or_default().push(sent);
            self.new += 1;
        }
        let earliest = got.at.0.saturating_sub_unsigned(SOON);
        while let Some((from, sent)) = self
            .all
            .get(self.old)
            .filter(|(_, sent)| sent.at.0 < earliest)
        {
            self.old += 1;
            // It is the first of its sender's, unless it was paired.
            let first = self
                .waiting
                .get(from)
                .and_then(|waiting| waiting.messages.front());
            if first.is_some_and(|first| first.id == sent.id) {
                self.take(from);
            }
        }
        let mut others = self.waiting.keys().copied().filter(|from| *from != by);
        let from = others.next()?;
        if others.next().is_some() {
            return None;
        }
        self.take(from)
    }

    fn take(&mut self, from: &'a AgentId) -> Option<Twin<'a>> {
        let waiting = self.waiting.get_mut(from)?;
        let one_name = waiting.names.len() == 1;
        let sent = waiting.messages.pop_front()?;
        if let Some(count) = waiting.names.get_mut(&sent.to) {
            *count -= 1;
            if *count == 0 {
                waiting.names.remove(&sent.to);
            }
        }
        if waiting.messages.is_empty() {
            self.waiting.remove(from);
        }
        Some(Twin {
            sent,
            from,
            one_name,
        })
    }
}

impl<'a> Waiting<'a> {
    fn push(&mut self, message: &'a Message<Address>) {
        self.messages.push_back(message);
        *self.names.entry(&message.to).or_default() += 1;
    }
}
