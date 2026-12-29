use {
    moonkit_machine::{
        Done, Error, MAX_MACHINE_SCROLL_DELTA, MAX_MACHINE_TYPE_CHARS, MAX_REPLY, MachineButton,
        MachineModifier, PORT, Request, exchange, exchange_with_auth, parse, read_reply,
    },
    serde_json::{Value, json},
    std::{
        io::{Cursor, ErrorKind},
        time::Duration,
    },
};

#[test]
fn v1_operations_keep_their_fields_and_watcher_policy() {
    assert_eq!(PORT, 7470);
    assert_eq!(MAX_MACHINE_SCROLL_DELTA, 100);
    assert_eq!(MachineButton::default(), MachineButton::Left);
    for line in include_str!("requests.jsonl").lines() {
        let request: Request = serde_json::from_str(line).unwrap();
        let wire: Value = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
        assert_eq!(
            request.is_read_only(),
            matches!(wire["op"].as_str(), Some("hello" | "screenshot" | "frame"))
        );
        let millis = if wire["op"] == "type" {
            33_024
        } else {
            33_000
        };
        assert_eq!(request.posting_time(), Duration::from_millis(millis));

        for auth in [None, Some(""), Some("秘密\"")] {
            let mut expected = wire.clone();
            if let Some(token) = auth {
                expected["auth"] = json!(token);
            }
            let len = serde_json::to_vec(&expected).unwrap().len();
            let mut buffer = vec![0; 4 + len];
            buffer.extend_from_slice(b"\0\0\0\x0b{\"ok\":true}next");
            let mut stream = Cursor::new(buffer);
            let reply = match auth {
                None => exchange(&mut stream, &request),
                Some(_) => exchange_with_auth(&mut stream, &request, auth),
            }
            .unwrap();
            parse::<Done>(&reply).unwrap();
            assert_eq!(stream.position(), (4 + len + 15) as u64);
            let sent = stream.into_inner();
            assert_eq!(sent[..4], (len as u32).to_be_bytes());
            assert_eq!(
                serde_json::from_slice::<Value>(&sent[4..4 + len]).unwrap(),
                expected
            );
        }
    }
}

#[test]
fn request_limit_counts_encoded_auth_and_rejects_before_writing() {
    const LIMIT: usize = 1 << 20;
    for auth in [None, Some("秘密\"")] {
        let mut body = json!({"op":"exec","argv":["echo",""],"timeout_ms":1000});
        if let Some(token) = auth {
            body["auth"] = json!(token);
        }
        let padding = LIMIT - serde_json::to_vec(&body).unwrap().len();
        let request = |len| Request::Exec {
            argv: vec!["echo".into(), "x".repeat(len)],
            cwd: None,
            timeout_ms: 1000,
        };
        let mut stream = Cursor::new(Vec::new());
        let result = exchange_with_auth(&mut stream, &request(padding + 1), auth);
        assert!(matches!(result, Err(Error::TooLarge(size)) if size == LIMIT + 1));
        assert!(stream.get_ref().is_empty());

        stream.get_mut().resize(4 + LIMIT, 0);
        stream
            .get_mut()
            .extend_from_slice(b"\0\0\0\x0b{\"ok\":true}");
        let reply = exchange_with_auth(&mut stream, &request(padding), auth).unwrap();
        assert_eq!(reply, br#"{"ok":true}"#);
        assert_eq!(stream.get_ref()[..4], (LIMIT as u32).to_be_bytes());
    }
}

#[test]
fn aliases_are_only_for_key_combinations() {
    use MachineModifier::{Cmd, Control, Fn, Option as Opt, Shift};
    for (name, modifier) in [
        ("command", Cmd),
        ("cmd", Cmd),
        ("control", Control),
        ("ctrl", Control),
        ("fn", Fn),
        ("alt", Opt),
        ("opt", Opt),
        ("option", Opt),
        ("shift", Shift),
    ] {
        assert_eq!(MachineModifier::parse(name), Some(modifier));
        assert_eq!(
            serde_json::from_value::<MachineModifier>(json!(name)).is_ok(),
            json!(modifier) == name
        );
    }
    for other in ["CMD", "Meta", "", " ctrl"] {
        assert_eq!(MachineModifier::parse(other), None);
    }
    assert_eq!(MAX_MACHINE_TYPE_CHARS, 4096);
    assert_eq!(
        Request::Type {
            text: "界".repeat(MAX_MACHINE_TYPE_CHARS)
        }
        .posting_time(),
        Duration::from_millis(65_768)
    );
}

#[test]
fn partial_frames_are_io_errors_and_oversize_leaves_the_body_unread() {
    assert_eq!(MAX_REPLY, 67_108_864);
    for partial in [&b"\0\0\0"[..], b"\0\0\0\x03xy"] {
        assert!(
            matches!(read_reply(partial), Err(Error::Io(e)) if e.kind() == ErrorKind::UnexpectedEof)
        );
    }
    let mut stream = &b"\x04\0\0\x01abc"[..];
    assert!(matches!(
        read_reply(&mut stream),
        Err(Error::TooLarge(67_108_865))
    ));
    assert_eq!(stream, b"abc");
    assert!(read_reply(&[0; 4][..]).unwrap().is_empty());
    assert!(
        matches!(read_reply(&b"\x04\0\0\0"[..]), Err(Error::Io(e)) if e.kind() == ErrorKind::UnexpectedEof)
    );
}
