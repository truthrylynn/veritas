//! Agent runner abstraction and registry.

pub mod http_llm;
pub mod jsonrpc;
pub mod mock;
pub mod process;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::cancel::CancelToken;
use crate::error::AgentError;
use crate::model::{AgentConfig, RunId, TaskId, TaskOutput};

pub use http_llm::HttpLlmAgent;
pub use jsonrpc::SubprocessJsonRpcAgent;
pub use mock::{MockAgent, MockOutcome, MockResult};
pub use process::ProcessAgent;

#[derive(Debug, Clone)]
pub struct AgentRequest {
    pub run_id: RunId,
    pub workflow_name: String,
    pub task_id: TaskId,
    pub attempt: u32,
    pub agent_name: String,
    pub agent_config: AgentConfig,
    pub prompt: Option<String>,
    pub extra_args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub working_dir: PathBuf,
    pub timeout: Duration,
    pub upstream: BTreeMap<TaskId, TaskOutput>,
}

impl AgentRequest {
    /// Convenience constructor with neutral defaults (useful in tests).
    pub fn new(task_id: &str, agent_config: AgentConfig) -> Self {
        Self {
            run_id: "run".into(),
            workflow_name: "wf".into(),
            task_id: task_id.into(),
            attempt: 1,
            agent_name: "agent".into(),
            agent_config,
            prompt: None,
            extra_args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            timeout: Duration::from_secs(30),
            upstream: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentResponse {
    pub output: String,
    pub stderr: String,
    pub json_output: Option<serde_json::Value>,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub metadata: BTreeMap<String, serde_json::Value>,
}

#[async_trait::async_trait]
pub trait AgentRunner: Send + Sync {
    fn kind(&self) -> &'static str;
    async fn execute(
        &self,
        req: AgentRequest,
        cancel: CancelToken,
    ) -> Result<AgentResponse, AgentError>;
}

pub struct AgentRegistry {
    runners: HashMap<String, Arc<dyn AgentRunner>>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl AgentRegistry {
    /// Registry with `process`, `mock`, `http_llm`, and `subprocess_jsonrpc` runners.
    pub fn with_defaults() -> Self {
        let mut r = Self::empty();
        r.register(Arc::new(ProcessAgent::new()));
        r.register(Arc::new(MockAgent::new()));
        r.register(Arc::new(HttpLlmAgent::new()));
        r.register(Arc::new(SubprocessJsonRpcAgent::new()));
        r
    }

    pub fn empty() -> Self {
        Self {
            runners: HashMap::new(),
        }
    }

    pub fn register(&mut self, runner: Arc<dyn AgentRunner>) {
        self.runners.insert(runner.kind().to_string(), runner);
    }

    pub fn get(&self, kind: &str) -> Option<Arc<dyn AgentRunner>> {
        self.runners.get(kind).cloned()
    }
}

/// Best-effort JSON detection: only objects/arrays count.
pub(crate) fn detect_json(stdout: &str) -> Option<serde_json::Value> {
    let t = stdout.trim();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    serde_json::from_str(t).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_defaults() {
        let r = AgentRegistry::with_defaults();
        assert_eq!(r.get("process").unwrap().kind(), "process");
        assert_eq!(r.get("mock").unwrap().kind(), "mock");
        assert_eq!(r.get("http_llm").unwrap().kind(), "http_llm");
        assert_eq!(
            r.get("subprocess_jsonrpc").unwrap().kind(),
            "subprocess_jsonrpc"
        );
        assert!(r.get("other").is_none());
    }

    #[test]
    fn detect_json_only_objects_and_arrays() {
        assert!(detect_json(" {\"a\":1}\n").is_some());
        assert!(detect_json("[1,2]").is_some());
        assert!(detect_json("42").is_none());
        assert!(detect_json("hello").is_none());
        assert!(detect_json("{broken").is_none());
    }
}
