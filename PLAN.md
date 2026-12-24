# `veritas` 아키텍처 및 상세 설계 문서 (`PLAN.md`)

> **대상 프로젝트**: `veritas` — Rust 기반 경량 에이전트 오케스트레이션 CLI / 라이브러리  
> **작업 디렉토리**: `/Users/youdong-yoon/workspace/veritas`  
> **타겟 툴체인**: `rustc 1.100.1` / `cargo 1.100.1` (Rust 2024 Edition, macOS 로컬 환경)  
> **문서 목적**: 구현 워커가 추가 의사결정 없이 즉시 크레이트 초기화·구현·빌드·테스트를 수행할 수 있도록 모듈 경계, 데이터 모델, 트레이트, 에러 타입, CLI 계약, 동시성/영속성 설계 및 작업 분해를 명세한다.

---

## 1. 프로젝트 개요 및 디렉토리 선정 근거

### 1.1 목표
`veritas`는 선언적 워크플로우 정의(JSON/YAML/TOML)를 받아 **DAG(Directed Acyclic Graph) 기반 병렬 태스크 스케줄링**, **다양한 에이전트 실행기(`ProcessAgent`, `HttpLlmAgent`, `SubprocessJsonRpcAgent`, `MockAgent`) 추상화**, **동시성 제한·재시도·타임아웃·우아한 종료·재개(`resume`)**, **로컬 영속 상태 및 이벤트 로그 기록**을 단일 경량 바이너리로 제공하는 Rust 오케스트레이터다.

### 1.2 독립 프로젝트(`/Users/youdong-yoon/workspace/veritas`) 설계 근거
`veritas`를 독립된 Rust 오케스트레이터 프로젝트로 유지하는 이유는 다음과 같다.

1. **단일 책임 원칙(SRP) 및 도메인 격리**: `veritas`는 범용 에이전트 워크플로우 실행 엔진으로, 특정 애플리케이션 도메인 코드나 런타임에 종속되지 않는다.
2. **빠른 컴파일 및 피드백 루프**: 최소 의존성의 단일 Rust 크레이트로 유지하여 `cargo check`/`cargo test`/`cargo clippy` 빌드 시간을 수 초~수십 초 수준으로 최소화한다.
3. **독립된 배포·버저닝·CI 생명주기**: 정적 단일 바이너리(`veritas`)로 빌드·설치하거나 타 프로젝트에서 라이브러리 크레이트로 재사용하기 용이하다.
4. **안전한 병렬 워커 개발**: 독립 Git 저장소와 격리된 `.veritas/` 상태 디렉토리를 가져 구현/테스트 워커가 타 저장소 작업과 충돌하지 않는다.

### 1.3 비목표 (현재 범위 외)
- 분산 멀티노드 스케줄러, 외부 DB(PostgreSQL/Redis), HTTP API 서버, Web UI.
- 복잡한 템플릿 엔진(조건문/반복문, Handlebars/Tera 등) — 경량 `{{...}}` 치환 엔진으로 제한.
- 동적 그래프 재구성(실행 중 새 태스크 추가).

---

## 2. 전체 아키텍처

```mermaid
flowchart TD
    CLI["CLI Layer (clap)<br/>init / validate / run / resume / status / list"]
    Model["Workflow & Run Models<br/>(serde JSON / YAML / TOML)"]
    DAG["DAG Validator & Planner<br/>(Kahn Topo Sort, Cycle DFS, Layers)"]
    Tpl["Template Engine<br/>({{vars}}, {{tasks.id.output/json}})"]
    Orch["Orchestrator / Scheduler<br/>(JoinSet + Semaphore + Retry + Timeout + Cancel)"]
    Bus["EventBus<br/>(Durable Sink + broadcast channel)"]
    Store["RunStore<br/>(.veritas/runs/&lt;run_id&gt;/ state.json, events.jsonl, outputs/)"]
    Reg["AgentRegistry"]
    Proc["ProcessAgent<br/>(tokio::process::Command)"]
    Http["HttpLlmAgent<br/>(OpenAI-compatible HTTP)"]
    Rpc["SubprocessJsonRpcAgent<br/>(JSON-RPC 2.0 stdio)"]
    Mock["MockAgent<br/>(Deterministic Test Runner)"]

    CLI --> Model
    CLI --> DAG
    CLI --> Orch
    CLI --> Store
    Orch --> DAG
    Orch --> Tpl
    Orch --> Bus
    Orch --> Store
    Orch --> Reg
    Bus --> Store
    Reg --> Proc
    Reg --> Http
    Reg --> Rpc
    Reg --> Mock
```

### 핵심 설계 원칙
- **라이브러리 우선 구조 (`src/lib.rs` + 얇은 `src/main.rs`)**: 모든 오케스트레이션 로직은 `veritas` 라이브러리로 노출하고, `main.rs`는 CLI 파싱·로깅 초기화·종료 코드 매핑만 담당한다.
- **결정론적 스케줄링 및 테스트 가능성**: 동일 DAG와 `MockAgent` 조합에서 실행 순서(동일 레벨 내 선언 순서 우선), 재시도 백오프, 상태 전이가 결정론적으로 검증 가능해야 한다.
- **크래시 안전 영속성**: `state.json`은 임시 파일 기록 후 원자적 `rename`으로 갱신하며, `events.jsonl`은 `EventBus::publish` 시점에 영속 싱크에 먼저 flush한 뒤 live 구독자에게 브로드캐스트한다.
- **최소 의존성**: `tokio`는 `full` 대신 필요한 피처만 명시적으로 활성화한다.

---

## 3. 크레이트 및 모듈 구조

### 3.1 `Cargo.toml` 의존성 구성
단일 패키지(lib + bin)로 구성하며 Rust 2024 에디션을 사용한다.

```toml
[package]
name = "veritas"
version = "0.1.0"
edition = "2024"
rust-version = "1.85"
description = "Lightweight Rust agent orchestration CLI and library"

[dependencies]
async-trait = "0.1"
chrono = { version = "0.4", features = ["serde", "clock"] }
clap = { version = "4", features = ["derive", "env"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
serde_yaml_ng = "0.10"
thiserror = "2"
tokio = { version = "1", features = ["rt-multi-thread", "macros", "process", "sync", "time", "signal", "io-util", "fs", "net"] }
toml = "0.8"
reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "fmt"] }
uuid = { version = "1", features = ["v4", "serde"] }

[dev-dependencies]
tempfile = "3"
```

> **의존성 선정 노트**:
> - 워크플로우 포맷은 JSON을 기본으로 하되 YAML(`serde_yaml_ng`)과 TOML(`toml`) 입력도 지원한다.
> - `reqwest`(rustls)를 통해 외부 네이티브 TLS 의존성 없이 `HttpLlmAgent`(OpenAI-compatible HTTP API)를 지원한다.
> - `async-trait`은 `Arc<dyn AgentRunner>` 기반 동적 디스패치를 간결하고 안전하게 유지하기 위해 포함한다.
> - 취소 토큰은 `tokio-util`을 추가하는 대신 `tokio::sync::watch` 기반 경량 `CancelToken`(약 30줄)으로 구현한다.
> - CLI 통합 테스트는 `std::process::Command::new(env!("CARGO_BIN_EXE_veritas"))`과 `tempfile`만 사용해 추가 테스트 프레임워크 의존성을 배제한다.

