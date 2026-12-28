//! A span of token usage folded into what a usage page shows: totals, a
//! series by agent, and shares by agent, model, machine and project, with
//! costs estimated by [`price`]. It is plain data, serialized as is.

use {
    crate::{
        Bucket, Range, Span, Speed, Tokens, UnixMillis,
        price::{Cost, price},
        project,
    },
    serde::{Deserialize, Serialize},
    std::collections::{HashMap, HashSet},
};

/// The most sessions a summary lists.
pub const TOP_SESSIONS: usize = 8;
/// The most models, machines, or projects a summary lists.
pub const MAX_SHARES: usize = 24;

/// One reply, or several of one session, model and speed within a point of
/// the series added up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    /// When the reply came, or any time within the point it falls in.
    pub at: UnixMillis,
    /// The session's id, unique across machines.
    pub session: String,
    pub title: Option<String>,
    pub agent: String,
    pub host_id: String,
    /// The machine's name to show.
    pub host: String,
    /// The working directory, which [`project`] names the project of.
    pub cwd: Option<String>,
    pub started_at: Option<UnixMillis>,
    pub updated_at: Option<UnixMillis>,
    pub model: String,
    pub speed: Speed,
    pub tokens: Tokens,
}

/// Totals of a span.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Totals {
    pub tokens: Tokens,
    pub processed: i64,
    pub cost: Cost,
    /// Cost of replies served in fast mode, and what that cost above
    /// standard speed.
    pub fast_cost: f64,
    pub fast_premium: f64,
    /// What cache reads saved over reading the same input fresh.
    pub cache_savings: f64,
    /// Tokens of models without a known price, left out of every cost.
    pub unpriced: i64,
    pub sessions: i64,
    /// Points of the series with any use.
    pub active: i64,
}

/// One agent's use within one point of the series.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct AgentPoint {
    pub agent: String,
    pub tokens: i64,
    pub cost: f64,
}

/// One point of the series, oldest first; empty points are kept.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Point {
    pub start: UnixMillis,
    pub agents: Vec<AgentPoint>,
}

/// One agent's, model's, machine's, or project's part of the span.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Share {
    pub key: String,
    pub label: String,
    /// The agent that used a model, or none when more than one did.
    pub agent: Option<String>,
    pub tokens: i64,
    pub cost: f64,
    /// Whether any of its tokens has a price; a share of only unpriced
    /// models has no cost to show.
    pub priced: bool,
}

/// A machine that has usage in the span, for choosing one.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct Machine {
    pub id: String,
    pub label: String,
}

/// One of the span's heaviest sessions.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct TopSession {
    pub id: String,
    pub title: Option<String>,
    pub agent: String,
    pub host: String,
    pub project: Option<String>,
    pub started_at: Option<UnixMillis>,
    pub updated_at: Option<UnixMillis>,
    pub tokens: i64,
    pub cost: f64,
}

/// Everything a usage page draws for one span. Every field defaults, so a
/// summary from an app that knows fewer of them still reads.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Summary {
    pub range: Range,
    pub since: UnixMillis,
    pub until: UnixMillis,
    pub bucket: Bucket,
    pub totals: Totals,
    /// The same span just before, for the change.
    pub previous: Totals,
    pub series: Vec<Point>,
    pub agents: Vec<Share>,
    pub models: Vec<Share>,
    pub hosts: Vec<Share>,
    pub projects: Vec<Share>,
    pub sessions: Vec<TopSession>,
    /// Every machine with usage in the span, whichever one the rows
    /// are of.
    pub machines: Vec<Machine>,
}

impl Totals {
    /// Adds up `rows`, all of them within `span`. A session can come in many
    /// rows, and counts once.
    #[must_use]
    pub fn of(span: &Span, rows: &[Row]) -> Self {
        let mut totals = Self::default();
        let mut active = HashSet::new();
        let mut sessions = HashSet::new();
        for row in rows {
            sessions.insert(&row.session);
            totals.tokens += row.tokens;
            if !row.tokens.is_empty() {
                active.insert(span.bucket_of(row.at));
            }
            let Some(price) = price(&row.model) else {
                totals.unpriced = totals.unpriced.saturating_add(row.tokens.processed());
                continue;
            };
            let cost = price.cost(&row.tokens, row.speed);
            totals.cost += cost;
            totals.cache_savings += price.cache_savings(&row.tokens, row.speed);
            match row.speed {
                Speed::Fast => {
                    let standard = price.cost(&row.tokens, Speed::Standard);
                    totals.fast_cost += cost.total();
                    totals.fast_premium += cost.total() - standard.total();
                },
                Speed::Standard => {},
            }
        }
        totals.processed = totals.tokens.processed();
        totals.sessions = sessions.len() as i64;
        totals.active = active.len() as i64;
        totals
    }
}

impl Summary {
    /// The summary of a span without any usage: every point, all zero.
    #[must_use]
    pub fn empty(span: &Span) -> Self {
        Self::fold(span, &[], Totals::default(), Vec::new())
    }

