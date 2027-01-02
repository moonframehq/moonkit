//! Fleet policy without a transport. Membership, authorization and peer
//! authentication belong to the app.

use {
    crate::{
        Cache, Field, Key, Refresh, Resource, Result, State, Summary, UnixMillis, model::Update,
    },
    serde::{Deserialize, Serialize},
};

/// What one reader needs. Use an absolute cutoff so time spent forwarding
/// the request does not change which answer qualifies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub key: Key,
    pub resource: Resource,
    pub fields: Vec<Field>,
    pub since: UnixMillis,
}

/// A peer request with its originating reader's revision requirement.
/// Send this value intact and call [`Self::route`] on the receiving peer.
/// Legacy requests without a revision are still accepted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardedRequest {
    #[serde(flatten)]
    pub read: Request,
    #[serde(default)]
    requirement: Requirement,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Requirement {
    #[default]
    Any,
    Revision {
        head_oid: String,
        base_branch: String,
        updated_at: UnixMillis,
        state: State,
    },
    // The reader kept an ordering guard but evicted the full revision.
    Fetch,
}

impl Requirement {
    pub(crate) fn accepts(&self, summary: &Summary) -> bool {
        match self {
            Self::Any => true,
            Self::Fetch => false,
            Self::Revision {
                head_oid,
                base_branch,
                updated_at,
                state,
            } => match summary.update_against(*updated_at, *state) {
                Update::Reject => false,
                Update::Replace => true,
                Update::Tied => summary.revision() == (head_oid, base_branch, *updated_at, *state),
            },
        }
    }
}

impl From<&Summary> for Requirement {
    fn from(summary: &Summary) -> Self {
        Self::Revision {
            head_oid: summary.head_oid.clone(),
            base_branch: summary.base_branch.clone(),
            updated_at: summary.updated_at,
            state: summary.state,
        }
    }
}

/// Only a local [`Refresh::Fetch`] starts an upstream request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub enum Route<M> {
    Local(Refresh),
    /// Send this request to the owner. Its inclusive lower bound also
    /// excludes the millisecond of the forwarding reader's last webhook.
    Forward {
        owner: M,
        request: ForwardedRequest,
    },
}

impl Request {
    /// Run inside a store transaction on an eligible reader. Supply only
    /// online peers authorized for this request, ordered by a stable rank
    /// (including a unique member id to break ties). All members with the
    /// same roster pick the same owner, regardless of iteration order.
    /// After disconnect, route again with the updated roster.
    pub fn route<M: Ord>(
        &self,
        cache: &mut Cache,
        now: UnixMillis,
        me: &M,
        peers: impl IntoIterator<Item = M>,
    ) -> Result<Route<M>> {
        self.route_for(&Requirement::Any, cache, now, me, peers)
    }

    fn route_for<M: Ord>(
        &self,
        requirement: &Requirement,
        cache: &mut Cache,
        now: UnixMillis,
        me: &M,
        peers: impl IntoIterator<Item = M>,
    ) -> Result<Route<M>> {
        if let Some(answer) = cache.ready(
            &self.key,
            self.resource,
            &self.fields,
            self.since,
            now,
            requirement,
        )? {
            return Ok(Route::Local(answer));
        }
        let Some(owner) = peers.into_iter().min().filter(|owner| owner < me) else {
            return cache.claim(&self.key, now).map(Route::Local);
        };
        let (since, requirement) = cache.forward(self, requirement, now);
        Ok(Route::Forward {
            owner,
            request: ForwardedRequest {
                read: Request {
                    since,
                    ..self.clone()
                },
                requirement,
            },
        })
    }
}

impl ForwardedRequest {
    /// Route as in [`Request::route`]. A cache hit must also satisfy the
    /// original reader's revision. Leases and quota pauses still apply.
    pub fn route<M: Ord>(
        &self,
        cache: &mut Cache,
        now: UnixMillis,
        me: &M,
        peers: impl IntoIterator<Item = M>,
    ) -> Result<Route<M>> {
        self.read
            .route_for(&self.requirement, cache, now, me, peers)
    }
}
