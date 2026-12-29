pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why an embedding cannot be kept or searched with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Most often it comes from another model.
    #[error("the embedding has {found} dimensions, expected {expected}")]
    Dimensions { expected: usize, found: usize },
    /// All zeros, or a value that is infinite or not a number.
    #[error("the embedding points nowhere: it is all zeros or not finite")]
    Direction,
}