    /// Folds `rows`, all of them within `span`. `previous` is what
    /// [`Totals::of`] answers for [`Span::previous`], for the change, and
    /// `machines` those a person can choose from.
    #[must_use]
    pub fn fold(span: &Span, rows: &[Row], previous: Totals, machines: Vec<Machine>) -> Self {
        let step = span.range().bucket().millis();
        let first = span.bucket_of(span.since());
        let mut series: Vec<Point> = (0..span.range().points())
            .map(|index| Point {
                start: UnixMillis(first.0.saturating_add(index * step)),
                agents: Vec::new(),
            })
            .collect();
        let mut agents: HashMap<String, Tally> = HashMap::new();
        let mut models: HashMap<String, Tally> = HashMap::new();
        let mut hosts: HashMap<String, Tally> = HashMap::new();
        let mut projects: HashMap<String, Tally> = HashMap::new();
        for row in rows {
            let (tokens, cost) = (row.tokens.processed(), cost_of(row));
            let index = row.at.0.saturating_sub(first.0).div_euclid(step);
            if let Some(point) = usize::try_from(index).ok().and_then(|i| series.get_mut(i)) {
                match point.agents.iter_mut().find(|a| a.agent == row.agent) {
                    Some(entry) => {
                        entry.tokens = entry.tokens.saturating_add(tokens);
                        entry.cost += cost.unwrap_or_default();
                    },
                    None => point.agents.push(AgentPoint {
                        agent: row.agent.clone(),
                        tokens,
                        cost: cost.unwrap_or_default(),
                    }),
                }
            }
            agents
                .entry(row.agent.clone())
                .or_default()
                .add(tokens, cost);
            let model = models.entry(row.model.clone()).or_default();
            model.used_by.add(&row.agent);
            model.add(tokens, cost);
            let host = hosts.entry(row.host_id.clone()).or_default();
            host.label.clone_from(&row.host);
            host.add(tokens, cost);
            let name = row
                .cwd
                .as_deref()
                .map(project)
                .unwrap_or_default()
                .to_owned();
            projects.entry(name).or_default().add(tokens, cost);
        }
        Self {
            range: span.range(),
            since: span.since(),
            until: span.until(),
            bucket: span.range().bucket(),
            totals: Totals::of(span, rows),
            previous,
            series,
            agents: shares(agents, MAX_SHARES),
            models: shares(models, MAX_SHARES),
            hosts: shares(hosts, MAX_SHARES),
            projects: shares(projects, MAX_SHARES),
            sessions: top_sessions(rows),
            machines,
        }
    }
}

/// What a row costs, if its model has a price.
fn cost_of(row: &Row) -> Option<f64> {
    price(&row.model).map(|price| price.cost(&row.tokens, row.speed).total())
}

/// Which agents used what a tally counts.
#[derive(Default)]
enum UsedBy {
    /// None was named: only a model's tally names them.
    #[default]
    Unnamed,
    One(String),
    Several,
}

impl UsedBy {
    fn add(&mut self, agent: &str) {
        match self {
            Self::Unnamed => *self = Self::One(agent.to_owned()),
            Self::One(first) if first == agent => {},
            Self::One(_) => *self = Self::Several,
            Self::Several => {},
        }
    }

    fn only(self) -> Option<String> {
        match self {
            Self::One(agent) => Some(agent),
            Self::Unnamed | Self::Several => None,
        }
    }
}

#[derive(Default)]
struct Tally {
    label: String,
    used_by: UsedBy,
    tokens: i64,
    cost: f64,
    priced: bool,
}

impl Tally {
    fn add(&mut self, tokens: i64, cost: Option<f64>) {
        self.tokens = self.tokens.saturating_add(tokens);
        self.cost += cost.unwrap_or_default();
        self.priced |= cost.is_some() && tokens > 0;
    }
}

fn shares(map: HashMap<String, Tally>, limit: usize) -> Vec<Share> {
    let mut shares: Vec<Share> = map
        .into_iter()
        .filter(|(_, tally)| tally.tokens > 0)
        .map(|(key, tally)| Share {
            label: if tally.label.is_empty() {
                key.clone()
            } else {
                tally.label
            },
            key,
            agent: tally.used_by.only(),
            tokens: tally.tokens,
            cost: tally.cost,
            priced: tally.priced,
        })
        .collect();
    shares.sort_by(|a, b| {
        b.cost
            .total_cmp(&a.cost)
            .then(b.tokens.cmp(&a.tokens))
            .then_with(|| a.key.cmp(&b.key))
    });
    shares.truncate(limit);
    shares
}

fn top_sessions(rows: &[Row]) -> Vec<TopSession> {
    let mut sessions: HashMap<&str, TopSession> = HashMap::new();
    for row in rows {
        let entry = sessions.entry(&row.session).or_insert_with(|| TopSession {
            id: row.session.clone(),
            title: row.title.clone(),
            agent: row.agent.clone(),
            host: row.host.clone(),
            project: row
                .cwd
                .as_deref()
                .map(project)
                .filter(|p| !p.is_empty())
                .map(str::to_owned),
            started_at: row.started_at,
            updated_at: row.updated_at,
            tokens: 0,
            cost: 0.,
        });
        entry.tokens = entry.tokens.saturating_add(row.tokens.processed());
        entry.cost += cost_of(row).unwrap_or_default();
    }
    let mut sessions: Vec<TopSession> = sessions.into_values().collect();
    sessions.sort_by(|a, b| {
        b.cost
            .total_cmp(&a.cost)
            .then(b.tokens.cmp(&a.tokens))
            .then_with(|| a.id.cmp(&b.id))
    });
    sessions.truncate(TOP_SESSIONS);
    sessions
}
