use std::time::Duration;

use {
    serde::{Deserialize, Serialize},
    serde_json::Value,
};

/// The inner node result. The app supplies the transport envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum SystemExecReply {
    /// A completed process, including nonzero exits. Moltis uses -1 when
    /// the OS supplies no exit code.
    Completed {
        /// Captured standard output.
        stdout: String,
        /// Captured standard error.
        stderr: String,
        /// Process exit code.
        #[serde(rename = "exitCode")]
        exit_code: i32,
    },
    /// A refusal, timeout or execution error reported by the worker.
    Error {
        /// Node message without any gateway prefix.
        error: String,
    },
}

impl SystemExecReply {
    /// Report the enforced [effective timeout](crate::SystemExecRequest::effective_timeout).
    #[must_use]
    pub fn timed_out(timeout: Duration) -> Self {
        Self::Error {
            error: format!("command timed out after {}ms", timeout.as_millis()),
        }
    }

    /// Match the Moltis gateway's legacy reader for an already received result.
    /// It prefers string stdout over an error and prints unrecognized JSON
    /// as stdout. The gateway adds its own `node exec error: ` prefix
    /// when reporting an error. Use ordinary deserialization for strict v1 peers.
    #[must_use]
    pub fn from_gateway_result(value: &Value) -> Self {
        if let Some(stdout) = value.get("stdout").and_then(Value::as_str) {
            return Self::Completed {
                stdout: stdout.to_owned(),
                stderr: value
                    .get("stderr")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                // The gateway narrows signed JSON integers to the low 32 bits.
                exit_code: value
                    .get("exitCode")
                    .and_then(Value::as_i64)
                    .unwrap_or_default() as i32,
            };
        }
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return Self::Error {
                error: error.to_owned(),
            };
        }
        Self::Completed {
            stdout: value.to_string(),
            stderr: String::new(),
            exit_code: 0,
        }
    }
}

impl From<crate::Error> for SystemExecReply {
    fn from(error: crate::Error) -> Self {
        Self::Error {
            error: error.to_string(),
        }
    }
}
