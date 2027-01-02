//! The small file that says whether a session was closed in order.
use {
    crate::{
        BootId, Error, Result,
        disk::{Disk, Step},
        files::{self, Files, at},
    },
    moonkit_lumen::durable::ResetGeneration,
    serde::{Deserialize, Serialize},
    std::{
        fs,
        io::{Read, Write},
    },
};

const VERSION: u32 = 1;
const MAX_LENGTH: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum State {
    Open,
    Clean,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Marker {
    pub(crate) state: State,
    /// The boot in which a writer last had the session, if it could be read.
    pub(crate) boot: Option<BootId>,
    pub(crate) generation: ResetGeneration,
}

/// What lies where the marker should be.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Found {
    Missing,
    /// Damaged, from a newer version, or refused by the disk.
    Unreadable,
    Marker(Marker),
}

/// The saved form.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    state: State,
    boot: Option<BootId>,
    generation: ResetGeneration,
}

impl Found {
    pub(crate) fn read(files: &Files) -> Result<Self> {
        if files::length(&files.marker)?.is_none() {
            return Ok(Self::Missing);
        }
        let mut bytes = Vec::new();
        let read = files::options()
            .read(true)
            .open(&files.marker)
            .and_then(|file| file.take(MAX_LENGTH + 1).read_to_end(&mut bytes));
        if read.is_err() || bytes.len() as u64 > MAX_LENGTH {
            return Ok(Self::Unreadable);
        }
        Ok(Self::parse(&bytes))
    }

    pub(crate) fn parse(bytes: &[u8]) -> Self {
        match serde_json::from_slice::<Saved>(bytes) {
            Ok(saved) if saved.version == VERSION => Self::Marker(Marker {
                state: saved.state,
                boot: saved.boot,
                generation: saved.generation,
            }),
            Ok(_) | Err(_) => Self::Unreadable,
        }
    }
}

impl Marker {
    /// Replace the marker atomically and sync it. Only for the writer's lock
    /// holder. The staged file has a fixed name, so crashes leave one at most.
    pub(crate) fn replace(self, files: &Files, disk: &mut Disk) -> Result<()> {
        let bytes = serde_json::to_vec(&Saved {
            version: VERSION,
            state: self.state,
            boot: self.boot,
            generation: self.generation,
        })
        .map_err(Error::Marker)?;
        let staged = &files.staged_marker;
        disk.run(Step::MarkerWrite, || {
            files::remove(staged)?;
            let mut file = files::create(staged)?;
            file.write_all(&bytes).map_err(at(staged))?;
            file.sync_all().map_err(at(staged))
        })?;
        disk.run(Step::MarkerRename, || {
            fs::rename(staged, &files.marker).map_err(at(&files.marker))
        })?;
        disk.run(Step::MarkerDirectory, || files.sync_directory())
    }
}
