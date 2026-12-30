//! Runs a [`Code`] step in a Luau state of its own: no files, processes,
//! network or clock. Source is limited to 64 KiB. VM limits are cooperative:
//! compilation and native library calls can run between interrupts and the
//! VM allocator does not cover compiler memory. For hard time or memory limits,
//! the app must run both checking and execution in a resource-limited worker
//! process it can terminate.
//!
//! Results must be trees (no shared tables). Use strings for IDs that cannot
//! be represented exactly as doubles. For string searches and splits the product
//! of the text and pattern or separator lengths in bytes must not exceed 2^26.

use {
    crate::{Results, actions::Code},
    mlua::{Function, Lua, LuaOptions, StdLib, Table, VmState},
    serde_json::{Map, Number, Value},
    std::{cell::Cell, collections::BTreeSet, ffi::c_void, rc::Rc},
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
    /// Bytes the state may hold. Zero is invalid.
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
    #[error("the step source exceeds 64 KiB")]
    SourceTooLarge,
    #[error("an input integer cannot be represented exactly in Luau; use text for identifiers")]
    InexactInteger,
    #[error("the step must return a function that takes the results")]
    NoFunction,
    #[error("a Luau memory limit must be greater than zero")]
    ZeroMemory,
    #[error("the step did too much work and was stopped")]
    TooMuchWork,
    #[error("the step was stopped")]
    Stopped,
    #[error("the step gave a result that is too large")]
    TooLarge,
    #[error("the step gave a result that nests too deep, or uses a table more than once")]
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
pub fn run(
    code: &Code,
    results: Results,
    limits: Limits,
    go_on: impl Fn() -> bool + 'static,
) -> Result<Value, Error> {
    check_size(code)?;
    if !go_on() {
        return Err(Error::Stopped);
    }
    let lua = open(limits.memory)?;
    let go_on = Rc::new(go_on);
    let poll = Rc::clone(&go_on);
    let stop = Rc::new(Cell::new(None));
    let (reason, left) = (Rc::clone(&stop), Cell::new(limits.interrupts));
    lua.set_interrupt(move |_| {
        let halt = match left.get().checked_sub(1) {
            None => Halt::TooMuchWork,
            // Asking costs more than counting.
            Some(count) if count % 256 != 0 || poll() => {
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
    let mut decoder = Decoder {
        room: limits.result,
        seen: BTreeSet::new(),
        go_on: go_on.as_ref(),
        visits: 0,
    };
    decoder.read(&answer?, 0)
}

/// Whether `code` is Luau at all, before a run needs it.
pub fn check(code: &Code) -> Result<(), Error> {
    check_size(code)?;
    let lua = open(Limits::default().memory)?;
    compile(&lua, code)?;
    Ok(())
}

fn check_size(code: &Code) -> Result<(), Error> {
    if code.source.len() > 64 << 10 {
        return Err(Error::SourceTooLarge);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Halt {
    TooMuchWork,
    Stopped,
}

fn open(memory: usize) -> Result<Lua, Error> {
    // mlua treats zero as an unlimited budget.
    if memory == 0 {
        return Err(Error::ZeroMemory);
    }
    let libs =
        StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::BIT | StdLib::BUFFER;
    let lua = Lua::new_with(libs, LuaOptions::new())?;
    let globals = lua.globals();
    for name in REMOVED {
        globals.raw_set(name, mlua::Value::Nil)?;
    }
    lua.set_memory_limit(memory)?;
    // Luau's plain find and split can compare the entire needle at each byte
    // without an interrupt. Bound that work before freezing the shared string
    // library.
    lua.load(
        r#"
        local find, split, kind, fail = string.find, string.split, type, error
        local function bound(text, needle)
            if kind(text) == "string" and kind(needle) == "string"
                and #text * #needle > 2^26 then
                fail("string search too large", 3)
            end
        end
        string.find = function(text, pattern, ...)
            bound(text, pattern)
            return find(text, pattern, ...)
        end
        string.split = function(text, separator, ...)
            bound(text, separator)
            return split(text, separator, ...)
        end
    "#,
    )
    .exec()?;
    lua.sandbox(true)?;
    Ok(lua)
}

fn compile(lua: &Lua, code: &Code) -> mlua::Result<Function> {
    // As text only: bytecode someone made could break the VM.
    lua.load(code.source.as_str())
        .set_mode(mlua::chunk::ChunkMode::Text)
        .set_name("=step")
        .into_function()
}

fn call(lua: &Lua, code: &Code, results: Results) -> Result<mlua::Value, Error> {
    let input = to_luau(lua, results.into_value())?;
    let step = compile(lua, code)?.call::<mlua::Value>(())?;
    let mlua::Value::Function(step) = step else {
        return Err(Error::NoFunction);
    };
    Ok(step.call(input)?)
}

/// JSON's null is nil, so a field that is null is not there.
fn to_luau(lua: &Lua, value: Value) -> Result<mlua::Value, Error> {
    Ok(match value {
        Value::Null => mlua::Value::Nil,
        Value::Bool(value) => mlua::Value::Boolean(value),
        Value::Number(value) => {
            let number = value.as_f64().ok_or(Error::NotFinite)?;
            if value
                .as_i128()
                .is_some_and(|integer| number as i128 != integer)
            {
                return Err(Error::InexactInteger);
            }
            mlua::Value::Number(number)
        },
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

struct Decoder<'a> {
    room: usize,
    seen: BTreeSet<*const c_void>,
    go_on: &'a dyn Fn() -> bool,
    visits: usize,
}

impl Decoder<'_> {
    fn poll(&mut self) -> Result<(), Error> {
        if self.visits.is_multiple_of(256) && !(self.go_on)() {
            return Err(Error::Stopped);
        }
        self.visits += 1;
        Ok(())
    }

    fn read(&mut self, value: &mlua::Value, depth: usize) -> Result<Value, Error> {
        self.poll()?;
        take(&mut self.room, 1)?;
        match value {
            mlua::Value::Nil => Ok(Value::Null),
            mlua::Value::Boolean(value) => Ok(Value::Bool(*value)),
            mlua::Value::Integer(value) => Ok(Value::Number((*value).into())),
            mlua::Value::Number(value) => number(*value),
            mlua::Value::String(value) => {
                take(&mut self.room, value.as_bytes().len())?;
                let text = value.to_str().map_err(|_| Error::NotText)?;
                Ok(Value::String(text.to_owned()))
            },
            mlua::Value::Table(table) if depth < MAX_DEPTH => self.table(table, depth),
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
    fn table(&mut self, table: &Table, depth: usize) -> Result<Value, Error> {
        // One sparse allocation can take a full scan even if it holds no values.
        // The root keeps every reachable table alive throughout conversion.
        if !self.seen.insert(table.to_pointer()) {
            return Err(Error::TooDeep);
        }
        let length = table.raw_len();
        if length > self.room {
            return Err(Error::TooLarge);
        }
        if length > 0 {
            let mut items = Vec::new();
            for index in 1..=length {
                items.push(self.read(&table.raw_get(index)?, depth + 1)?);
            }
            // A hole can offset an extra key, so check the keys themselves.
            for pair in table.pairs::<mlua::Value, mlua::Value>() {
                self.poll()?;
                let (mlua::Value::Integer(index), _) = pair? else {
                    return Err(Error::MixedTable);
                };
                if index < 1 || index as usize > length {
                    return Err(Error::MixedTable);
                }
            }
            return Ok(Value::Array(items));
        }
        let mut fields = Map::new();
        for pair in table.pairs::<mlua::Value, mlua::Value>() {
            let (key, field) = pair?;
            let mlua::Value::String(key) = key else {
                return Err(Error::MixedTable);
            };
            take(&mut self.room, key.as_bytes().len())?;
            let key = key.to_str().map_err(|_| Error::NotText)?.to_owned();
            fields.insert(key, self.read(&field, depth + 1)?);
        }
        if fields.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        Ok(Value::Object(fields))
    }
}

/// Whole numbers stay whole, so `3` is not `3.0` in what the next step reads.
fn number(value: f64) -> Result<Value, Error> {
    // A direct cast to u64 would clamp 2^64 to u64::MAX.
    if value.fract() == 0.0 {
        let integer = value as i128;
        if let Ok(signed) = i64::try_from(integer) {
            return Ok(Value::from(signed));
        }
        if let Ok(unsigned) = u64::try_from(integer) {
            return Ok(Value::from(unsigned));
        }
    }
    let value = Number::from_f64(value).ok_or(Error::NotFinite)?;
    Ok(Value::Number(value))
}

fn take(room: &mut usize, amount: usize) -> Result<(), Error> {
    *room = room.checked_sub(amount).ok_or(Error::TooLarge)?;
    Ok(())
}
