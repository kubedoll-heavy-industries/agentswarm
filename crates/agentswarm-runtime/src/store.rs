//! Task persistence layer: abstracts storage backends for the task lifecycle.
//!
//! Provides both an in-memory store (for testing and ephemeral deployments)
//! and a SQLite-backed store (for durability across restarts).

use std::collections::HashMap;
use std::str::FromStr;

use async_trait::async_trait;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Row;
use tokio::sync::Mutex;

use agentswarm_proto::task::{Task, TaskState};

use crate::error::RuntimeError;

/// Async storage backend for tasks.
///
/// Implementations are responsible for serializing and deserializing the
/// full [`Task`] graph, including nested messages, parts, artifacts, and
/// metadata.
#[async_trait]
pub trait TaskStore: Send + Sync {
    /// Retrieve a task by ID.
    async fn get(&self, id: &str) -> Result<Option<Task>, RuntimeError>;

    /// Retrieve all stored tasks.
    async fn list(&self) -> Result<Vec<Task>, RuntimeError>;

    /// Persist a task (upsert).
    async fn save(&self, task: &Task) -> Result<(), RuntimeError>;

    /// Delete a task by ID.
    async fn remove(&self, id: &str) -> Result<(), RuntimeError>;

    /// Count of stored tasks.
    async fn len(&self) -> usize;

    /// Whether the store is empty.
    async fn is_empty(&self) -> bool {
        self.len().await == 0
    }
}

// ------------------------------------------------------------------
// In-memory implementation
// ------------------------------------------------------------------

/// Ephemeral task store backed by a `HashMap`.
///
/// Suitable for testing and deployments where task durability is not
/// required. All state is lost on process exit.
pub struct InMemoryTaskStore {
    tasks: Mutex<HashMap<String, Task>>,
}

impl Default for InMemoryTaskStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryTaskStore {
    pub fn new() -> Self {
        Self {
            tasks: Mutex::new(HashMap::new()),
        }
    }
}

#[async_trait]
impl TaskStore for InMemoryTaskStore {
    async fn get(&self, id: &str) -> Result<Option<Task>, RuntimeError> {
        let tasks = self.tasks.lock().await;
        Ok(tasks.get(id).cloned())
    }

    async fn list(&self) -> Result<Vec<Task>, RuntimeError> {
        let tasks = self.tasks.lock().await;
        Ok(tasks.values().cloned().collect())
    }

    async fn save(&self, task: &Task) -> Result<(), RuntimeError> {
        let mut tasks = self.tasks.lock().await;
        tasks.insert(task.id.clone(), task.clone());
        Ok(())
    }

    async fn remove(&self, id: &str) -> Result<(), RuntimeError> {
        let mut tasks = self.tasks.lock().await;
        tasks.remove(id);
        Ok(())
    }

    async fn len(&self) -> usize {
        let tasks = self.tasks.lock().await;
        tasks.len()
    }
}

// ------------------------------------------------------------------
// SQLite implementation
// ------------------------------------------------------------------

/// Durable task store backed by SQLite.
///
/// Tasks are serialized to JSON and stored in a single table. The store
/// is suitable for production deployments where task state must survive
/// process restarts.
pub struct SqliteTaskStore {
    pool: sqlx::SqlitePool,
}

impl SqliteTaskStore {
    /// Open (or create) a SQLite database at `path`.
    ///
    /// # Errors
    ///
    /// Returns `RuntimeError` if the database cannot be opened or the
    /// schema migration fails.
    pub async fn open(path: &str) -> Result<Self, RuntimeError> {
        let options = sqlite_connect_options(path)?;
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await
            .map_err(|e| RuntimeError::AgentError(format!("sqlite connect: {e}")))?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS tasks (
                id              TEXT PRIMARY KEY,
                context_id      TEXT,
                status_state    TEXT NOT NULL,
                status_message  TEXT,
                status_timestamp TEXT NOT NULL,
                history         TEXT NOT NULL,
                artifacts       TEXT NOT NULL,
                metadata        TEXT
            )
            "#,
        )
        .execute(&pool)
        .await
        .map_err(|e| RuntimeError::AgentError(format!("sqlite migrate: {e}")))?;

