use agentswarm_proto::agent_card::AgentCard;
use agentswarm_proto::artifact::Artifact;
use agentswarm_proto::message::Message;
use agentswarm_proto::task::Task;

/// Core agent trait that all agentswarm agents must implement.
#[async_trait::async_trait]
pub trait Agent: Send + Sync {
    /// Handle an incoming message and produce a response.
    async fn handle_message(&self, message: Message)
    -> Result<Message, crate::error::RuntimeError>;

    /// Return this agent's card (capabilities, skills, identity).
    fn agent_card(&self) -> &AgentCard;

    /// Process a task, driving it through the state machine and producing artifacts.
    async fn handle_task(
        &self,
        task: &mut Task,
    ) -> Result<Vec<Artifact>, crate::error::RuntimeError>;
}
