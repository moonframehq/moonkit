//! Which session a store opens, and which of its writers may commit.

use {
    super::SessionId,
    serde::{Deserialize, Serialize},
    std::path::{Component, Path, PathBuf},
};

/// A session named in full: the same id under another profile or workspace
/// is a different session.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionScope {
    profile: String,
    workspace: PathBuf,
    session: SessionId,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidScope {
    #[error("A session needs a profile")]
    Profile,
    #[error("The workspace path {} is not canonical", .0.display())]
    Workspace(PathBuf),
}

impl SessionScope {
    /// `workspace` must come from [`std::fs::canonicalize`]. This reads no
    /// disk, so it refuses only paths that cannot be canonical.
    pub fn new(
        profile: impl Into<String>,
        workspace: impl Into<PathBuf>,
        session: SessionId,
    ) -> Result<Self, InvalidScope> {
        let (profile, workspace) = (profile.into(), workspace.into());
        if profile.is_empty() {
            return Err(InvalidScope::Profile);
        }
        // Rebuilding from components also drops `.` and doubled separators,
        // which `Path` comparison hides but stored bytes would not.
        let rebuilt = workspace.components().collect::<PathBuf>();
        let parent = Component::ParentDir;
        if !workspace.is_absolute()
            || workspace.components().any(|part| part == parent)
            || rebuilt.as_os_str() != workspace.as_os_str()
        {
            return Err(InvalidScope::Workspace(workspace));
        }
        Ok(Self {
            profile,
            workspace,
            session,
        })
    }

    #[must_use]
    pub fn profile(&self) -> &str {
        &self.profile
    }

    #[must_use]
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    #[must_use]
    pub fn session(&self) -> &SessionId {
        &self.session
    }
}

/// Counts the times this session may have lost commits. Synced before use, so
/// unlike the writer count it never goes back: it has an order, and a
/// submission can carry it alone.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct ResetGeneration(u64);

impl ResetGeneration {
    /// For a store reading back the number it saved, in its marker or a
    /// column. Everyone else takes it from a [`Generation`].
    #[must_use]
    pub const fn new(number: u64) -> Self {
        Self(number)
    }

    /// The number to save.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    fn next(self) -> Result<Self, GenerationExhausted> {
        self.0.checked_add(1).map(Self).ok_or(GenerationExhausted)
    }
}

/// Which writer a commit or an approval challenge belongs to.
///
/// A hard reset can roll the writer count back, so the same count may name
/// two writers. It is only ever compared with its reset generation, and has
/// no order: a generation is the current one or it is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Generation {
    reset: ResetGeneration,
    writer: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("The session ran out of generations")]
pub struct GenerationExhausted;

impl Generation {
    pub(super) const FIRST: Self = Self {
        reset: ResetGeneration(0),
        writer: 0,
    };

    /// What a submission frozen now carries.
    #[must_use]
    pub fn reset(self) -> ResetGeneration {
        self.reset
    }

    pub(super) fn next_writer(self) -> Result<Self, GenerationExhausted> {
        let writer = self.writer.checked_add(1).ok_or(GenerationExhausted)?;
        Ok(Self { writer, ..self })
    }

    /// The first writer after a reset, which comes after every reset either
    /// this or `marker` knows of.
    pub(super) fn next_reset(self, marker: ResetGeneration) -> Result<Self, GenerationExhausted> {
        Ok(Self {
            reset: self.reset.max(marker).next()?,
            ..self.next_writer()?
        })
    }
}
