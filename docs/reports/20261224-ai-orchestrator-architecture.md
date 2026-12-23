# AI 에이전트 오케스트레이션(`loom` / `veritas`) 아키텍처·디자인 패턴 심층 분석 리포트

- **WO**: `WO-20261224-05`
- **분석 일시**: 2026-12-24
- **분석 대상**:
  - `/Users/youdong-yoon/workspace/loom` (`usagi/loom-extensions_20261224`, 커밋 `814976e`)
  - `/Users/youdong-yoon/.paseo/worktrees/2wosgiwn/usagi-rust-orchestrator-20261224` (`veritas` 이관 브랜치 `usagi/rust-orchestrator_20261224`, 커밋 `4aa7dd9`)

---

## 1. 계층 구조(L0~L4), 의존성 방향 및 모듈 책임 분리

### 1.1 크레이트 구조 및 의존성 구성
- **단일 패키지(lib + bin) / 라이브러리 우선 구조**: `Cargo.toml` (Rust 2024 Edition, MSRV 1.85). 전체 약 7,439 LOC(`src/` 6,287 LOC + `tests/` 1,152 LOC).
- **최소 피처 의존성(13개 + dev 1개)**:
  - `tokio`는 `full` 대신 9개 피처(`rt-multi-thread`, `macros`, `process`, `sync`, `time`, `signal`, `io-util`, `fs`, `net`)만 선택 활성화.
  - `reqwest`는 `default-features = false`, `features = ["json", "rustls-tls"]`로 네이티브 OpenSSL 의존 제거.
  - `tokio-util`을 추가하지 않고 자체 `CancelToken`(80줄)과 무의존 `{{...}}` 템플릿 엔진(349줄)을 구현.
- **파사드와 얇은 진입점**:
  - `src/lib.rs` (L1~L22): 10개 모듈 공개 및 핵심 타입(`Orchestrator`, `RunOptions`, `ResumeOptions`, `AgentRegistry`, `AgentRunner`, `HttpLlmAgent`, `SubprocessJsonRpcAgent`, `EventBus`, `RunStore`, `CancelToken`, 에러·모델 타입) re-export.
  - `src/main.rs` (L1~L29): `Cli::parse()` → `tracing_subscriber` stderr 초기화(`-v`: info, `-vv`: debug, 기본 warn, `RUST_LOG` 우선) → `cli::execute(cli)` → `ExitCode` 매핑만 담당.

### 1.2 L0~L4 실제 모듈 의존 방향 검증
전체 `src/`의 `use crate::`를 전수 조사한 결과 **순환 의존성 0건**, 엄격한 상향→하향 단방향 DAG 계층이 성립합니다.

| 계층 | 모듈 | 책임 | 실제 내부 의존 (`use crate::`) | 비고 |
|---|---|---|---|---|
| **L0 (기초)** | `src/error.rs` | 도메인별 `thiserror` 계층, 종료 코드 매핑 | 없음 | 순수 타입 |
| **L0 (기초)** | `src/cancel.rs` | `watch` 채널 기반 경량 취소 토큰 | 없음 | 순수 비동기 프리미티브 |
| **L0 (기초)** | `src/model.rs` | 워크플로우·에이전트·실행 상태 스키마 및 JSON/TOML/YAML 파싱 | `error` (`L0→L0`) | `Workflow::from_path`(L117-L121)가 `std::fs::read_to_string` 포함(경미한 I/O 혼재) |
| **L1 (순수 로직)** | `src/template.rs` | `{{...}}` 파서·정적 분석·렌더러 | `error`, `model` | Zero I/O |
| **L1 (순수 로직)** | `src/dag.rs` | 정적 검증, Kahn 위상 정렬, 사이클 검출, 레이어·조상 계산 | `error`, `model`, `template` | Zero I/O (`dag→template` 단방향) |
| **L2 (인프라)** | `src/event.rs` | `RunEvent`, `EventEnvelope`, `EventSink` trait, `EventBus` | `error`, `model` | `EventSink`로 저장소 구현체와 역전(DIP) |
| **L2 (인프라)** | `src/store.rs` | 파일시스템 기반 `RunStore` + `EventSink` 구현 | `error`, `model`, `event` | `store→event` 단방향 |
| **L2 (추상화)** | `src/agent/mod.rs` | `AgentRunner`, `AgentRegistry`, 4종 구현체 | `error`, `cancel`, `model` | `dag`/`template`/`store`/`event`와 완전 격리 |
| **L3 (엔진)** | `src/orchestrator.rs` | DAG 스케줄러, 동시성·재시도·취소·`resume` 엔진 | `agent`, `cancel`, `dag`, `error`, `event`, `model`, `store`, `template` | L0~L2 조합, L4 미참조 |
| **L4 (인터페이스)** | `src/cli/mod.rs` | `clap` 서브커맨드, 시그널 처리, 테이블/JSON 출력 | `orchestrator`, `dag`, `store`, `agent`, `cancel`, `event`, `model`, `error` | 하향 참조 유지 |

