use {
    moonkit_daytona::{Error, Image, Method, Missing, Named, Readiness, Request, SandboxId, list},
    serde_json::{Value, json},
};

fn json_body<T: Send + Sync + 'static>(request: Request<T>) -> serde_json::Result<Value> {
    assert_eq!(request.method(), Method::Post);
    assert_eq!(request.path(), "/sandbox");
    serde_json::from_slice(request.body().unwrap_or_default())
}

#[test]
fn named_devices_always_send_ownership_and_only_configured_options() {
    for snapshot in [None, Some(""), Some("user/snap")] {
        for target in [None, Some(""), Some("us")] {
            let name = "builder \"α\"\n";
            let mut expected = json!({"name": name, "labels":{"herdr.dev/device":"true"}});
            if let Some(s) = snapshot {
                expected["snapshot"] = json!(s);
            }
            if let Some(t) = target {
                expected["target"] = json!(t);
            }
            let request = Named {
                name,
                snapshot,
                target,
            }
            .request()
            .unwrap();
            assert_eq!(json_body(request).unwrap(), expected);
        }
    }
}

#[test]
fn image_creation_omits_labels_without_a_language() {
    for image in [None, Some(""), Some("repo/x:tag")] {
        for target in [None, Some(""), Some("eu")] {
            for language in [None, Some(""), Some("rust")] {
                let mut expected = json!({});
                if let Some(i) = image {
                    expected["image"] = json!(i);
                }
                if let Some(t) = target {
                    expected["target"] = json!(t);
                }
                if let Some(lang) = language {
                    expected["labels"] = json!({"code-toolbox-language":lang});
                }
                let request = Image {
                    image,
                    target,
                    language,
                }
                .request()
                .unwrap();
                assert_eq!(json_body(request).unwrap(), expected);
            }
        }
    }
}

#[test]
fn raw_and_escaped_path_delimiters_never_reach_routes() {
    for bad in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "a?b",
        "#",
        "a%2fb",
        "%2E%2e",
        "x y",
        "é",
        "a\0",
        "a\n",
        &"x".repeat(129),
    ] {
        assert!(
            matches!(SandboxId::new(bad), Err(Error::InvalidId)),
            "{bad:?}"
        );
    }
    for valid in ["a", "X_4-9", &"z".repeat(128)] {
        let id = SandboxId::new(valid).unwrap();
        assert_eq!(id.as_str(), valid);
        assert_eq!(id.get().path(), format!("/sandbox/{valid}"));
        assert_eq!(id.start().path(), format!("/sandbox/{valid}/start"));
        assert_eq!(id.delete(Missing::Status404).path(), id.get().path());
    }
    let receipt = Image::default()
        .request()
        .unwrap()
        .decode(201, br#"{"id":"..\/x"}"#)
        .unwrap();
    assert!(matches!(SandboxId::new(&receipt.id), Err(Error::InvalidId)));
}

#[test]
fn only_create_sends_json_and_only_read_treats_404_as_deleted() {
    let id = SandboxId::new("a").unwrap();
    let read = id.get();
    assert_eq!(read.method(), Method::Get);
    assert!(read.body().is_none());
    assert!(matches!(read.decode(404, b""), Err(Error::Deleted)));
    let start = id.start();
    assert_eq!(start.method(), Method::Post);
    assert!(start.body().is_none());
    start.decode(202, b"not json").unwrap();
    assert!(matches!(
        start.decode(404, b""),
        Err(Error::Status { code: 404, .. })
    ));
    assert!(matches!(
        list().decode(404, b""),
        Err(Error::Status { code: 404, .. })
    ));
    assert!(matches!(
        Image::default().request().unwrap().decode(404, b""),
        Err(Error::Status { code: 404, .. })
    ));
}

