# `veritas`

**`veritas`**는 선언적 워크플로우(JSON / TOML / YAML)를 기반으로 **DAG(Directed Acyclic Graph) 병렬 태스크 스케줄링**, **다양한 에이전트 실행기 추상화**, **재시도·타임아웃·우아한 종료·재개(`resume`)**, **로컬 영속 상태 및 이벤트 로그 기록**을 단일 경량 바이너리로 제공하는 Rust 에이전트 오케스트레이션 CLI 및 라이브러리입니다.

---

## 목차

- [주요 기능](#주요-기능)
- [아키텍처 (L0~L4)](#아키텍처-l0l4)
- [빌드 및 설치](#빌드-및-설치)
- [빠른 시작](#빠른-시작)
- [CLI 사용법](#cli-사용법)
- [워크플로우 스펙 (JSON / TOML / YAML)](#워크플로우-스펙-json--toml--yaml)
- [에이전트 4종](#에이전트-4종)
- [영속 상태 및 이벤트 로그](#영속-상태-및-이벤트-로그)
- [테스트 및 검증](#테스트-및-검증)
- [Git Flow 및 협업 규칙](#git-flow-및-협업-규칙)

---

## 주요 기능

- **다중 포맷 워크플로우**: 파일 확장자(`.json`, `.toml`, `.yaml`/`.yml`) 자동 감지 지원
- **정적 DAG 검증 및 계획**: Kahn 위상 정렬, 사이클 경로 추출(`a -> b -> c -> a`), 비조상 템플릿 참조 및 누락 변수 사전 검출
- **비동기 병렬 스케줄링**: `tokio::task::JoinSet` + `Semaphore` 기반 동시성 제한, 지수 백오프 재시도, 태스크별 타임아웃, `allow_failure`, `fail_fast`
- **4종 에이전트 실행기**: `process`, `http_llm`, `subprocess_jsonrpc`, `mock`
- **크래시 안전 영속화 및 재개**: 원자적 `state.json`(tmp + rename), append-only `events.jsonl`, `outputs/` 원문 저장 및 `veritas resume`을 통한 미완료 태스크 재실행
- **파이프라인 친화적 CLI**: `--json` 모드에서 `stdout`에 순수 JSON만 출력하고 로그/진행 상황은 `stderr`로 분리

---

## 아키텍처 (L0~L4)

`veritas`는 순환 의존 없는 단방향 5계층(L0~L4) 및 라이브러리 우선(`src/lib.rs` + 얇은 `src/main.rs`) 구조로 설계되어 있습니다.

| 계층 | 모듈 | 역할 |
|---|---|---|
| **L0 (기초)** | `src/error.rs`, `src/cancel.rs`, `src/model.rs` | 도메인별 에러(`thiserror`) 및 종료 코드 매핑, `watch` 기반 `CancelToken`, 워크플로우·실행 상태 모델 |
| **L1 (순수 로직)** | `src/template.rs`, `src/dag.rs` | Zero-I/O `{{...}}` 템플릿 파서/렌더러, Kahn 위상 정렬, 사이클 검출, 실행 레이어 계산 |
| **L2 (인프라/추상화)** | `src/event.rs`, `src/store.rs`, `src/agent/` | `EventBus`(영속 `EventSink` 우선 flush + `broadcast`), 파일시스템 기반 `RunStore`, `AgentRunner` & `AgentRegistry` |
| **L3 (엔진)** | `src/orchestrator.rs` | DAG 스케줄러 루프, `Semaphore` 동시성 제어, 재시도/타임아웃/취소 전파, `resume` 복원 |
| **L4 (인터페이스)** | `src/cli/`, `src/main.rs` | `clap` 서브커맨드(`init`, `validate`, `run`, `resume`, `status`, `list`), 시그널 핸들링(`SIGINT`/`SIGTERM`), 출력 포매터 |

---

## 빌드 및 설치

- **요구 사양**: Rust 2024 Edition (MSRV `1.85` 이상)

```bash
# 디버그 빌드
cargo build

# 릴리스 빌드
cargo build --release

# 로컬 바이너리 설치 (~/.cargo/bin/veritas)
cargo install --path .
```

> **참고**: 다중 에이전트가 동시에 빌드·테스트를 실행하는 공유 로컬 환경에서는 CPU/메모리 경합 방지를 위해 [테스트 및 검증](#테스트-및-검증) 절의 `run-heavy.sh` 래퍼 사용을 권장합니다.

---

## 빠른 시작

저장소에 포함된 실행 가능한 예제(`examples/workflow.json`, `examples/workflow.toml`, `examples/workflow.yaml`)를 바로 검증하고 실행할 수 있습니다.

```bash
# 1. 샘플 워크플로우 생성 (기본: veritas.workflow.json)
cargo run -- init

# 2. 워크플로우 정적 검증 및 실행 레이어 확인
cargo run -- validate examples/workflow.json
cargo run -- validate examples/workflow.toml
cargo run -- validate examples/workflow.yaml

# 3. 드라이런으로 실행 계획 확인 (상태 저장 및 에이전트 실행 없음)
cargo run -- run examples/workflow.json --dry-run

# 4. 실제 실행 및 상태 조회
cargo run -- run examples/workflow.json
cargo run -- status latest --events
cargo run -- list
```

---

## CLI 사용법

### 전역 옵션

```text
veritas [GLOBAL OPTIONS] <COMMAND>

  --state-dir <PATH>   상태 저장 디렉토리 [기본값: .veritas, 환경변수: VERITAS_STATE_DIR]
  -v, --verbose        로그 상세도 증가 (-v: info, -vv: debug; stderr 출력)
  --json               기계 판독 가능한 JSON을 stdout으로 출력 (로그/진행 표시는 stderr)
  -h, --help           도움말 출력
  -V, --version        버전 출력
```

### 서브커맨드

| 커맨드 | 설명 | 주요 옵션 |
|---|---|---|
| `veritas init [PATH]` | 샘플 워크플로우 파일 생성 (기본: `veritas.workflow.json`) | `--name <NAME>`, `--force` |
| `veritas validate <WORKFLOW>` | 워크플로우 파싱, DAG/템플릿/변수 정적 검증 | `--var <KEY=VALUE>` (반복 가능) |
| `veritas run <WORKFLOW>` | 워크플로우 실행 | `-c, --concurrency <N>`, `--dry-run`, `--fail-fast`, `--var <KEY=VALUE>`, `--run-id <ID>` |
| `veritas resume <RUN_ID>` | 실패/취소된 실행의 미완료 태스크부터 재개 (`latest`·고유 접두사 지원) | `-c, --concurrency <N>`, `--fail-fast`, `--var <KEY=VALUE>` |
| `veritas status <RUN_ID>` | 실행 상태 및 태스크별 결과 조회 (`latest`·고유 접두사 지원) | `--events` (이벤트 타임라인 함께 출력) |
| `veritas list` | 최근 실행 목록 조회 (`started_at` 내림차순) | `-n, --limit <N>` (기본 `20`), `--status <pending\|running\|succeeded\|failed\|cancelled>` |

### 종료 코드

| 코드 | 의미 |
|---|---|
| `0` | 정상 완료 |
| `1` | 워크플로우 실행 실패 또는 에이전트 오류 |
| `2` | 워크플로우 정의·DAG 검증·템플릿·CLI 인자 오류 |
| `3` | 저장소(`RunStore`) 또는 파일 I/O 오류 |
| `130` | 사용자/시그널 취소 (`SIGINT` / `SIGTERM`) |

---

## 워크플로우 스펙 (JSON / TOML / YAML)

워크플로우는 확장자에 따라 자동 파싱됩니다.
- `.json` (또는 확장자 없음) → JSON
- `.toml` → TOML
- `.yaml` / `.yml` → YAML

### 최상위 필드

- `version` (문자열, 기본 `"1"`): 현재 `"1"`만 지원
- `name` (문자열, 필수): 워크플로우 이름
- `description` (문자열, 선택): 설명
- `vars` (키-값 맵, 선택): 기본 변수 맵 (`--var KEY=VALUE`로 오버라이드 가능)
- `defaults` (객체, 선택):
  - `agent`: 기본 에이전트 이름
  - `concurrency`: 최대 동시 실행 태스크 수 (기본 `4`)
  - `timeout_secs`: 태스크 기본 타임아웃 초 (기본 `300`)
  - `working_dir`: 기본 작업 디렉토리
  - `fail_fast`: 첫 실패 시 나머지 태스크 취소 여부 (기본 `false`)
  - `retry`: `{ max_attempts (기본 1), backoff_ms (기본 500), max_backoff_ms (기본 30000), backoff_multiplier (기본 2.0), retry_on (기본 ["non_zero_exit", "timeout", "execution_error"]) }`
  - `env`: 기본 환경변수 맵
- `agents` (맵): 에이전트 이름 → `AgentConfig` 정의
- `tasks` (배열, 필수): `TaskSpec` 목록 (`id`, `description`, `agent`, `depends_on`, `prompt`, `args`, `working_dir`, `timeout_secs`, `allow_failure`, `retry`, `env`)

### 템플릿 표현식 (`{{...}}`)

| 표현식 | 설명 |
|---|---|
| `{{workflow.name}}` | 워크플로우 이름 |
| `{{run.id}}` | 현재 실행 ID (`YYYYMMDD-HHMMSS-<8hex>`) |
| `{{task.id}}` | 현재 태스크 ID |
| `{{vars.<key>}}` | `workflow.vars` + CLI `--var` 병합 값 |
| `{{tasks.<dep_id>.output}}` | 선행 태스크의 `stdout` (끝 개행 `\r`/`\n` 제거) |
| `{{tasks.<dep_id>.json}}` | 선행 태스크의 전체 `json_output` 문자열 |
| `{{tasks.<dep_id>.json.<dot.path>}}` | 선행 태스크 `json_output`의 점(`.`) 경로 탐색 값 |
| `{{tasks.<dep_id>.exit_code}}` | 선행 태스크의 종료 코드 |
| `{{prompt}}` | `process` 에이전트 `args` 전용 예약 토큰 (렌더링된 `task.prompt`로 치환) |

> 예제 파일은 [`examples/workflow.json`](examples/workflow.json), [`examples/workflow.toml`](examples/workflow.toml), [`examples/workflow.yaml`](examples/workflow.yaml)을 참고하세요.

---

## 에이전트 4종

`agents.<name>.type` 필드로 4가지 내장 에이전트를 선택할 수 있습니다.

1. **`process` (`ProcessAgent`)**: 로컬 CLI/스크립트 프로세스 실행 (`tokio::process::Command`)
   - 주요 필드: `command`, `args`, `working_dir`, `stdin_template`, `output_mode` (`text` | `json`), `max_output_bytes` (기본 1 MiB), `env`
   - 태스크의 `args`는 에이전트 기본 `args` 뒤에 추가(append)되며, 인자 내 `{{prompt}}` 치환 및 `stdin_template`/`prompt`의 `stdin` 전달을 지원합니다.
   - `VERITAS_RUN_ID`, `VERITAS_WORKFLOW_NAME`, `VERITAS_TASK_ID`, `VERITAS_ATTEMPT` 환경변수가 자동 주입됩니다.
2. **`http_llm` (`HttpLlmAgent`)**: OpenAI 호환 Chat Completions HTTP API 호출 (`reqwest` + `rustls-tls`)
   - 주요 필드: `endpoint`, `model`, `api_key_env`, `system_prompt`, `temperature`, `max_tokens`, `output_mode`, `max_output_bytes`, `headers`
   - `api_key_env` 지정 시 태스크 환경 또는 프로세스 환경변수에서 Bearer 토큰을 읽어 `Authorization` 헤더로 전송합니다.
3. **`subprocess_jsonrpc` (`SubprocessJsonRpcAgent`)**: `stdio` NDJSON 기반 JSON-RPC 2.0 서브프로세스 실행
   - 주요 필드: `command`, `args`, `method` (기본 `"task/execute"`), `working_dir`, `output_mode`, `max_output_bytes`, `env`
   - `run_id`, `workflow_name`, `task_id`, `attempt`, `prompt`, `upstream`을 JSON-RPC `params`로 전달합니다.
4. **`mock` (`MockAgent`)**: 결정론적 테스트 및 드라이런용 인메모리 실행기
   - 주요 필드: `output`, `stderr`, `exit_code` (기본 `0`), `delay_ms` (기본 `0`), `fail_times` (기본 `0`)

---

## 영속 상태 및 이벤트 로그

실행 결과는 `--state-dir`(기본 `.veritas`) 아래에 실행 단위로 기록됩니다.

```text
.veritas/
└── runs/
    └── 20261224-034500-a1b2c3d4/
        ├── workflow.json        # 실행 시점 워크플로우 스냅샷
        ├── state.json           # 최신 RunState (tmp + atomic rename)
        ├── events.jsonl         # append-only EventEnvelope 로그
        └── outputs/
            ├── gather.stdout
            └── gather.stderr
```

---

## 테스트 및 검증

공유 로컬 환경에서는 모든 무거운 `cargo` 명령을 `run-heavy.sh` 래퍼로 직렬화하여 실행합니다.

```bash
# 전체 단위 + 통합 + CLI E2E 테스트
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo test --all-targets

# 정적 분석 (경고 0개 기준)
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo clippy --all-targets -- -D warnings

# 포맷 검사
cargo fmt --check

# 예제 워크플로우 3종 검증
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo run -- validate examples/workflow.json
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo run -- validate examples/workflow.toml
/Users/youdong-yoon/.paseo-ops/bot-modes/run-heavy.sh cargo run -- validate examples/workflow.yaml
```

---

## Git Flow 및 협업 규칙

자세한 브랜치 정책과 병합 절차는 [`GIT_FLOW.md`](GIT_FLOW.md)를 따릅니다.

- **기본 운영 브랜치**: `production` (직접 커밋/Push 금지, QA 완료 후 `staging`에서 병합)
- **통합 검증 브랜치**: `staging` (`review/{yyyymmdd}` 검수 후 병합)
- **당일 병합 브랜치**: `review/{yyyymmdd}` (당일 KST 기준 없으면 `staging`에서 생성)
- **봇/작업 브랜치**: 독립 Git worktree에서 `{bot-name}/{작업내용}_{yyyymmdd}` (긴급 수정은 `production` 기준 `hotfix/{작업내용}_{yyyymmdd}`)로 작업
- **커밋 & 병합 원칙**:
  - Conventional Commits(`feat:`, `fix:`, `refactor:`, `chore:`, `docs:`, `perf:`, `ci:`) 준수
  - PR은 rebase merge를 기본으로 깔끔한 선형 히스토리를 유지하며, **사용자 승인 없이 `review/{yyyymmdd}` 이상 상위 브랜치로 자동 병합 금지**
  - `git push --force` 및 상위 브랜치 직접 커밋 금지