### 1.3 `loom`과 `veritas` 이관 브랜치(`usagi/rust-orchestrator_20261224`) 비교
- **이관 관계**: `loom`은 3커밋(`0b27d3d` MVP T1-T7 → `64341d9` 확장 RED 테스트 → `814976e` `resume`/TOML·YAML/`http_llm`/`subprocess_jsonrpc` 구현)으로 진화했고, `veritas`는 최신 `814976e` 스냅샷을 단일 커밋(`4aa7dd9`)으로 이관·리브랜딩했습니다.
- **코드 시맨틱 차이 0건**: 전체 `src/` 및 `tests/`를 식별자 정규화(`loom`→`veritas`, `LoomError`→`VeritasError`, `LOOM_*`→`VERITAS_*`, `.loom`→`.veritas`) 후 비교한 결과, import 정렬·`rustfmt` 줄바꿈 외 **런타임 로직 차이는 전무**합니다.
- **문서·거버넌스 차이**: `veritas`에만 `AGENTS.md`, `CLAUDE.md`, `GIT_FLOW.md`, `README.md`(현재 `# veritas` 1줄)가 존재하며, `veritas/PLAN.md`는 확장 기능을 구현 완료 항목으로 반영했습니다(단, 일부 문서-코드 불일치 존재 — 6절 참고).

---

## 2. 워크플로우·DAG 모델링, 템플릿 치환 및 정적 검증 디자인

### 2.1 데이터 모델 및 다중 포맷 직렬화 (`src/model.rs`)
- **결정론적 컬렉션 선택**: `vars`, `agents`, `env`, `headers`, `RunState.tasks` 등 모든 맵에 `BTreeMap`을 사용하여 JSON/TOML/YAML 직렬화 출력 순서를 결정론적으로 유지합니다.
- **TOML 직렬화 호환 설계**: `Workflow`(L79-L91), `WorkflowDefaults`(L135-L149), `AgentConfig`(L163-L219), `TaskSpec`(L251-L276)에서 `BTreeMap` 필드를 구조체 하단에 배치하고 `skip_serializing_if = "BTreeMap::is_empty"`를 적용해 TOML의 *"values must be emitted before tables"* 제약을 회피합니다.
- **내부 태그 `AgentConfig`**: `#[serde(tag = "type", rename_all = "snake_case")]` 사용. `SubprocessJsonRpc`는 `#[serde(rename = "subprocess_jsonrpc")]`(L202)를 명시했습니다.
- **포맷 자동 감지 (`WorkflowFormat::from_path`, L59-L72)**: `.json`/없음→JSON, `.toml`→TOML, `.yaml`/`.yml`→YAML, 미지원 확장자는 `ValidationError::UnsupportedFormat`(종료 코드 2)을 반환합니다.

