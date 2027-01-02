mod decisions;
mod handles;
mod saved;
mod submissions;

use {
    super::{
        MemoryStore, SavePoint, SessionScope, Sessions,
        conformance::{self, Fixture, driver::DriverFixture},
    },
    std::collections::BTreeSet,
};

#[derive(Default)]
pub(super) struct Memory(pub(super) MemoryStore);

impl Fixture for Memory {
    type Mark = Option<SavePoint>;
    type Store = MemoryStore;

    fn store(&self) -> &MemoryStore {
        &self.0
    }

    fn mark(&self, scope: &SessionScope) -> Option<SavePoint> {
        self.0.save_point(scope)
    }

    fn hard_reset(&self, scope: &SessionScope, mark: Option<SavePoint>) {
        self.0.hard_reset(scope, mark.unwrap());
    }

    fn lose_database(&self, scope: &SessionScope) {
        self.0.lose_database(scope);
    }
}

impl DriverFixture for Memory {
    fn sessions(&self) -> Sessions<MemoryStore> {
        Sessions::new(self.0.clone())
    }
}

#[tokio::test]
async fn driven_runs_survive_their_worker() {
    conformance::driver::run(Memory::default).await;
}

#[test]
fn the_memory_store_passes_the_suite() {
    conformance::run(Memory::default);
}

#[test]
fn every_case_has_its_own_name() {
    let cases = conformance::cases::<Memory>();
    let names = cases.iter().map(|(name, _)| name).collect::<BTreeSet<_>>();
    assert_eq!(names.len(), cases.len());
}
