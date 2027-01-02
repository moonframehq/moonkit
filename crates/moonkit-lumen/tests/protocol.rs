use moonkit_lumen::protocol::*;

#[test]
fn routing_is_opt_in_and_legacy_tuning_stays_compatible() -> Result<(), serde_json::Error> {
    let old: Snapshot =
        serde_json::from_str(r#"{"profile":"simple","revision":1,"catalog":[],"providers":[]}"#)?;
    assert!(!old.supports_routing);
    assert!(!old.supports_local);
    assert!(old.imports.is_empty());
    assert!(old.auxiliary.is_none());
    assert!(old.local.is_none());
    let mut tuning: Tuning = serde_json::from_str(r#"{"wire_api":"responses"}"#)?;
    assert_eq!(tuning.stream_transport, None);
    assert!(tuning.fallbacks.is_empty());
    let old_wire = serde_json::to_value(&tuning)?;
    assert!(old_wire.get("stream_transport").is_none());
    assert!(old_wire.get("fallbacks").is_none());

    tuning.stream_transport = Some(ProviderStreamTransport::Auto);
    tuning.fallbacks = vec!["second".into(), "first".into()];
    let wire = serde_json::to_value(&tuning)?;
    assert_eq!(wire["stream_transport"], "auto");
    assert_eq!(wire["fallbacks"], serde_json::json!(["second", "first"]));
    assert_eq!(serde_json::from_value::<Tuning>(wire)?, tuning);
    Ok(())
}

#[test]
fn local_controls_reject_paths_and_implicit_downloads() -> Result<(), serde_json::Error> {
    let raw = r#"{"version":1,"profile":"simple","op":"local","revision":2,"action":{"kind":"download","backend":"GGUF","id":"lab/model","filename":"model.gguf","consent":true}}"#;
    let request: Request = serde_json::from_str(raw)?;
    assert_eq!(serde_json::to_value(&request)?["action"]["id"], "lab/model");
    assert!(request.op.helper_timeout() > Operation::Snapshot.helper_timeout());
    assert!(serde_json::from_str::<Request>(&raw.replace("filename", "path")).is_err());
    assert!(serde_json::from_str::<Request>(&raw.replace(",\"consent\":true", "")).is_err());
    Ok(())
}

#[test]
fn import_requires_an_explicit_source_audience_and_consent() -> Result<(), serde_json::Error> {
    let json = r#"{"version":1,"profile":"simple","op":"import","revision":1,"source":"env:OPENAI_API_KEY","kind":"openai","audience":"https://api.openai.com/v1","alias":"Work","consent":true}"#;
    let request: Request = serde_json::from_str(json)?;
    assert!(matches!(request.op, Operation::Import {
        consent: true,
        ..
    }));
    for key in ["source", "audience", "consent"] {
        let mut value: serde_json::Value = serde_json::from_str(json)?;
        if let Some(object) = value.as_object_mut() {
            object.remove(key);
        }
        assert!(serde_json::from_value::<Request>(value).is_err());
    }
    assert!(serde_json::from_str::<Request>(&json.replace("\"alias\"", "\"path\"")).is_err());
    let clear = Request::new("simple", Operation::Auxiliary {
        revision: 1,
        role: AuxiliaryRole::Titles,
        choice: None,
        consent: false,
    });
    let wire = serde_json::to_value(clear)?;
    assert_eq!(wire["op"], "auxiliary");
    assert!(wire["choice"].is_null());
    Ok(())
}

#[test]
fn private_request_and_safe_result() -> Result<(), serde_json::Error> {
    let json = r#"{"version":1,"profile":"simple","op":"test","revision":42,"draft":{"alias":"Local","key":"fixture"}}"#;
    let request: Request = serde_json::from_str(json)?;
    assert!(matches!(request.op, Operation::Test { revision: 42, .. }));
    assert!(serde_json::from_str::<Request>(&json.replace("revision", "unknown")).is_err());
    let result = Response {
        version: VERSION,
        event: Event::Result {
            snapshot: Snapshot::default(),
        },
    };
    let value = serde_json::to_value(result)?;
    assert_eq!(value["event"], "result");
    assert_eq!(value["version"], VERSION);
    assert!(!value.to_string().contains("key"));
    Ok(())
}

#[test]
fn closed_choices_keep_wire_names_and_reject_unknown_values() -> Result<(), serde_json::Error> {
    let raw = serde_json::json!({
        "id":"model", "choice":"choice", "status":"limited", "enabled":true,
        "reasoning":"high", "tuning":{"tool_mode":"off", "cache_retention":"short",
        "wire_api":"responses", "stream_transport":"websocket"}
    });
    let model: Model = serde_json::from_value(raw.clone())?;
    assert_eq!(model.status, ModelStatus::Limited);
    let encoded = serde_json::to_value(&model)?;
    for field in [
        "status",
        "reasoning",
        "tuning/tool_mode",
        "tuning/cache_retention",
        "tuning/wire_api",
        "tuning/stream_transport",
    ] {
        let key = format!("/{field}");
        assert_eq!(encoded.pointer(&key), raw.pointer(&key));
        let mut invalid = raw.clone();
        *invalid.pointer_mut(&key).expect("fixture field") = "invalid".into();
        assert!(serde_json::from_value::<Model>(invalid).is_err());
    }
    assert!(serde_json::from_str::<AuxiliaryRole>(r#""unknown""#).is_err());
    Ok(())
}