### 2.2 DAG 검증, Kahn 위상 정렬 및 사이클 검출 (`src/dag.rs`)
`validate_and_plan(workflow, cli_vars)`(L85-L331)은 `ExecutionPlan`(`topological_order`, `layers`, `dependencies`, `dependents`, `ancestors`, `task_map`)을 생성합니다.
1. **기본/태스크 정적 규칙**: `version == "1"`, `tasks` 비어있지 않음, `concurrency >= 1`, `timeout_secs >= 1`, `RetryPolicy`(`max_attempts >= 1`, `backoff_multiplier >= 1.0 && !is_nan()`), `valid_task_id`(`[A-Za-z0-9_-]`, 1..=64자), 중복 ID, `SelfDependency`, `UnknownDependency`, 중복 의존성 자동 제거(L137), 에이전트 해석(`MissingAgent`/`UnknownAgent`).
2. **결정론적 Kahn 위상 정렬 (L163-L194)**: 진입 차수 0인 노드를 원래 `workflow.tasks` 선언 순서(`order_ids`)대로 `VecDeque`에 삽입해 동일 레벨 내 결정론적 순서를 보장합니다.
3. **사이클 경로 추출 (`find_cycle`, L50-L83)**: `topo.len() != order_ids.len()`이면 Kahn 잔여 노드에서 `deps` 간선을 추적해 첫 재방문 지점 슬라이스 `path[p..]`를 추출하고 `reverse()`로 실행 흐름 방향(`"a -> b -> c -> a"`)의 `ValidationError::CycleDetected`를 생성합니다.
4. **레이어 및 전이 조상 집합 (L197-L218)**: 위상 순서대로 `layer[u] = max(layer[d] + 1)`(루트는 0)과 전이적 조상 `ancestors[u] = ⋃({d} ∪ ancestors[d])`을 계산합니다.
5. **정적 템플릿·조상·변수 검증 (L220-L319)**: 태스크의 `prompt`/`args`/`env`/`defaults.env`/에이전트 설정을 검사해 `NonAncestorTaskRef` 및 `TemplateError::MissingVariable`을 실행 전 조기 검출합니다.
6. **다중 오류 일괄 수집 (L322-L330)**: 2개 이상이면 `ValidationError::Multiple(errs)`로 한 번에 보고합니다.

### 2.3 경량 템플릿 파서/렌더러 (`src/template.rs`)
- **단일 패스 스캐너 `parse` (L88-L111)**: `{{`와 `}}`를 스캔해 `Vec<Segment>`(`Lit` / `Expr`)로 분해하며 바이트 오프셋 기반 에러(`UnclosedPlaceholder`, `EmptyPlaceholder`, `UnknownExpression`)를 제공합니다.
- **지원 표현식 (`Expr`, L9-L19)**: `workflow.name`, `run.id`, `task.id`, `vars.<k>`, `tasks.<id>.output`, `tasks.<id>.exit_code`, `tasks.<id>.json` 및 `tasks.<id>.json.<dot.path>`(`json_lookup` L147-L157), 예약 토큰 `prompt`.
- **2단계 `{{prompt}}` 치환 파이프라인**: `analyze_template`(L114-L137)는 인자 필드에서만 `{{prompt}}`를 허용하고, `render_template`(L161-L214)는 `Expr::Prompt`를 `"{{prompt}}"` 그대로 보존하여 후단 `ProcessAgent`가 최종 치환하도록 위임합니다.
- **출력 정규화**: `tasks.<id>.output`은 `trim_end_matches(['\r', '\n'])`로 끝 개행을 제거해 셸 인자 깨짐을 방지합니다.

---

## 3. 비동기 실행·동시성 제어 (`src/orchestrator.rs`, `src/cancel.rs`)

### 3.1 `JoinSet` + `Semaphore` 스케줄링 루프
- **구조**: `Engine::execute`(L581-L715)가 `Arc<Semaphore::new(concurrency)>`와 `JoinSet<TaskResult>`를 구동합니다.
- **RAII 동시성 상한**: `try_acquire_owned()`로 논블로킹 permit을 획득해 `Engine::dispatch`(L339-L361) → `run_task(..., _permit: OwnedSemaphorePermit)`에 소유권을 이전합니다. 정상 종료·에러·패닉·abort 모든 경로에서 permit이 자동 반환됩니다.
- **3분기 이벤트 루프 (`tokio::select!`, L619-L669)**:
  1. `join_set.join_next()` — 완료 결과 처리(`handle_result`) 또는 패닉 역추적(`running_ids: HashMap<tokio::task::Id, TaskId>` → `fail_unknown_join`, L562-L580).
  2. `token.cancelled(), if !self.cancelling` — `begin_cancel` 진입 및 5초 grace deadline 설정.
  3. `sleep_until(grace), if grace.is_some()` — `SHUTDOWN_GRACE = 5s`(L25) 초과 시 `join_set.abort_all()` + 잔여 `Running` 태스크를 `Cancelled`로 확정 저장.

