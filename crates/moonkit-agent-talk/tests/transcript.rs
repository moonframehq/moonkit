//! How a transcript stands at a time, and how it is replayed.

use {
    moonkit_agent_talk::{
        Address, AgentId, Event, Kind, Message, MessageId, Pace, Party, Replay, Talk, Transcript,
        UnixMillis, Words,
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
