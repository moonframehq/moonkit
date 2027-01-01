use {crate::ToolCall, serde_json::Value};

fn is_null_sentinel(value: &Value) -> bool {
    value.as_str().is_some_and(|raw| {
        let normalized = raw.trim().to_ascii_lowercase();
        matches!(normalized.as_str(), "none" | "null")
    })
}

fn declares(schema: &Value, expected: &str) -> bool {
    match schema.get("type") {
        Some(Value::String(kind)) => kind == expected,
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind.as_str() == Some(expected)),
        _ => false,
    }
}

fn schema_type_is_only_null(schema: &Value) -> bool {
    match schema.get("type") {
        Some(Value::String(kind)) => kind == "null",
        Some(Value::Array(kinds)) => {
            !kinds.is_empty() && kinds.iter().all(|kind| kind.as_str() == Some("null"))
        },
        _ => false,
    }
}

fn schema_enum_includes(schema: &Value, expected: &Value) -> bool {
    schema
        .get("enum")
        .and_then(Value::as_array)
        .is_some_and(|values| values.iter().any(|value| value == expected))
}

fn schema_allows_null(
    schema: &Value,
    parent_required: Option<&[Value]>,
    property_name: Option<&str>,
) -> bool {
    if declares(schema, "null") || schema_enum_includes(schema, &Value::Null) {
        return true;
    }

    let is_optional = property_name.is_some_and(|name| {
        !parent_required.is_some_and(|required| {
            required
                .iter()
                .any(|entry| entry.as_str().is_some_and(|entry| entry == name))
        })
    });

    // Strict-mode providers make originally-optional enum fields nullable.
    // Some compatible backends return host-language sentinels like "None"
    // instead of JSON null.
    is_optional && schema.get("enum").and_then(Value::as_array).is_some()
}

fn normalize_argument_value(
    value: &mut Value,
    schema: &Value,
    parent_required: Option<&[Value]>,
    property_name: Option<&str>,
) {
    // A string that the schema permits is already valid, even when it
    // happens to look like JSON or a provider's null sentinel.
    if value.is_string()
        && (schema_enum_includes(schema, value)
            || (declares(schema, "string") && schema.get("enum").is_none()))
    {
        return;
    }
    if value.as_str() == Some("") && schema_type_is_only_null(schema) {
        *value = Value::Null;
        return;
    }

    if is_null_sentinel(value) && schema_allows_null(schema, parent_required, property_name) {
        *value = Value::Null;
        return;
    }

    if declares(schema, "array")
        && let Some(raw) = value.as_str()
        && raw.trim_start().starts_with('[')
        && let Ok(parsed @ Value::Array(_)) = serde_json::from_str(raw)
    {
        *value = parsed;
    }

    match value {
        Value::Object(args) => {
            let required = schema
                .get("required")
                .and_then(Value::as_array)
                .map(Vec::as_slice);
            let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
                return;
            };

            for (name, nested_value) in args {
                if let Some(nested_schema) = properties.get(name) {
                    normalize_argument_value(nested_value, nested_schema, required, Some(name));
                }
            }
        },
        Value::Array(values) => {
            if let Some(items) = schema.get("items") {
                for nested_value in values {
                    normalize_argument_value(nested_value, items, None, None);
                }
            }
        },
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {},
    }
}

/// Normalize stringified arrays and null sentinels in assembled tool calls.
///
/// Some OpenAI-compatible providers translate JSON Schema nullability through a
/// host-language sentinel and return strings like `"None"` for nullable enum
/// fields. The schema still tells us those fields were intended to be JSON null,
/// so repair them before tool execution. Metadata and raw stream events stay intact.
pub fn normalize_tool_call_arguments_from_schemas(tool_calls: &mut [ToolCall], tools: &[Value]) {
    for tool_call in tool_calls {
        let Some(tool) = tools.iter().find(|tool| {
            tool.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name == tool_call.name)
        }) else {
            continue;
        };
        let Some(parameters) = tool.get("parameters") else {
            continue;
        };
        normalize_argument_value(&mut tool_call.arguments, parameters, None, None);
    }
}
