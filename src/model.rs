//! Core data models: workflow definitions and run state.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::artifact::ArtifactSpec;
use crate::budget::BudgetPolicySpec;
use crate::error::{ValidationError, VeritasError};
use crate::org::RaciBinding;

pub type RunId = String;
pub type TaskId = String;

pub fn default_workflow_version() -> String {
    "1".to_string()
}
pub fn default_concurrency() -> usize {
    4
}
pub fn default_timeout_secs() -> u64 {
    300
}
pub fn default_max_output_bytes() -> usize {
    1_048_576
}
pub fn default_max_attempts() -> u32 {
    1
}
pub fn default_backoff_ms() -> u64 {
    500
}
pub fn default_max_backoff_ms() -> u64 {
    30_000
}
pub fn default_backoff_multiplier() -> f64 {
    2.0
}
pub fn default_retry_conditions() -> Vec<RetryCondition> {
    vec![
        RetryCondition::NonZeroExit,
        RetryCondition::Timeout,
        RetryCondition::ExecutionError,
    ]
}

/// Generates a run id: `YYYYMMDD-HHMMSS-<8hex>` (UTC).
pub fn generate_run_id() -> RunId {
    let short = uuid::Uuid::new_v4().simple().to_string();
    format!("{}-{}", Utc::now().format("%Y%m%d-%H%M%S"), &short[..8])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowFormat {
    Json,
    Toml,
    Yaml,
}

impl WorkflowFormat {
    /// Detects workflow format from file extension (defaults to JSON when extensionless).
    pub fn from_path(path: &Path) -> Result<Self, ValidationError> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        match ext.as_deref() {
            None | Some("json") => Ok(WorkflowFormat::Json),
            Some("toml") => Ok(WorkflowFormat::Toml),
            Some("yaml" | "yml") => Ok(WorkflowFormat::Yaml),
            Some(other) => Err(ValidationError::UnsupportedFormat {
                path: path.to_path_buf(),
                extension: other.to_string(),
            }),
        }
    }
}

