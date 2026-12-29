//! What a script can reach, and what it cannot change.

#![allow(clippy::unwrap_used)]

use {
    mlua::Lua,
    moonkit_luau::{Limits, Meter, Policy, open, seal, text},
};

/// Gone under every policy: files, processes, environments, code loading.
const ALWAYS_GONE: &[&str] = &[
    "collectgarbage",
    "coroutine",
    "debug",
    "dofile",
    "gcinfo",
    "getfenv",
    "io",
    "load",
    "loadstring",
    "newproxy",
    "os",
    "print",
    "require",
    "setfenv",
];

const SAFE: &[&str] = &[
    "bit32.band",
    "buffer.create",
    "math.floor",
    "string.upper",
    "table.concat",
    "utf8.len",
];

const CATCHING_AND_RANDOM: &[&str] = &["math.random", "math.randomseed", "pcall", "xpcall"];

fn sealed(policy: Policy) -> Lua {
    let lua = open(Limits::default(), policy, &Meter::default()).unwrap();
    seal(&lua).unwrap();
    lua
}

/// Asserts in Luau that each name is there, or that none is.
fn check(lua: &Lua, names: &[&str], there: bool) {
    for name in names {
        let found = text(lua, &format!("return {name} ~= nil"), "check")
            .eval::<bool>()
            .unwrap();
        assert_eq!(found, there, "{name}");
    }
}

#[test]
fn deterministic_removes_catching_and_randomness() {
    let lua = sealed(Policy::Deterministic);
    check(&lua, ALWAYS_GONE, false);
    check(&lua, CATCHING_AND_RANDOM, false);
    check(&lua, SAFE, true);
}

#[test]
fn interactive_keeps_catching_and_randomness() {
    let lua = sealed(Policy::Interactive);
    check(&lua, ALWAYS_GONE, false);
    check(&lua, CATCHING_AND_RANDOM, true);
    check(&lua, SAFE, true);
}

#[test]
fn sealed_libraries_and_app_globals_cannot_be_changed() {
    let lua = open(Limits::default(), Policy::Interactive, &Meter::default()).unwrap();
    let app = lua.create_table().unwrap();
    app.raw_set("name", "app").unwrap();
    lua.globals().raw_set("app", app).unwrap();
    seal(&lua).unwrap();
    for change in [
        "string.upper = nil",
        "getmetatable('').__index = nil",
        "app.name = 'other'",
    ] {
        let error = text(&lua, change, "change").exec().unwrap_err();
        assert!(matches!(error, mlua::Error::RuntimeError(_)), "{error:?}");
    }
}

#[test]
fn errors_name_the_chunk_and_its_line() {
    let lua = sealed(Policy::Interactive);
    let error = text(&lua, "\nerror('no')", "main.luau").exec().unwrap_err();
    assert!(error.to_string().contains("main.luau:2: no"), "{error}");
}

#[test]
fn bytecode_is_never_loaded() {
    let bytecode = mlua::chunk::Compiler::new().compile("return 42").unwrap();
    let lua = sealed(Policy::Interactive);
    // Luau's own loader runs it; ours must take it for text.
    assert_eq!(lua.load(&bytecode).eval::<i64>().unwrap(), 42);
    // Bytecode as the UTF-8 text a script's file would have to be.
    let source = String::from_utf8_lossy(&bytecode);
    let error = text(&lua, &source, "evil").eval::<i64>().unwrap_err();
    assert!(
        matches!(error, mlua::Error::SyntaxError { .. }),
        "{error:?}"
    );
}