        Ok(Self { pool })
    }

    /// Create an in-memory SQLite store (for testing).
    pub async fn open_in_memory() -> Result<Self, RuntimeError> {
        Self::open(":memory:").await
    }

    fn row_to_task(row: &sqlx::sqlite::SqliteRow) -> Result<Task, RuntimeError> {
        let id: String = row.try_get("id").map_err(sql_err)?;
        let context_id: Option<String> = row.try_get("context_id").map_err(sql_err)?;
        let status_state: String = row.try_get("status_state").map_err(sql_err)?;
        let status_message_json: Option<String> = row.try_get("status_message").map_err(sql_err)?;
        let status_timestamp_str: String = row.try_get("status_timestamp").map_err(sql_err)?;
        let history_json: String = row.try_get("history").map_err(sql_err)?;
        let artifacts_json: String = row.try_get("artifacts").map_err(sql_err)?;
        let metadata_json: Option<String> = row.try_get("metadata").map_err(sql_err)?;

        let status_state: TaskState = serde_json::from_str(&format!("\"{status_state}\""))
            .map_err(|e| RuntimeError::AgentError(format!("deserialize status_state: {e}")))?;

        let status_message: Option<agentswarm_proto::message::Message> = status_message_json
            .map(|s: String| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| RuntimeError::AgentError(format!("deserialize status_message: {e}")))?;

        let status_timestamp = chrono::DateTime::parse_from_rfc3339(&status_timestamp_str)
            .map_err(|e| RuntimeError::AgentError(format!("parse timestamp: {e}")))?
            .with_timezone(&chrono::Utc);

        let history: Vec<agentswarm_proto::message::Message> = serde_json::from_str(&history_json)
            .map_err(|e| RuntimeError::AgentError(format!("deserialize history: {e}")))?;

        let artifacts: Vec<agentswarm_proto::artifact::Artifact> =
            serde_json::from_str(&artifacts_json)
                .map_err(|e| RuntimeError::AgentError(format!("deserialize artifacts: {e}")))?;

        let metadata: Option<serde_json::Value> = metadata_json
            .map(|s: String| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| RuntimeError::AgentError(format!("deserialize metadata: {e}")))?;

        Ok(Task {
            id,
            context_id,
            status: agentswarm_proto::task::TaskStatus {
                state: status_state,
                message: status_message,
                timestamp: status_timestamp,
            },
            history,
            artifacts,
            metadata,
        })
    }
}

fn sqlite_connect_options(path: &str) -> Result<SqliteConnectOptions, RuntimeError> {
    if path == ":memory:" {
        return SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|e| RuntimeError::AgentError(format!("sqlite options: {e}")));
    }

    if path.starts_with("sqlite:") {
        return SqliteConnectOptions::from_str(path)
            .map(|options| options.create_if_missing(true))
            .map_err(|e| RuntimeError::AgentError(format!("sqlite options: {e}")));
    }

    Ok(SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true))
}

fn sql_err(e: sqlx::Error) -> RuntimeError {
    RuntimeError::AgentError(format!("sqlite row: {e}"))
}

#[async_trait]
impl TaskStore for SqliteTaskStore {
    async fn get(&self, id: &str) -> Result<Option<Task>, RuntimeError> {
        let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| RuntimeError::AgentError(format!("sqlite get: {e}")))?;