### 3.2 상태 머신 (`RunStatus`, `TaskStatus`)
- **`RunStatus`** (`src/model.rs:312-319`): `Pending` → `Running` → (`Succeeded` | `Failed` | `Cancelled`). `resume` 시 (`Failed` | `Cancelled` | `Pending`) → `Running` 재진입 가능.
- **`TaskStatus`** (`src/model.rs:333-341`): `Pending` → `Running` → (`Succeeded` | `Failed` | `Cancelled`), 또는 실행 전 `Pending` → (`Skipped` | `Cancelled`).
- **최종 `RunStatus` 판정 (`src/orchestrator.rs:695-706`)**: `self.cancelling && self.fail_fast_reason.is_none()` → `Cancelled`(exit `130`), `Failed && !allow_failure` 1개 이상 → `Failed`(exit `1`), 그 외 → `Succeeded`(exit `0`).

### 3.3 지수 백오프 재시도 및 시도별 타임아웃
- **재시도 루프 (`run_task`, L135-L282)**: `1..=max_attempts`를 permit 보유 상태로 수행하며 매 시도의 `AttemptRecord`를 기록합니다.
- **결정론적 지수 백오프 (`compute_backoff_ms`, L64-L68)**: `(backoff_ms * backoff_multiplier.powi(failed_attempt.saturating_sub(1))).round().min(max_backoff_ms)`.
- **에러-재시도 조건 매핑 (`retry_condition`, L101-L119)**: `Timeout`→`Timeout`, `NonZeroExit`→`NonZeroExit`, `InvalidOutput`→`InvalidOutput`, `SpawnFailed | Execution | RunnerNotFound | JsonRpc`→`ExecutionError`, `HttpStatus { status }`는 **429 또는 5xx만** `ExecutionError`, `Cancelled`는 재시도 제외.
- **백오프 중 즉시 취소**: `tokio::select!`로 백오프 sleep과 `cancel.cancelled()`를 경합(L274-L277).

### 3.4 실패 전파(`Skipped` / `allow_failure` / `fail_fast`)와 취소 전파
- **`allow_failure == true`** (L536-L537): `release_dependents`로 후속 태스크를 차단하지 않습니다(단, 실패 출력은 `self.outputs`에 미등록되므로 후속 템플릿 참조 시 `MissingTaskOutput`).
- **`allow_failure == false`** (L538-L547): `skip_descendants`(L464-L491)가 DFS로 모든 후손을 수집하고 `topological_order` 순으로 `Pending` 후손을 `Skipped`로 전이·`ready` 큐 제거·`TaskSkipped` 이벤트를 발행합니다.
- **`fail_fast`와 외부 취소의 토큰 격리 (L587-L595)**: 내부 `token = CancelToken::new()`과 브릿지 태스크를 분리하여 `fail_fast` 발동 시 최종 상태가 `Cancelled`가 아닌 `Failed`로 귀결됩니다.
- **`CancelToken` (`src/cancel.rs:6-48`) & 시그널 (`src/cli/mod.rs:358-379`)**: `watch::channel(false)` 기반이며 CLI는 Unix `SIGINT`+`SIGTERM`을 감지해 우아한 종료를 트리거합니다.

---

## 4. 영속화·이벤트 소싱 및 `resume` 복원 메커니즘

### 4.1 저장소 레이아웃 및 원자적 갱신 (`src/store.rs`)
`<state_dir>/runs/<run_id>/` 하위에 4종 아티팩트를 보관합니다(`RunId` 형식 `YYYYMMDD-HHMMSS-<8hex>`, `src/model.rs:46-49`).
- `workflow.json`: 실행 시점 스냅샷(`init_run`, L73-L75). 경로 탈출(`../`), `.` 시작, 예약어 `"latest"`, 중복 ID 사전 차단(L48-L71).
- `state.json`: `save_state`(L82-L95)가 `state.json.tmp.<pid>`에 `write_all` + `flush()` 후 `fs::rename`으로 원자 교체.
- `events.jsonl`: `append_event`(L97-L109)가 `O_CREAT | O_APPEND`로 1줄 1 JSON(`EventEnvelope`) 기록 후 즉시 `flush()`.
- `outputs/<task_id>.{stdout,stderr}`: 전체 출력 원문 보관(`save_task_output`, L111-L125). `state.json`에는 UTF-8 문자 경계 안전 4 KiB `output_preview`만 유지(`orchestrator.rs:121-129`).
- **조회 편의 (`resolve_run_id`, L157-L188)**: `"latest"`, 정확 일치, 고유 접두사 매칭(`AmbiguousRunPrefix`) 지원.

