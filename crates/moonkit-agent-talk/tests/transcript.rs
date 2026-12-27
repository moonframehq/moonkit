//! How a transcript stands at a time, and how it is replayed.

use {
    moonkit_agent_talk::{
        Address, Agent, AgentId, App, Event, Kind, Message, MessageId, Pace, Party, Replay, Talk,
        Transcript, UnixMillis, Words,
    },
    std::time::Duration,
};

const HOUR: i64 = 60 * 60;

fn agent(id: &str) -> Address {
    Address::Agent(AgentId(id.to_owned()))
}

fn party(id: &str) -> Party {
    Party::Agent(AgentId(id.to_owned()))
}

fn said(second: i64, from: Address, to: Address, kind: Kind) -> Event {
    Event::Message(Message {
        id: MessageId(format!("{second}")),
        at: UnixMillis::from_secs(second),
        from,
        to,
        kind,
        words: Words::new("x"),
    })
}

fn transcript(events: impl IntoIterator<Item = Event>) -> Transcript {
    let mut talk = Talk::default();
    talk.extend(events);
    talk.transcript()
}

#[test]
fn a_message_read_twice_counts_once_and_order_does_not_matter() {
    let first = said(1, Address::User, agent("a"), Kind::Prompt);
    let second = said(2, agent("a"), Address::User, Kind::Reply);
    let talk = transcript([second.clone(), first.clone(), second]);
    let kinds: Vec<Kind> = talk.messages.iter().map(|message| message.kind).collect();
    assert_eq!(kinds, [Kind::Prompt, Kind::Reply]);
}

#[test]
fn who_is_asked_works_until_they_answer() {
    let talk = transcript([
        said(1, Address::User, agent("a"), Kind::Prompt),
        said(2, agent("a"), agent("b"), Kind::Task),
        said(3, agent("b"), agent("a"), Kind::Answer),
        said(4, agent("a"), Address::User, Kind::Reply),
    ]);
    let works = |second| {
        let moment = talk.moment(UnixMillis::from_secs(second));
        (
            moment.said,
            moment.works(&party("a")),
            moment.works(&party("b")),
        )
    };
    assert_eq!(works(0), (0, false, false));
    assert_eq!(works(2), (2, true, true));
    assert_eq!(works(3), (3, true, false));
    assert_eq!(works(9), (4, false, false));
}

#[test]
fn a_stop_ends_what_was_asked_of_it_and_what_it_waited_for() {
    let talk = transcript([
        said(1, Address::User, agent("a"), Kind::Prompt),
        said(2, agent("a"), agent("b"), Kind::Task),
        said(3, Address::User, agent("a"), Kind::Stop),
    ]);
    assert!(talk.moment(UnixMillis::from_secs(3)).waits.is_empty());
}

#[test]
fn a_sub_agent_that_was_stopped_does_not_stop_who_started_it() {
    let helper = Agent {
        parent: Some(AgentId("a".to_owned())),
        ..Agent::new(AgentId("b".to_owned()), App::Claude)
    };
    let talk = transcript([
        Event::Agent(helper),
        said(1, Address::User, agent("a"), Kind::Prompt),
        said(2, agent("a"), agent("b"), Kind::Task),
        said(3, agent("a"), agent("c"), Kind::Task),
        said(4, agent("b"), agent("a"), Kind::Stop),
    ]);
    let moment = talk.moment(UnixMillis::from_secs(4));
    assert!(moment.works(&party("a")) && moment.works(&party("c")));
    assert!(!moment.works(&party("b")));
}

fn name(name: &str) -> Address {
    Address::Name(name.to_owned())
}

/// `sent` as it is in the log of who got it.
fn got(id: usize, second: i64, from: Address, to: Address) -> Event {
    Event::Message(Message {
        id: MessageId(format!("got {id}")),
        at: UnixMillis::from_secs(second),
        from,
        to,
        kind: Kind::Message,
        words: Words::new("x"),
    })
}

#[test]
fn the_same_words_from_two_senders_are_told_apart_by_who_got_them() {
    // Both say "x" at once. Who got it cannot be who sent it.
    let talk = transcript([
        said(1, agent("a"), name("bee"), Kind::Message),
        said(2, agent("a"), name("bee"), Kind::Message),
        said(3, agent("b"), name("ay"), Kind::Message),
        got(1, 3, name("ay"), agent("b")),
        got(2, 4, name("bee"), agent("a")),
    ]);
    let between: Vec<_> = talk.messages.iter().map(|m| (&m.from, &m.to)).collect();
    let (a, b) = (party("a"), party("b"));
    assert_eq!(between, [(&a, &b), (&a, &b), (&b, &a)]);
}

#[test]
fn the_same_words_much_later_are_another_message() {
    let talk = transcript([
        said(1, agent("a"), name("bee"), Kind::Message),
        got(1, HOUR, name("ay"), agent("b")),
    ]);
    assert_eq!(talk.messages.len(), 2);
}