### 3.2 디렉토리 및 모듈 경계

```text
/Users/youdong-yoon/workspace/veritas/
├── Cargo.toml
├── PLAN.md
├── src/
│   ├── lib.rs              # 공개 모듈 및 핵심 타입 re-export
│   ├── main.rs             # 바이너리 진입점 (tracing 초기화, tokio runtime, ExitCode 매핑)
│   ├── error.rs            # 도메인별 에러 타입 (thiserror) 및 종료 코드 매핑
│   ├── cancel.rs           # tokio::sync::watch 기반 CancelToken
│   ├── model.rs            # Workflow, TaskSpec, AgentConfig, RunState, TaskState 등 데이터 모델
│   ├── template.rs         # {{...}} 템플릿 파서, 정적 참조 검증, 런타임 렌더링
│   ├── dag.rs              # DAG 검증(사이클/참조/에이전트/템플릿), 위상 정렬, 레이어 계산
│   ├── event.rs            # RunEvent, EventEnvelope, EventSink 트레이트, EventBus
│   ├── store.rs            # RunStore (.veritas/runs/<run_id>/ 파일 저장/조회/접두사 매칭)
│   ├── agent/
│   │   ├── mod.rs          # AgentRunner 트레이트, AgentRequest/Response, AgentRegistry
│   │   ├── process.rs      # ProcessAgent (로컬 CLI/스크립트 프로세스 실행기)
│   │   ├── http_llm.rs     # HttpLlmAgent (OpenAI-compatible / Anthropic HTTP LLM 실행기)
│   │   ├── jsonrpc.rs      # SubprocessJsonRpcAgent (JSON-RPC 2.0 stdio 실행기)
│   │   └── mock.rs         # MockAgent (결정론적 테스트 및 dry-test용 실행기)
│   ├── orchestrator.rs     # Orchestrator, 스케줄러 루프, Semaphore 동시성, 재시도/타임아웃/취소
│   └── cli/
│       ├── mod.rs          # clap Args/Commands 정의 및 서브커맨드 디스패치
│       ├── init.rs         # 샘플 워크플로우(veritas.workflow.json) 생성 로직
│       └── output.rs       # 사람용 출력(테이블/진행 로그) 및 --json 출력 포매터
└── tests/
    ├── orchestrator_integration.rs  # MockAgent & ProcessAgent 기반 오케스트레이터 통합 테스트
    └── cli_e2e.rs                   # 바이너리 실행 기반 CLI E2E 테스트
```

### 3.3 모듈 의존 방향 (단방향 계층 유지)
- **L0 (기초)**: `error`, `cancel`, `model`
- **L1 (순수 로직)**: `template` → (`error`, `model`), `dag` → (`error`, `model`, `template`)
- **L2 (인프라/추상화)**: `event` → (`error`, `model`), `store` → (`error`, `model`, `event`), `agent` → (`error`, `cancel`, `model`)
- **L3 (엔진)**: `orchestrator` → (`error`, `cancel`, `model`, `template`, `dag`, `event`, `store`, `agent`)
- **L4 (인터페이스)**: `cli` → (`orchestrator`, `dag`, `store`, `agent`, `model`, `error`)

> 순환 모듈 의존은 금지한다. `dag`와 `template`은 I/O 없는 순수 함수 중심으로 작성해 단위 테스트를 초고속으로 유지한다.

---

## 4. 핵심 데이터 모델 (`src/model.rs`)

모든 모델은 `Serialize`, `Deserialize`, `Debug`, `Clone`을 파생하며 JSON 직렬화 필드는 `snake_case`로 통일한다.

### 4.1 타입 별칭 및 식별자 규칙
```rust
pub type RunId = String;   // 형식: "YYYYMMDD-HHMMSS-<8hex>" (예: "20261224-034500-a1b2c3d4")
pub type TaskId = String;  // 허용 문자: ASCII [A-Za-z0-9_-], 길이 1..=64
```
- `RunId`는 UTC 타임스탬프 접두사와 UUIDv4 앞 8자리(소문자 hex)를 결합해 생성한다. 파일시스템 정렬만으로도 시간순 파악이 가능하며 충돌 가능성이 극히 낮다.

