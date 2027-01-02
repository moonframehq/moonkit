//! Names each operation that durability depends on, so that tests can fail it
//! or kill the process on either side of it. Other builds just run it.
use crate::Result;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    // keep-sorted start
    Checkpoint,
    Commit,
    ContentRename,
    ContentSync,
    CreateDatabase,
    Directory,
    LogSync,
    MarkerDirectory,
    MarkerRename,
    MarkerWrite,
    ParentDirectory,
    // keep-sorted end
}

#[derive(Default)]
pub(crate) struct Disk {
    #[cfg(test)]
    pub(crate) hook: Option<Hook>,
}

/// Called before and after each step. An error takes the step's place.
#[cfg(test)]
pub(crate) type Hook = Box<dyn FnMut(Step, Moment) -> Result<()> + Send>;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Moment {
    Before,
    After,
}

impl Disk {
    #[cfg(not(test))]
    pub(crate) fn run<T>(&mut self, _: Step, work: impl FnOnce() -> Result<T>) -> Result<T> {
        work()
    }

    #[cfg(test)]
    pub(crate) fn run<T>(&mut self, step: Step, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let Some(hook) = &mut self.hook else {
            return work();
        };
        hook(step, Moment::Before)?;
        let value = work()?;
        hook(step, Moment::After)?;
        Ok(value)
    }
}