pub fn default_jsonrpc_method() -> String {
    "task/execute".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workflow {
    #[serde(default = "default_workflow_version")]
    pub version: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_department: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_policy: Option<BudgetPolicySpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub human_groups: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub defaults: WorkflowDefaults,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, AgentConfig>,
    pub tasks: Vec<TaskSpec>,
}

impl Workflow {
    /// Parses a workflow from JSON text.
    pub fn from_json_str(s: &str) -> Result<Self, ValidationError> {
        serde_json::from_str(s).map_err(|e| ValidationError::InvalidWorkflow(e.to_string()))
    }

    pub fn from_toml_str(s: &str) -> Result<Self, ValidationError> {
        toml::from_str(s).map_err(|e| ValidationError::InvalidWorkflow(e.to_string()))
    }

    pub fn from_yaml_str(s: &str) -> Result<Self, ValidationError> {
        serde_yaml_ng::from_str(s).map_err(|e| ValidationError::InvalidWorkflow(e.to_string()))
    }

    pub fn from_str_with_format(s: &str, format: WorkflowFormat) -> Result<Self, ValidationError> {
        match format {
            WorkflowFormat::Json => Self::from_json_str(s),
            WorkflowFormat::Toml => Self::from_toml_str(s),
            WorkflowFormat::Yaml => Self::from_yaml_str(s),
        }
    }

    pub fn from_path(path: &Path) -> Result<Self, VeritasError> {
        let format = WorkflowFormat::from_path(path)?;
        let text = std::fs::read_to_string(path)?;
        Ok(Self::from_str_with_format(&text, format)?)
    }

    pub fn to_string_pretty(&self, format: WorkflowFormat) -> Result<String, ValidationError> {
        match format {
            WorkflowFormat::Json => serde_json::to_string_pretty(self)
                .map_err(|e| ValidationError::InvalidWorkflow(e.to_string())),
            WorkflowFormat::Toml => toml::to_string_pretty(self)
                .map_err(|e| ValidationError::InvalidWorkflow(e.to_string())),
            WorkflowFormat::Yaml => serde_yaml_ng::to_string(self)
                .map_err(|e| ValidationError::InvalidWorkflow(e.to_string())),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDefaults {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    #[serde(default)]
    pub fail_fast: bool,
    #[serde(default)]
    pub retry: RetryPolicy,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl Default for WorkflowDefaults {
    fn default() -> Self {
        Self {
            agent: None,
            concurrency: default_concurrency(),
            timeout_secs: default_timeout_secs(),
            retry: RetryPolicy::default(),
            working_dir: None,
            env: BTreeMap::new(),
            fail_fast: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentConfig {
    Process {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        working_dir: Option<PathBuf>,
        #[serde(default)]
        stdin_template: Option<String>,
        #[serde(default)]
        output_mode: OutputMode,
        #[serde(default = "default_max_output_bytes")]
        max_output_bytes: usize,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    Mock {
        #[serde(default)]
        output: String,
        #[serde(default)]
        stderr: String,
        #[serde(default)]
        exit_code: i32,
        #[serde(default)]
        delay_ms: u64,
        #[serde(default)]
        fail_times: u32,
    },
    HttpLlm {
        endpoint: String,
        model: String,
        #[serde(default)]
        api_key_env: Option<String>,
        #[serde(default)]
        system_prompt: Option<String>,
        #[serde(default)]
        temperature: Option<f32>,
        #[serde(default)]
        max_tokens: Option<u32>,
        #[serde(default)]
        output_mode: OutputMode,
        #[serde(default = "default_max_output_bytes")]
        max_output_bytes: usize,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default)]
        provider: LlmProvider,
        #[serde(default)]
        anthropic_version: Option<String>,
    },
    /// Extension point: dispatched to a runner registered under `kind`.
    Custom {
        kind: String,
        #[serde(default)]
        config: serde_json::Value,
    },
    #[serde(rename = "subprocess_jsonrpc")]
    SubprocessJsonRpc {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default = "default_jsonrpc_method")]
        method: String,
        #[serde(default)]
        working_dir: Option<PathBuf>,
        #[serde(default)]
        output_mode: OutputMode,
        #[serde(default = "default_max_output_bytes")]
        max_output_bytes: usize,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
}

impl AgentConfig {
    /// Runner kind used for registry lookup.
    pub fn kind(&self) -> &str {
        match self {
            AgentConfig::Custom { kind, .. } => kind.as_str(),
            AgentConfig::Process { .. } => "process",
            AgentConfig::Mock { .. } => "mock",
            AgentConfig::HttpLlm { .. } => "http_llm",
            AgentConfig::SubprocessJsonRpc { .. } => "subprocess_jsonrpc",
        }
    }

    pub fn output_mode(&self) -> OutputMode {
        match self {
            AgentConfig::Process { output_mode, .. }
            | AgentConfig::HttpLlm { output_mode, .. }
            | AgentConfig::SubprocessJsonRpc { output_mode, .. } => *output_mode,
            AgentConfig::Mock { .. } | AgentConfig::Custom { .. } => OutputMode::Text,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LlmProvider {
    #[serde(rename = "openai")]
    #[default]
    OpenAi,
    #[serde(rename = "anthropic")]
    Anthropic,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Agent,
    ApprovalGate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: TaskId,
    #[serde(default)]
    pub kind: TaskKind,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raci: Option<RaciBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_quorum: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approver_groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_approvers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_risk_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_requester: Option<String>,
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub produces: Vec<ArtifactSpec>,
    #[serde(default)]
    pub depends_on: Vec<TaskId>,
    #[serde(default)]
    pub prompt: Option<String>,
    /// Appended to the agent's default `args`.
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub allow_failure: bool,
    #[serde(default)]
    pub retry: Option<RetryPolicy>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryPolicy {
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    #[serde(default = "default_backoff_ms")]
    pub backoff_ms: u64,
    #[serde(default = "default_max_backoff_ms")]
    pub max_backoff_ms: u64,
    #[serde(default = "default_backoff_multiplier")]
    pub backoff_multiplier: f64,
    #[serde(default = "default_retry_conditions")]
    pub retry_on: Vec<RetryCondition>,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: default_max_attempts(),
            backoff_ms: default_backoff_ms(),
            max_backoff_ms: default_max_backoff_ms(),
            backoff_multiplier: default_backoff_multiplier(),
            retry_on: default_retry_conditions(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryCondition {
    NonZeroExit,
    Timeout,
    ExecutionError,
    InvalidOutput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Pending,
    Running,
    WaitingApproval,
    Succeeded,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            RunStatus::Pending => "pending",
            RunStatus::Running => "running",
            RunStatus::WaitingApproval => "waiting_approval",
            RunStatus::Succeeded => "succeeded",
            RunStatus::Failed => "failed",
            RunStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    WaitingApproval,
    Succeeded,
    Failed,
    Skipped,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Running => "running",
            TaskStatus::WaitingApproval => "waiting_approval",
            TaskStatus::Succeeded => "succeeded",
            TaskStatus::Failed => "failed",
            TaskStatus::Skipped => "skipped",
            TaskStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunState {
    pub run_id: RunId,
    pub workflow_name: String,
    pub workflow_path: Option<PathBuf>,
    pub status: RunStatus,
    pub concurrency: usize,
    pub fail_fast: bool,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub tasks: BTreeMap<TaskId, TaskState>,
    pub task_order: Vec<TaskId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
}

impl RunState {
    pub fn count_status(&self, status: TaskStatus) -> usize {
        self.tasks.values().filter(|t| t.status == status).count()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskState {
    pub task_id: TaskId,
    pub agent: String,
    pub status: TaskStatus,
    pub allow_failure: bool,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub attempts: Vec<AttemptRecord>,
    pub output_preview: Option<String>,
    pub stdout_path: Option<PathBuf>,
    pub stderr_path: Option<PathBuf>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub skip_reason: Option<String>,
}

impl TaskState {
    pub fn new(task_id: &str, agent: &str, allow_failure: bool) -> Self {
        Self {
            task_id: task_id.to_string(),
            agent: agent.to_string(),
            status: TaskStatus::Pending,
            allow_failure,
            started_at: None,
            finished_at: None,
            duration_ms: None,
            attempts: Vec::new(),
            output_preview: None,
            stdout_path: None,
            stderr_path: None,
            exit_code: None,
            error: None,
            skip_reason: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptRecord {
    pub attempt: u32,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub exit_code: Option<i32>,
    pub succeeded: bool,
    pub error: Option<String>,
}

/// Upstream output made available to downstream template rendering.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskOutput {
    pub output: String,
    pub stderr: String,
    pub json_output: Option<serde_json::Value>,
    pub exit_code: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_defaults_applied() {
        let wf: Workflow = serde_json::from_str(r#"{"name":"w","tasks":[{"id":"a"}]}"#).unwrap();
        assert_eq!(wf.version, "1");
        assert_eq!(wf.defaults.concurrency, 4);
        assert_eq!(wf.defaults.timeout_secs, 300);
        assert_eq!(wf.defaults.retry.max_attempts, 1);
        assert_eq!(wf.defaults.retry.backoff_ms, 500);
        assert_eq!(wf.defaults.retry.max_backoff_ms, 30_000);
        assert_eq!(wf.defaults.retry.retry_on, default_retry_conditions());
        assert!(!wf.defaults.fail_fast);
    }

    #[test]
    fn workflow_roundtrip() {
        let src = r#"{
            "version":"1","name":"w","description":"d","vars":{"k":"v"},
            "defaults":{"agent":"sh","concurrency":2,"timeout_secs":10,
                        "retry":{"max_attempts":3,"retry_on":["timeout","invalid_output"]},
                        "fail_fast":true},
            "agents":{
              "sh":{"type":"process","command":"sh","args":["-c"],"output_mode":"json"},
              "m":{"type":"mock","output":"o","exit_code":2,"delay_ms":5,"fail_times":1}
            },
            "tasks":[{"id":"a","args":["echo"],"allow_failure":true,"timeout_secs":5},
                     {"id":"b","depends_on":["a"],"agent":"m","prompt":"p"}]
        }"#;
        let wf: Workflow = serde_json::from_str(src).unwrap();
        let json = serde_json::to_string(&wf).unwrap();
        let wf2: Workflow = serde_json::from_str(&json).unwrap();
        assert_eq!(
            serde_json::to_value(&wf).unwrap(),
            serde_json::to_value(&wf2).unwrap()
        );
        match &wf2.agents["sh"] {
            AgentConfig::Process {
                output_mode,
                max_output_bytes,
                ..
            } => {
                assert_eq!(*output_mode, OutputMode::Json);
                assert_eq!(*max_output_bytes, 1_048_576);
            }
            _ => panic!("expected process"),
        }
        assert_eq!(wf2.agents["m"].kind(), "mock");
        assert_eq!(wf2.defaults.retry.max_attempts, 3);
        assert_eq!(
            wf2.defaults.retry.retry_on,
            vec![RetryCondition::Timeout, RetryCondition::InvalidOutput]
        );
    }

    #[test]
    fn run_state_roundtrip() {
        let mut tasks = BTreeMap::new();
        let mut ts = TaskState::new("a", "sh", false);
        ts.status = TaskStatus::Succeeded;
        ts.attempts.push(AttemptRecord {
            attempt: 1,
            started_at: Utc::now(),
            finished_at: Utc::now(),
            duration_ms: 3,
            exit_code: Some(0),
            succeeded: true,
            error: None,
        });
        tasks.insert("a".to_string(), ts);
        let st = RunState {
            run_id: generate_run_id(),
            workflow_name: "w".into(),
            workflow_path: Some("w.json".into()),
            status: RunStatus::Running,
            concurrency: 2,
            fail_fast: false,
            started_at: Utc::now(),
            finished_at: None,
            duration_ms: None,
            tasks,
            task_order: vec!["a".into()],
            vars: BTreeMap::from([("env".into(), "prod".into())]),
        };
        let json = serde_json::to_string(&st).unwrap();
        assert!(json.contains("\"status\":\"running\""));
        let back: RunState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.run_id, st.run_id);
        assert_eq!(back.tasks["a"].status, TaskStatus::Succeeded);
        assert_eq!(back.count_status(TaskStatus::Succeeded), 1);
        assert_eq!(back.vars.get("env").map(String::as_str), Some("prod"));
    }

    #[test]
    fn run_state_deserializes_without_vars_field() {
        let json = r#"{
            "run_id": "20261224-000000-deadbeef",
            "workflow_name": "legacy",
            "workflow_path": null,
            "status": "failed",
            "concurrency": 1,
            "fail_fast": false,
            "started_at": "2026-12-24T00:00:00Z",
            "finished_at": "2026-12-24T00:00:01Z",
            "duration_ms": 1000,
            "tasks": {},
            "task_order": []
        }"#;
        let st: RunState = serde_json::from_str(json).unwrap();
        assert!(st.vars.is_empty());
    }

    #[test]
    fn run_id_format() {
        let id = generate_run_id();
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[1].len(), 6);
        assert_eq!(parts[2].len(), 8);
        assert!(parts[2].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn task_output_roundtrip() {
        let o = TaskOutput {
            output: "x".into(),
            stderr: String::new(),
            json_output: Some(serde_json::json!({"a":1})),
            exit_code: 0,
        };
        let back: TaskOutput = serde_json::from_str(&serde_json::to_string(&o).unwrap()).unwrap();
        assert_eq!(back.json_output, o.json_output);
    }

    #[test]
    fn invalid_workflow_json_is_validation_error() {
        assert!(matches!(
            Workflow::from_json_str("{not json"),
            Err(ValidationError::InvalidWorkflow(_))
        ));
    }

    #[test]
    fn workflow_format_from_path_detects_extensions() {
        assert_eq!(
            WorkflowFormat::from_path(Path::new("a.json")).unwrap(),
            WorkflowFormat::Json
        );
        assert_eq!(
            WorkflowFormat::from_path(Path::new("a.JSON")).unwrap(),
            WorkflowFormat::Json
        );
        assert_eq!(
            WorkflowFormat::from_path(Path::new("a.toml")).unwrap(),
            WorkflowFormat::Toml
        );
        assert_eq!(
            WorkflowFormat::from_path(Path::new("my.pipeline.Toml")).unwrap(),
            WorkflowFormat::Toml
        );
        assert_eq!(
            WorkflowFormat::from_path(Path::new("a.yaml")).unwrap(),
            WorkflowFormat::Yaml
        );
        assert_eq!(
            WorkflowFormat::from_path(Path::new("a.yml")).unwrap(),
            WorkflowFormat::Yaml
        );
        assert_eq!(
            WorkflowFormat::from_path(Path::new("my.pipeline.v1.YML")).unwrap(),
            WorkflowFormat::Yaml
        );
        assert!(matches!(
            WorkflowFormat::from_path(Path::new("wf.txt")),
            Err(ValidationError::UnsupportedFormat { .. })
        ));
    }

    #[test]
    fn toml_and_yaml_roundtrip_and_errors() {
        let toml_src = r#"
version = "1"
name = "toml-wf"

[vars]
topic = "veritas"

[defaults]
agent = "sh"
concurrency = 2

[defaults.retry]
max_attempts = 2

[agents.sh]
type = "process"
command = "sh"
args = ["-c"]
output_mode = "json"

[agents.llm]
type = "http_llm"
endpoint = "http://127.0.0.1:8080/v1/chat/completions"
model = "gpt-4o-mini"

[agents.rpc]
type = "subprocess_jsonrpc"
command = "cat"

[[tasks]]
id = "a"
prompt = """
line 1 {{vars.topic}}
line 2
"""
"#;
        let wf = Workflow::from_toml_str(toml_src).unwrap();
        assert_eq!(wf.name, "toml-wf");
        assert_eq!(wf.agents.len(), 3);
        let toml_out = wf.to_string_pretty(WorkflowFormat::Toml).unwrap();
        let wf_back = Workflow::from_toml_str(&toml_out).unwrap();
        assert_eq!(
            serde_json::to_value(&wf).unwrap(),
            serde_json::to_value(&wf_back).unwrap()
        );

        let yaml_src = r#"
version: "1"
name: yaml-wf
vars:
  topic: veritas
defaults:
  agent: sh
agents:
  sh:
    type: process
    command: sh
    args: ["-c"]
tasks:
  - id: a
    prompt: |
      hello {{vars.topic}}
"#;
        let ywf = Workflow::from_yaml_str(yaml_src).unwrap();
        assert_eq!(ywf.name, "yaml-wf");
        let yaml_out = ywf.to_string_pretty(WorkflowFormat::Yaml).unwrap();
        let ywf_back = Workflow::from_yaml_str(&yaml_out).unwrap();
        assert_eq!(
            serde_json::to_value(&ywf).unwrap(),
            serde_json::to_value(&ywf_back).unwrap()
        );

        assert!(matches!(
            Workflow::from_toml_str("[tasks\n id ="),
            Err(ValidationError::InvalidWorkflow(_))
        ));
        assert!(matches!(
            Workflow::from_yaml_str("tasks:\n  - id: [unclosed"),
            Err(ValidationError::InvalidWorkflow(_))
        ));
    }
}
