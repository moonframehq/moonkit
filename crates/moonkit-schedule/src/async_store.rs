use {
    crate::{Job, MemoryStore, Run, Store, UnixMillis},
    async_trait::async_trait,
    std::convert::Infallible,
};

/// [`Store`] for an async database. It can be a trait object, so an app can
/// choose its store at launch: `Arc<dyn AsyncStore<P, D, Error = E>>`.
/// Implement it under `#[async_trait]`, re-exported by this crate.
#[async_trait]
pub trait AsyncStore<P, D>: Send + Sync {
    type Error;

    /// Every job, in any order.
    async fn jobs(&self) -> Result<Vec<Job<P>>, Self::Error>;

    /// Adds a job, or replaces the one with its id.
    async fn save_job(&self, job: &Job<P>) -> Result<(), Self::Error>;

    /// Removes a job, and says whether it was there. Its runs stay until
    /// [`Self::prune_runs`].
    async fn remove_job(&self, id: &str) -> Result<bool, Self::Error>;

    /// Adds a run that ended and saves its job, both or neither: a crash
    /// between the two would run the job again.
    async fn finish_run(&self, job: &Job<P>, run: &Run<D>) -> Result<(), Self::Error>;

    /// A job's `limit` most recently started runs, oldest first.
    async fn runs(&self, job_id: &str, limit: usize) -> Result<Vec<Run<D>>, Self::Error>;

    /// Removes the runs of every job started before `before`, and says how
    /// many.
    async fn prune_runs(&self, before: UnixMillis) -> Result<u64, Self::Error>;
}

#[async_trait]
impl<P, D> AsyncStore<P, D> for MemoryStore<P, D>
where
    P: Clone + Send + Sync,
    D: Clone + Send + Sync,
{
    type Error = Infallible;

    async fn jobs(&self) -> Result<Vec<Job<P>>, Infallible> {
        Store::jobs(self)
    }

    async fn save_job(&self, job: &Job<P>) -> Result<(), Infallible> {
        Store::save_job(self, job)
    }

    async fn remove_job(&self, id: &str) -> Result<bool, Infallible> {
        Store::<P, D>::remove_job(self, id)
    }

    async fn finish_run(&self, job: &Job<P>, run: &Run<D>) -> Result<(), Infallible> {
        Store::finish_run(self, job, run)
    }

    async fn runs(&self, job_id: &str, limit: usize) -> Result<Vec<Run<D>>, Infallible> {
        Store::<P, D>::runs(self, job_id, limit)
    }

    async fn prune_runs(&self, before: UnixMillis) -> Result<u64, Infallible> {
        Store::<P, D>::prune_runs(self, before)
    }
}
