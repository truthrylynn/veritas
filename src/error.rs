//! Error types and CLI exit code mapping.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum VeritasError {
    #[error("validation failed: {0}")]
    Validation(#[from] ValidationError),

    #[error("template error: {0}")]
    Template(#[from] TemplateError),

    #[error("agent error: {0}")]
    Agent(#[from] AgentError),

    #[error("store error: {0}")]
    Store(#[from] StoreError),

    #[error("workflow execution failed: {failed_tasks} task(s) failed")]
    ExecutionFailed { failed_tasks: usize },

    #[error("run cancelled: {reason}")]
    Cancelled { reason: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl VeritasError {
    /// Maps the error to a process exit code.
    pub fn exit_code(&self) -> u8 {
        match self {
            VeritasError::ExecutionFailed { .. } | VeritasError::Agent(_) => 1,
            VeritasError::Validation(_) | VeritasError::Template(_) => 2,
            VeritasError::Store(_) | VeritasError::Io(_) => 3,
            VeritasError::Cancelled { .. } => 130,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ValidationError {
    #[error("unsupported workflow version '{0}' (expected '1' or '2')")]
    UnsupportedVersion(String),
    #[error("workflow must contain at least one task")]
    EmptyTasks,
    #[error("invalid task id '{0}' (allowed: [A-Za-z0-9_-], max 64 chars)")]
    InvalidTaskId(String),
    #[error("duplicate task id '{0}'")]
    DuplicateTaskId(String),
    #[error("task '{task_id}' depends on unknown task '{dependency}'")]
    UnknownDependency { task_id: String, dependency: String },
    #[error("task '{0}' cannot depend on itself")]
    SelfDependency(String),
    #[error("cycle detected in workflow DAG: {0}")]
    CycleDetected(String),
    #[error("task '{task_id}' has no agent configured (and workflow.defaults.agent is unset)")]
    MissingAgent { task_id: String },
    #[error("task '{task_id}' references unknown agent '{agent}'")]
    UnknownAgent { task_id: String, agent: String },
    #[error("invalid retry policy on '{scope}': {reason}")]
    InvalidRetryPolicy { scope: String, reason: String },
    #[error("invalid concurrency: {0} (must be >= 1)")]
    InvalidConcurrency(usize),
    #[error("invalid timeout_secs on '{scope}': {value} (must be >= 1)")]
    InvalidTimeout { scope: String, value: u64 },
    #[error("invalid template in task '{task_id}' ({field}): {source}")]
    InvalidTemplate {
        task_id: String,
        field: String,
        #[source]
        source: TemplateError,
    },
    #[error(
        "task '{task_id}' references task '{referenced}' in template, but '{referenced}' is not an upstream dependency"
    )]
    NonAncestorTaskRef { task_id: String, referenced: String },
    /// Workflow file could not be parsed (addition to the plan: maps to exit code 2).
    #[error("invalid workflow definition: {0}")]
    InvalidWorkflow(String),
    #[error(
        "unsupported workflow format for '{path}' (extension '{extension}'); expected .json, .toml, .yaml, or .yml"
    )]
    UnsupportedFormat { path: PathBuf, extension: String },
    #[error("cannot resume run '{run_id}': {reason}")]
    CannotResume { run_id: String, reason: String },
    #[error("invalid org definition: {0}")]
    InvalidOrg(String),
    #[error("invalid authority policy: {0}")]
    InvalidPolicy(String),
    #[error("duplicate artifact name '{name}' produced by task '{task_id}'")]
    DuplicateArtifactName { task_id: String, name: String },
    #[error("task '{task_id}' references unknown artifact '{artifact}'")]
    UnknownArtifactRef { task_id: String, artifact: String },
    #[error(
        "task '{task_id}' references artifact '{artifact}' produced by '{producer}', which is not an upstream dependency"
    )]
    NonAncestorArtifactRef {
        task_id: String,
        artifact: String,
        producer: String,
    },
    #[error("multiple validation errors:\n{}", .0.iter().map(|e| format!("  - {e}")).collect::<Vec<_>>().join("\n"))]
    Multiple(Vec<ValidationError>),
}

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("unclosed template placeholder starting at byte {0}")]
    UnclosedPlaceholder(usize),
    #[error("empty template placeholder at byte {0}")]
    EmptyPlaceholder(usize),
    #[error("unknown template expression '{0}'")]
    UnknownExpression(String),
    #[error("missing variable '{0}'")]
    MissingVariable(String),
    #[error("missing upstream task output for '{0}'")]
    MissingTaskOutput(String),
    #[error("task '{task_id}' output is not valid JSON (needed for '{path}')")]
    TaskOutputNotJson { task_id: String, path: String },
    #[error("json path '{path}' not found in output of task '{task_id}'")]
    JsonPathNotFound { task_id: String, path: String },
    #[error("missing artifact '{0}'")]
    MissingArtifact(String),
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("no runner registered for agent kind '{0}'")]
    RunnerNotFound(String),
    #[error("failed to spawn process '{command}': {source}")]
    SpawnFailed {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("process exited with non-zero code {code}: {stderr}")]
    NonZeroExit {
        code: i32,
        stdout: String,
        stderr: String,
    },
    #[error("task timed out after {timeout_secs}s")]
    Timeout { timeout_secs: u64 },
    #[error("task cancelled")]
    Cancelled,
    #[error("invalid output: {0}")]
    InvalidOutput(String),
    #[error("HTTP status {status}: {body}")]
    HttpStatus { status: u16, body: String },
    #[error("JSON-RPC error {code}: {message}")]
    JsonRpc { code: i64, message: String },
    #[error("agent execution failed: {0}")]
    Execution(String),
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("run '{0}' not found")]
    RunNotFound(String),
    #[error("run prefix '{prefix}' is ambiguous; matches: {matches:?}")]
    AmbiguousRunPrefix {
        prefix: String,
        matches: Vec<String>,
    },
    #[error("no runs found in state directory '{0}'")]
    NoRunsFound(PathBuf),
    #[error("failed to serialize/deserialize store file '{path}': {source}")]
    Serde {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("store I/O error on '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_mapping() {
        assert_eq!(
            VeritasError::ExecutionFailed { failed_tasks: 1 }.exit_code(),
            1
        );
        assert_eq!(VeritasError::Agent(AgentError::Cancelled).exit_code(), 1);
        assert_eq!(
            VeritasError::Validation(ValidationError::EmptyTasks).exit_code(),
            2
        );
        assert_eq!(
            VeritasError::Template(TemplateError::MissingVariable("x".into())).exit_code(),
            2
        );
        assert_eq!(
            VeritasError::Store(StoreError::RunNotFound("x".into())).exit_code(),
            3
        );
        assert_eq!(
            VeritasError::Io(std::io::Error::other("boom")).exit_code(),
            3
        );
        assert_eq!(
            VeritasError::Cancelled {
                reason: "sig".into()
            }
            .exit_code(),
            130
        );
    }

    #[test]
    fn multiple_errors_are_listed() {
        let e = ValidationError::Multiple(vec![
            ValidationError::EmptyTasks,
            ValidationError::DuplicateTaskId("a".into()),
        ]);
        let s = e.to_string();
        assert!(s.contains("  - workflow must contain"));
        assert!(s.contains("  - duplicate task id 'a'"));
    }
}
