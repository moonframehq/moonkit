use {
    moonkit_machine::{
        AgentCapabilities, Done, Error, Exec, FrameReply, Hello, Picture, Refusal, StreamReply,
        parse, parse_value, png_size,
    },
    serde_json::json,
};

#[test]
fn raw_and_gateway_refusals_precede_payload_checks() {
    for (code, expected) in [
        ("failed", Refusal::Failed),
        ("invalid", Refusal::Invalid),
        ("not_ready", Refusal::NotReady),
        ("unsupported", Refusal::Unsupported),
        ("screen_recording", Refusal::ScreenRecording),
        ("accessibility", Refusal::Accessibility),
    ] {
        let body = json!({"ok":false,"error":code,"message":"denied","width":"invalid"});
        assert_eq!(json!(expected), code);
        for result in [
            parse::<Picture>(&serde_json::to_vec(&body).unwrap()),
            parse_value(body),
        ] {
            assert!(
                matches!(result, Err(Error::Refused { refusal, message }) if refusal == expected && message == "denied")
            );
        }
    }
    for body in [
        json!({"ok":false}),
        json!({"ok":false,"error":null,"message":null}),
    ] {
        assert!(
            matches!(parse_value::<Exec>(body), Err(Error::Refused { refusal:Refusal::Failed, message }) if message.is_empty())
        );
    }
}

