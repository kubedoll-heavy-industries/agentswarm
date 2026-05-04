use cid::Cid;
use serde::{Deserialize, Serialize};

use crate::cid_util::cid_from_blake3;
use crate::part::Part;

/// Task output composed of Parts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub artifact_id: Cid,
    pub parts: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

impl Artifact {
    pub fn new(parts: Vec<Part>) -> Self {
        let artifact_id = Self::compute_id(&parts, None, None, None, None);
        Self {
            artifact_id,
            parts,
            name: None,
            description: None,
            extensions: None,
            metadata: None,
        }
    }

    pub fn with_name(mut self, name: String) -> Self {
        self.artifact_id = Self::compute_id(
            &self.parts,
            Some(&name),
            self.description.as_deref(),
            self.extensions.as_deref(),
            self.metadata.as_ref(),
        );
        self.name = Some(name);
        self
    }

    pub fn with_description(mut self, description: String) -> Self {
        self.artifact_id = Self::compute_id(
            &self.parts,
            self.name.as_deref(),
            Some(&description),
            self.extensions.as_deref(),
            self.metadata.as_ref(),
        );
        self.description = Some(description);
        self
    }

    fn compute_id(
        parts: &[Part],
        name: Option<&str>,
        description: Option<&str>,
        extensions: Option<&[String]>,
        metadata: Option<&serde_json::Value>,
    ) -> Cid {
        let json = serde_json::to_vec(&(parts, name, description, extensions, metadata))
            .expect("serializable type");
        cid_from_blake3(&json)
    }
}
