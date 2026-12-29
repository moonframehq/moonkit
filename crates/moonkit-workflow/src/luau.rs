//! Runs a [`Code`] step in a Luau state of its own: no files, processes,
//! network or clock, and a limit on memory and on work. It blocks, so call it
//! off the thread that draws.

use {
    crate::{Results, actions::Code},
    mlua::{Function, Lua, LuaOptions, StdLib, Table, VmState},
    serde_json::{Map, Number, Value},
    std::{cell::Cell, rc::Rc},
};

/// Globals a step has no use for: they load code, or tell of the host.
const REMOVED: [&str; 7] = [
    "collectgarbage",
    "getfenv",
    "loadstring",
    "newproxy",
    "print",
    // It reads files.
    "require",
    "setfenv",
];

/// How deep a result nests at most.
const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Bytes the state may hold.
    pub memory: usize,
    /// How often Luau may ask whether to go on: at each loop and call.
    pub interrupts: u64,
    /// Values in the result, and bytes of text in it.
    pub result: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory: 64 << 20,
            interrupts: 50_000_000,
            result: 1 << 20,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The step's own mistake, with its line, or its memory running out.
    #[error("{0}")]
    Luau(#[from] mlua::Error),
    #[error("the step must return a function that takes the results")]
    NoFunction,
    #[error("the step did too much work and was stopped")]
    TooMuchWork,
    #[error("the step was stopped")]
    Stopped,
    #[error("the step gave a result that is too large")]
    TooLarge,
    #[error("the step gave a result that nests too deep, or holds itself")]
    TooDeep,
    #[error("the step gave a {0}, which is not data")]
    NotData(&'static str),
    #[error("the step gave text that is not UTF-8")]
    NotText,
    #[error("the step gave a number that is infinite or not a number")]
    NotFinite,
    #[error(
        "the step gave a table with both a list and named fields, or with keys that are not text"
    )]
    MixedTable,
}

/// Runs `code` with the results so far, and gives its own. `go_on` is asked
/// often and from this thread: say no once the person stopped the run or its
/// time is up.
///
/// Luau has only floats: a whole number beyond 2^53 is rounded before the
/// code sees it. An id that long should be text in the result it comes from.
pub fn run(
    code: &Code,
    results: Results,
    limits: Limits,
    go_on: impl Fn() -> bool + 'static,
) -> Result<Value, Error> {
    let lua = open(limits.memory)?;
    let stop = Rc::new(Cell::new(None));
    let (reason, left) = (Rc::clone(&stop), Cell::new(limits.interrupts));
    lua.set_interrupt(move |_| {
        let halt = match left.get().checked_sub(1) {
            None => Halt::TooMuchWork,
            // Asking costs more than counting.
            Some(count) if count % 256 != 0 || go_on() => {
                left.set(count);
                return Ok(VmState::Continue);
            },
            Some(_) => Halt::Stopped,
        };
        // Zero from here on, so code that catches the error gets no further.
        left.set(0);
        if reason.get().is_none() {
            reason.set(Some(halt));
        }
        Err(mlua::Error::runtime("stopped"))
    });
    let answer = call(&lua, code, results);
    match stop.get() {
        Some(Halt::TooMuchWork) => return Err(Error::TooMuchWork),
        Some(Halt::Stopped) => return Err(Error::Stopped),
        None => {},
    }
    let mut room = limits.result;
    from_luau(&answer?, 0, &mut room)
}

/// Whether `code` is Luau at all, before a run needs it.
pub fn check(code: &Code) -> Result<(), Error> {
    let lua = open(Limits::default().memory)?;
    chunk(&lua, code).into_function()?;
    Ok(())
}

#[derive(Clone, Copy)]
enum Halt {
    TooMuchWork,
    Stopped,
}

fn open(memory: usize) -> Result<Lua, Error> {
    let libs =
        StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::BIT | StdLib::BUFFER;
    let lua = Lua::new_with(libs, LuaOptions::new())?;
    let globals = lua.globals();
    for name in REMOVED {
        globals.raw_set(name, mlua::Value::Nil)?;
    }
    lua.set_memory_limit(memory)?;
    lua.sandbox(true)?;
    Ok(lua)
}

fn chunk<'a>(lua: &Lua, code: &'a Code) -> mlua::chunk::Chunk<'a> {
    // As text only: bytecode someone made could break the VM.
    lua.load(code.source.as_str())
        .set_mode(mlua::chunk::ChunkMode::Text)
        .set_name("=step")
}

