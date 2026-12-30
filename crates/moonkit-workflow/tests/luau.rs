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

#[test]
fn each_result_table_is_scanned_at_most_once() {
    for body in [
        "local t = table.create(50000) return {t, t}",
        "local t = {v=1} return {a=t,b=t}",
    ] {
        assert!(matches!(run(body), Err(Error::TooDeep)));
    }
    assert_eq!(run("return {{}, {}}").unwrap(), json!([[], []]));
    assert!(matches!(
        run("local t = {1,2,3} t[2]=nil t.x=1 return t"),
        Err(Error::MixedTable)
    ));
}

#[test]
fn cancellation_covers_short_steps_and_result_conversion() {
    let source = "return function() return table.create(3000, 1) end";
    assert!(matches!(
        run_as(source.to_owned(), LIMITS, || false),
        Err(Error::Stopped)
    ));
    let polls = Cell::new(0);
    let result = run_as(source.to_owned(), LIMITS, move || {
        polls.set(polls.get() + 1);
        polls.get() < 4
    });
    assert!(matches!(result, Err(Error::Stopped)));
}

#[test]
fn checking_and_running_apply_the_same_source_limit() {
    let mut code = Code {
        source: " ".repeat(64 << 10),
    };
    assert!(luau::check(&code).is_ok());
    code.source.push(' ');
    assert!(matches!(luau::check(&code), Err(Error::SourceTooLarge)));
    assert!(matches!(
        run_as(code.source, LIMITS, || true),
        Err(Error::SourceTooLarge)
    ));
}

#[test]
fn native_search_work_is_bounded_for_both_call_styles() {
    for body in [
        "return string.find(string.rep('a', 20000),string.rep('a', 5000),1,true)",
        "return string.rep('a', 20000):find(string.rep('a', 5000))",
        "return string.split(string.rep('a', 20000), string.rep('a', 5000))",
        "return string.rep('a', 20000):split(string.rep('a', 5000))",
    ] {
        assert!(matches!(run(body), Err(Error::Luau(_))));
    }
    assert_eq!(
        run("return {string.find('abcd','bc')}").unwrap(),
        json!([2, 3])
    );
    assert_eq!(
        run("return {('a,b'):split(), ('a--b'):split('--')}").unwrap(),
        json!([["a", "b"], ["a", "b"]])
    );
}

#[test]
fn integer_input_cannot_silently_round() {
    let code = Code {
        source: "return function(r) return r.input.id end".to_owned(),
    };
    let convert = |id: Value| luau::run(&code, Results::new(json!({"id": id})), LIMITS, || true);
    for value in [
        json!(9007199254740993_u64),
        json!(-9007199254740993_i64),
        json!(i64::MAX),
        json!(u64::MAX),
    ] {
        assert!(matches!(convert(value), Err(Error::InexactInteger)));
    }
    for value in [
        json!(-9007199254740992_i64),
        json!(9007199254740992_u64),
        json!(9_007_199_254_740_994_u64),
        json!(i64::MIN),
        json!(1_u64 << 63),
        json!(u64::MAX - 2047),
        json!(18_446_744_073_709_551_616.0),
        json!(1e80),
        json!("9007199254740993"),
        json!(0.5),
    ] {
        assert_eq!(convert(value.clone()).unwrap(), value);
    }
}

#[test]
fn zero_bytes_never_means_unlimited_memory() {
    let limits = Limits {
        memory: 0,
        ..LIMITS
    };
    assert!(matches!(
        run_as("return function() return 1 end".to_owned(), limits, || true),
        Err(Error::ZeroMemory)
    ));
}

#[test]
fn execution_requires_the_same_chunk_syntax_as_validation() {
    let code = Code {
        source: "function(r) return 1 end".to_owned(),
    };
    assert!(luau::check(&code).is_err());
    assert!(matches!(
        run_as(code.source, LIMITS, || true),
        Err(Error::Luau(_))
    ));
}

#[test]
fn even_a_short_step_checks_for_cancellation_before_returning() {
    let first = Cell::new(true);
    let source = "return function() return 1 end".to_owned();
    assert!(matches!(
        run_as(source, LIMITS, move || first.replace(false)),
        Err(Error::Stopped)
    ));
}

#[test]
fn a_hole_in_a_list_cannot_hide_an_extra_key() {
    for key in ["true", "0", "-1", "1.5", "1000"] {
        let body = format!("local t = {{1,2,3}} t[2] = nil t[{key}] = 4 return t");
        assert!(matches!(run(&body), Err(Error::MixedTable)), "{key}");
    }
    let sparse = "local t = {1,2,3} t[2] = nil return t";
    assert_eq!(run(sparse).unwrap(), json!([1, null, 3]));
}
