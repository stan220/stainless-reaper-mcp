use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub const PROTOCOL_VERSION: u16 = 4;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BridgeRequest {
    pub version: u16,
    pub id: Uuid,
    pub command: String,
    pub args: Value,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_project_file: Option<String>,
}

impl BridgeRequest {
    pub fn new(command: impl Into<String>, args: Value) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            id: Uuid::new_v4(),
            command: command.into(),
            args,
            dry_run: false,
            undo_label: None,
            expected_project_file: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BridgeErrorBody {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BridgeResponse {
    pub version: u16,
    pub id: Uuid,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<BridgeErrorBody>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_uses_protocol_v4_and_unique_ids() {
        let first = BridgeRequest::new("bridge.ping", json!({}));
        let second = BridgeRequest::new("bridge.ping", json!({}));
        assert_eq!(first.version, 4);
        assert_ne!(first.id, second.id);
        assert!(!first.dry_run);
    }

    #[test]
    fn response_round_trip_preserves_error_details() {
        let response = BridgeResponse {
            version: PROTOCOL_VERSION,
            id: Uuid::new_v4(),
            ok: false,
            engine: Some("lua".into()),
            data: None,
            error: Some(BridgeErrorBody {
                code: "BRIDGE_NOT_RESPONDING".into(),
                message: "No heartbeat".into(),
                retryable: true,
                details: Some(json!({"age_ms": 9000})),
            }),
        };
        let raw = serde_json::to_string(&response).unwrap();
        let decoded: BridgeResponse = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded, response);
    }
}
