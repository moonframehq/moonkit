pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Lua(#[from] mlua::Error),
}

/// For an app whose own functions return Lua's errors.
impl From<Error> for mlua::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Lua(error) => error,
        }
    }
}

/// Raised through Lua when a script runs past [`Limits::interrupts`]. Find it
/// with [`mlua::Error::downcast_ref`], wherever Lua wrapped it.
///
/// [`Limits::interrupts`]: crate::Limits::interrupts
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("ran out of instructions; is there an endless loop?")]
pub struct OutOfInstructions;
