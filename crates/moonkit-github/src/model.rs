//! Repository identity is independent of the checkout that led to it.

use {
    crate::{Error, Result, UnixMillis},
    serde::{Deserialize, Serialize},
    std::num::NonZeroU64,
};

/// GitHub authority (including any port) and stable user or installation id.
/// Use distinct namespaces for users and installations. Never pass a token.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "(String, String)")]
pub struct Account(String, String);

fn valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 255 && value.bytes().all(|b| b.is_ascii_graphic())
}

impl Account {
    pub fn new(host: &str, principal: &str) -> Result<Self> {
        if !valid(host) || host.contains(['/', '@', '?', '#', '\\']) || !valid(principal) {
            return Err(Error::Invalid("account"));
        }
        Ok(Self(host.to_ascii_lowercase(), principal.to_owned()))
    }

    pub fn host(&self) -> &str {
        &self.0
    }

    pub fn principal(&self) -> &str {
        &self.1
    }
}

impl TryFrom<(String, String)> for Account {
    type Error = Error;

    fn try_from((host, principal): (String, String)) -> Result<Self> {
        Self::new(&host, &principal)
    }
}

/// The grant identifies which readers may see the same data. Supply a
/// different, non-secret id for every distinct permission set or tenant.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "(Account, String, String)")]
pub struct Scope(Account, String, String);

impl Scope {
    pub fn new(account: Account, grant: &str, repo: &str) -> Result<Self> {
        let part = |s: &str| {
            !matches!(s, "." | "..")
                && valid(s)
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        let Some((owner, name)) = repo.split_once('/') else {
            return Err(Error::Invalid("repository"));
        };
        if !part(owner) || !part(name) || !valid(grant) {
            return Err(Error::Invalid("scope"));
        }
        Ok(Self(account, grant.to_owned(), repo.to_ascii_lowercase()))
    }

    pub fn account(&self) -> &Account {
        &self.0
    }

    pub fn grant(&self) -> &str {
        &self.1
    }

    pub fn repository(&self) -> &str {
        &self.2
    }

    pub fn pull(&self, number: u64) -> Result<Key> {
        Ok(Key {
            scope: self.clone(),
            number: NonZeroU64::new(number).ok_or(Error::Invalid("pull request number"))?,
        })
    }
}

impl TryFrom<(Account, String, String)> for Scope {
    type Error = Error;

    fn try_from((account, grant, repo): (Account, String, String)) -> Result<Self> {
        Self::new(account, &grant, &repo)
    }
}

/// One pull request as seen under a particular grant.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Key {
    pub scope: Scope,
    pub number: NonZeroU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Draft,
    Open,
    Closed,
    Merged,
}

/// Core fields read together. A change of head invalidates old checks and reviews.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub title: String,
    pub state: State,
    pub head_oid: String,
    pub head_branch: String,
    pub base_branch: String,
    pub updated_at: UnixMillis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Pending,
    Passed,
    Failed,
    Skipped,
    Cancelled,
    Neutral,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub outcome: Outcome,
}

/// An incomplete page is useful for display but cannot prove all checks passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Checks {
    Partial(Vec<Check>),
    Complete(Vec<Check>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Review {
    Approved,
    ChangesRequested,
    Required,
    Undecided,
}

/// One bounded read to share with authorized peers. An omitted group wasn't
/// read. An empty group was read and found empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub key: Key,
    /// Non-secret identifier of the computer that fetched the data.
    pub source: String,
    /// Start of the upstream request, preserved across relays.
    pub observed: UnixMillis,
    pub summary: Summary,
    pub checks: Option<Checks>,
    pub review: Option<Review>,
    pub description: Option<String>,
}