        match row {
            Some(r) => Ok(Some(Self::row_to_task(&r)?)),
            None => Ok(None),
        }
    }

    async fn list(&self) -> Result<Vec<Task>, RuntimeError> {
        let rows = sqlx::query("SELECT * FROM tasks")
            .fetch_all(&self.pool)
            .await
            .map_err(|e| RuntimeError::AgentError(format!("sqlite list: {e}")))?;

        rows.iter()
            .map(Self::row_to_task)
            .collect::<Result<Vec<_>, _>>()
    }

    async fn save(&self, task: &Task) -> Result<(), RuntimeError> {
        let status_state = serde_json::to_string(&task.status.state)
            .map_err(|e| RuntimeError::AgentError(format!("serialize state: {e}")))?;
        let status_state = status_state.trim_matches('"').to_string();

        let status_message = task
            .status
            .message
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| RuntimeError::AgentError(format!("serialize message: {e}")))?;

        let timestamp = task.status.timestamp.to_rfc3339();

        let history = serde_json::to_string(&task.history)
            .map_err(|e| RuntimeError::AgentError(format!("serialize history: {e}")))?;

        let artifacts = serde_json::to_string(&task.artifacts)
            .map_err(|e| RuntimeError::AgentError(format!("serialize artifacts: {e}")))?;

        let metadata = task
            .metadata
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| RuntimeError::AgentError(format!("serialize metadata: {e}")))?;

        sqlx::query(
            r#"
            INSERT INTO tasks (id, context_id, status_state, status_message,
                               status_timestamp, history, artifacts, metadata)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                context_id = excluded.context_id,
                status_state = excluded.status_state,
                status_message = excluded.status_message,
                status_timestamp = excluded.status_timestamp,
                history = excluded.history,
                artifacts = excluded.artifacts,
                metadata = excluded.metadata
            "#,
        )
        .bind(&task.id)
        .bind(&task.context_id)
        .bind(status_state)
        .bind(status_message)
        .bind(timestamp)
        .bind(history)
        .bind(artifacts)
        .bind(metadata)
        .execute(&self.pool)
        .await
        .map_err(|e| RuntimeError::AgentError(format!("sqlite save: {e}")))?;

        Ok(())
    }

    async fn remove(&self, id: &str) -> Result<(), RuntimeError> {
        sqlx::query("DELETE FROM tasks WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| RuntimeError::AgentError(format!("sqlite remove: {e}")))?;
        Ok(())
    }

    async fn len(&self) -> usize {
        let result = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tasks")
            .fetch_one(&self.pool)
            .await;
        result.unwrap_or(0) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentswarm_proto::message::{Message, Role};
    use agentswarm_proto::part::Part;

    fn sample_task(id: &str) -> Task {
        Task {
            id: id.to_string(),
            context_id: Some("ctx-1".to_string()),
            status: agentswarm_proto::task::TaskStatus {
                state: TaskState::Working,
                message: Some(Message::new(
                    Role::Agent,
                    vec![Part::Text {
                        text: "hello".into(),
                        metadata: None,
                    }],
                )),
                timestamp: chrono::Utc::now(),
            },
            history: vec![Message::new(
                Role::User,
                vec![Part::Text {
                    text: "hi".into(),
                    metadata: None,
                }],
            )],
            artifacts: vec![],
            metadata: Some(serde_json::json!({"key": "value"})),
        }
    }

    #[tokio::test]
    async fn test_in_memory_crud() {
        let store = InMemoryTaskStore::new();
        let task = sample_task("task-1");

        assert!(store.is_empty().await);

        store.save(&task).await.unwrap();
        assert_eq!(store.len().await, 1);

        let fetched = store.get("task-1").await.unwrap().unwrap();
        assert_eq!(fetched.id, "task-1");
        assert_eq!(fetched.status.state, TaskState::Working);
        assert_eq!(fetched.history.len(), 1);

        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 1);

        store.remove("task-1").await.unwrap();
        assert!(store.get("task-1").await.unwrap().is_none());
        assert!(store.is_empty().await);
    }

    #[tokio::test]
    async fn test_in_memory_upsert() {
        let store = InMemoryTaskStore::new();
        let mut task = sample_task("task-1");
        store.save(&task).await.unwrap();

        task.status.state = TaskState::Completed;
        store.save(&task).await.unwrap();

        let fetched = store.get("task-1").await.unwrap().unwrap();
        assert_eq!(fetched.status.state, TaskState::Completed);
    }

    #[tokio::test]
    async fn test_sqlite_crud() {
        let store = SqliteTaskStore::open_in_memory().await.unwrap();
        let task = sample_task("task-1");

        assert!(store.is_empty().await);

        store.save(&task).await.unwrap();
        assert_eq!(store.len().await, 1);

        let fetched = store.get("task-1").await.unwrap().unwrap();
        assert_eq!(fetched.id, "task-1");
        assert_eq!(fetched.status.state, TaskState::Working);
        assert_eq!(fetched.history.len(), 1);
        assert_eq!(fetched.metadata, Some(serde_json::json!({"key": "value"})));

        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 1);

        store.remove("task-1").await.unwrap();
        assert!(store.get("task-1").await.unwrap().is_none());
        assert!(store.is_empty().await);
    }

    #[tokio::test]
    async fn test_sqlite_upsert() {
        let store = SqliteTaskStore::open_in_memory().await.unwrap();
        let mut task = sample_task("task-1");
        store.save(&task).await.unwrap();

        task.status.state = TaskState::Completed;
        store.save(&task).await.unwrap();

        let fetched = store.get("task-1").await.unwrap().unwrap();
        assert_eq!(fetched.status.state, TaskState::Completed);
    }

    #[tokio::test]
    async fn test_sqlite_persists_message_cid() {
        let store = SqliteTaskStore::open_in_memory().await.unwrap();
        let task = sample_task("task-1");
        store.save(&task).await.unwrap();

        let fetched = store.get("task-1").await.unwrap().unwrap();
        // Verify CID-based message_id roundtrips correctly
        assert_eq!(fetched.history[0].message_id, task.history[0].message_id);
    }

    #[tokio::test]
    async fn test_sqlite_file_open_creates_missing_database() {
        let tmpdir = std::env::temp_dir().join(format!(
            "agentswarm-runtime-store-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmpdir).unwrap();
        let db_path = tmpdir.join("tasks.db");
        let store = SqliteTaskStore::open(db_path.to_str().unwrap()).await.unwrap();

        assert!(db_path.exists());
        assert!(store.is_empty().await);
        std::fs::remove_dir_all(tmpdir).unwrap();
    }
}
