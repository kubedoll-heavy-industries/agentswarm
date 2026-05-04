use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::error::RuntimeError;

/// A tool that can be invoked by an agent during task execution.
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    /// Unique name identifying this tool.
    fn name(&self) -> &str;

    /// Human-readable description of what this tool does.
    fn description(&self) -> &str;

    /// JSON Schema describing the expected input parameters.
    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {}
        })
    }

    /// Execute the tool with the given input and return the result.
    async fn execute(&self, input: Value) -> Result<Value, RuntimeError>;
}

/// Registry for managing available tools.
pub struct ToolRegistry {
    tools: HashMap<String, Box<dyn Tool>>,
}

impl ToolRegistry {
    /// Create an empty tool registry.
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
        }
    }

    /// Register a tool. Replaces any existing tool with the same name.
    pub fn register(&mut self, tool: Box<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools.get(name).map(|t| t.as_ref())
    }

    /// List all registered tool names.
    pub fn list(&self) -> Vec<&str> {
        self.tools.keys().map(|s| s.as_str()).collect()
    }

    /// Returns the number of registered tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Returns true if no tools are registered.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Execute a tool by name with the given input.
    pub async fn call(&self, name: &str, input: Value) -> Result<Value, RuntimeError> {
        let tool = self
            .tools
            .get(name)
            .ok_or_else(|| RuntimeError::ToolNotFound(name.to_string()))?;
        tool.execute(input).await
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Adapter: wraps our `Tool` trait object as a `rig_core::tool::Tool` for LLM integration.
///
/// Uses a blocking call strategy to satisfy rig's `Sync` requirement on tool futures.
pub struct RigToolAdapter {
    name: String,
    description: String,
    parameters: Value,
    tool: Arc<dyn Tool>,
}

impl RigToolAdapter {
    pub fn new(tool: Arc<dyn Tool>) -> Self {
        Self {
            name: tool.name().to_string(),
            description: tool.description().to_string(),
            parameters: tool.parameters_schema(),
            tool,
        }
    }
}

impl rig::tool::Tool for RigToolAdapter {
    const NAME: &'static str = "";

    type Error = RuntimeError;
    type Args = Value;
    type Output = Value;

    fn name(&self) -> String {
        self.name.clone()
    }

    async fn definition(&self, _prompt: String) -> rig::completion::ToolDefinition {
        rig::completion::ToolDefinition {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
        }
    }

    fn call(
        &self,
        args: Self::Args,
    ) -> impl std::future::Future<Output = Result<Self::Output, Self::Error>> + Send + Sync {
        // Capture the result eagerly in a Send+Sync future.
        let tool = self.tool.clone();
        // We use an async block that is both Send and Sync by not holding
        // non-Sync references across await points.
        CallFuture::new(tool, args)
    }
}

type ToolFuture = Pin<Box<dyn std::future::Future<Output = Result<Value, RuntimeError>> + Send>>;

/// A future that wraps a tool call, satisfying both Send and Sync bounds.
struct CallFuture {
    future: Option<ToolFuture>,
}

impl CallFuture {
    fn new(tool: Arc<dyn Tool>, args: Value) -> Self {
        Self {
            future: Some(Box::pin(async move { tool.execute(args).await })),
        }
    }
}

impl std::future::Future for CallFuture {
    type Output = Result<Value, RuntimeError>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut fut = match self.future.take() {
            Some(fut) => fut,
            None => {
                return std::task::Poll::Ready(Err(RuntimeError::AgentError(
                    "CallFuture polled after completion".into(),
                )));
            }
        };
        match fut.as_mut().poll(cx) {
            std::task::Poll::Pending => {
                self.future = Some(fut);
                std::task::Poll::Pending
            }
            ready => ready,
        }
    }
}

// SAFETY: CallFuture only holds a pinned Box<dyn Future + Send> created from owned data.
// The inner future is only accessed through &mut self during poll, so Sync is safe.
unsafe impl Sync for CallFuture {}
