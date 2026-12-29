use {
    crate::{OutOfInstructions, Result},
    mlua::{
        Lua, LuaOptions, StdLib, Value, VmState,
        chunk::{Chunk, ChunkMode},
    },
    std::{
        num::NonZeroUsize,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
    },
};

/// What a state may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Luau's interrupt checks between two [`Meter::reset`]s: one per loop
    /// iteration, call and pattern matching step, roughly. Work a library call
    /// does between two checks is not counted, so this does not bound time.
    pub interrupts: u64,
    /// Bytes the state may hold. Not zero, which Luau would read as no limit.
    pub memory: NonZeroUsize,
}

const DEFAULT_MEMORY: NonZeroUsize = match NonZeroUsize::new(32 * 1024 * 1024) {
    Some(bytes) => bytes,
    None => NonZeroUsize::MIN,
};

impl Default for Limits {
    fn default() -> Self {
        Self {
            interrupts: 10_000_000,
            memory: DEFAULT_MEMORY,
        }
    }
}

/// Globals no script gets: code loading, environments, the collector, and
/// output. `os`, `io`, `debug` and `coroutine` are never opened at all.
const REMOVED: &[&str] = &[
    "collectgarbage",
    "gcinfo",
    "getfenv",
    "loadstring",
    "newproxy",
    "print",
    "require",
    "setfenv",
];

/// What a script goes without, beyond files, processes, environments, code
/// loading and output, which none gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// No `math.random`, and no way to catch a refusal of the app's and carry
    /// on. For a script whose steps are planned ahead. It does not make every
    /// run identical: `tostring` of a table still shows its address.
    Deterministic,
    /// A script that keeps running, such as a mod: it may catch errors and use
    /// `math.random`.
    Interactive,
}

/// Counts a state's interrupt checks. Its clones count together. Reset it
/// before each load and call, so each gets the whole budget.
#[derive(Clone, Debug, Default)]
pub struct Meter(Arc<AtomicU64>);

impl Meter {
    pub fn reset(&self) {
        self.0.store(0, Ordering::Relaxed);
    }

    /// Interrupt checks since the last reset.
    pub fn used(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// A state with the safe libraries, held to `limits`. It is not sealed yet:
/// add the app's globals, then call [`seal`] before running any script.
pub fn open(limits: Limits, policy: Policy, meter: &Meter) -> Result<Lua> {
    let libs =
        StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::BIT | StdLib::BUFFER;
    let lua = Lua::new_with(libs, LuaOptions::new())?;
    let globals = lua.globals();
    for name in REMOVED {
        globals.raw_set(*name, Value::Nil)?;
    }
    match policy {
        Policy::Interactive => {},
        Policy::Deterministic => {
            globals.raw_set("pcall", Value::Nil)?;
            globals.raw_set("xpcall", Value::Nil)?;
            let math = globals.raw_get::<mlua::Table>("math")?;
            math.raw_set("random", Value::Nil)?;
            math.raw_set("randomseed", Value::Nil)?;
        },
    }
    lua.set_memory_limit(limits.memory.get())?;
    let count = meter.0.clone();
    lua.set_interrupt(move |_| {
        let used = count.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        if used > limits.interrupts {
            return Err(mlua::Error::external(OutOfInstructions));
        }
        Ok(VmState::Continue)
    });
    Ok(lua)
}

/// A script's source as a chunk named `name` in errors. Always read as text:
/// Luau does not verify bytecode, so a file that looks like it could escape
/// the sandbox. As text it is a syntax error.
pub fn text<'a>(lua: &Lua, source: &'a str, name: &str) -> Chunk<'a> {
    lua.load(source)
        .set_mode(ChunkMode::Text)
        .set_name(format!("={name}"))
}

/// Freezes every library and the app's globals. What a script assigns goes to
/// a table of its own on top.
pub fn seal(lua: &Lua) -> Result<()> {
    Ok(lua.sandbox(true)?)
}