### 4.2 워크플로우 정의 모델
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workflow {
    #[serde(default = "default_workflow_version")]
    pub version: String, // MVP에서는 "1"만 허용
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub defaults: WorkflowDefaults,
    #[serde(default)]
    pub agents: BTreeMap<String, AgentConfig>,
    pub tasks: Vec<TaskSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDefaults {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,        // 기본값: 4
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,         // 기본값: 300
    #[serde(default)]
    pub retry: RetryPolicy,
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub fail_fast: bool,           // 기본값: false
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
        max_output_bytes: usize,   // 기본값: 1_048_576 (1 MiB)
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    Mock {
        #[serde(default)]
        output: String,
        #[serde(default)]
        stderr: String,
        #[serde(default)]
        exit_code: i32,            // 기본값: 0
        #[serde(default)]
        delay_ms: u64,             // 기본값: 0
        #[serde(default)]
        fail_times: u32,           // 처음 N회 시도 실패 후 성공 시뮬레이션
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
    },
    #[serde(rename = "subprocess_jsonrpc")]
    SubprocessJsonRpc {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default = "default_jsonrpc_method")]
        method: String,            // 기본값: "task/execute"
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    #[default]
    Text,  // stdout 텍스트 그대로 사용; 유효한 JSON 객체/배열이면 json_output에 best-effort 파싱
    Json,  // stdout이 반드시 유효한 JSON이어야 하며, 파싱 실패 시 AgentError::InvalidOutput 반환
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: TaskId,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,          // 미지정 시 defaults.agent 사용
    #[serde(default)]
    pub depends_on: Vec<TaskId>,
    #[serde(default)]
    pub prompt: Option<String>,         // 템플릿 렌더링 후 stdin 또는 {{prompt}} 치환에 전달
    #[serde(default)]
    pub args: Option<Vec<String>>,      // 지정 시 ProcessAgent의 기본 args 뒤에 추가(또는 대체 정책 명시)
    #[serde(default)]
    pub env: BTreeMap<String, String>,  // defaults.env -> agent.env -> task.env 순으로 병합
    #[serde(default)]
    pub working_dir: Option<PathBuf>,   // task -> agent -> defaults -> workflow 파일 디렉토리 순 우선
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub retry: Option<RetryPolicy>,
    #[serde(default)]
    pub allow_failure: bool,            // true면 실패해도 후속 태스크를 skip하지 않고 전체 런 실패 유발 안 함
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryPolicy {
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,              // 기본값: 1 (>= 1, 1이면 재시도 없음)
    #[serde(default = "default_backoff_ms")]
    pub backoff_ms: u64,                // 기본값: 500
    #[serde(default = "default_max_backoff_ms")]
    pub max_backoff_ms: u64,            // 기본값: 30_000
    #[serde(default = "default_backoff_multiplier")]
    pub backoff_multiplier: f64,        // 기본값: 2.0 (>= 1.0)
    #[serde(default = "default_retry_conditions")]
    pub retry_on: Vec<RetryCondition>,  // 기본값: [NonZeroExit, Timeout, ExecutionError]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryCondition {
    NonZeroExit,
    Timeout,
    ExecutionError,
    InvalidOutput,
}
```

> **`TaskSpec.args` 병합 규칙 (명확화)**: `AgentConfig::Process.args`가 기본 인자 목록이며, `TaskSpec.args`가 `Some(extra)`로 지정되면 **기본 `args` 뒤에 그대로 추가(append)**된다. 이를 통해 `"sh": { command: "sh", args: ["-c"] }` 같은 공용 에이전트 정의에 태스크별 스크립트 인자 `["echo hello"]`를 깔끔하게 결합할 수 있다.

### 4.3 런타임 상태 모델 (`state.json`)
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
    Cancelled,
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
    pub task_order: Vec<TaskId>, // 위상 정렬 순서 보존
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
    pub output_preview: Option<String>,      // 최대 4 KiB 미리보기
    pub stdout_path: Option<PathBuf>,        // .veritas/runs/<run_id>/outputs/<task_id>.stdout
    pub stderr_path: Option<PathBuf>,        // .veritas/runs/<run_id>/outputs/<task_id>.stderr
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub skip_reason: Option<String>,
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

/// 인메모리에서 후속 태스크 템플릿 렌더링에 전달되는 업스트림 출력
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskOutput {
    pub output: String,
    pub stderr: String,
    pub json_output: Option<serde_json::Value>,
    pub exit_code: i32,
}
```

### 4.4 워크플로우 JSON 예시 (`veritas init` 생성 포맷 기준)
```json
{
  "version": "1",
  "name": "sample-pipeline",
  "description": "Gather context, run two parallel analyses, and summarize",
  "vars": {
    "topic": "veritas"
  },
  "defaults": {
    "agent": "shell",
    "concurrency": 4,
    "timeout_secs": 60,
    "retry": {
      "max_attempts": 2,
      "backoff_ms": 200
    }
  },
  "agents": {
    "shell": {
      "type": "process",
      "command": "sh",
      "args": ["-c"],
      "output_mode": "text"
    }
  },
  "tasks": [
    {
      "id": "gather",
      "description": "Collect initial metadata",
      "args": ["printf '{\"project\":\"%s\",\"status\":\"ready\"}' \"{{vars.topic}}\""]
    },
    {
      "id": "analyze_a",
      "depends_on": ["gather"],
      "args": ["echo \"Branch A received: {{tasks.gather.json.project}}\""]
    },
    {
      "id": "analyze_b",
      "depends_on": ["gather"],
      "args": ["echo \"Branch B status: {{tasks.gather.json.status}}\""]
    },
    {
      "id": "summarize",
      "depends_on": ["analyze_a", "analyze_b"],
      "prompt": "A={{tasks.analyze_a.output}} | B={{tasks.analyze_b.output}}",
      "args": ["cat"]
    }
  ]
}
```

---

## 5. 트레이트 인터페이스 및 에러 설계

### 5.1 에러 타입 (`src/error.rs`)
`thiserror`를 사용해 계층별 에러를 정의하고, CLI 종료 코드를 일관되게 매핑한다.

```rust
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

#[derive(Debug, thiserror::Error)]
pub enum ValidationError {
    #[error("unsupported workflow version '{0}' (expected '1')")]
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
    CycleDetected(String), // 예: "a -> b -> c -> a"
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
    #[error("task '{task_id}' references task '{referenced}' in template, but '{referenced}' is not an upstream dependency")]
    NonAncestorTaskRef { task_id: String, referenced: String },
    #[error("invalid workflow definition: {0}")]
    InvalidWorkflow(String),
    #[error("unsupported workflow format for '{path}' (extension '{extension}'); expected .json, .toml, .yaml, or .yml")]
    UnsupportedFormat { path: PathBuf, extension: String },
    #[error("cannot resume run '{run_id}': {reason}")]
    CannotResume { run_id: String, reason: String },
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
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("no runner registered for agent kind '{0}'")]
    RunnerNotFound(String),
    #[error("failed to spawn process '{command}': {source}")]
    SpawnFailed { command: String, #[source] source: std::io::Error },
    #[error("process exited with non-zero code {code}: {stderr}")]
    NonZeroExit { code: i32, stdout: String, stderr: String },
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
    AmbiguousRunPrefix { prefix: String, matches: Vec<String> },
    #[error("no runs found in state directory '{0}'")]
    NoRunsFound(PathBuf),
    #[error("failed to serialize/deserialize store file '{path}': {source}")]
    Serde { path: PathBuf, #[source] source: serde_json::Error },
    #[error("store I/O error on '{path}': {source}")]
    Io { path: PathBuf, #[source] source: std::io::Error },
}
```

#### CLI 종료 코드 매핑 (`VeritasError::exit_code(&self) -> u8`)
| 종료 코드 | 의미 | 해당 에러 |
|---|---|---|
| `0` | 정상 완료 | `Ok(_)` |
| `1` | 워크플로우 실행 실패 | `ExecutionFailed`, `Agent(_)` |
| `2` | 정의/검증/템플릿/CLI 인자 오류 | `Validation(_)`, `Template(_)`, `clap` 파싱 오류 |
| `3` | 저장소/파일 I/O 오류 | `Store(_)`, `Io(_)` |
| `130` | 사용자/시그널 취소 (`SIGINT`/`SIGTERM`) | `Cancelled` |

### 5.2 취소 토큰 (`src/cancel.rs`)
```rust
#[derive(Clone, Debug)]
pub struct CancelToken {
    tx: Arc<tokio::sync::watch::Sender<bool>>,
    rx: tokio::sync::watch::Receiver<bool>,
}

impl CancelToken {
    pub fn new() -> Self;
    pub fn cancel(&self);
    pub fn is_cancelled(&self) -> bool;
    pub async fn cancelled(&self); // watch::Receiver::changed() 루프로 true가 될 때까지 대기
}
```

### 5.3 `AgentRunner` 트레이트 및 레지스트리 (`src/agent/mod.rs`)
```rust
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

impl AgentRegistry {
    pub fn with_defaults() -> Self; // "process", "mock", "http_llm", "subprocess_jsonrpc" 등록
    pub fn register(&mut self, runner: Arc<dyn AgentRunner>);
    pub fn get(&self, kind: &str) -> Option<Arc<dyn AgentRunner>>;
}
```

#### `ProcessAgent` 동작 명세 (`src/agent/process.rs`)
1. `AgentConfig::Process`를 추출한다 (다른 타입이면 `AgentError::Execution`).
2. 최종 인자 구성: `config.args` + `req.extra_args`. 각 인자에 `{{prompt}}` 문자열이 있으면 `req.prompt.unwrap_or_default()`로 치환한다.
3. 환경 변수 주입: 프로세스 환경에 `req.env`와 다음 표준 메타 변수를 추가한다.
   - `VERITAS_RUN_ID`, `VERITAS_WORKFLOW_NAME`, `VERITAS_TASK_ID`, `VERITAS_ATTEMPT`
4. `tokio::process::Command::new(&config.command)` 구성:
   - `.args(&final_args)`
   - `.current_dir(&req.working_dir)`
   - `.envs(&env_map)`
   - `.stdin(Stdio::piped())`, `.stdout(Stdio::piped())`, `.stderr(Stdio::piped())`
   - `.kill_on_drop(true)`
5. `stdin` 전달: `config.stdin_template`이 지정되어 있으면 렌더링된 `stdin_template`을, 그렇지 않고 `req.prompt`가 있으면 `req.prompt`를 비동기로 기록한 뒤 `drop(stdin)`으로 EOF를 전달한다. 둘 다 없으면 즉시 `stdin`을 닫는다.
6. `stdout`/`stderr` 병렬 수집: 각 스트림을 `tokio::spawn` 태스크로 읽어 `max_output_bytes`까지 버퍼에 저장하고 초과분은 드레인(파이프 블로킹 방지)하며 잘림 메타데이터(`stdout_truncated: true`)를 기록한다.
7. 타임아웃 및 취소 제어:
   ```rust
   tokio::select! {
       res = child.wait() => { /* 정상 종료 처리 */ }
       _ = tokio::time::sleep(req.timeout) => {
           let _ = child.kill().await;
           let _ = child.wait().await;
           return Err(AgentError::Timeout { timeout_secs: req.timeout.as_secs() });
       }
       _ = cancel.cancelled() => {
           let _ = child.kill().await;
           let _ = child.wait().await;
           return Err(AgentError::Cancelled);
       }
   }
   ```
8. 종료 코드 검사:
   - `code != 0` → `Err(AgentError::NonZeroExit { code, stdout, stderr })`
   - `code == 0`:
     - `OutputMode::Json`: `serde_json::from_str(&stdout)` 실패 시 `Err(AgentError::InvalidOutput(...))`
     - `OutputMode::Text`: `stdout.trim()`이 유효한 JSON 객체/배열이면 `json_output = Some(v)`(best-effort), 아니면 `None`.

#### `MockAgent` 동작 명세 (`src/agent/mock.rs`)
- 두 가지 모드를 모두 지원한다.
  1. **선언적 `AgentConfig::Mock` 실행**: 워크플로우 JSON의 `output`, `stderr`, `exit_code`, `delay_ms`, `fail_times`를 그대로 시뮬레이션 (호출별 `attempt <= fail_times`이면 `NonZeroExit` 반환). `delay_ms` 대기 중에도 `cancel.cancelled()`에 즉시 응답한다.
  2. **프로그래밍 테스트용 스크립트 모드**:
     - `MockAgent::new()`
     - `.with_task_outcomes(task_id, Vec<MockOutcome>)` (시도 순서대로 pop; 재시도 후 성공, 타임아웃, 취소 테스트 용이)
     - `.with_handler(Arc<dyn Fn(&AgentRequest) -> MockOutcome + Send + Sync>)`
     - `.recorded_requests() -> Vec<AgentRequest>` (호출 순서, 동시 실행 수, 렌더링 결과 단언용)
     - `.max_concurrent_observed() -> usize` (내부 `AtomicUsize`로 동시성 제한 준수 여부를 테스트에서 직접 단언!)

---

## 6. 템플릿 엔진 및 DAG 검증 설계

### 6.1 템플릿 엔진 (`src/template.rs`)
외부 크레이트 없이 단일 패스 스캐너로 `{{ ... }}` 표현식을 파싱·렌더링한다.

#### 지원 표현식
| 표현식 | 의미 |
|---|---|
| `{{workflow.name}}` | 워크플로우 이름 |
| `{{run.id}}` | 현재 실행 ID |
| `{{task.id}}` | 현재 태스크 ID |
| `{{vars.<key>}}` | `workflow.vars` + CLI `--var key=val` 병합 결과 |
| `{{tasks.<dep_id>.output}}` | 선행 태스크 `dep_id`의 `stdout`에서 끝 개행을 제거한 문자열(`output.trim_end_matches(['\r', '\n'])`). 셸 인자 치환 시 의도치 않은 개행 깨짐을 방지한다 |
| `{{tasks.<dep_id>.json}}` | 선행 태스크의 `json_output` 전체 JSON 문자열 |
| `{{tasks.<dep_id>.json.<dot.path>}}` | 선행 태스크의 `json_output`에서 점(`.`) 경로 탐색. 문자열이면 따옴표 없이 값만, 그 외 JSON 값이면 compact JSON 문자열로 치환 |
| `{{tasks.<dep_id>.exit_code}}` | 선행 태스크의 종료 코드 문자열 |
| `{{prompt}}` | `ProcessAgent`의 `args`에서만 허용되는 예약 토큰 (정적 검증에서 허용 처리) |

#### 공개 API
```rust
pub fn validate_template(input: &str, allow_prompt_token: bool) -> Result<Vec<TaskId>, TemplateError>;
pub fn render_template(input: &str, ctx: &TemplateContext<'_>) -> Result<String, TemplateError>;
```
- `validate_template`은 문법 오류를 검출함과 동시에 참조된 모든 `dep_id` 목록을 반환해 `DagValidator`가 **조상(ancestor) 여부**를 정적으로 검증할 수 있게 한다.

### 6.2 DAG 검증 및 실행 계획 (`src/dag.rs`)
```rust
#[derive(Debug, Clone)]
pub struct ExecutionPlan {
    pub topological_order: Vec<TaskId>,
    pub layers: Vec<Vec<TaskId>>,                   // 병렬 실행 가능한 레벨 단위 (dry-run 표시용)
    pub dependencies: HashMap<TaskId, Vec<TaskId>>, // task -> direct deps
    pub dependents: HashMap<TaskId, Vec<TaskId>>,   // task -> direct children
    pub ancestors: HashMap<TaskId, HashSet<TaskId>>,// task -> all transitive deps
    pub task_map: HashMap<TaskId, TaskSpec>,
}

pub fn validate_and_plan(workflow: &Workflow, cli_vars: &BTreeMap<String, String>) -> Result<ExecutionPlan, ValidationError>;
```

#### 검증 규칙 체크리스트 (가능한 오류를 수집해 `ValidationError::Multiple`로 일괄 보고)
1. `workflow.version == "1"` 확인.
2. `workflow.tasks`가 비어 있지 않은지 확인.
3. `workflow.defaults.concurrency >= 1`, `timeout_secs >= 1`, `retry.max_attempts >= 1`, `retry.backoff_multiplier >= 1.0` 확인.
4. 각 `TaskSpec`:
   - `id` 유효성(`[A-Za-z0-9_-]`, 1..=64자) 및 중복 검사.
   - `depends_on` 자기 참조(`SelfDependency`) 및 미존재 태스크(`UnknownDependency`) 검사.
   - 해석된 에이전트(`task.agent.or(defaults.agent)`) 존재 및 `workflow.agents` 등록 여부 검사.
   - 태스크별 `timeout_secs`, `retry` 유효성 검사.
5. **사이클 검출 (Kahn's Algorithm + DFS 경로 추출)**:
   - 진입 차수(`in_degree`) 0인 노드를 원래 `tasks` 선언 순서로 큐에 넣어 위상 정렬 수행.
   - 처리된 노드 수 < 전체 태스크 수이면 잔여 서브그래프에서 DFS로 정확한 순환 경로(`"a -> b -> c -> a"`)를 추출해 `ValidationError::CycleDetected` 반환.
6. **레벨(`layers`) 및 조상 집합(`ancestors`) 계산**:
   - 위상 순서대로 `layer[u] = max(layer[dep] + 1)` (의존성 없으면 `0`).
   - `ancestors[u] = union(dep, ancestors[dep])`.
7. **템플릿 정적 검증**:
   - 각 태스크의 `prompt`, `args`, `env` 값 및 해당 에이전트의 `stdin_template`/`args`를 `validate_template`으로 검사.
   - 추출된 `tasks.<ref_id>.*`가 `ancestors[task_id]`에 포함되지 않으면 `ValidationError::NonAncestorTaskRef` 반환.
   - `vars.<key>`가 `workflow.vars ∪ cli_vars`에 존재하지 않으면 `ValidationError::InvalidTemplate(MissingVariable)` 반환 (실행 전 조기 실패).

---

## 7. 동시성, 스케줄링, 재시도, 취소 및 상태 저장 설계

### 7.1 `EventBus` 및 `RunStore` (`src/event.rs`, `src/store.rs`)

#### 디렉토리 레이아웃 (`.veritas/runs/<run_id>/`)
```text
.veritas/
└── runs/
    └── 20261224-034500-a1b2c3d4/
        ├── workflow.json        # 실행 시점의 워크플로우 스냅샷
        ├── state.json           # 최신 실행 상태 (atomic tmp + rename)
        ├── events.jsonl         # append-only 구조화 이벤트 로그 (1줄 = 1 JSON)
        └── outputs/
            ├── gather.stdout
            ├── gather.stderr
            └── ...
```

#### 이벤트 스키마 (`src/event.rs`)
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub run_id: RunId,
    pub event: RunEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    RunStarted {
        workflow_name: String,
        total_tasks: usize,
        concurrency: usize,
        fail_fast: bool,
    },
    RunCancelling {
        reason: String,
    },
    RunFinished {
        status: RunStatus,
        duration_ms: u64,
        succeeded: usize,
        failed: usize,
        skipped: usize,
        cancelled: usize,
    },
    TaskQueued {
        task_id: TaskId,
    },
    TaskAttemptStarted {
        task_id: TaskId,
        attempt: u32,
        max_attempts: u32,
        agent: String,
    },
    TaskAttemptFailed {
        task_id: TaskId,
        attempt: u32,
        error: String,
        will_retry: bool,
        next_backoff_ms: Option<u64>,
    },
    TaskSucceeded {
        task_id: TaskId,
        attempt: u32,
        exit_code: i32,
        duration_ms: u64,
    },
    TaskFailed {
        task_id: TaskId,
        attempts: u32,
        error: String,
        allow_failure: bool,
    },
    TaskSkipped {
        task_id: TaskId,
        reason: String,
    },
    TaskCancelled {
        task_id: TaskId,
        reason: String,
    },
}
```

#### `EventBus` 내구성 보장 설계
- `broadcast::Sender` 단독 사용 시 느린 구독자에서 `Lagged`로 이벤트가 유실될 수 있다.
- 따라서 `EventBus`는 다음 2단계로 발행한다:
  1. `AtomicU64`로 `seq` 채번 후 `EventEnvelope` 생성.
  2. 등록된 **영속 싱크(`Option<Arc<dyn EventSink>>`, 기본값은 `RunStore`)**에 동기/비동기 `append_event(&envelope)` 및 flush 수행 (유실 0 보장).
  3. `broadcast::Sender<EventEnvelope>` (용량 1024)로 live 관찰자(CLI 진행 출력기, 테스트 리스너)에게 브로드캐스트.

#### `RunStore` 핵심 메서드 (`src/store.rs`)
```rust
pub struct RunStore {
    root_dir: PathBuf, // 기본값: ".veritas"
}

impl RunStore {
    pub fn new(root_dir: impl Into<PathBuf>) -> Self;
    pub fn init_run(&self, workflow: &Workflow, state: &RunState) -> Result<PathBuf, StoreError>;
    pub fn save_state(&self, state: &RunState) -> Result<(), StoreError>;          // state.json.tmp -> rename
    pub fn append_event(&self, envelope: &EventEnvelope) -> Result<(), StoreError>; // O_APPEND + flush
    pub fn save_task_output(&self, run_id: &str, task_id: &str, stdout: &str, stderr: &str) -> Result<(PathBuf, PathBuf), StoreError>;
    pub fn load_state(&self, run_id_or_prefix: &str) -> Result<RunState, StoreError>; // "latest" 및 접두사 매칭 지원
    pub fn load_events(&self, run_id: &str) -> Result<Vec<EventEnvelope>, StoreError>;
    pub fn list_runs(&self, status_filter: Option<RunStatus>, limit: usize) -> Result<Vec<RunState>, StoreError>;
}
```
- **원자적 `state.json` 갱신**: `<run_dir>/state.json.tmp.<pid>`에 쓰고 `flush()` 후 `std::fs::rename`으로 교체해 `veritas status`/`veritas list`가 반쯤 쓰인 JSON을 읽는 문제를 원천 차단한다.

### 7.2 `Orchestrator` / 스케줄러 설계 (`src/orchestrator.rs`)

```rust
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub run_id: Option<RunId>,
    pub workflow_path: Option<PathBuf>,
    pub concurrency: Option<usize>,
    pub fail_fast: Option<bool>,
    pub vars: BTreeMap<String, String>,
    pub base_working_dir: PathBuf,
}

