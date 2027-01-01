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

// GitHub timestamps can be ahead of the receiving computer. Bound the
// difference against receipt, not request start (a PR can change in flight).
pub(crate) const CLOCK_SKEW_MS: i64 = 5 * 60 * 1000;

/// Whether the upstream state alone settles a comparison, before considering
/// request times or combining fields from the same revision.
pub(crate) enum Update {
    Reject,
    Tied,
    Replace,
}

impl Summary {
    pub(crate) fn update_against(&self, updated_at: UnixMillis, state: State) -> Update {
        if self.updated_at < updated_at || (state == State::Merged && self.state != State::Merged) {
            return Update::Reject;
        }
        if self.updated_at > updated_at || (self.state == State::Merged && state != State::Merged) {
            return Update::Replace;
        }
        Update::Tied
    }

    pub(crate) fn revision(&self) -> (&str, &str, UnixMillis, State) {
        (
            &self.head_oid,
            &self.base_branch,
            self.updated_at,
            self.state,
        )
    }

    fn validate(&self, received: UnixMillis) -> Result<()> {
        if !valid(&self.head_oid) || self.updated_at.0 > received.0.saturating_add(CLOCK_SKEW_MS) {
            return Err(Error::Invalid("summary"));
        }
        if self.title.len() > 4096 || self.head_branch.len() > 1024 || self.base_branch.len() > 1024
        {
            return Err(Error::Capacity);
        }
        Ok(())
    }
}

fn validate_details(checks: Option<&Checks>, description: Option<&str>) -> Result<()> {
    if description.is_some_and(|s| s.len() > 256 * 1024) {
        return Err(Error::Capacity);
    }
    if let Some(Checks::Partial(items) | Checks::Complete(items)) = checks
        && (items.len() > 1000 || items.iter().any(|check| check.name.len() > 512))
    {
        return Err(Error::Capacity);
    }
    Ok(())
}

fn validate_observation(source: &str, observed: UnixMillis, through: UnixMillis) -> Result<()> {
    if !valid(source) || observed > through {
        return Err(Error::Invalid("observation"));
    }
    Ok(())
}

impl Report {
    // A caller can reuse a large scratch buffer for a tiny result. Keep
    // normal growth slack but don't pin that allocation in a shared snapshot.
    pub(crate) fn compact(&mut self) {
        fn trim(text: &mut String) {
            if text.capacity() > text.len().saturating_mul(2) {
                text.shrink_to_fit();
            }
        }

        trim(&mut self.source);
        trim(&mut self.summary.title);
        trim(&mut self.summary.head_oid);
        trim(&mut self.summary.head_branch);
        trim(&mut self.summary.base_branch);
        if let Some(description) = &mut self.description {
            trim(description);
        }
        if let Some(Checks::Partial(items) | Checks::Complete(items)) = &mut self.checks {
            if items.capacity() > items.len().saturating_mul(2) {
                items.shrink_to_fit();
            }
            for item in items {
                trim(&mut item.name);
            }
        }
    }

    pub(crate) fn validate(&self, now: UnixMillis) -> Result<()> {
        validate_observation(&self.source, self.observed, now)?;
        self.summary.validate(now)?;
        validate_details(self.checks.as_ref(), self.description.as_deref())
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
    /// Check timestamps and coverage only. Use Cache::begin or Request::route
    /// to also account for webhooks received by this store.
    pub fn covers(&self, fields: &[Field], since: UnixMillis) -> bool {
        self.summary.observed >= since
            && fields
                .iter()
                .all(|&field| self.observed(field).is_some_and(|at| at >= since))
    }

    pub(crate) fn observed(&self, field: Field) -> Option<UnixMillis> {
        match field {
            Field::Checks => Some(self.checks.as_ref()?.observed),
            Field::CompleteChecks => self
                .checks
                .as_ref()
                .filter(|c| matches!(c.value, Checks::Complete(_)))
                .map(|c| c.observed),
            Field::Review => Some(self.review.as_ref()?.observed),
            Field::Description => Some(self.description.as_ref()?.observed),
        }
    }

    pub(crate) fn validate(&self, received: UnixMillis) -> Result<()> {
        let observed = self.summary.observed;
        validate_observation(&self.summary.source, observed, received)?;
        self.summary.value.validate(received)?;
        let checks = self
            .checks
            .as_ref()
            .map(|c| c.validate(observed))
            .transpose()?;
        let description = self
            .description
            .as_ref()
            .map(|d| d.validate(observed))
            .transpose()?;
        if let Some(review) = &self.review {
            review.validate(observed)?;
        }
        validate_details(checks, description.map(String::as_str))
    }
}

impl<T> Sample<T> {
    fn validate(&self, through: UnixMillis) -> Result<&T> {
        validate_observation(&self.source, self.observed, through)?;
        Ok(&self.value)
    }
}

impl From<Report> for Snapshot {
    fn from(report: Report) -> Self {
        let Report {
            observed,
            source,
            summary,
            checks,
            review,
            description,
            ..
        } = report;
        Self {
            checks: checks.map(|value| Sample {
                observed,
                source: source.clone(),
                value,
            }),
            review: review.map(|value| Sample {
                observed,
                source: source.clone(),
                value,
            }),
            description: description.map(|value| Sample {
                observed,
                source: source.clone(),
                value,
            }),
            summary: Sample {
                observed,
                source,
                value: summary,
            },
        }
    }
}
