// Wire expectations checked against Moltis 11d6e5545, crates/protocol/src/node_exec.rs,
// node-host/src/runner.rs (handle_system_exec) and gateway/src/node_exec.rs
// (exec_on_node and parse_exec_result). No gateway, filesystem or clock required.
// A separate comparison compiled the pure portions of those functions and
// matched 577 accepted and 15,814 rejected inputs, 1,536 host payloads and
// 108 gateway results. The cases below pin the individual rules in CI.

use std::{collections::HashMap, time::Duration};

use {
    moonkit_exec::{
        Error, SYSTEM_EXEC_COMMAND, SystemExecReply, SystemExecRequest, is_safe_remote_env_key,
        is_valid_env_key,
    },
    serde_json::{from_value, json, to_value},
};

#[test]
fn omitted_arguments_become_an_array_and_absent_options_disappear() {
    assert_eq!(SYSTEM_EXEC_COMMAND, "system.exec.v1");
    for input in [
        json!({"program":"p","timeoutMs":0}),
        json!({"program":"p","args":[],"cwd":null,"env":{},"timeoutMs":0}),
    ] {
        let request: SystemExecRequest = from_value(input).unwrap();
        request.validate().unwrap();
        assert_eq!(
            to_value(request).unwrap(),
            json!({"program":"p","args":[],"timeoutMs":0})
        );
    }
}

#[test]
fn host_and_worker_preserve_literal_arguments_and_leave_paths_to_the_app() {
    let wire = json!({
        "program":"a program", "args":["","a b","; touch sentinel","$(id)","*","x&&y","\n","🪐"],
        "cwd":"../some directory", "env":{"LC_ALL":"C","TERM":""}, "timeoutMs":1500
    });
    let request: SystemExecRequest = from_value(wire.clone()).unwrap();
    request.validate().unwrap();
    assert_eq!(to_value(&request).unwrap(), wire);
    let host = SystemExecRequest::for_host(
        request.program.clone(),
        request.args.clone(),
        request.cwd.as_deref(),
        Some(&request.env),
        Duration::from_millis(1500),
    );
    assert_eq!(host, request);
}

#[test]
fn wrong_shapes_legacy_commands_and_guest_argv_are_rejected() {
    for wire in [
        json!({"command":"echo hello","timeoutMs":1}),
        json!({"program":"p","argv":["p"],"timeoutMs":1}),
        json!({"program":"p","timeoutMs":1,"extra":null}),
        json!({"program":"p","timeout_ms":1}),
        json!({"program":"p"}),
        json!({"timeoutMs":1}),
        json!({"program":null,"timeoutMs":1}),
        json!({"program":"p","args":null,"timeoutMs":1}),
        json!({"program":"p","args":[1],"timeoutMs":1}),
        json!({"program":"p","cwd":false,"timeoutMs":1}),
        json!({"program":"p","env":null,"timeoutMs":1}),
        json!({"program":"p","env":{"LANG":3},"timeoutMs":1}),
        json!({"program":"p","timeoutMs":-1}),
        json!({"program":"p","timeoutMs":0.5}),
        json!({"program":"p","timeoutMs":"1"}),
    ] {
        let err = from_value::<SystemExecRequest>(wire).unwrap_err();
        let reply = SystemExecReply::from(Error::from(err));
        assert!(
            matches!(reply, SystemExecReply::Error { error } if error.starts_with("invalid system.exec.v1 request: "))
        );
    }
}

#[test]
fn nul_checks_precede_program_checks_then_local_policy_then_env_keys() {
    let mut request: SystemExecRequest = from_value(json!({
        "program":"", "args":["ok","a\0b","c\0"], "cwd":"\0",
        "env":{"PATH":""}, "timeoutMs":5
    }))
    .unwrap();
    assert_eq!(
        request.validate().unwrap_err().to_string(),
        r#"process argument contains NUL: "a\0b""#
    );
    request.args.clear();
    assert!(matches!(
        request.validate(),
        Err(Error::DirectoryOrValueNul)
    ));
    request.cwd = Some(String::new());
    request.env.insert("PATH".into(), "\0".into());
    assert_eq!(
        request.validate().unwrap_err().to_string(),
        "working directory and environment values must not contain NUL"
    );
    request.env.insert("PATH".into(), String::new());
    assert!(matches!(request.validate(), Err(Error::InvalidProgram)));
    request.program = "p\0".into();
    assert_eq!(
        request.validate().unwrap_err().to_string(),
        "program must not be empty or contain NUL"
    );
    request.program = "p".into();
    request.validate_strings().unwrap();
    let refusal = request.validate_env_keys().unwrap_err();
    assert_eq!(
        to_value(SystemExecReply::from(refusal)).unwrap(),
        json!({"error":"environment variable 'PATH' is not allowed for node execution"})
    );
}

