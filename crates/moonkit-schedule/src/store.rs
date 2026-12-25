//! Where an app keeps its jobs. Implement the trait that suits the database:
//! [`Store`] for a blocking one such as `rusqlite`, or `AsyncStore`, behind
//! the `async` feature, for one such as `sqlx`. Both promise the same.

use {
    crate::{Job, Run, UnixMillis},
    std::{
        collections::BTreeMap,
        convert::Infallible,
        sync::{Mutex, MutexGuard, PoisonError},
    },
};

/// Keeps jobs with payload `P` and runs with detail `D`, blocking.
///
/// Methods take `&self`, so it can be implemented on a borrowed transaction
/// to save a job along with the app's own records.
pub trait Store<P, D> {
    type Error;

    /// Every job, in any order.
    fn jobs(&self) -> Result<Vec<Job<P>>, Self::Error>;

    /// Adds a job, or replaces the one with its id.
    fn save_job(&self, job: &Job<P>) -> Result<(), Self::Error>;

    /// Removes a job, and says whether it was there. Its runs stay until
    /// [`Self::prune_runs`].
    fn remove_job(&self, id: &str) -> Result<bool, Self::Error>;

    /// Adds a run that ended and saves its job, both or neither: a crash
    /// between the two would run the job again.
    fn finish_run(&self, job: &Job<P>, run: &Run<D>) -> Result<(), Self::Error>;

    /// A job's `limit` most recently started runs, oldest first.
    fn runs(&self, job_id: &str, limit: usize) -> Result<Vec<Run<D>>, Self::Error>;

    /// Removes the runs of every job started before `before`, and says how
    /// many.
    fn prune_runs(&self, before: UnixMillis) -> Result<u64, Self::Error>;
}

/// Keeps everything in memory, for tests and jobs that need not outlive the
/// app. With the `async` feature it is an
/// `AsyncStore` too.
#[derive(Debug)]
pub struct MemoryStore<P, D>(Mutex<Records<P, D>>);

#[derive(Debug)]
struct Records<P, D> {
    jobs: BTreeMap<String, Job<P>>,
    /// In the order they started.
    runs: Vec<Run<D>>,
}

impl<P, D> Default for MemoryStore<P, D> {
    fn default() -> Self {
        Self(Mutex::new(Records {
            jobs: BTreeMap::new(),
            runs: Vec::new(),
        }))
    }
}

impl<P, D> MemoryStore<P, D> {
    fn records(&self) -> MutexGuard<'_, Records<P, D>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<P: Clone, D: Clone> Store<P, D> for MemoryStore<P, D> {
    type Error = Infallible;

    fn jobs(&self) -> Result<Vec<Job<P>>, Infallible> {
        Ok(self.records().jobs.values().cloned().collect())
    }

    fn save_job(&self, job: &Job<P>) -> Result<(), Infallible> {
        self.records().jobs.insert(job.id.clone(), job.clone());
        Ok(())
    }

    fn remove_job(&self, id: &str) -> Result<bool, Infallible> {
        Ok(self.records().jobs.remove(id).is_some())
    }

    fn finish_run(&self, job: &Job<P>, run: &Run<D>) -> Result<(), Infallible> {
        let mut records = self.records();
        records.jobs.insert(job.id.clone(), job.clone());
        let at = records
            .runs
            .partition_point(|other| other.started_at <= run.started_at);
        records.runs.insert(at, run.clone());
        Ok(())
    }

    fn runs(&self, job_id: &str, limit: usize) -> Result<Vec<Run<D>>, Infallible> {
        let records = self.records();
        let latest = records.runs.iter().rev().filter(|run| run.job_id == job_id);
        let mut runs = latest.take(limit).cloned().collect::<Vec<_>>();
        runs.reverse();
        Ok(runs)
    }

    fn prune_runs(&self, before: UnixMillis) -> Result<u64, Infallible> {
        let mut records = self.records();
        let old = records.runs.partition_point(|run| run.started_at < before);
        Ok(records.runs.drain(..old).len() as u64)
    }
}
