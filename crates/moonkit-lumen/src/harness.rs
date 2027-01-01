//! Outbound ACP notifications.
pub(crate) mod out;
pub(crate) mod steer;
pub(crate) struct Out {
    pub(crate) method: String,
    pub(crate) params: serde_json::Value,
}
