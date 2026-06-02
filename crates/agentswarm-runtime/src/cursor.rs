//! Shared cursor and message-handle state for harness bindings.
//!
//! Harnesses expose different handle names (`turnId`, `messageId`, provider
//! cursors), but registry and store backends need one stable shape for resume
//! and catchup state.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessCursorState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_user_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_assistant_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub observation: serde_json::Value,
}

impl HarnessCursorState {
    pub fn from_options(options: &serde_json::Value) -> Self {
        let cursor = options.get("cursor").unwrap_or(options);
        Self {
            last_turn_id: cursor
                .get("lastTurnId")
                .or_else(|| options.get("lastTurnId"))
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned),
            last_user_message_id: cursor
                .get("lastUserMessageId")
                .or_else(|| options.get("lastUserMessageId"))
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned),
            last_assistant_message_id: cursor
                .get("lastAssistantMessageId")
                .or_else(|| options.get("lastAssistantMessageId"))
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned),
            observation: cursor
                .get("observation")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        }
    }

    pub fn to_options_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    pub fn with_last_turn_id(mut self, turn_id: impl Into<String>) -> Self {
        self.last_turn_id = Some(turn_id.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_state_reads_nested_and_legacy_options() {
        let nested = HarnessCursorState::from_options(&serde_json::json!({
            "cursor": {
                "lastTurnId": "turn_nested",
                "lastUserMessageId": "msg_user",
                "lastAssistantMessageId": "msg_assistant",
                "observation": { "lastObservedTurnId": "turn_nested" }
            }
        }));
        assert_eq!(nested.last_turn_id.as_deref(), Some("turn_nested"));
        assert_eq!(nested.last_user_message_id.as_deref(), Some("msg_user"));
        assert_eq!(
            nested.last_assistant_message_id.as_deref(),
            Some("msg_assistant")
        );
        assert_eq!(nested.observation["lastObservedTurnId"], "turn_nested");

        let legacy = HarnessCursorState::from_options(&serde_json::json!({
            "lastTurnId": "turn_legacy"
        }));
        assert_eq!(legacy.last_turn_id.as_deref(), Some("turn_legacy"));
    }

    #[test]
    fn cursor_state_serializes_stable_options_shape() {
        let value = HarnessCursorState::default()
            .with_last_turn_id("turn_new")
            .to_options_value();
        assert_eq!(value["lastTurnId"], "turn_new");
        assert!(value.get("lastUserMessageId").is_none());
    }
}