#[test]
fn sender_filters_by_name_only_and_receiver_rejects_the_whole_request() {
    for (keys, valid, allowed) in [
        (
            &[
                "TERM",
                "LANG",
                "COLORTERM",
                "NO_COLOR",
                "FORCE_COLOR",
                "LC_",
                "LC_0",
                "LC_a_Z",
            ][..],
            true,
            true,
        ),
        (
            &[
                "PATH",
                "LD_PRELOAD",
                "NODE_OPTIONS",
                "term",
                "LANGUAGE",
                "LC",
                "_",
            ][..],
            true,
            false,
        ),
        (
            &["", "1TERM", "LC_é", "LC_=x", "LC_$(id)", "LC_a-b", "LC_\0"][..],
            false,
            false,
        ),
    ] {
        for &key in keys {
            assert_eq!(is_valid_env_key(key), valid, "{key:?}");
            assert_eq!(is_safe_remote_env_key(key), allowed, "{key:?}");
            let env = HashMap::from([("LC_ALL".into(), "C".into()), (key.into(), "v".into())]);
            let mut request =
                SystemExecRequest::for_host("p".into(), vec![], None, Some(&env), Duration::ZERO);
            assert_eq!(request.env.contains_key(key), allowed);
            assert_eq!(request.env["LC_ALL"], "C");
            request.validate().unwrap();
            request.env = env;
            assert_eq!(request.validate().is_ok(), allowed);
        }
    }
    let env = HashMap::from([("TERM".into(), "x\0".into())]);
    let request = SystemExecRequest::for_host("p".into(), vec![], None, Some(&env), Duration::ZERO);
    assert_eq!(request.env, env);
    assert!(matches!(
        request.validate(),
        Err(Error::DirectoryOrValueNul)
    ));
}

#[test]
fn host_saturates_and_worker_caps_before_applying_the_one_ms_floor() {
    let mut request = SystemExecRequest::for_host(
        "p".into(),
        vec![],
        None,
        None,
        Duration::from_secs(u64::MAX),
    );
    assert_eq!(request.timeout_ms, u64::MAX);
    for (requested, cap, expected) in [
        (u64::MAX, Duration::MAX, u64::MAX),
        (u64::MAX, Duration::from_secs(300), 300000),
        (500, Duration::from_micros(2999), 2),
        (500, Duration::from_micros(999), 1),
        (500, Duration::ZERO, 1),
        (0, Duration::MAX, 1),
        (15, Duration::from_secs(1), 15),
    ] {
        request.timeout_ms = requested;
        assert_eq!(
            request.effective_timeout(cap),
            Duration::from_millis(expected)
        );
        assert_eq!(request.timeout_ms, requested);
    }
}

#[test]
fn nonzero_exits_are_results_and_timeouts_are_errors() {
    assert!(
        from_value::<SystemExecReply>(json!({
            "stdout":"", "stderr":"", "exitCode":0, "timedOut":true, "truncated":false
        }))
        .is_err()
    );
    for code in [0, 17, -1] {
        let wire = json!({"stdout":"out","stderr":"err","exitCode":code});
        let reply = SystemExecReply::Completed {
            stdout: "out".into(),
            stderr: "err".into(),
            exit_code: code,
        };
        assert_eq!(to_value(&reply).unwrap(), wire);
        assert_eq!(from_value::<SystemExecReply>(wire.clone()).unwrap(), reply);
        assert_eq!(SystemExecReply::from_gateway_result(&wire), reply);
    }
    let reply = SystemExecReply::timed_out(Duration::from_millis(7));
    let wire = json!({"error":"command timed out after 7ms"});
    assert_eq!(to_value(&reply).unwrap(), wire);
    assert_eq!(from_value::<SystemExecReply>(wire.clone()).unwrap(), reply);
    assert_eq!(SystemExecReply::from_gateway_result(&wire), reply);
}

#[test]
fn only_the_legacy_gateway_reader_accepts_partial_or_ambiguous_results() {
    for (wire, output, code) in [
        (json!({"stdout":"a","error":"b"}), "a", 0),
        (json!({"stdout":"b","stderr":1,"exitCode":"7"}), "b", 0),
        (json!({"stdout":"c","exitCode":4294967295_i64}), "c", -1),
        (json!({"stdout":"d","exit_code":7}), "d", 0),
        (json!({"other":true}), r#"{"other":true}"#, 0),
        (json!(null), "null", 0),
    ] {
        assert!(from_value::<SystemExecReply>(wire.clone()).is_err());
        assert_eq!(
            SystemExecReply::from_gateway_result(&wire),
            SystemExecReply::Completed {
                stdout: output.into(),
                stderr: String::new(),
                exit_code: code
            }
        );
    }
    assert_eq!(
        SystemExecReply::from_gateway_result(&json!({"stdout":false,"error":"denied"})),
        SystemExecReply::Error {
            error: "denied".into()
        }
    );
}
