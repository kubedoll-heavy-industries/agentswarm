//! A simple configuration-driven agent implementation.

use agentswarm_proto::agent_card::AgentCard;
use agentswarm_proto::artifact::Artifact;
use agentswarm_proto::message::{Message, Role};
use agentswarm_proto::part::Part;
use agentswarm_proto::task::Task;

use crate::agent::Agent;
use crate::error::RuntimeError;

/// A simple agent that echoes messages back.
///
/// This is a placeholder agent used when no LLM backend is configured.
/// In production, use the `llm` module to create an LLM-backed agent.
pub struct SimpleAgent {
    card: AgentCard,
}

impl SimpleAgent {
    /// Create a new simple agent with the given card.
    pub fn new(card: AgentCard) -> Self {
        Self { card }
    }
}

#[async_trait::async_trait]
impl Agent for SimpleAgent {
    async fn handle_message(&self, message: Message) -> Result<Message, RuntimeError> {
        let text = message
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");

        let mut response = Message::new(
            Role::Agent,
            vec![Part::Text {
                text: format!("echo: {text}"),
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

    async fn handle_task(&self, _task: &mut Task) -> Result<Vec<Artifact>, RuntimeError> {
        Ok(vec![])
    }
}