### 4.2 `EventBus` 내구성 보장 (`src/event.rs`)
- `EventBus::publish`(L129-L148)는 `seq: Mutex<u64>` 락 보유 상태에서 (1) 단조 증가 `seq` 채번, (2) `EventSink::append_event` 동기 실행 및 flush(싱크 실패 시 에러 반환·live 브로드캐스트 차단), (3) 성공 시 `observer`(`mpsc`)와 `broadcast`(1024)로 팬아웃합니다.

### 4.3 `resume` 복원 메커니즘 (`src/orchestrator.rs:722-869`)
1. **상태 가드 및 재검증**: `RunStatus::Running`이면 `ValidationError::CannotResume`(exit 2) 거부. `store.load_workflow` 후 `validate_and_plan` 재실행.
2. **멱등성 보장 (L744-L753)**: 전체 `Succeeded`이면 즉시 기존 `RunState` 반환(no-op).
3. **완료 태스크 재사용 & 출력 복원 (L758-L795)**: `TaskStatus::Succeeded` 태스크는 `store.load_task_output`으로 `outputs/`를 읽어 `output_mode`에 맞춰 `json_output` 재파싱 후 보존; 미완료 태스크는 `TaskState::new`로 리셋.
4. **프런티어 재계산 (L797-L808)**: 미완료 태스크의 `remaining` 의존성 수를 `!succeeded_set.contains(dep)` 기준으로 재계산해 미완료 프런티어부터 디스패치.
5. **이벤트 시퀀스 연속성 (L810-L819, L856-L866)**: `load_events` 마지막 `seq`를 이어받아 `EventBus::with_initial_seq`를 생성하고 `RunEvent::RunResumed`를 기존 `events.jsonl`에 연속 append.

---

## 5. 에이전트 추상화 및 레지스트리 패턴 (`src/agent/`)

### 5.1 Strategy + Registry 패턴
- **`AgentRunner` trait (`src/agent/mod.rs:66-73`)**: `#[async_trait]`, `Send + Sync`, `kind() -> &'static str`, `execute(AgentRequest, CancelToken) -> Result<AgentResponse, AgentError>`.
- **`AgentRegistry` (`src/agent/mod.rs:75-108`)**: `HashMap<String, Arc<dyn AgentRunner>>`. `with_defaults()`가 4종(`process`, `mock`, `http_llm`, `subprocess_jsonrpc`)을 등록하며, `register()` 덮어쓰기로 테스트 목 주입 가능.
- **공유 JSON 탐지 (`detect_json`, `src/agent/mod.rs:111-117`)**: `{` 또는 `[`로 시작하는 출력만 best-effort JSON으로 파싱.

### 5.2 4종 구현체 비교

