use cid::Cid;
use serde::{Deserialize, Serialize};

use crate::cid_util::cid_from_blake3;
use crate::part::Part;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Agent,
}

/// A message exchanged between client and agent.
///
/// Messages form a hash-chain: the `prev` field references the CID of the
/// previous message in the chain, providing tamper-evidence and ordering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub message_id: Cid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev: Option<Cid>,
    pub role: Role,
    pub parts: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_task_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

impl Message {
    pub fn new(role: Role, parts: Vec<Part>) -> Self {
        let message_id = Self::compute_id(&role, &parts, None, None, None, None, None, None);
        Self {
            message_id,
            prev: None,
            role,
            parts,
            context_id: None,
            task_id: None,
            reference_task_ids: None,
            extensions: None,
            metadata: None,
        }
    }

    pub fn chain(mut self, prev: Cid) -> Self {
        let message_id = Self::compute_id(
            &self.role,
            &self.parts,
            Some(&prev),
            self.context_id.as_deref(),
            self.task_id.as_deref(),
            self.reference_task_ids.as_deref(),
            self.extensions.as_deref(),
            self.metadata.as_ref(),
        );
        self.message_id = message_id;
        self.prev = Some(prev);
        self
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_id(
        role: &Role,
        parts: &[Part],
        prev: Option<&Cid>,
        context_id: Option<&str>,
        task_id: Option<&str>,
        reference_task_ids: Option<&[String]>,
        extensions: Option<&[String]>,
        metadata: Option<&serde_json::Value>,
    ) -> Cid {
        let json = serde_json::to_vec(&(
            role,
            parts,
            prev,
            context_id,
            task_id,
            reference_task_ids,
            extensions,
            metadata,
        ))
        .expect("serializable type");
        cid_from_blake3(&json)
    }
}
