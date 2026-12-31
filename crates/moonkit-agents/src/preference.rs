//! Resolve a saved agent against the current host without changing the saved choice.

/// How the agent for a new chat was chosen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Selection<A> {
    /// The user's choice is available on this host.
    Preferred(A),
    /// The first available agent, for use until the preferred agent returns.
    Fallback(A),
}

impl<A> Selection<A> {
    /// The agent to start, including a temporary fallback.
    #[must_use]
    pub fn agent(self) -> A {
        match self {
            Self::Preferred(agent) | Self::Fallback(agent) => agent,
        }
    }

    /// Only an available preference, for hosts with their own default.
    #[must_use]
    pub fn preferred(self) -> Option<A> {
        match self {
            Self::Preferred(agent) => Some(agent),
            Self::Fallback(_) => None,
        }
    }
}

/// Prefer the remembered agent when available, otherwise use the first in
/// host order. Returns `None` for an empty list, including during discovery.
/// Pass agent IDs or protocol values directly. No catalog lookup is needed.
#[must_use]
pub fn select_agent<A: Eq>(
    preferred: Option<A>,
    available: impl IntoIterator<Item = A>,
) -> Option<Selection<A>> {
    let mut available = available.into_iter();
    let first = available.next()?;
    let Some(preferred) = preferred else {
        return Some(Selection::Fallback(first));
    };
    if first == preferred || available.any(|agent| agent == preferred) {
        return Some(Selection::Preferred(preferred));
    }
    Some(Selection::Fallback(first))
}
