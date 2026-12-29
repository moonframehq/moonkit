//! A script is stopped at its limits, and each run gets the whole budget.

#![allow(clippy::unwrap_used)]

use {
    mlua::Lua,
    moonkit_luau::{Limits, Meter, OutOfInstructions, Policy, open, seal},
    std::num::NonZeroUsize,
};

const TIGHT: Limits = Limits {
    interrupts: 10_000,
    memory: NonZeroUsize::new(4 * 1024 * 1024).unwrap(),
};

fn sealed(policy: Policy, limits: Limits) -> (Lua, Meter) {
    let meter = Meter::default();
    let lua = open(limits, policy, &meter).unwrap();
    seal(&lua).unwrap();
    meter.reset();
    (lua, meter)
}

fn ran_out(error: &mlua::Error) -> bool {
    error.downcast_ref::<OutOfInstructions>().is_some()
}

#[test]
fn an_endless_loop_runs_out_of_instructions() {
    for policy in [Policy::Deterministic, Policy::Interactive] {
        let (lua, _) = sealed(policy, TIGHT);
        let error = lua.load("while true do end").exec().unwrap_err();
        assert!(ran_out(&error), "{error:?}");
    }
}

#[test]
fn a_backtracking_pattern_runs_out_of_instructions() {
    let (lua, _) = sealed(Policy::Deterministic, TIGHT);
    let error = lua
        .load("string.find(string.rep('x', 100000), 'x-y')")
        .exec()
        .unwrap_err();
    assert!(ran_out(&error), "{error:?}");
}

/// `mlua/send`, which any crate in an app's build may turn on, needs the
/// interrupt and so the meter to cross threads.
#[test]
fn the_meter_can_cross_threads() {
    fn crosses<T: Send + Sync>() {}
    crosses::<Meter>();
}

#[test]
fn reset_gives_the_next_run_the_whole_budget() {
    let (lua, meter) = sealed(Policy::Deterministic, TIGHT);
    let busy = lua
        .load("return function() local n = 0 for i = 1, 500 do n += i end return n end")
        .eval::<mlua::Function>()
        .unwrap();
    // Together these need five times the budget.
    for _ in 0..100 {
        meter.reset();
        busy.call::<i64>(()).unwrap();
    }
    assert!(meter.used() > 0);
}

#[test]
fn a_clone_of_the_meter_counts_with_it() {
    let (lua, meter) = sealed(Policy::Interactive, TIGHT);
    let clone = meter.clone();
    lua.load("for i = 1, 100 do end").exec().unwrap();
    assert!(clone.used() > 0);
    clone.reset();
    assert_eq!(meter.used(), 0);
}

#[test]
fn a_caught_budget_error_still_stops_the_script() {
    let (lua, _) = sealed(Policy::Interactive, TIGHT);
    let error = lua
        .load("pcall(function() while true do end end)\nwhile true do end")
        .exec()
        .unwrap_err();
    assert!(ran_out(&error), "{error:?}");
}

#[test]
fn growing_past_the_memory_limit_fails() {
    let limits = Limits {
        interrupts: u64::MAX,
        ..TIGHT
    };
    let (lua, _) = sealed(Policy::Interactive, limits);
    let error = lua
        .load("local t = {} for i = 1, 1e9 do t[i] = string.rep('x', 1024) end")
        .exec()
        .unwrap_err();
    assert!(matches!(error, mlua::Error::MemoryError(_)), "{error:?}");
}

#[test]
fn the_budget_error_survives_becoming_lua_s_own() {
    let (lua, _) = sealed(Policy::Interactive, TIGHT);
    let error = lua.load("while true do end").exec().unwrap_err();
    let error = mlua::Error::from(moonkit_luau::Error::from(error));
    assert!(ran_out(&error), "{error:?}");
}
