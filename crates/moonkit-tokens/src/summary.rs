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
            let cost = priced(&row.model, row.speed, &row.tokens);
            sessions.insert(&row.session);
            totals.tokens += row.tokens;
            totals.cost += cost.cost;
            totals.cache_savings += cost.savings;
            if row.speed == Speed::Fast {
                totals.fast_cost += cost.cost.total();
                totals.fast_premium += cost.premium;
            }
            if !cost.priced {
                totals.unpriced = totals.unpriced.saturating_add(row.tokens.processed());
            }
            if !row.tokens.is_empty() {
                active.insert(span.bucket_of(row.at));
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
            let cost = priced(&row.model, row.speed, &row.tokens);
            let (tokens, total) = (row.tokens.processed(), cost.cost.total());
            let index = row.at.0.saturating_sub(first.0).div_euclid(step);
            if let Some(point) = usize::try_from(index).ok().and_then(|i| series.get_mut(i)) {
                match point.agents.iter_mut().find(|a| a.agent == row.agent) {
                    Some(entry) => {
                        entry.tokens = entry.tokens.saturating_add(tokens);
                        entry.cost += total;
                    },
                    None => point.agents.push(AgentPoint {
                        agent: row.agent.clone(),
                        tokens,
                        cost: total,
                    }),
                }
            }
            agents
                .entry(row.agent.clone())
                .or_default()
                .add(tokens, total, cost.priced);
            let model = models.entry(row.model.clone()).or_default();
            model.used_by(&row.agent);
            model.add(tokens, total, cost.priced);
            let host = hosts.entry(row.host_id.clone()).or_default();
            host.label.clone_from(&row.host);
            host.add(tokens, total, cost.priced);
            let name = row
                .cwd
                .as_deref()
                .map(project)
                .unwrap_or_default()
                .to_owned();
            projects
                .entry(name)
                .or_default()
                .add(tokens, total, cost.priced);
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

/// What one group of tokens costs: by type, the fast premium, the cache
/// savings, and whether it was priced at all.
struct Priced {
    cost: Cost,
    premium: f64,
    savings: f64,
    priced: bool,
}

fn priced(model: &str, speed: Speed, tokens: &Tokens) -> Priced {
    match price(model) {
        Some(price) => {
            let cost = price.cost(tokens, speed);
            let premium = match speed {
                Speed::Fast => cost.total() - price.cost(tokens, Speed::Standard).total(),
                Speed::Standard => 0.,
            };
            Priced {
                cost,
                premium,
                savings: price.cache_savings(tokens, speed),
                priced: true,
            }
        },
        None => Priced {
            cost: Cost::default(),
            premium: 0.,
            savings: 0.,
            priced: false,
        },
    }
}

#[derive(Default)]
struct Tally {
    label: String,
    agent: Option<String>,
    /// Whether more than one agent used it, so it has none to name.
    shared: bool,
    tokens: i64,
    cost: f64,
    priced: bool,
}

impl Tally {
    fn used_by(&mut self, agent: &str) {
        let first = self.agent.get_or_insert_with(|| agent.to_owned());
        self.shared |= first != agent;
    }

    fn add(&mut self, tokens: i64, cost: f64, priced: bool) {
        self.tokens = self.tokens.saturating_add(tokens);
        self.cost += cost;
        self.priced |= priced && tokens > 0;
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
            agent: tally.agent.filter(|_| !tally.shared),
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
        let cost = priced(&row.model, row.speed, &row.tokens).cost.total();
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
        entry.cost += cost;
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