pub struct Orchestrator {
    registry: Arc<AgentRegistry>,
    store: Arc<RunStore>,
}

impl Orchestrator {
    pub fn new(registry: Arc<AgentRegistry>, store: Arc<RunStore>) -> Self;
    pub async fn run(
        &self,
        workflow: &Workflow,
        options: RunOptions,
        cancel: CancelToken,
        event_tx_observer: Option<tokio::sync::mpsc::UnboundedSender<EventEnvelope>>,
    ) -> Result<RunState, VeritasError>;
}
```

#### 스케줄러 실행 알고리즘
1. **사전 검증 및 초기화**:
   - `validate_and_plan(workflow, &options.vars)` 실행.
   - `effective_concurrency = options.concurrency.unwrap_or(workflow.defaults.concurrency)` 검증 (`>= 1`).
   - `RunState` 생성(모든 태스크 `Pending`), `store.init_run()` 호출, `RunStarted` 발행, `state.status = Running` 저장.
2. **자료구조**:
   - `remaining_deps: HashMap<TaskId, usize>`: 각 태스크의 미완료 선행 의존성 수.
   - `ready_queue: VecDeque<TaskId>`: `remaining_deps == 0`인 태스크를 `plan.topological_order` 순서대로 적재.
   - `completed_outputs: HashMap<TaskId, TaskOutput>`: 완료된 태스크의 출력 저장.
   - `semaphore = Arc::new(tokio::sync::Semaphore::new(effective_concurrency))`.
   - `join_set: tokio::task::JoinSet<TaskExecutionResult>`.
3. **메인 이벤트 루프**:
   - **디스패치 조건**: `!cancel.is_cancelled()`이고 `ready_queue`가 비어 있지 않으며 `semaphore.try_acquire_owned()`(또는 실행 중인 태스크가 없을 때는 `acquire_owned().await`)로 permit을 획득할 수 있는 동안:
     - `ready_queue.pop_front()` → 태스크 상태를 `Running`으로 변경 및 `state.json` 저장.
     - 필요한 업스트림 출력 스냅샷(`upstream`)과 렌더링된 `AgentRequest`를 준비.
     - `join_set.spawn(...)`에 permit 소유권(`OwnedSemaphorePermit`)을 넘겨 실행. 태스크 종료 시 permit이 자동 반환(drop)된다.
   - **완료/취소 대기 (`tokio::select!`)**:
     - `Some(joined) = join_set.join_next()` 수신 시:
       - `TaskExecutionResult`에 따라 `TaskState` 갱신, `outputs/<task_id>.{stdout,stderr}` 저장, `state.json` 원자적 저장.
       - **성공 시**: `completed_outputs`에 출력 저장. 모든 직접 후속 태스크(`plan.dependents[id]`)의 `remaining_deps`를 1 감소시키고, 0이 되며 아직 `Pending`인 태스크를 `ready_queue`에 추가 (`TaskQueued` 발행).
       - **실패 시**:
         - `task.allow_failure == true`: 후속 태스크를 차단하지 않고 `remaining_deps`를 정상 감소시킨다(단, 실패 태스크의 출력은 빈/에러 상태로 등록하지 않으므로 후속 태스크 템플릿이 해당 출력을 참조하면 런타임 `MissingTaskOutput`으로 처리됨 — 정적 정책으로 `allow_failure: true`인 태스크는 후속 태스크가 `tasks.<id>.output`을 참조할 때 주의가 필요함을 문서화).
         - `task.allow_failure == false`:
           - BFS/DFS로 해당 태스크의 모든 후손(descendants) 중 `Pending` 상태인 태스크를 즉시 `TaskStatus::Skipped`로 전이하고 `TaskSkipped` 이벤트를 발행하며 `ready_queue`에서도 제거한다.
           - `fail_fast == true`이면 `cancel.cancel()`을 호출하고 `RunCancelling { reason: "fail_fast triggered by task '<id>'" }`를 발행한다.
     - `_ = cancel.cancelled()` 수신 시 (최초 1회):
       - `RunCancelling` 발행.
       - 아직 시작되지 않은 모든 `Pending` 태스크(및 `ready_queue`)를 `TaskStatus::Cancelled`로 전이하고 `TaskCancelled` 발행.
       - 실행 중인 `join_set` 태스크들이 취소를 감지해 자식 프로세스를 `kill().await`하고 종료할 때까지 최대 **5초(shutdown grace period)** 대기 후 잔여 태스크는 `join_set.abort_all()`로 강제 정리.
   - **종료 조건**: `join_set.is_empty()`이고 (`ready_queue.is_empty()` 또는 `cancel.is_cancelled()`).
4. **최종 상태 판정**:
   - `cancel.is_cancelled()`이고 외부 취소(fail_fast가 아닌 시그널 취소)이면 `RunStatus::Cancelled`.
   - `allow_failure == false`인 태스크 중 `Failed`가 1개 이상이면 `RunStatus::Failed`.
   - 그 외 모든 경우 `RunStatus::Succeeded`.
   - `state.finished_at`, `duration_ms` 기록 → `store.save_state(&state)` → `RunFinished` 이벤트 발행.

#### 태스크 단위 재시도 및 타임아웃 로직
- **Permit 보유 정책**: 태스크가 세마포어 permit을 보유한 상태에서 재시도 루프를 수행한다(구현 단순성·동시 태스크 상한 보장·결정론적 테스트 용이). 백오프 대기 중 `cancel.cancelled()`가 발생하면 즉시 대기 중단 후 `Cancelled`로 반환한다.
- **재시도 가능 판정**:
  - `AgentError::Timeout` → `RetryCondition::Timeout`
  - `AgentError::NonZeroExit` → `RetryCondition::NonZeroExit`
  - `AgentError::SpawnFailed | AgentError::Execution` → `RetryCondition::ExecutionError`
  - `AgentError::InvalidOutput` → `RetryCondition::InvalidOutput`
  - `AgentError::Cancelled` → **절대 재시도하지 않음**
- **지수 백오프 계산** (결정론적):
  ```rust
  pub fn compute_backoff_ms(policy: &RetryPolicy, failed_attempt: u32) -> u64 {
      let exp = failed_attempt.saturating_sub(1) as i32;
      let raw = (policy.backoff_ms as f64) * policy.backoff_multiplier.powi(exp);
      (raw.round() as u64).min(policy.max_backoff_ms)
  }
  ```

#### 우아한 종료 (CLI 시그널 처리)
- `veritas run` 실행 시 백그라운드 시그널 리스너 태스크가 `tokio::signal::ctrl_c()`(Unix에서는 `SIGTERM` 포함)를 감지하면 `CancelToken::cancel()`을 호출한다.
- `Orchestrator`는 진행 중인 자식 프로세스 종료 및 최종 `state.json` / `events.jsonl` flush 완료 후 `VeritasError::Cancelled`를 반환하며 프로세스는 종료 코드 `130`으로 종료한다.

---

## 8. CLI 스펙 (`src/cli/`)

### 8.1 전역 옵션
```text
veritas [GLOBAL OPTIONS] <COMMAND>

