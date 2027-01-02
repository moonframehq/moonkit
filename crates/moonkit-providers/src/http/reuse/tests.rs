use {
    super::{Arc, PoisonError, Result, ToolSchemas, Transport},
    serde_json::json,
};

#[test]
fn transport_retains_no_key_and_only_reuses_the_same_instance_and_root() -> Result<()> {
    let transport = Transport::default();
    let root = "http://127.0.0.1:9876/a";
    let first = transport.endpoint("one", root, Some("first-key"))?;
    let key = first.key.as_ref().map(Arc::downgrade);
    let schemas = Arc::downgrade(&first.schemas);
    drop(first);
    assert!(key.is_some_and(|key| key.upgrade().is_none()));
    let endpoint = transport.clone().endpoint("one", root, None)?;
    assert!(endpoint.key.is_none());
    assert!(schemas.ptr_eq(&Arc::downgrade(&endpoint.schemas)));
    let second = transport.endpoint("two", root, None)?;
    assert!(!Arc::ptr_eq(&endpoint.schemas, &second.schemas));
    let other = transport.endpoint("two", "http://127.0.0.1:9876/b", None)?;
    assert!(!Arc::ptr_eq(&second.schemas, &other.schemas));
    let separate = Transport::default().endpoint("two", root, None)?;
    assert!(!Arc::ptr_eq(&separate.schemas, &second.schemas));
    Ok(())
}

#[test]
fn schema_hits_require_the_same_format_strictness_and_active_definitions() {
    let schemas = ToolSchemas::default();
    let mut tools = vec![
        json!({"name":"a","description":"first","parameters":{"type":"object","properties":{"text":{"type":"string"}}}}),
    ];
    let last = || {
        schemas
            .last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    };
    let original = schemas.responses(&tools, true);
    let first = last();
    let mut cached = schemas.responses(&tools, true);
    assert!(first.zip(last()).is_some_and(|(a, b)| Arc::ptr_eq(&a, &b)));
    assert!(Arc::ptr_eq(&original, &cached));
    Arc::make_mut(&mut cached)[0]["description"] = json!("changed by caller");
    assert_eq!(schemas.responses(&tools, true), original);
    assert_eq!(schemas.responses(&tools, false)[0]["strict"], false);
    assert_eq!(schemas.chat(&tools, false)[0]["function"]["name"], "a");
    tools[0]["parameters"]["properties"]["text"]["type"] = json!("integer");
    assert_eq!(
        schemas.chat(&tools, false)[0]["function"]["parameters"]["properties"]["text"]["type"],
        "integer"
    );
    tools[0]["description"] = json!("second");
    assert_eq!(
        schemas.chat(&tools, false)[0]["function"]["description"],
        "second"
    );
    let mut second = tools[0].clone();
    second["name"] = json!("b");
    tools.push(second);
    assert_eq!(schemas.chat(&tools, false)[1]["function"]["name"], "b");
    tools.reverse();
    assert_eq!(schemas.chat(&tools, false)[0]["function"]["name"], "b");
    tools.truncate(1);
    assert!(matches!(&schemas.chat(&tools,false)[..],[tool] if tool["function"]["name"]=="b"));
}

#[test]
fn oversized_tool_sets_are_converted_without_retention() {
    let schemas = ToolSchemas::default();
    let definitions =
        [json!({"name":"a","description":"d".repeat(1024*1024),"parameters":{"type":"object"}})];
    assert_eq!(
        schemas.responses(&definitions, true)[0]["description"],
        definitions[0]["description"]
    );
    assert!(
        schemas
            .last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
    );
}
