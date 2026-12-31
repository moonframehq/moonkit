//! Fleet policy without a transport. Membership, authorization and peer
//! authentication belong to the app.

use {
    crate::{Cache, Field, Key, Refresh, Resource, Result, UnixMillis},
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

/// Only a local [`Refresh::Fetch`] starts an upstream request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub enum Route<M> {
    Local(Refresh),
    /// Send this request to the owner. Its inclusive lower bound also
    /// excludes the millisecond of the forwarding reader's last webhook.
    Forward {
        owner: M,
        request: Request,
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
        if let Some(answer) = cache.ready(&self.key, self.resource, &self.fields, self.since, now) {
            return Ok(Route::Local(answer));
        }
        if let Some(owner) = peers.into_iter().min().filter(|owner| owner < me) {
            let since = cache.shared_since(&self.key, self.since)?;
            return Ok(Route::Forward {
                owner,
                request: Request {
                    since,
                    ..self.clone()
                },
            });
        }
        cache.claim(&self.key, now).map(Route::Local)
    }
}
