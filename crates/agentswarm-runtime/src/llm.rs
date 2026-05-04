//! LLM-backed agent implementation using rig-core.

use std::sync::Arc;

use rig::completion::CompletionModel;
use tracing::debug;

use agentswarm_proto::agent_card::AgentCard;
use agentswarm_proto::artifact::Artifact;
use agentswarm_proto::message::{Message, Role};
use agentswarm_proto::part::Part;
use agentswarm_proto::task::Task;

use crate::agent::Agent;
use crate::error::RuntimeError;
use crate::tools::ToolRegistry;

/// An agent backed by a rig-core LLM model.
///
/// Bridges the A2A protocol types to rig's completion API,
/// wiring in the tool registry for function calling.
pub struct LlmAgent<M: CompletionModel> {
    card: AgentCard,
    rig_agent: rig::agent::Agent<M>,
    tools: Arc<ToolRegistry>,
}

impl<M: CompletionModel> LlmAgent<M> {
    /// Create a new LLM agent with the given model, card, and tools.
    pub fn new(model: M, card: AgentCard, preamble: &str, tools: Arc<ToolRegistry>) -> Self {
        let rig_agent = rig::agent::AgentBuilder::new(model)
            .preamble(preamble)
            .build();

        Self {
            card,
            rig_agent,
            tools,
        }
    }
}

#[async_trait::async_trait]
impl<M: CompletionModel + 'static> Agent for LlmAgent<M> {
    async fn handle_message(&self, message: Message) -> Result<Message, RuntimeError> {
        let prompt_text = extract_text(&message);

        let response_text = rig::completion::Prompt::prompt(&self.rig_agent, &*prompt_text)
            .await
            .map_err(|e| RuntimeError::LlmError(e.to_string()))?;

        let mut response = Message::new(
            Role::Agent,
            vec![Part::Text {
                text: response_text,
                metadata: None,
            }],
        );
        response.context_id = message.context_id.clone();
        response.task_id = message.task_id.clone();
        Ok(response)
    }

    fn agent_card(&self) -> &AgentCard {
        &self.card
    }

    async fn handle_task(&self, task: &mut Task) -> Result<Vec<Artifact>, RuntimeError> {
        let last_user_msg = task.history.iter().rev().find(|m| m.role == Role::User);

        if let Some(msg) = last_user_msg {
            let _prompt = extract_text(msg);

            let tool_names = self.tools.list();
            if !tool_names.is_empty() {
                debug!(tools = ?tool_names, "tools available for task");
            }
        }

        Ok(vec![])
    }
}

/// Extract all text content from a message's parts.
fn extract_text(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text, .. } => Some(text.as_str()),
            Part::File { .. } | Part::Data { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