impl Report {
    pub(crate) fn validate(&self, now: UnixMillis) -> Result<()> {
        if !valid(&self.source) || !valid(&self.summary.head_oid) || self.observed > now {
            return Err(Error::Invalid("observation"));
        }
        let summary = &self.summary;
        if summary.title.len() > 4096
            || summary.head_branch.len() > 1024
            || summary.base_branch.len() > 1024
            || self
                .description
                .as_ref()
                .is_some_and(|s| s.len() > 256 * 1024)
        {
            return Err(Error::Capacity);
        }
        if let Some(Checks::Partial(items) | Checks::Complete(items)) = &self.checks
            && (items.len() > 1000 || items.iter().any(|check| check.name.len() > 512))
        {
            return Err(Error::Capacity);
        }
        Ok(())
    }
}

/// A group of fields with its original provenance and freshness.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sample<T> {
    pub observed: UnixMillis,
    pub source: String,
    pub value: T,
}

/// The last good answer, including any details retained from earlier reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub summary: Sample<Summary>,
    pub checks: Option<Sample<Checks>>,
    pub review: Option<Sample<Review>>,
    pub description: Option<Sample<String>>,
}

/// Required coverage. The summary is always required.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Field {
    Checks,
    CompleteChecks,
    Review,
    Description,
}

impl Snapshot {
    /// Every requested group must have been observed on or after `since`.
    pub fn covers(&self, fields: &[Field], since: UnixMillis) -> bool {
        self.summary.observed >= since
            && fields.iter().all(|field| match field {
                Field::Checks | Field::CompleteChecks => self.checks.as_ref().is_some_and(|c| {
                    c.observed >= since
                        && (*field == Field::Checks || matches!(c.value, Checks::Complete(_)))
                }),
                Field::Review => self.review.as_ref().is_some_and(|r| r.observed >= since),
                Field::Description => self
                    .description
                    .as_ref()
                    .is_some_and(|d| d.observed >= since),
            })
    }

    /// A later summary may have arrived first. Only enrich the same PR
    /// revision, keeping the original age and source of every field.
    pub(crate) fn backfill(&self, report: Report) -> Option<Self> {
        let current = &self.summary.value;
        if current.head_oid != report.summary.head_oid
            || current.base_branch != report.summary.base_branch
            || current.updated_at != report.summary.updated_at
            || current.state != report.summary.state
        {
            return None;
        }

        let mut next = self.clone();
        let observed = report.observed;
        let source = &report.source;
        // At the same instant a complete page improves a partial one.
        if let Some(Sample {
            observed: at,
            value: Checks::Partial(_),
            ..
        }) = &next.checks
            && *at == observed
            && matches!(report.checks, Some(Checks::Complete(_)))
        {
            next.checks = None;
        }
        fill(&mut next.checks, report.checks, observed, source);
        fill(&mut next.review, report.review, observed, source);
        fill(&mut next.description, report.description, observed, source);
        (next != *self).then_some(next)
    }

    pub(crate) fn merge(previous: Option<&Self>, report: Report) -> Self {
        let Report {
            observed,
            source,
            summary,
            checks,
            review,
            description,
            ..
        } = report;
        let same_head = previous.filter(|old| {
            old.summary.value.head_oid == summary.head_oid
                && old.summary.value.base_branch == summary.base_branch
        });
        let unchanged = same_head.filter(|old| old.summary.value.updated_at == summary.updated_at);
        let sample = |value| Sample {
            observed,
            source: source.clone(),
            value,
        };
        Self {
            checks: checks
                .map(sample)
                .or_else(|| same_head.and_then(|old| old.checks.clone())),
            review: review
                .map(|value| Sample {
                    observed,
                    source: source.clone(),
                    value,
                })
                .or_else(|| unchanged.and_then(|old| old.review.clone())),
            description: description
                .map(|value| Sample {
                    observed,
                    source: source.clone(),
                    value,
                })
                .or_else(|| unchanged.and_then(|old| old.description.clone())),
            summary: Sample {
                observed,
                source,
                value: summary,
            },
        }
    }
}

fn fill<T>(slot: &mut Option<Sample<T>>, value: Option<T>, observed: UnixMillis, source: &str) {
    if let Some(value) = value
        && slot.as_ref().is_none_or(|old| old.observed < observed)
    {
        *slot = Some(Sample {
            value,
            observed,
            source: source.to_owned(),
        });
    }
}
