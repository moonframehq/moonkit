use {
    crate::{Reference, StepId},
    serde::{Deserialize, Serialize},
    std::fmt,
};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("'{0}' cannot name a step: use 1 to 64 of a-z, 0-9, - and _, and not 'input'")]
    StepId(String),
    #[error(
        "'{{{{{0}}}}}' is not a reference: write a step's id, then what of its result, as in {{{{find.issues}}}}"
    )]
    Reference(String),
    #[error("a '{{{{' has no '}}}}' after it")]
    Unclosed,
    #[error("a template exceeds 64 KiB or 1024 references")]
    TemplateTooLarge,
    #[error("rendered text exceeds 1 MiB")]
    RenderTooLarge,
    #[error("{0}")]
    Value(#[from] ValueError),
    #[error("step '{0}' is still running")]
    StillRunning(StepId),
    #[error("resolve step '{0}' before changing it or its dependencies")]
    Unresolved(StepId),
    #[error("the workflow has no step '{0}'")]
    NoStep(StepId),
    #[error("step '{0}' is not running")]
    NotRunning(StepId),
    #[error("how step '{0}' ended is known already")]
    NotUnknown(StepId),
    #[error("the saved run does not fit its workflow at step '{0}'")]
    Saved(StepId),
}

/// Why a reference or a question about its value failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ValueError {
    #[error("the result has no '{0}'")]
    Missing(Reference),
    #[error("'{0}' is not a number, so it cannot be above or below one")]
    NotANumber(Reference),
    #[error("'{0}' is neither text nor a list, so it cannot contain anything")]
    NotAContainer(Reference),
}

/// One thing wrong with a workflow, in words the agent that wrote it can act
/// on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Problem {
    #[error("it has no steps")]
    NoSteps,
    #[error("it has more than {} steps", crate::MAX_STEPS)]
    TooManySteps,
    #[error("it has more than {} links", crate::MAX_LINKS)]
    TooManyLinks,
    #[error("two steps are called '{0}'")]
    SameId(StepId),
    #[error("the link from '{from}' to '{to}' names a step that is not there: '{missing}'")]
    LinkToNothing {
        from: StepId,
        to: StepId,
        missing: StepId,
    },
    #[error("two links go from '{from}' to '{to}'")]
    SameLink { from: StepId, to: StepId },
    #[error(
        "the link from '{from}' to '{to}' needs \"when\": \"yes\" or \"no\", as '{from}' asks a question"
    )]
    NoBranch { from: StepId, to: StepId },
    #[error("the link from '{from}' to '{to}' has a \"when\", but '{from}' asks no question")]
    NeedlessBranch { from: StepId, to: StepId },
    #[error("the links go around in a circle through '{0}'")]
    Cycle(StepId),
    #[error("step '{step}' uses '{reference}', and there is no such step")]
    ReferenceToNothing { step: StepId, reference: Reference },
    #[error("step '{step}' uses '{reference}', which is a question and gives no result")]
    ReferenceToQuestion { step: StepId, reference: Reference },
    #[error("step '{step}' uses '{reference}', which has not always run before it")]
    ReferenceToMaybe { step: StepId, reference: Reference },
}

/// All that is wrong with a workflow, so it can be mended in one go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problems(pub(crate) Vec<Problem>);

impl Problems {
    /// At least one.
    #[must_use]
    pub fn list(&self) -> &[Problem] {
        &self.0
    }
}

impl std::error::Error for Problems {}

impl fmt::Display for Problems {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, problem) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{problem}")?;
        }
        Ok(())
    }
}