GLOBAL OPTIONS:
  --state-dir <PATH>   상태 저장 디렉토리 [default: .veritas, env: VERITAS_STATE_DIR]
  -v, --verbose        로그 상세도 증가 (-v: info, -vv: debug; 기본: warn, stderr 출력)
  --json               기계 판독 가능한 JSON을 stdout으로 출력 (모든 로그/진행 표시는 stderr로 분리)
  -h, --help
  -V, --version
```

> **출력 스트림 계약**: `--json` 활성화 시 `stdout`에는 오직 단일 유효 JSON 페이로드만 출력한다. `tracing` 로그와 사람이 읽는 진행 메시지는 항상 `stderr`로 출력해 파이프라인(`veritas run wf.json --json | jq .`)이 깨지지 않도록 보장한다.

### 8.2 서브커맨드 상세

#### 1) `veritas init [PATH]`
- **인자/옵션**:
  - `PATH`: 생성할 워크플로우 파일 경로 (기본값: `veritas.workflow.json`)
  - `--name <NAME>`: 워크플로우 이름 (기본값: `"sample-pipeline"`)
  - `--force`: 기존 파일 덮어쓰기 허용 (미지정 시 파일 존재하면 에러 반환, 종료 코드 `3`)
- **동작**: 4.4절의 4-태스크 병렬 파이프라인 샘플 JSON 파일을 생성하고 안내 메시지(또는 `--json` 결과 `{ "path": "...", "workflow_name": "..." }`)를 출력한다.

#### 2) `veritas validate <WORKFLOW>`
- **인자/옵션**:
  - `WORKFLOW`: 워크플로우 파일 경로 (`.json`, `.toml`, `.yaml`/`.yml`)
  - `--var <KEY=VALUE>` (반복 가능): 템플릿 변수 오버라이드
- **동작**: 확장자별 파싱 → `validate_and_plan()` 실행.
- **성공 출력**:
  - 일반 모드: 워크플로우 이름, 태스크 수, 에이전트 목록, 실행 레이어(`Layer 0: [gather]`, `Layer 1: [analyze_a, analyze_b]`, ...).
  - `--json` 모드: `{ "valid": true, "workflow_name": "...", "task_count": 4, "topological_order": [...], "layers": [[...]] }`.
- **실패 출력**: 구체적 검증 오류 목록 출력 후 종료 코드 `2`.

#### 3) `veritas run <WORKFLOW>`
- **인자/옵션**:
  - `WORKFLOW`: 워크플로우 파일 경로 (`.json`, `.toml`, `.yaml`/`.yml`)
  - `-c, --concurrency <N>`: 최대 동시 실행 태스크 수 (미지정 시 `workflow.defaults.concurrency`)
  - `--dry-run`: 실제 에이전트를 실행하거나 `.veritas/runs/`에 기록하지 않고 실행 계획(레이어, 해석된 에이전트, 타임아웃, 재시도 정책, 정적 템플릿 검증 결과)만 출력 후 종료 코드 `0`
  - `--fail-fast`: 첫 실패 시 즉시 나머지 태스크 취소
  - `--var <KEY=VALUE>` (반복 가능): `workflow.vars` 오버라이드
  - `--run-id <ID>`: 실행 ID 수동 지정 (테스트/외부 연동용)
- **동작**:
  - 일반 모드: `EventBus` 구독자로 태스크 시작/재시도/성공/실패/스킵을 `stderr`에 간결히 출력하고, 완료 후 최종 요약 테이블을 `stdout`에 출력.
  - `--json` 모드: 완료된 `RunState` JSON을 `stdout`에 출력.
- **종료 코드**: 성공 `0`, 실행 실패 `1`, 검증 실패 `2`, 저장소/파일 오류 `3`, 시그널 취소 `130`.

#### 4) `veritas status <RUN_ID>`
- **인자/옵션**:
  - `RUN_ID`: 전체 실행 ID, 고유 접두사(예: `20261224-0345`), 또는 최신 실행을 가리키는 `"latest"`
  - `--events`: `events.jsonl` 이벤트 타임라인도 함께 표시
- **동작**: `RunStore::load_state()`로 상태 조회 후 실행 메타데이터 및 태스크별 상태/시도 횟수/소요 시간/종료 코드/에러 테이블 출력 (`--json` 시 `state` + 선택적 `events` JSON 반환).

#### 5) `veritas resume <RUN_ID>`
- **인자/옵션**:
  - `RUN_ID`: 재개할 실행 ID, 고유 접두사, 또는 `"latest"`
  - `-c, --concurrency <N>`: 최대 동시 실행 태스크 수 오버라이드
  - `--fail-fast`: 첫 실패 시 즉시 나머지 태스크 취소
  - `--var <KEY=VALUE>` (반복 가능): 템플릿 변수 오버라이드
- **동작**: 저장된 `workflow.json`, `state.json`, `outputs/`를 복원해 이미 `Succeeded`인 태스크는 건너뛰고 `Failed`/`Cancelled`/`Skipped`/`Pending` 태스크부터 이어서 실행한다.

#### 6) `veritas list`
- **인자/옵션**:
  - `-n, --limit <N>`: 최대 출력 개수 (기본값: `20`)
  - `--status <STATUS>`: 상태 필터 (`pending|running|succeeded|failed|cancelled`)
- **동작**: `.veritas/runs/*/state.json`을 스캔해 `started_at` 내림차순으로 정렬 출력 (`RUN_ID`, `WORKFLOW`, `STATUS`, `TASKS(ok/total)`, `DURATION`, `STARTED_AT`). 저장소 디렉토리가 아직 없으면 빈 목록으로 정상 종료(`0`).

---

## 9. 작업 분해 (Task Breakdown) 및 완료 기준

구현 워커는 아래 의존 그래프에 따라 순차 또는 병렬로 구현을 진행할 수 있다.

```mermaid
flowchart LR
    T1["T1: 프로젝트 부트스트랩<br/>Cargo.toml, error, cancel, model"]
    T2["T2: 템플릿 & DAG 검증<br/>template.rs, dag.rs"]
    T3["T3: 에이전트 계층<br/>agent/mod, process, mock"]
    T4["T4: 이벤트 & 저장소<br/>event.rs, store.rs"]
    T5["T5: 오케스트레이터 엔진<br/>orchestrator.rs"]
    T6["T6: CLI 계층<br/>cli/, main.rs"]
    T7["T7: 통합/E2E 테스트 & 품질 검증<br/>tests/, clippy, smoke"]

    T1 --> T2
    T1 --> T3
    T1 --> T4
    T2 --> T5
    T3 --> T5
    T4 --> T5
    T5 --> T6
    T6 --> T7
```

> **병렬화 힌트**: `T1` 완료 후 `T2`, `T3`, `T4`는 서로 파일 충돌 없이 병렬 워커로 동시 구현 가능하다.

### 태스크별 상세 명세 및 Acceptance Criteria

| ID | 태스크 | 소유 파일 | 완료 기준 (Acceptance Criteria) |
|---|---|---|---|
| **T1** | 프로젝트 부트스트랩 및 코어 타입 | `Cargo.toml`, `src/lib.rs`, `src/error.rs`, `src/cancel.rs`, `src/model.rs` | - 3.1절 의존성으로 `cargo check` 통과<br>- 모든 데이터 모델 JSON 직렬화/역직렬화 라운드트립 단위 테스트 통과<br>- `VeritasError::exit_code()` 매핑 및 `CancelToken` 단위 테스트 통과 |
| **T2** | 템플릿 엔진 및 DAG 검증기 | `src/template.rs`, `src/dag.rs` | - `{{vars.*}}`, `{{tasks.<id>.output}}`, `{{tasks.<id>.json.<path>}}`, `{{workflow.name}}`, `{{run.id}}`, `{{task.id}}` 파싱/렌더링 구현<br>- 사이클 검출(정확한 순환 경로 포함), 중복 ID, 미존재 의존성, 비조상 템플릿 참조, 누락 변수/에이전트 검증 단위 테스트 모두 통과 |
| **T3** | `AgentRunner`, `ProcessAgent`, `MockAgent` | `src/agent/mod.rs`, `src/agent/process.rs`, `src/agent/mock.rs` | - `ProcessAgent`: stdout/stderr 캡처, stdin/prompt 전달, `VERITAS_*` 환경변수, `OutputMode::Json` 검증, 타임아웃 kill, 취소 kill, 출력 바이트 상한 처리<br>- `MockAgent`: 선언적 `AgentConfig::Mock` + 스크립트 결과 큐 + 호출 기록/최대 동시성 측정 지원<br>- 에이전트 단위 테스트 통과 |
| **T4** | `EventBus` 및 `RunStore` | `src/event.rs`, `src/store.rs` | - `EventBus`: 단조 증가 `seq`, 영속 `EventSink` 우선 flush + `broadcast` 전달<br>- `RunStore`: `workflow.json`, 원자적 `state.json`, append-only `events.jsonl`, `outputs/<task>.{stdout,stderr}` 저장<br>- `latest` 및 접두사 매칭(모호함 에러 포함), `list_runs` 필터/정렬 단위 테스트 통과 |
| **T5** | `Orchestrator` 및 스케줄러 | `src/orchestrator.rs` | - `Semaphore` 기반 동시성 상한 엄격 준수<br>- 준비된 태스크 병렬 실행 및 업스트림 출력 컨텍스트 전달<br>- 지수 백오프 재시도, 시도별 타임아웃, 실패 전파(후손 `Skipped`), `allow_failure`, `fail_fast`, `CancelToken` 우아한 종료 구현<br>- 모든 상태 전이마다 `state.json` + `events.jsonl` 정합성 유지 |
| **T6** | CLI 및 진입점 구현 | `src/cli/mod.rs`, `src/cli/init.rs`, `src/cli/output.rs`, `src/main.rs` | - `init`, `validate`, `run`(`--concurrency`, `--dry-run`, `--fail-fast`, `--var`, `--json`), `status`(`latest`/접두사/`--events`), `list`(`--limit`/`--status`) 구현<br>- `--json` 모드에서 `stdout`이 순수 유효 JSON임을 보장<br>- `SIGINT`/`SIGTERM` 시그널 핸들링으로 `CancelToken` 트리거 및 종료 코드 `130` 반환 |
| **T7** | 통합/E2E 테스트 및 최종 품질 게이트 | `tests/orchestrator_integration.rs`, `tests/cli_e2e.rs` | - 10절의 모든 단위·통합·E2E 테스트 통과<br>- `cargo clippy --all-targets -- -D warnings` 경고 0개<br>- 실제 바이너리로 `init` → `validate` → `run --dry-run` → `run` → `status latest` → `list` 스모크 시나리오 통과 |

---

## 10. 테스트 전략 및 검증 명령 규약

### 10.1 필수 테스트 목록

#### 단위 테스트 (각 모듈 내 `#[cfg(test)]`)
1. **`template`**:
   - 기본 변수/메타데이터/업스트림 출력/중첩 JSON 경로 치환 성공
   - 닫히지 않은 `{{`, 빈 `{{}}`, 알 수 없는 표현식, 누락 변수, 비JSON 출력에 대한 `.json.` 접근 에러 검증
2. **`dag`**:
   - 선형 체인, 다이아몬드 DAG, 다중 루트/다중 리프 그래프의 `topological_order` 및 `layers` 검증
   - 2-노드/3-노드 사이클 검출 및 에러 메시지에 순환 경로 포함 확인
   - 자기 참조, 중복 ID, 미존재 의존성, 미존재 에이전트, 비조상 태스크 템플릿 참조 거부 확인
3. **`agent::process`**:
   - 정상 명령 실행 및 stdout/stderr/exit_code 캡처
   - `prompt` → `stdin` 전달 및 `{{prompt}}` 인자 치환
   - `OutputMode::Json` 파싱 성공 및 비JSON 출력 시 `AgentError::InvalidOutput`
   - `sleep` 프로세스에 대한 타임아웃 강제 종료(`AgentError::Timeout`) 및 취소 강제 종료(`AgentError::Cancelled`)
   - `max_output_bytes` 초과 출력 잘림 처리(행 없이 정상 종료)
4. **`store` & `event`**:
   - `init_run` → `save_state` → `append_event` → `load_state`/`load_events` 라운드트립
   - `status latest`, 고유 접두사 매칭, 모호한 접두사(`AmbiguousRunPrefix`), 없는 ID(`RunNotFound`)
   - `list_runs`의 최신순 정렬 및 `--status`/`--limit` 필터링

#### 통합 테스트 (`tests/orchestrator_integration.rs`)
1. `test_diamond_dag_parallel_execution_and_context_passing`: 4-태스크 다이아몬드 DAG에서 가운데 2개 태스크가 병렬 실행되고, 마지막 태스크가 두 업스트림 출력을 템플릿으로 수신함을 검증.
2. `test_concurrency_limit_enforced`: 6개의 독립 태스크에 `concurrency = 2`와 `MockAgent(delay_ms = 50)`을 적용해 `MockAgent::max_concurrent_observed() <= 2`임을 단언.
3. `test_retry_succeeds_after_transient_failures`: 처음 2회 실패 후 3회차에 성공하는 `MockAgent`로 `AttemptRecord` 3개, `TaskAttemptFailed` 2회, `TaskSucceeded` 1회 기록 확인.
4. `test_failure_propagates_skip_to_descendants_while_independent_branch_continues`: 2개의 독립 브랜치 중 A 브랜치 실패 시 A의 후손만 `Skipped`, B 브랜치는 `Succeeded`, 전체 런은 `Failed`임을 검증.
5. `test_fail_fast_cancels_remaining_tasks`: `fail_fast = true`에서 한 태스크 실패 시 나머지 대기/실행 태스크가 취소됨을 검증.
6. `test_allow_failure_does_not_fail_run`: `allow_failure = true` 태스크가 실패해도 전체 런이 `Succeeded`로 종료됨을 검증.
7. `test_external_cancellation_persists_cancelled_state`: 실행 도중 `CancelToken::cancel()` 호출 시 실행 중 태스크 중단, 미시작 태스크 `Cancelled`, `state.json`에 `RunStatus::Cancelled` 및 `events.jsonl`에 `RunCancelling`/`RunFinished` 저장 확인.
8. `test_process_agent_end_to_end_pipeline`: 실제 `sh -c` 프로세스를 사용하는 3-태스크 워크플로우에서 JSON 출력 파싱 및 후속 전달 검증.

#### CLI E2E 테스트 (`tests/cli_e2e.rs`)
1. `cli_init_validate_dry_run_run_status_list_flow`: `tempfile::TempDir` 내에서 `veritas init` → `veritas validate` → `veritas run --dry-run` → `veritas run --json` → `veritas status latest --events --json` → `veritas list --json` 전체 흐름 및 각 종료 코드 `0` 검증.
2. `cli_validate_cycle_returns_exit_code_2`: 순환 DAG 워크플로우 검증 시 종료 코드 `2` 및 에러 메시지 확인.
3. `cli_run_failed_task_returns_exit_code_1`: 실패하는 셸 태스크 실행 시 종료 코드 `1` 및 `status`에 실패 기록 확인.
4. `cli_json_stdout_is_strictly_valid_json`: `-vv --json` 조합에서도 `stdout`이 `serde_json::from_slice`로 깔끔하게 파싱됨을 검증.

### 10.2 무거운 명령 실행 규약 (`run-heavy.sh` 필수 사용)
로컬 Mac 환경에서 다중 워커가 동시에 Rust 빌드/테스트를 돌려 CPU·메모리 경합이 발생하지 않도록, **모든 무거운 Cargo 명령은 반드시 `/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh` 래퍼를 통해 실행**한다.

(`run-heavy.sh`는 `/Users/youdong-yoon/.paseo-ops/locks/heavy.lock` 원자적 디렉토리 잠금과 25분 stale lock 자동 해제를 제공한다.)

```bash
# 작업 디렉토리: /Users/youdong-yoon/workspace/veritas

# 1. 빠른 타입/컴파일 검사
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo check --all-targets

# 2. 바이너리 빌드
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo build

# 3. 전체 단위 + 통합 + CLI E2E 테스트
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo test --all-targets

# 4. Clippy 정적 분석 (경고 0개 필수)
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo clippy --all-targets -- -D warnings

# 5. 포맷 확인
cargo fmt --check
```

---

## 11. 확장 기능 (구현 완료 및 향후 포인트)
- **구현 완료된 확장 기능**:
  - `HttpLlmAgent` (`src/agent/http_llm.rs`): OpenAI-compatible Chat Completions HTTP API 기반 LLM 에이전트 실행기.
  - `SubprocessJsonRpcAgent` (`src/agent/jsonrpc.rs`): JSON-RPC 2.0 stdio 프로토콜 기반 서브프로세스 에이전트 실행기.
  - `veritas resume <RUN_ID>`: `state.json`과 `outputs/`를 기반으로 `Succeeded` 태스크를 건너뛰고 `Failed`/`Cancelled` 지점부터 재실행.
  - JSON/YAML/TOML 워크플로우 입력 지원: 파일 확장자(`.json`, `.yaml`/`.yml`, `.toml`)에 따라 자동 파싱.
- **향후 확장 포인트**:
  - 원격 분산 워커 실행기 또는 MCP(Model Context Protocol) 네이티브 클라이언트 어댑터 추가.
