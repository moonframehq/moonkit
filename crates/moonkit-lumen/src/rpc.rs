use {
    crate::{Error, Result},
    acp::v1 as wire,
    serde::Serialize,
    serde_json::{Value, json},
};
#[derive(Debug)]
pub(crate) enum Inbound {
    Request {
        id: wire::RequestId,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: wire::RequestId,
        result: std::result::Result<Value, wire::Error>,
    },
}

/// Classifies one line; `None` for anything that is not a JSON-RPC message.
pub(crate) fn classify(line: &[u8]) -> Option<Inbound> {
    classify_value(serde_json::from_slice(line).ok()?)
}

fn classify_value(message: Value) -> Option<Inbound> {
    let Value::Object(mut message) = message else {
        return None;
    };
    let id = message
        .remove("id")
        .and_then(|id| serde_json::from_value::<wire::RequestId>(id).ok());
    let params = message.remove("params").unwrap_or(Value::Null);
    if let Some(Value::String(method)) = message.remove("method") {
        return Some(match id {
            Some(id) => Inbound::Request { id, method, params },
            None => Inbound::Notification { method, params },
        });
    }
    let id = id?;
    if let Some(error) = message.remove("error") {
        let error = serde_json::from_value(error).unwrap_or_else(|_| wire::Error::internal_error());
        return Some(Inbound::Response {
            id,
            result: Err(error),
        });
    }
    Some(Inbound::Response {
        id,
        result: Ok(message.remove("result").unwrap_or(Value::Null)),
    })
}

fn line(message: &Value) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(message).map_err(Error::Encode)?;
    line.push(b'\n');
    Ok(line)
}

pub(crate) fn request_line(id: i64, method: &str, params: &impl Serialize) -> Result<Vec<u8>> {
    let params = serde_json::to_value(params).map_err(Error::Encode)?;
    line(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
}

pub(crate) fn notify_line(method: &str, params: &impl Serialize) -> Result<Vec<u8>> {
    let params = serde_json::to_value(params).map_err(Error::Encode)?;
    line(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
}

pub(crate) fn response_line(
    id: &wire::RequestId,
    result: std::result::Result<Value, wire::Error>,
) -> Result<Vec<u8>> {
    let message = match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    };
    line(&message)
}