#[test]
fn only_a_well_formed_positive_envelope_acknowledges_input() {
    for body in [
        json!(null),
        json!([true, null, null]),
        json!(true),
        json!("ok"),
    ] {
        let bytes = serde_json::to_vec(&body).unwrap();
        for result in [parse::<Done>(&bytes), parse_value(body)] {
            assert!(matches!(result, Err(Error::InvalidEnvelope)));
        }
    }
    for body in [
        json!({"requestError":"expired"}),
        json!({"ok":1}),
        json!({"ok":"true"}),
        json!({"ok":null}),
        json!({"ok":false,"error":"other"}),
        json!({"ok":true,"error":"other"}),
        json!({"ok":true,"message":false}),
    ] {
        let bytes = serde_json::to_vec(&body).unwrap();
        for result in [parse::<Done>(&bytes), parse_value(body)] {
            assert!(matches!(result, Err(Error::Reply(_))));
        }
    }
    for raw in [r#"{"ok":true,"ok":false}"#, r#"{"ok":true}{}"#, "{"] {
        assert!(matches!(
            parse::<Done>(raw.as_bytes()),
            Err(Error::Reply(_))
        ));
    }
    parse::<Done>(b" \n{\"ok\":true,\"extra\":42}").unwrap();
    assert!(matches!(
        parse::<FrameReply>(br#"{"ok":true,"hash":"a","hash":"b","width":1,"height":1}"#),
        Err(Error::Reply(_))
    ));
    assert!(matches!(
        parse_value::<Exec>(json!({"ok":true})),
        Err(Error::Reply(_))
    ));
}

#[test]
fn generic_readiness_preserves_native_grants_and_requires_a_ready_desktop() {
    for bits in 0_u16..256 {
        let bit = |mask: u16| bits & mask != 0;
        let mut body = json!({"ok":true,"version":1,"width":2048,"height":1280,"scale":2,
            "accessibility":bit(1),"screen_recording":bit(2),"preview":true});
        let legacy: Hello = parse(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(legacy.permissions(), (bit(1), bit(2)));
        assert_eq!(legacy.effective_capabilities(), AgentCapabilities {
            desktop_ready: true,
            exec: true,
            pointer: bit(1),
            keyboard: bit(1),
            text: bit(1),
            screenshot: bit(2)
        });
        let explicit = AgentCapabilities {
            exec: bit(4),
            desktop_ready: bit(8),
            pointer: bit(16),
            keyboard: bit(32),
            text: bit(64),
            screenshot: bit(128),
        };
        body["capabilities"] = json!(explicit);
        let hello: Hello = parse_value(body).unwrap();
        assert_eq!(hello.effective_capabilities(), explicit);
        let input = [8, 16, 32, 64].into_iter().all(bit);
        let capture = [8, 128].into_iter().all(bit);
        assert_eq!(hello.permissions(), (bit(1) || input, bit(2) || capture));
    }
    let mut linux = json!({"ok":true,"version":1,"width":800,"height":600,"scale":1,
        "capabilities":{"desktop_ready":true,"screenshot":true,"keyboard":true,"text":true,"pointer":true,"exec":false}});
    let hello: Hello = parse_value(linux.clone()).unwrap();
    assert_eq!(
        (hello.accessibility, hello.screen_recording),
        (false, false)
    );
    assert_eq!(hello.permissions(), (true, true));
    linux["capabilities"] = json!({"exec":true});
    assert!(matches!(parse_value::<Hello>(linux), Err(Error::Reply(_))));
}

#[test]
fn swift_signal_and_exit_replies_keep_independent_utf8_tails() {
    let mut result: Exec = parse_value(
        json!({"ok":true,"signal":15,"timed_out":true,"truncated":false,
        "stdout":"0🙃é","stderr":"a界bc"}),
    )
    .unwrap();
    assert_eq!(result.status, None);
    assert!(result.timed_out);
    for (out, err, stdout, stderr, cut) in [
        (7, 6, "0🙃é", "a界bc", false),
        (5, 5, "é", "界bc", true),
        (10, 10, "é", "界bc", true),
        (1, 4, "", "bc", true),
        (0, 0, "", "", true),
    ] {
        result.limit_output(out, err);
        assert_eq!(result.stdout, stdout);
        assert_eq!(result.stderr, stderr);
        assert_eq!(result.truncated, cut);
    }
    let mut exited: Exec = parse(
        br#"{"ok":true,"status":23,"timed_out":false,"truncated":true,"stdout":"x","stderr":"y"}"#,
    )
    .unwrap();
    exited.limit_output(1, 1);
    assert_eq!(exited.status, Some(23));
    assert!(exited.truncated);
    assert!(!exited.timed_out);
}

#[test]
fn frame_hash_and_stream_negotiation_allow_legacy_replies() {
    let mut body = json!({"ok":true,"width":1024,"height":768,"hash":"last"});
    assert_eq!(parse_value::<FrameReply>(body.clone()).unwrap().jpeg, None);
    assert!(!parse_value::<StreamReply>(body.clone()).unwrap().stream);
    body["jpeg"] = json!("/9j/");
    assert_eq!(
        parse_value::<FrameReply>(body.clone())
            .unwrap()
            .jpeg
            .as_deref(),
        Some("/9j/")
    );
    body["stream"] = json!(true);
    assert!(parse_value::<StreamReply>(body).unwrap().stream);
}

#[test]
fn gateway_moves_encoded_data_and_requires_both_declared_dimensions_after_decode() {
    let value = json!({"ok":true,"width":1,"height":1,"png":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"});
    let ptr = value["png"].as_str().unwrap().as_ptr();
    let picture: Picture = parse_value(value).unwrap();
    assert_eq!(picture.png.as_ptr(), ptr);
    let mut header = *b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01";
    picture.validate_png(&header).unwrap();
    for i in 0..header.len() {
        assert_eq!(png_size(&header[..i]), None);
        let mut wrong = header;
        wrong[i] ^= 2;
        assert!(matches!(picture.validate_png(&wrong), Err(Error::NotPng)));
        if i < 16 {
            assert_eq!(png_size(&wrong), None);
        }
    }
    for dimension in [0_u32, 1, 16_384, 16_385, u32::MAX] {
        for (w, h) in [(dimension, 1), (1, dimension)] {
            header[16..20].copy_from_slice(&w.to_be_bytes());
            header[20..].copy_from_slice(&h.to_be_bytes());
            assert_eq!(
                png_size(&header),
                (1..=16_384).contains(&dimension).then_some((w, h))
            );
        }
    }
}

#[test]
fn serialized_payloads_keep_null_fields_and_leave_ok_to_the_host() {
    let hello: Hello =
        parse_value(json!({"ok":true,"version":1,"width":5,"height":4,"scale":2})).unwrap();
    assert_eq!(
        json!(hello),
        json!({
            "version":1,"width":5,"height":4,"scale":2.0,
            "accessibility":false,"screen_recording":false,"capabilities":null
        })
    );
    let exec: Exec = parse_value(
        json!({"ok":true,"signal":9,"stdout":"","stderr":"x","timed_out":true,"truncated":false}),
    )
    .unwrap();
    assert_eq!(
        json!(exec),
        json!({"status":null,"stdout":"","stderr":"x","timed_out":true,"truncated":false})
    );
    let frame: FrameReply =
        parse_value(json!({"ok":true,"width":5,"height":4,"hash":"h"})).unwrap();
    assert_eq!(
        json!(frame),
        json!({"width":5,"height":4,"hash":"h","jpeg":null})
    );
    let picture: Picture =
        parse_value(json!({"ok":true,"width":5,"height":4,"png":"abc"})).unwrap();
    assert_eq!(json!(picture), json!({"width":5,"height":4,"png":"abc"}));
}

#[test]
fn moltis_wraps_observations_in_input() {
    use moonkit_machine::Request;
    for (request, op) in [
        (Request::Hello, "hello"),
        (Request::Screenshot, "screenshot"),
    ] {
        assert_eq!(json!({"input":request}), json!({"input":{"op":op}}));
    }
}
