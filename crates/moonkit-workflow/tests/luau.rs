//! What a code step can do, and what it cannot.

#![cfg(feature = "luau")]
#![allow(clippy::unwrap_used)]

use {
    moonkit_workflow::{
        Results,
        actions::Code,
        luau::{self, Error, Limits},
    },
    serde_json::{Value, json},
    std::cell::Cell,
};

/// Small, so a test that uses them up is quick.
const LIMITS: Limits = Limits {
    memory: 8 << 20,
    interrupts: 200_000,
    result: 10_000,
};

fn run_as(
    source: String,
    limits: Limits,
    go_on: impl Fn() -> bool + 'static,
) -> Result<Value, Error> {
    let mut results = Results::new(Value::Null);
    let found = json!({ "issues": [{ "id": 1 }, { "id": 2 }], "at": null });
    results.insert(&"find".parse().unwrap(), found);
    luau::run(&Code { source }, results, limits, go_on)
}

/// `body` is a function's, with the results in `r`.
fn run(body: &str) -> Result<Value, Error> {
    run_as(format!("return function(r) {body} end"), LIMITS, || true)
}

#[test]
fn a_step_makes_a_result_from_the_ones_before() {
    let body =
        "return { count = #r.find.issues, first = r.find.issues[1].id, half = 0.5, none = {} }";
    assert_eq!(
        run(body).unwrap(),
        json!({ "count": 2, "first": 1, "half": 0.5, "none": [] })
    );
    assert_eq!(run("return r.find.at").unwrap(), Value::Null);
}

#[test]
fn a_step_reaches_nothing_outside() {
    let body = "return { tostring(io), tostring(os), tostring(require), tostring(loadstring), tostring(getfenv), tostring(debug), tostring(print) }";
    assert_eq!(run(body).unwrap(), json!(vec!["nil"; 7]));
    assert!(
        run("string.format = nil").is_err(),
        "the libraries are read-only"
    );
}

#[test]
fn a_step_that_never_ends_is_stopped() {
    assert!(matches!(run("while true do end"), Err(Error::TooMuchWork)));
    let caught = "while true do pcall(function() while true do end end) end";
    assert!(matches!(run(caught), Err(Error::TooMuchWork)));
    let pattern = "return string.find(string.rep('a', 40), string.rep('a*', 40) .. 'b')";
    assert!(matches!(run(pattern), Err(Error::TooMuchWork)));
}

#[test]
fn a_person_can_stop_a_step() {
    let asked = Cell::new(0);
    let go_on = move || {
        asked.set(asked.get() + 1);
        asked.get() < 3
    };
    let source = "return function() while true do end end".to_owned();
    assert!(matches!(run_as(source, LIMITS, go_on), Err(Error::Stopped)));
}

#[test]
fn a_step_that_eats_memory_fails_alone() {
    let body = "local t = {} while true do table.insert(t, string.rep('x', 100000) .. #t) end";
    let Err(Error::Luau(error)) = run(body) else {
        panic!("it must run out of memory");
    };
    assert!(error.to_string().contains("memory"), "{error}");
}

#[test]
fn only_data_comes_out() {
    assert!(matches!(
        run("return function() end"),
        Err(Error::NotData("function"))
    ));
    assert!(matches!(
        run("return { 1, 2, a = 3 }"),
        Err(Error::MixedTable)
    ));
    assert!(matches!(
        run("return { [true] = 1 }"),
        Err(Error::MixedTable)
    ));
    assert!(matches!(run("return 0 / 0"), Err(Error::NotFinite)));
    assert!(matches!(run("return '\\xff'"), Err(Error::NotText)));
    assert!(matches!(
        run("local t = {} t.t = t return t"),
        Err(Error::TooDeep)
    ));
    assert!(matches!(
        run("return string.rep('x', 20000)"),
        Err(Error::TooLarge)
    ));
    assert!(matches!(
        run("return table.create(20000, 1)"),
        Err(Error::TooLarge)
    ));
}

#[test]
fn a_hole_in_a_list_hides_nothing_beside_it() {
    let holed = |rest: &str| {
        run(&format!(
            "local t = {{1, 2, 3, 4}} t[2] = nil {rest} return t"
        ))
    };
    assert_eq!(holed("").unwrap(), json!([1, null, 3, 4]));
    for beside in ["t.label = 'kept'", "t[10] = 1", "t[0] = 1", "t[1.5] = 1"] {
        assert!(matches!(holed(beside), Err(Error::MixedTable)), "{beside}");
    }
}

#[test]
fn a_mistake_says_its_line() {
    let error = run("\n\nerror('oh no')").unwrap_err().to_string();
    assert!(error.contains("step:3: oh no"), "{error}");
    let code = |source: &str| Code {
        source: source.to_owned(),
    };
    assert!(luau::check(&code("return function(")).is_err());
    assert!(luau::check(&code("return function() end")).is_ok());
    assert!(matches!(
        run_as("return 3".to_owned(), LIMITS, || true),
        Err(Error::NoFunction)
    ));
}
