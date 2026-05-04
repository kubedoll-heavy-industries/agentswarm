use serde::{Deserialize, Serialize};

/// A2A protocol methods.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum A2AMethod {
    #[serde(rename = "message/send")]
    SendMessage,
    #[serde(rename = "message/stream")]
    SendStreamingMessage,
    #[serde(rename = "tasks/get")]
    GetTask,
    #[serde(rename = "tasks/list")]
    ListTasks,
    #[serde(rename = "tasks/cancel")]
    CancelTask,
    #[serde(rename = "tasks/subscribe")]
    SubscribeToTask,
    #[serde(rename = "tasks/pushNotificationConfig/set")]
    CreateTaskPushNotificationConfig,
    #[serde(rename = "tasks/pushNotificationConfig/get")]
    GetTaskPushNotificationConfig,
    #[serde(rename = "tasks/pushNotificationConfig/list")]
    ListTaskPushNotificationConfigs,
    #[serde(rename = "tasks/pushNotificationConfig/delete")]
    DeleteTaskPushNotificationConfig,
    #[serde(rename = "agent/card")]
    GetExtendedAgentCard,
}