| 구현체 | 파일 | 프로토콜/실행 방식 | 타임아웃·취소·출력 상한 처리 | 주요 특징 |
|---|---|---|---|---|
| **`ProcessAgent`** | `src/agent/process.rs` | `tokio::process::Command` (`kill_on_drop(true)`) | `select!` → `child.kill().await` + reader abort; `read_limited`로 `max_output_bytes` 초과분 드레인 + 2초 drain timeout | `{{prompt}}` 인자 치환, `stdin_template.or(prompt)` EOF 전달, `LOOM_*`/`VERITAS_*` 환경변수 4종, `*_truncated` 메타데이터 |
| **`HttpLlmAgent`** | `src/agent/http_llm.rs` | 공유 `reqwest::Client` (`rustls-tls`) OpenAI Chat Completions POST | `select!`로 인플라이트 HTTP future 취소; 응답 수신 후 `bytes.len() > max_output_bytes` 검사 | `api_key_env` Bearer 인증, 커스텀 헤더, `choices[0].message.content` 추출, `model`/`usage` 메타데이터, 비-2xx→`HttpStatus` |
| **`SubprocessJsonRpcAgent`** | `src/agent/jsonrpc.rs` | stdio NDJSON JSON-RPC 2.0 (`id: 1`, 기본 `task/execute`) | `BufReader::read_line` 루프 `select!` + `total_bytes > max_bytes` 즉시 kill; `GRACE_EXIT=500ms` 후 kill | `params`에 `run_id`/`task_id`/`prompt`/`upstream` JSON 전달, notification 스킵, `error`→`AgentError::JsonRpc` |
| **`MockAgent`** | `src/agent/mock.rs` | 인메모리 결정론적 테스트 실행기 | `delay_ms` / `MockResult::Hang` 중 `select!`로 즉시 반응 | 3단 디스패치(태스크별 결과 큐 → 커스텀 `MockHandler` → `AgentConfig::Mock`), RAII `ConcurrencyGuard` + `max_concurrent_observed()` |

- **구조적 제약**: `AgentConfig`가 닫힌 enum(`src/model.rs:163-219`)이므로 새 설정 스키마 추가 시 `model::AgentConfig`, `dag::validate_and_plan`, `orchestrator::Engine::build_job` 3곳 동시 수정 필요.

---

## 6. 설계상 강점과 향후 확장/개선 포인트 (6건)

### 설계상 강점
- Zero-I/O 정적 검증 + `ValidationError::Multiple` 다중 오류 보고
- `MockAgent` 동시성 실측·로컬 `TcpListener` HTTP 목·`CARGO_BIN_EXE_*` CLI E2E 등 높은 테스트 용이성
- `state.json` tmp+rename, `EventBus` 락 기반 `seq` 채번 및 영속 싱크 우선 flush, `--json` stdout 순수 JSON 규율
- 최소 피처 `tokio`·`rustls-tls`·자체 `CancelToken`·`BTreeMap` 기반 결정론적 스냅샷

### 향후 개선 포인트 (6건)
1. **비정상 종료(`SIGKILL`/OOM) 후 `resume` 불가**: `Running` 상태로 남으면 `CannotResume`으로 차단됨(`src/orchestrator.rs:730-736`) → PID/락 생존 확인 또는 `--force` 재개 옵션 필요.
2. **`resume` 시 CLI `--var` 유실 및 `duration_ms` 덮어쓰기**: `RunOptions.vars`가 상태 파일에 저장되지 않고(`L899-L915`), `duration_ms`가 재개 구간 시간으로 덮어써짐(`L868`).
3. **백오프 대기 중 세마포어 Permit 점유**: `run_task`(`L135-L140, L274-L277`)가 긴 재시도 백오프 동안 permit을 유지해 head-of-line blocking 가능 → 백오프 전 permit 반납·재획득 구조 권장.
4. **자식 프로세스 그룹 미종료 & `SubprocessJsonRpcAgent` 파이프/템플릿 불일치**: `child.kill()`만 호출해 손자 프로세스 고아 가능(`process_group(0)`+`killpg` 권장); `dag.rs:278`은 `SubprocessJsonRpc.args`의 `{{prompt}}`를 허용하나 `jsonrpc.rs:62-64`는 미치환, `stderr.take(max_bytes)` 드레인 누락 및 `stdin.write_all` 인라인 블로킹 위험.
5. **`HttpLlmAgent` 사후 크기 검사 & `AgentConfig` 닫힌 enum**: `resp.bytes().await` 전체 적재 후 크기 검사(`http_llm.rs:106-135`) → 청크 스트리밍 검사 권장; `AgentConfig::Custom` 도입으로 라이브러리 확장성(OCP) 개선.
6. **`veritas` 이관 문서-코드 불일치 및 `README.md` 보완**: `veritas/PLAN.md`(L44)는 Anthropic HTTP API 지원을 명시하나 실제 `http_llm.rs`(L1-L189)는 OpenAI 호환 포맷만 구현되어 있고 `AgentConfig` 블록도 구버전입니다. `review` 승격 전 `PLAN.md` 정합성 보정·`README.md` 작성이 필요합니다.