/// Comparing each message with every other would take minutes.
#[test]
fn a_log_full_of_messages_between_agents_is_read_at_once() {
    const MANY: usize = 50_000;
    let mut talk = Talk::default();
    for at in 0..MANY {
        let second = at as i64;
        let id = |what: &str| MessageId(format!("{what} {at}"));
        let who = agent(&format!("chat {at}"));
        let message = |id, from, to, kind| {
            Event::Message(Message {
                id,
                at: UnixMillis::from_secs(second / 1000),
                from,
                to,
                kind,
                words: Words::new("the same words"),
            })
        };
        // Sent and got by one agent alone, so that none is another's twin.
        talk.push(message(id("sent"), agent("a"), name("b"), Kind::Message));
        talk.push(message(id("got"), name("b"), agent("a"), Kind::Message));
        let folder = Address::Folder(format!("/{at}"));
        talk.push(message(id("start"), agent("a"), folder, Kind::Start));
        talk.push(message(id("prompt"), Address::User, who, Kind::Prompt));
    }
    let transcript = talk.transcript();
    assert_eq!(transcript.messages.len(), MANY * 4);
    let moment = transcript.moment(UnixMillis::from_secs(MANY as i64));
    assert_eq!(moment.waits.len(), MANY * 2);
}

#[test]
fn an_app_can_say_who_someone_is_after_the_fact() {
    let pane = Address::Pane("w1:p2".to_owned());
    let mut talk = Talk::default();
    talk.push(said(1, agent("a"), pane.clone(), Kind::Typed));
    assert_eq!(
        talk.transcript().messages[0].to,
        Party::Unknown("w1:p2".to_owned())
    );
    talk.push(Event::Found {
        address: pane,
        agent: AgentId("b".to_owned()),
    });
    assert_eq!(talk.transcript().messages[0].to, party("b"));
}

#[test]
fn quiet_hours_are_folded_and_busy_seconds_are_not_lost() {
    let talk = transcript([
        said(10, Address::User, agent("a"), Kind::Prompt),
        said(11, agent("a"), Address::User, Kind::Reply),
        said(12 * HOUR, Address::User, agent("a"), Kind::Prompt),
    ]);
    let span = UnixMillis(0)..=UnixMillis::from_secs(24 * HOUR);
    let pace = Pace::default();
    let replay = Replay::new(&talk, span.clone(), pace);
    let most = pace.most.unwrap();
    assert_eq!(replay.length(), pace.least * 2 + most * 2);

    let full = Replay::new(&talk, span, Pace { most: None, ..pace });
    assert!(full.length() > Duration::from_secs(700));
}

#[test]
fn a_time_shown_and_the_time_played_agree() {
    let talk = transcript((1..20).map(|at| said(at * at * 60, agent("a"), agent("b"), Kind::Task)));
    let end = UnixMillis::from_secs(24 * HOUR);
    let replay = Replay::new(&talk, UnixMillis(0)..=end, Pace::default());
    assert_eq!(replay.time_at(Duration::ZERO), UnixMillis(0));
    assert_eq!(replay.time_at(replay.length() * 2), end);
    let mut before = UnixMillis(0);
    for step in 0..=200 {
        let played = replay.length() * step / 200;
        let at = replay.time_at(played);
        assert!(at >= before);
        let again = replay.played_at(at);
        assert!(
            again.abs_diff(played) < Duration::from_millis(2),
            "{played:?} {again:?}"
        );
        before = at;
    }
}

#[test]
fn a_transcript_with_no_messages_still_plays_to_its_end() {
    let end = UnixMillis::from_secs(HOUR);
    let replay = Replay::new(&Transcript::default(), UnixMillis(0)..=end, Pace::default());
    assert_eq!(replay.time_at(replay.length()), end);
    // A span the wrong way round is an instant.
    let replay = Replay::new(&Transcript::default(), end..=UnixMillis(0), Pace::default());
    assert_eq!(replay.time_at(replay.length()), end);
}

#[test]
fn a_replay_of_all_time_does_not_overflow() {
    let (first, last) = (UnixMillis(i64::MIN), UnixMillis(i64::MAX));
    let talk = transcript([said(1, Address::User, agent("a"), Kind::Prompt)]);
    let pace = Pace {
        most: None,
        ..Pace::default()
    };
    let replay = Replay::new(&talk, first..=last, pace);
    assert_eq!(replay.time_at(Duration::ZERO), first);
    assert_eq!(replay.time_at(replay.length()), last);
    let _ = replay.time_at(replay.length() / 3);
}

/// Every message may be the twin of every other.
#[test]
fn the_same_words_from_many_senders_are_read_at_once() {
    const MANY: usize = 50_000;
    let mut talk = Talk::default();
    for at in 0..MANY {
        let sender = agent(&format!("a{}", at % 1000));
        let mut sent = said(1, sender, name(&format!("n{at}")), Kind::Message);
        if let Event::Message(sent) = &mut sent {
            sent.id = MessageId(format!("sent {at}"));
        }
        talk.push(sent);
        talk.push(got(at, 2, name("x"), agent(&format!("b{at}"))));
    }
    assert_eq!(talk.transcript().messages.len(), MANY * 2);
}