fn call(lua: &Lua, code: &Code, results: Results) -> Result<mlua::Value, Error> {
    let input = to_luau(lua, results.into_value())?;
    let step = chunk(lua, code).eval::<mlua::Value>()?;
    let mlua::Value::Function(step) = step else {
        return Err(Error::NoFunction);
    };
    let step: Function = step;
    Ok(step.call(input)?)
}

/// JSON's null is nil, so a field that is null is not there.
fn to_luau(lua: &Lua, value: Value) -> mlua::Result<mlua::Value> {
    Ok(match value {
        Value::Null => mlua::Value::Nil,
        Value::Bool(value) => mlua::Value::Boolean(value),
        Value::Number(value) => mlua::Value::Number(value.as_f64().unwrap_or(f64::NAN)),
        Value::String(value) => mlua::Value::String(lua.create_string(&value)?),
        Value::Array(items) => {
            let table = lua.create_table()?;
            for (index, item) in items.into_iter().enumerate() {
                table.raw_set(index + 1, to_luau(lua, item)?)?;
            }
            mlua::Value::Table(table)
        },
        Value::Object(fields) => {
            let table = lua.create_table()?;
            for (key, field) in fields {
                table.raw_set(key, to_luau(lua, field)?)?;
            }
            mlua::Value::Table(table)
        },
    })
}

fn from_luau(value: &mlua::Value, depth: usize, room: &mut usize) -> Result<Value, Error> {
    take(room, 1)?;
    match value {
        mlua::Value::Nil => Ok(Value::Null),
        mlua::Value::Boolean(value) => Ok(Value::Bool(*value)),
        mlua::Value::Integer(value) => Ok(Value::Number((*value).into())),
        mlua::Value::Number(value) => number(*value),
        mlua::Value::String(value) => {
            take(room, value.as_bytes().len())?;
            let text = value.to_str().map_err(|_| Error::NotText)?;
            Ok(Value::String(text.to_owned()))
        },
        mlua::Value::Table(table) if depth < MAX_DEPTH => from_table(table, depth, room),
        mlua::Value::Table(_) => Err(Error::TooDeep),
        other @ (mlua::Value::LightUserData(_)
        | mlua::Value::Vector(_)
        | mlua::Value::Function(_)
        | mlua::Value::Thread(_)
        | mlua::Value::UserData(_)
        | mlua::Value::Buffer(_)
        | mlua::Value::Error(_)
        | mlua::Value::Other(_)) => Err(Error::NotData(other.type_name())),
    }
}

/// A list, or an object. An empty table is a list.
fn from_table(table: &Table, depth: usize, room: &mut usize) -> Result<Value, Error> {
    let length = table.raw_len();
    if length > 0 || table.is_empty() {
        // Anything beside the list would be lost without a word. Counting is
        // not enough: a hole in the list makes room for a named field.
        for pair in table.pairs::<mlua::Value, mlua::Value>() {
            if !is_place(&pair?.0, length) {
                return Err(Error::MixedTable);
            }
        }
        let mut items = Vec::new();
        for index in 1..=length {
            items.push(from_luau(&table.raw_get(index)?, depth + 1, room)?);
        }
        return Ok(Value::Array(items));
    }
    let mut fields = Map::new();
    for pair in table.pairs::<mlua::Value, mlua::Value>() {
        let (key, field) = pair?;
        let mlua::Value::String(key) = key else {
            return Err(Error::MixedTable);
        };
        take(room, key.as_bytes().len())?;
        let key = key.to_str().map_err(|_| Error::NotText)?.to_owned();
        fields.insert(key, from_luau(&field, depth + 1, room)?);
    }
    Ok(Value::Object(fields))
}

/// Whether `key` is a place in a list of `length`.
fn is_place(key: &mlua::Value, length: usize) -> bool {
    if let mlua::Value::Integer(key) = key {
        return usize::try_from(*key).is_ok_and(|key| (1..=length).contains(&key));
    }
    let mlua::Value::Number(key) = key else {
        return false;
    };
    key.fract() == 0.0 && (1.0..=length as f64).contains(key)
}

/// Whole numbers stay whole, so `3` is not `3.0` in what the next step reads.
fn number(value: f64) -> Result<Value, Error> {
    const WHOLE: f64 = 9_007_199_254_740_992.0; // 2^53
    if value.fract() == 0.0 && value.abs() <= WHOLE {
        return Ok(Value::Number((value as i64).into()));
    }
    let value = Number::from_f64(value).ok_or(Error::NotFinite)?;
    Ok(Value::Number(value))
}

fn take(room: &mut usize, amount: usize) -> Result<(), Error> {
    *room = room.checked_sub(amount).ok_or(Error::TooLarge)?;
    Ok(())
}