#[test]
fn delete_rules_disagree_on_empty_404_and_non_404_with_literal_text() {
    let id = SandboxId::new("s").unwrap();
    let device = id.delete(Missing::Status404);
    let toolbox = id.delete(Missing::BodyNotFound);
    assert_eq!(device.method(), Method::Delete);
    assert!(device.body().is_none());
    for (status, text, by_status, by_body) in [
        (204, "", true, true),
        (299, "bad json", true, true),
        (404, "", true, false),
        (404, "Not Found", true, false),
        (404, r#"{"message":"not found"}"#, true, true),
        (500, "sandbox not found", false, true),
        (403, "not found", false, true),
        (500, "not\nfound", false, false),
        (404, r#"{"message":"not\u0020found"}"#, true, false),
        (300, "", false, false),
    ] {
        assert_eq!(
            device.decode(status, text.as_bytes()).is_ok(),
            by_status,
            "{status} {text}"
        );
        assert_eq!(
            toolbox.decode(status, text.as_bytes()).is_ok(),
            by_body,
            "{status} {text}"
        );
    }
}

#[test]
fn named_replies_require_name_and_id_but_default_missing_state() {
    let create = Named {
        name: "n",
        snapshot: None,
        target: None,
    }
    .request()
    .unwrap();
    let get = SandboxId::new("s").unwrap().get();
    for request in [create, get] {
        let sandbox = request
            .decode(200, br#"{"id":"s","name":"n","extra":4}"#)
            .unwrap();
        assert_eq!((sandbox.id.as_str(), sandbox.name.as_str()), ("s", "n"));
        assert_eq!(sandbox.readiness(), Readiness::Pending(String::new()));
        assert_eq!(sandbox.error_reason, None);
        for bad in [
            "",
            "{",
            "null",
            "{}",
            r#"{"id":"s"}"#,
            r#"{"name":"n"}"#,
            r#"{"name":1,"id":"s"}"#,
            r#"{"name":"n","id":"s","state":null}"#,
            r#"{"name":"n","id":"s","errorReason":false}"#,
        ] {
            assert!(
                matches!(request.decode(200, bad.as_bytes()), Err(Error::Json(_))),
                "{bad}"
            );
        }
    }
}

#[test]
fn positional_sandbox_replies_may_omit_the_error_reason() {
    let read = SandboxId::new("s").unwrap().get();
    let sandbox = read.decode(200, br#"["s","builder","started"]"#).unwrap();
    assert_eq!(sandbox.readiness(), Readiness::Ready);
    assert_eq!(sandbox.error_reason, None);
}

#[test]
fn listing_accepts_both_shapes_and_rejects_a_single_bad_item() {
    let request = list();
    assert_eq!(request.method(), Method::Get);
    assert_eq!(request.path(), "/sandbox?limit=100");
    assert!(request.body().is_none());
    let items = json!([{"id":"b","name":"B"},{"id":"a","name":"A","state":"started"}]);
    for data in [items.clone(), json!({"items":items,"total":200})] {
        let got = request.decode(200, data.to_string().as_bytes()).unwrap();
        assert_eq!(got.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [
            "b", "a"
        ]);
        assert_eq!(got[1].readiness(), Readiness::Ready);
    }
    for empty in ["[]", r#"{"items":[]}"#] {
        assert!(request.decode(200, empty.as_bytes()).unwrap().is_empty());
    }
    for bad in [
        "{}",
        r#"{"items":null}"#,
        r#"{"items":[{"id":"s","name":"ok"},{}]}"#,
        "[false]",
    ] {
        assert!(request.decode(200, bad.as_bytes()).is_err());
    }
}

#[test]
fn readiness_preserves_failure_reasons_and_unknown_states() {
    let read = SandboxId::new("s").unwrap().get();
    for (state, reason, expected) in [
        ("started", None, Readiness::Ready),
        ("stopped", None, Readiness::Stopped),
        ("paused", None, Readiness::Stopped),
        ("archived", None, Readiness::Stopped),
        ("destroying", None, Readiness::Deleted),
        ("destroyed", None, Readiness::Deleted),
        (
            "build_failed",
            Some(""),
            Readiness::Failed("build_failed".into()),
        ),
        ("error", None, Readiness::Failed("error".into())),
        ("error", Some("quota"), Readiness::Failed("quota".into())),
        ("build_failed", Some(" "), Readiness::Failed(" ".into())),
        (
            "next_new_state",
            None,
            Readiness::Pending("next new state".into()),
        ),
        ("STARTED", None, Readiness::Pending("STARTED".into())),
    ] {
        let body = json!({"id":"s","name":"n","state":state,"errorReason":reason});
        let sandbox = read.decode(200, body.to_string().as_bytes()).unwrap();
        assert_eq!(sandbox.state, state);
        assert_eq!(sandbox.readiness(), expected);
    }
}

#[test]
fn image_reply_only_needs_a_string_id_and_never_assumes_a_proxy_is_trusted() {
    let request = Image::default().request().unwrap();
    let minimal = request.decode(201, br#"{"id":"s"}"#).unwrap();
    assert_eq!(minimal.id, "s");
    assert_eq!(minimal.workspace_dir, "/home/daytona");
    assert_eq!(minimal.toolbox_proxy_url, None);
    for (info, expected) in [
        (json!({"projectDir":"/p","homeDir":"/h"}), "/p"),
        (json!({"projectDir":"","homeDir":"/h"}), ""),
        (json!({"projectDir":[],"homeDir":"/h"}), "/h"),
        (json!({"homeDir":123}), "/home/daytona"),
        (json!(false), "/home/daytona"),
        (Value::Null, "/home/daytona"),
    ] {
        let body = json!({"id":"s","info":info,"toolboxProxyUrl":"untrusted","state":"error"});
        let receipt = request.decode(201, body.to_string().as_bytes()).unwrap();
        assert_eq!(receipt.workspace_dir, expected);
        assert_eq!(receipt.toolbox_proxy_url.as_deref(), Some("untrusted"));
    }
    assert_eq!(
        request
            .decode(200, br#"{"id":"s","toolboxProxyUrl":42}"#)
            .unwrap(),
        minimal
    );
    for bad in ["null", "[]", "{}", r#"{"id":42}"#, r#"{"id":null}"#] {
        assert!(matches!(
            request.decode(200, bad.as_bytes()),
            Err(Error::MissingId)
        ));
    }
    assert!(matches!(request.decode(201, b"{"), Err(Error::Json(_))));
}

#[test]
fn failure_status_wins_over_json_and_only_a_short_message_survives() {
    let request = list();
    assert!(matches!(
        request.decode(401, b"invalid"),
        Err(Error::Authentication)
    ));
    assert!(matches!(request.decode(403, b"[]"), Err(Error::Forbidden)));
    for (body, expected) in [
        ("<html>".into(), None),
        (r#"{"message":123}"#.into(), None),
        (r#"{"message":" \n"}"#.into(), None),
        (
            r#"{"message":"one\u2028two\u2029three"}"#.into(),
            Some("one two three".into()),
        ),
        (
            r#"{"message":[" a\nb",3,null,"c\t! "]}"#.into(),
            Some("a b; c !".into()),
        ),
        (
            json!({"message":"é".repeat(350)}).to_string(),
            Some("é".repeat(300)),
        ),
    ] {
        assert!(
            matches!(request.decode(422,body.as_bytes()),Err(Error::Status{ code:422,message }) if message == expected)
        );
    }
}
