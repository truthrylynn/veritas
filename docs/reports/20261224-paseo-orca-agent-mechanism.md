# Paseo 및 Orca 에이전트 연결·실시간 상태 추적·멀티에이전트 조율 아키텍처 분석 리포트

> **분석 기준**: 집 Mac 로컬 실물 파일(읽기 전용, 시크릿/토큰/키 파일 미열람)  
> **주요 확인 경로**:
> - Paseo 앱 번들·ASAR 내부 서버/클라이언트/프로토콜 패키지: [`/Applications/Paseo.app/Contents/Resources/`](file:///Applications/Paseo.app/Contents/Resources/) (`app.asar`, `app-dist/`, `bin/paseo`, `builtin-plugins/`)
> - Paseo 런타임·플러그인: [`/Users/youdong-yoon/.paseo/`](file:///Users/youdong-yoon/.paseo/) (`paseo.db`, `paseo.pid`, `worker-owner-endpoint.json`, `agent-requests/`, `runtime/`, `terminal-worker/`, `daemon.log`, `plugins/`)
> - Orca 로컬 스킬·훅·런타임 DB/메타데이터: [`/Users/youdong-yoon/.agents/skills/`](file:///Users/youdong-yoon/.agents/skills/), [`/Users/youdong-yoon/.claude/orca-agent-view.json`](file:///Users/youdong-yoon/.claude/orca-agent-view.json), [`/Users/youdong-yoon/.orca/agent-hooks/`](file:///Users/youdong-yoon/.orca/agent-hooks/), [`/Users/youdong-yoon/Library/Application Support/orca/`](file:///Users/youdong-yoon/Library/Application%20Support/orca/)

---

## 1. Paseo 아키텍처 분석

### 1.1 런타임 프로세스 토폴로지 및 진입점

- **CLI 및 Electron 노드 런타임**: [`bin/paseo`](file:///Applications/Paseo.app/Contents/Resources/bin/paseo) 래퍼는 macOS에서 `Paseo Helper (Plugin)` 바이너리를 `ELECTRON_RUN_AS_NODE=1` 환경으로 실행하여 `app.asar.unpacked/dist/daemon/node-entrypoint-runner.js`를 통해 `app.asar/node_modules/@getpaseo/cli/dist/index.js`로 진입합니다.
- **데몬·워커·소켓 구조** ([`paseo.pid`](file:///Users/youdong-yoon/.paseo/paseo.pid), [`worker-owner-endpoint.json`](file:///Users/youdong-yoon/.paseo/worker-owner-endpoint.json)):
  - 데몬 리스너: `127.0.0.1:6767` (HTTP/WebSocket) 및 로컬 소유자 Unix 도메인 소켓(`ownerEndpoint`: `/var/folders/.../paseo-501/owner-*.sock`)
  - 슈퍼바이저(`pid: 3716`)와 데몬 워커(`pid: 3719`, `supervisorPid: 3716`) 분리 구조
  - **터미널 PTY 워커 분리** (`app.asar/node_modules/@getpaseo/server/dist/server/terminal/terminal-worker-runtime.js`): 데몬 업데이트와 무관하게 PTY 세션을 생존시키기 위해 `terminal-worker.mjs`, `node-pty`, zsh 셸 통합 스크립트를 [`/Users/youdong-yoon/.paseo/terminal-worker/`](file:///Users/youdong-yoon/.paseo/terminal-worker/) 하위 버전+해시 디렉터리(`0.22.1-add8086bc63d/`)로 복제해 별도 워커 프로세스로 구동합니다.
  - **외부/웹 클라이언트**: [`app-dist/`](file:///Applications/Paseo.app/Contents/Resources/app-dist/)는 Expo 기반 정적 웹 클라이언트 번들이며, 실제 서버·프로토콜·클라이언트 코어(`@getpaseo/server`, `@getpaseo/client`, `@getpaseo/protocol`, `@getpaseo/plugin`, `@getpaseo/relay`)는 [`app.asar`](file:///Applications/Paseo.app/Contents/Resources/app.asar) 내부에 패키징되어 있습니다.

### 1.2 에이전트 생성·세션 연결·실행 프로토콜

Paseo는 `provider-registry.js`(`PROVIDER_CLIENT_FACTORIES`)와 `PluginAgentClientRegistry`(`plugin-provider.js`)를 통해 **프로바이더별 네이티브/표준 프로토콜을 단일 `AgentManager` 스트림 인터페이스로 추상화**합니다.

| 프로바이더 계열 | 구현 경로 (`app.asar` 또는 `builtin-plugins` / `plugins`) | 연결·실행 메커니즘 및 프로토콜 |
|---|---|---|
| **ACP 기반 코어 프로바이더** (`copilot`, `cursor`, `kimi`, `kiro`, `trae`, generic `acp`) | `node_modules/@getpaseo/server/dist/server/server/agent/providers/acp-agent.js` (`ACPAgentClient`, `GenericACPAgentClient` 등) | 로컬 CLI를 `spawnProcess(..., stdio: ["pipe","pipe","pipe"])`로 실행 → `createBoundedNdJsonStream` + `@agentclientprotocol/sdk`의 `ClientSideConnection`으로 stdio NDJSON 기반 ACP (`initialize`, `session/new`, `session/load`, `session/prompt`, `session/cancel`, `sessionUpdate` 알림) 수행 |
| **Claude** | `.../providers/claude/agent.js` (`ClaudeAgentClient`), `.../providers/claude/query.js` (`claudeQuery`) | `@anthropic-ai/claude-agent-sdk`의 `query` API 사용. 커스텀 `spawnClaudeCodeProcess` 훅으로 `spawnProcess(..., stdio: ["pipe","pipe","pipe"])` 서브프로세스를 관리 |
| **Codex** | `.../providers/codex-app-server-agent.js` (`CodexAppServerAgentClient`), `.../providers/codex/app-server-transport.js` (`CodexAppServerClient`) | Codex `app-server` 서브프로세스와 stdio LF 구분 JSON-RPC 통신 (`ProviderLineReader`, 최대 라인 한도 `CODEX_PROVIDER_LINE_BYTES = 128 MiB`, `request`/`notify`/`requestHandlers`/`notificationHandler`) |
| **OpenCode** | `.../providers/opencode/v2/runtime.js` (`V2Runtime`), `.../opencode/v2/session.js`, `.../opencode/event-consumer.js` (`OpenCodeEventConsumer`) | 로컬 헬퍼 HTTP 서버(`http://127.0.0.1:<port>`) 기동(또는 외부 서버 연결) + 브리지 플러그인([`runtime/opencode/paseo-*.mjs`](file:///Users/youdong-yoon/.paseo/runtime/opencode/)) 주입 후, `@opencode/client` / `@opencode-ai/sdk/v2/client`로 REST 호출 및 **SSE 스트림** 소비(`DEFAULT_STREAM_IDLE_TIMEOUT_MS = 45000`, watchdog 재연결) |
| **Pi / OMP** | `.../providers/pi/agent.js` (`PiRpcAgentClient`), `.../providers/omp/agent.js` (`OmpAgentClient`), `.../providers/jsonl-rpc-process.js` (`JsonlRpcProcess`) | CLI 서브프로세스를 stdio 파이프로 실행하고 `JsonlFrameDecoder` 기반 JSONL-RPC 프레임 송수신 (`request`, `requestStopWork`, 30초 기본 타임아웃) |
| **플러그인 프로바이더** (`antigravity-provider`, `goose-provider`, `hermes-provider`, `hoplite-provider`, `fx-provider`, `muse-provider`, `better-paseo-antigravity`) | `.../plugins/runtime.js` (`PluginRuntime`), `.../plugins/plugin-process.js`, `.../agent/plugin-provider.js` (`PluginAgentClientRegistry`) | 서드파티 플러그인은 `stdio: ["ignore","pipe","pipe","ipc"]` 자식 프로세스로 포크(내장 플러그인은 in-process 큐 채널 사용), `PluginProcessRequestSchema` IPC로 `provider.connect` / `provider.event` / `provider.input` 중계.<br>- `antigravity`/`goose`/`hermes`/`hoplite`/`fx`는 `@getpaseo/plugin/server/acp`의 `runAcpProvider` 사용.<br>- [`muse-provider/server/connection.ts`](file:///Applications/Paseo.app/Contents/Resources/builtin-plugins/muse-provider/server/connection.ts)는 `muse serve` 서브프로세스와 독자 `MspConnection`(readline JSON-RPC) 사용.<br>- [`better-paseo-antigravity`](file:///Users/youdong-yoon/.paseo/plugins/better-paseo-antigravity/1da36a50-eee6-490e-96be-bf75aaaed255/checkout/server/transport.ts)는 `createTransport` + `Watch`로 ACP stdio 위에 2단계 Stop 취소 타임아웃 및 가드형 SSE 무응답(stall) 자동 복구 계층을 추가 ([`acp-stall-recovery.md`](file:///Users/youdong-yoon/.paseo/plugins/better-paseo-antigravity/1da36a50-eee6-490e-96be-bf75aaaed255/checkout/docs/acp-stall-recovery.md), [`sse-stall-recovery.md`](file:///Users/youdong-yoon/.paseo/plugins/better-paseo-antigravity/1da36a50-eee6-490e-96be-bf75aaaed255/checkout/docs/sse-stall-recovery.md)) |

- **에이전트 내부 MCP 엔드포인트 연결** (`loopback-agent-endpoint.js`, `agent/mcp-server.js`, `mcp-server/internal/http-server.js`):
  - 각 실행 에이전트에게는 루프백 전용 내부 MCP HTTP 엔드포인트 `/_internal/mcp/agents` (`POST`/`GET`/`DELETE`, `isLoopbackRemoteAddress` 검증)가 제공됩니다.
  - 외부 MCP 클라이언트용으로는 Express + `@modelcontextprotocol/server`(`createMcpHandler`) + OAuth/Bearer 토큰 인증 라우트(`/mcp`, `/.well-known/oauth-protected-resource`)가 별도로 구성됩니다.
- **생성 멱등성(Idempotency)**: [`/Users/youdong-yoon/.paseo/agent-requests/`](file:///Users/youdong-yoon/.paseo/agent-requests/)에 요청별 해시 JSON(`{ fingerprint, agentId, state: "completed" }`)을 기록하여 중복 생성을 방지하며, 영속 에이전트 메타데이터는 [`/Users/youdong-yoon/.paseo/agents/<workspace-slug>/<agentId>.json`](file:///Users/youdong-yoon/.paseo/agents/)에 저장됩니다(`provider`, `persistence`, `runtimeInfo`, `labels`, `metadata`, `lastSettledTurnId`, `requiresAttention`, `attentionReason` 등).

### 1.3 실시간 상태 감시·이벤트 스트리밍 원리

1. **인메모리 이벤트 버스 및 스트림 병합 (`AgentManager` & `AgentStreamCoalescer`)**:
   - 각 프로바이더 세션의 `session.subscribe(...)` 이벤트(`turn_started`, `timeline`, `permission_requested`, `turn_completed`, `turn_canceled`, `turn_failed`)가 `AgentManager`로 유입됩니다 (`agent-manager.js`).
   - `AgentStreamCoalescer` (`agent-stream-coalescer.js`)는 `assistant_message`, `reasoning`, `tool_call` 타임라인 이벤트를 **기본 60ms 윈도우**(`AGENT_STREAM_COALESCE_DEFAULT_WINDOW_MS = 60`)로 병합하되, 첫 토큰은 유휴 직후 즉시(leading-edge) 플러시하고 터미널 상태의 `tool_call`(`completed`/`failed`/`canceled`)도 즉시 플러시합니다.
   - `AgentRunState` (`agent-run-state.js`)는 포그라운드 실행(`ForegroundTurnStream`, `ForegroundPromptStart`)과 알림 전용 턴(`notificationOnlySources`)을 구분 추적하며, 프로토콜 계층의 `deriveAgentStateBucket` (`@getpaseo/protocol/dist/agent-state-bucket.js`)은 상태를 `needs_input` → `failed` → `running` → `waiting`(`waitingOn > 0` 또는 백그라운드 작업) → `attention` → `done` 우선순위로 산출합니다.

2. **WebSocket 양방향 스트리밍 + 바이너리 프레이밍 + E2EE 릴레이**:
   - `VoiceAssistantWebSocketServer` (`websocket-server.js`)가 `ws` 기반 `WebSocketServer`를 운영하며, JSON 제어 메시지와 `@getpaseo/protocol/binary-frames` 바이너리 프레임(diff, 터미널, 파일전송, 플러그인, 호스트 라우팅 `HOST_ROUTE_OPCODE`)을 함께 처리합니다.
   - `FrameTransport` + `createNodeDeflateRawCodec`으로 바이너리 청킹/압축을 지원하고, `ApplicationSocketLease`로 응답 없는 물리 소켓을 만료 처리합니다 (`daemon.log`에서 `Client connected via hello`, `Client socket disconnected; session remains attached`, `Closing physical WebSocket with expired application lease` 확인).
   - `createAgentUpdatesService` (`session/agent-updates/agent-updates-service.js`)는 구독자별 필터(`statuses`, `requiresAttention`, `workspaceId`, `labels` 등)에 맞춰 `agent_update`와 `agent_stream` 이벤트를 에이전트별 직렬 큐(`enqueueAgentUpdate`)로 푸시합니다.
   - 원격 호스트 간 연결은 `ConnectedHosts` (`connected-hosts/index.js`)가 `hostLink: true` WebSocket 채널 + `createHostChannelTransport` 멀티플렉싱으로 연결하며, 외부 릴레이는 `@getpaseo/relay`(`Noise` 기반 E2EE) + `relay-transport.js`를 사용합니다.

3. **SQLite WAL + 오프스레드 체크포인터** ([`paseo.db`](file:///Users/youdong-yoon/.paseo/paseo.db), `daemon-database.js`, `wal-checkpointer.js`):
   - `node:sqlite`(`DatabaseSync`)를 `PRAGMA journal_mode = WAL`, `synchronous = NORMAL`, `checkpoint_fullfsync = ON`, `busy_timeout = 5000ms`로 오픈합니다.
   - 메인 이벤트 루프 블로킹을 막기 위해 `WalCheckpointer`가 `node:worker_threads` 워커 스레드에서 `Atomics.wait` 기반으로 1초마다 `PRAGMA wal_checkpoint(PASSIVE)`를 수행합니다(백스톱 `wal_autocheckpoint = 10000` pages).
   - **주요 테이블**:
     - 타임라인/상태: `timeline_scopes`(루트·서브에이전트 스코프별 `epoch`, `next_seq`, `provider_switch`), `timeline_rows`, `timeline_text`, `timeline_source_ranges`, `timeline_retirements`, `timeline_retired_keys`
     - 에이전트 메시지 큐: `agent_message_queue_recipients`, `agent_message_queue_items`(`urgency`: `steer`/`interrupt`, `state`: `queued`/`dispatching`, `held`, `source_json`)
     - 반응형 구독: `agent_subscriptions`(`subscriber_agent_id`, `target_agent_id`, `target_server_id`, `bound_to_parent`, `last_notified_turn_id`)
     - MCP 인증: `mcp_server_credentials`, `mcp_server_oauth_keys`

4. **터미널 내 에이전트 활동 훅 (Terminal Agent Hooks)**:
   - 터미널 워커 안에서 직접 실행되는 CLI 에이전트(Claude, Codex, OpenCode)의 상태 감지를 위해 `agent-hook-installer.js`가 각 도구의 설정 파일(`.claude/settings.json`, `.codex/hooks.json`, OpenCode 플러그인)에 `paseo hooks <provider> <event>` 명령을 설치하고(`PASEO_TERMINAL_ID` 가드), 루프백 `/api/terminal-activity` 엔드포인트로 `running` / `idle` / `needs-input` 상태를 보고합니다.

5. **플러그인 라이프사이클 훅 및 관측 플러그인**:
   - 플러그인 프로세스는 내부 `ipc://plugin/<pluginId>` 전송으로 `DaemonClient`를 연결하며(`plugin-process.js`), 데몬이 발행하는 라이프사이클 훅(`agent.created`, `agent.turn_started`, `agent.turn_ended`, `agent.permission_requested`, `agent.permission_resolved`, `agent.archived`, `agent.closed`, `workspace.created` 등)을 구독합니다.
   - [`agent-observatory`](file:///Users/youdong-yoon/.paseo/plugins/agent-observatory/0be824c1-dad9-4e80-9be6-046395f73c86/checkout/agent-observatory/server/lifecycle-hub.ts): `lifecycleHub` 프록시로 이벤트당 단일 호스트 리스너만 등록해 `structuredClone` 비용을 줄이고, Paseo 0.13+에서 비어 오는 `agent.turn_ended` 타임라인을 `turnTimeline`으로 에이전트별 직렬 조회하여 텔레메트리·알림·사이드바 배지·프로바이더 서브에이전트를 추적합니다.
   - [`follow-up`](file:///Users/youdong-yoon/.paseo/plugins/follow-up/3b0db5ea-69b8-4b0b-8561-f21ed3b6ef7e/node_modules/paseo-follow-up/index.server.ts): 동일한 `server.on("agent.*")` 훅들로 디렉터리·인박스·오버시어·주의(attention) 상태를 실시간 동기화합니다.
   - [`progress`](file:///Users/youdong-yoon/.paseo/plugins/progress/f4f7b6e6-3e25-4791-a630-1b4a80fa82d2/node_modules/@stevecastaneda/paseo-progress/index.server.ts): `attachProgressTools`로 에이전트 MCP 도구(`progress_*`)를 노출하고, `server.addHook("agent.turn.after" / "agent.archive.after")`로 턴 종료/아카이브 시 응답 상태를 정리합니다.

### 1.4 멀티에이전트 간 메시지 전달·조율

1. **네이티브 MCP 도구 기반 생성·전달·구독** (`tools/tool-metadata.js`, `tools/paseo-tools.js`):
   - 에이전트는 `create_agent`, `send_agent_prompt`, `subscribe_agent`, `unsubscribe_agent`, `list_agent_subscriptions`, `get_agent_status`, `get_agent_activity`, `respond_to_permission`, `cancel_agent`, `kill_agent`, `archive_agent` 도구를 사용합니다.
   - **메시지 큐 및 전달 엔진** (`agent-messages/delivery.js`, `agent-messages/envelope.js`):
     - SQLite(`agent_message_queue_items`)에 영속 큐잉되며, 수신 에이전트가 실행 중일 때 `urgency`에 따라 일반 FIFO 대기, `steer`(조향 지원 프로바이더의 현재 턴에 주입), `interrupt`(현재 턴 중단 후 교체)로 분기합니다.
     - 다수의 `agent-notification`은 `QUIET_MS = 2000ms`(최대 `MAX_COLLECTING_MS = 10000ms`) 창에서 배치 합산됩니다.
     - 모든 전달 메시지 끝에는 `<paseo-message kind="agent-message|agent-notification|..." message-id="..." source-agent-id="..." source-agent-title="..." length="..."/>` 마커가 부착되어 발신자 출처와 메시지 경계를 안전하게 구분합니다.

2. **반응형 구독 및 자동 기상 (`createAgentSubscriptions`)** (`agent-subscriptions/index.js`, `internal/observation-stream.js`, `internal/notification.js`):
   - `agent_subscriptions` 테이블에 영속 저장되며, 로컬 및 원격(`target_server_id`) 대상의 상태 스트림(`observation-stream.js`)을 감시합니다.
   - 대상 에이전트가 정착(`finished`, `errored`, `needs permission`, `was closed`, `was canceled`, `was archived`, `was deleted`, `host removed`)하면 `formatSubscriptionNotificationBody`가 `<agent-response>` 또는 `<permission-request>` 블록을 생성해 구독 에이전트의 메시지 큐로 전달하여 **폴링 없이 반응형으로 깨웁니다**.
   - 순환 대기 방지를 포함한 `waitingOn` 카운트 및 `last_notified_turn_id` 기반 중복 알림 방지 로직을 내장합니다.

3. **핸드오프(Handoff) 및 `paseo-bots` 플러그인 조율**:
   - **기본 `paseo-handoff` 스킬** ([`paseo-handoff/SKILL.md`](file:///Users/youdong-yoon/.gemini/config/skills/paseo-handoff/SKILL.md)): 새 워크스페이스(필요시 worktree)에 `create_agent`로 `[Handoff] <task>` 브리핑 프롬프트를 전달하고 폴링 없이 반환하는 워크플로입니다.
   - **`paseo-bots` 플러그인** ([`server/tools/bots.ts`](file:///Users/youdong-yoon/.paseo/plugins/paseo-bots/b294e94b-2b0d-494f-bdec-0e6b6d580e3e/node_modules/@oliexe/paseo-bots/server/tools/bots.ts), [`server/handoff-notifications.ts`](file:///Users/youdong-yoon/.paseo/plugins/paseo-bots/b294e94b-2b0d-494f-bdec-0e6b6d580e3e/node_modules/@oliexe/paseo-bots/server/handoff-notifications.ts)):
     - `ask_bot` / `check_chat` 도구를 등록하며, `ASKED_BY_LABEL` 검사로 봇 간 재귀 요청 루프를 차단합니다(`mayAsk`).
     - 대상 봇의 채팅 에이전트를 생성/재개하면서 `HANDOFF_REQUEST_METADATA` 및 라벨(`ASKED_BY_LABEL`, `ASKED_IN_LABEL`, `ASK_NOTIFY_LABEL`)을 기록합니다.
     - `wait: true`일 때 최대 ~50초(`ASK_WAIT_MS`) 동안 `paseo.agents.ref(chatId).waitForFinish(...)`로 대기하고, 미완료 또는 `wait: false`인 경우 `HandoffNotifications` 아웃박스(SHA-256 영수증 파일 기반 중복 방지 + 프롬프트 인젝션 경계 헤더 `[Completion update from ...]`)가 턴 종료 훅을 받아 요청자 봇 채팅으로 완료 알림을 비동기 배달합니다.

---

## 2. Orca 아키텍처 분석 (로컬 실물 근거 및 검증 범위 구분)

### 2.1 검증 가능 범위 vs 본체 부재로 인한 미검증 범위

- **본체 미설치 확인**: `which orca` 결과 PATH에 `orca` CLI가 없고 `/Applications/`에도 `Orca.app`이 존재하지 않습니다. 따라서 **Orca 메인 앱/데몬 내부 소스 코드(IPC 서버 구현, WebSocket/gRPC/Unix 소켓 RPC 핸들러, UI 상태 머신, CLI 바이너리 내부 코드, `orca skills get`으로 출력되는 내장 스킬 본문)**는 직접 코드 확인이 불가능합니다.
- **직접 실물 확인 가능했던 로컬 아티팩트**:
  1. 스킬 스텁: [`~/.agents/skills/orca-cli/SKILL.md`](file:///Users/youdong-yoon/.agents/skills/orca-cli/SKILL.md), [`~/.agents/skills/orchestration/SKILL.md`](file:///Users/youdong-yoon/.agents/skills/orchestration/SKILL.md)
  2. Claude/Codex/OMP(Pi) 에이전트 훅 스크립트 및 익스텐션 실물 코드:
     - [`~/.orca/agent-hooks/claude-hook.sh`](file:///Users/youdong-yoon/.orca/agent-hooks/claude-hook.sh), [`claude-statusline.sh`](file:///Users/youdong-yoon/.orca/agent-hooks/claude-statusline.sh), [`codex-hook.sh`](file:///Users/youdong-yoon/.orca/agent-hooks/codex-hook.sh)
     - [`~/Library/Application Support/orca/claude-hook-plugin/orca-status-hooks/hooks/hooks.json`](file:///Users/youdong-yoon/Library/Application%20Support/orca/claude-hook-plugin/orca-status-hooks/hooks/hooks.json)
     - [`~/Library/Application Support/orca/claude-agent-view/.../hooks/register.js`](file:///Users/youdong-yoon/Library/Application%20Support/orca/claude-agent-view/0c4245cb3f55668b987b/orca-agent-view/hooks/register.js) 및 [`~/.claude/orca-agent-view.json`](file:///Users/youdong-yoon/.claude/orca-agent-view.json)
     - [`~/Library/Application Support/orca/omp-managed-status-extension/orca-agent-status.ts`](file:///Users/youdong-yoon/Library/Application%20Support/orca/omp-managed-status-extension/orca-agent-status.ts)
  3. 런타임 메타데이터·소켓·SQLite 스키마(WAL):
     - [`~/Library/Application Support/orca/daemon/daemon-v74.sock`](file:///Users/youdong-yoon/Library/Application%20Support/orca/daemon/) 및 `daemon-host/macos/terminal-host-.../Orca Agents.app`
     - [`~/Library/Application Support/orca/shell-wrappers/`](file:///Users/youdong-yoon/Library/Application%20Support/orca/shell-wrappers/) (`zsh/.orca-shell-wrapper`, `bash/rcfile`, `fish`)
     - [`~/Library/Application Support/orca/agent-session-domain.db`](file:///Users/youdong-yoon/Library/Application%20Support/orca/agent-session-domain.db) (WAL)
     - [`~/Library/Application Support/orca/orchestration.db`](file:///Users/youdong-yoon/Library/Application%20Support/orca/orchestration.db) (WAL)

### 2.2 에이전트 연결·실행 및 세션 모델 (로컬 실물 확인분)

1. **터미널/Pane 중심 + 구조화 세션 하이브리드 모델**:
   - `orca-cli` 스킬과 훅 환경변수(`ORCA_PANE_KEY`, `ORCA_TAB_ID`, `ORCA_WORKTREE_ID`, `ORCA_TERMINAL_HANDLE`, `ORCA_CLI_COMMAND`, `ORCA_AGENT_LAUNCH_TOKEN`, `ORCA_STRUCTURED_SESSION`)에서 확인되듯, Orca는 **PTY 터미널 호스트(`daemon-host/.../Orca Agents.app`, `daemon-v74.sock`) + 셸 래퍼(`ZDOTDIR` 기반 `.orca-shell-wrapper`)** 위에서 에이전트(Claude, Codex, Pi/OMP 등)를 실행하거나 구조화 세션(`agent-session-domain.db`)으로 관리합니다.
   - `agent-session-domain.db`의 `agent_session_records` 테이블은 `adopted_native_id` 가상 컬럼으로 프로바이더 네이티브 ID(`providerHandleChain[#-1].handle.nativeId` / `sessionId` / `threadId`)를 매핑하며, `journal_items` 테이블에 `codex_thread_id`, `codex_turn_id`, `provider_turn_id`, `owner_fence`, `execution_owner`, `lifecycle_state` 등을 저장합니다.
   - `orchestration.db`의 `worker_terminal_resources` 및 `worker_bound_terminals` 테이블은 각 워커 디스패치(`origin_dispatch_id`, `owner_dispatch_id`)가 특정 `terminal_handle`, `pane_key`, `process_incarnation`, `worktree_id`를 소유·이전·해제(`ownership_state`: `owned`/`transferred`/`user_owned`/`external`/`released`)하는 구조를 명시합니다.

2. **로컬 데몬 소켓 및 CLI 진입**:
   - `daemon/daemon-v74.sock` Unix 소켓과 `daemon-v74.automatic-work-run.json` 상태 파일이 존재합니다.
   - 에이전트/사용자는 `ORCA_CLI_COMMAND`(또는 `orca`) CLI로 로컬 런타임과 통신하며(`orca skills get ...`, `orca status --json` 등), 본체 미설치로 CLI↔`daemon-v74.sock` 간 구체적 와이어 포맷(JSON-RPC/gRPC/HTTP 등)은 직접 확인 불가합니다.

### 2.3 실시간 상태 감시·이벤트 보고 원리 (로컬 실물 확인분)

로컬 훅 스크립트와 익스텐션 코드에서 Orca의 **실시간 에이전트 상태 수집 파이프라인**이 매우 구체적으로 확인됩니다.

1. **루프백 HTTP Hook Ingestion 서버 (`http://127.0.0.1:${ORCA_AGENT_HOOK_PORT}/...`)**:
   - 모든 에이전트 훅은 `ORCA_AGENT_HOOK_ENDPOINT` 파일(동적 포트·토큰·전송 버전 보유)을 읽어 `X-Orca-Agent-Hook-Token` 헤더와 함께 로컬 루프백 HTTP POST로 상태를 보고합니다.
   - **Claude Code 상태 훅** ([`claude-hook-plugin/orca-status-hooks/hooks/hooks.json`](file:///Users/youdong-yoon/Library/Application%20Support/orca/claude-hook-plugin/orca-status-hooks/hooks/hooks.json), [`~/.orca/agent-hooks/claude-hook.sh`](file:///Users/youdong-yoon/.orca/agent-hooks/claude-hook.sh)):
     - 구독 이벤트: `SessionStart`, `UserPromptSubmit`, `Stop`, `StopFailure`, `SubagentStart`, `SubagentStop`, `TeammateIdle`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionRequest`, `PostCompact`, `Elicitation`, `ElicitationResult`, `PostToolBatch`.
     - 엔드포인트: `POST http://127.0.0.1:${ORCA_AGENT_HOOK_PORT}/hook/claude` (`raw-json-v1` 모드 시 Base64 메타데이터 헤더 `X-Orca-Agent-Hook-Meta`, 프로세스 정보 `X-Orca-Agent-Process`, tmux pane `X-Orca-Tmux-Pane`).
     - **동기식 의사결정(Approval/Gate) 지원**: `PreToolUse`(`max_time=8`, `X-Orca-Hook-Decision: claude-pre-tool-use-v1`) 및 `PermissionRequest`(`max_time=126`, `claude-permission-request-v1`)는 HTTP 응답 JSON(`hookSpecificOutput`)을 stdout으로 돌려주어 **Orca가 도구 실행/권한 승인 결정을 실시간 개입**할 수 있습니다.
     - **오프라인 스풀링(Spool)**: Orca가 재시작 중이거나 응답 불가 시 `spool_hook_event`가 `agent-hooks/spool/pane-<id>.jsonl`(최대 5MB, 7일 보관)에 중요 이벤트를 JSONL로 기록해 유실을 방지합니다.
   - **Claude Statusline 훅** ([`claude-statusline.sh`](file:///Users/youdong-yoon/.orca/agent-hooks/claude-statusline.sh)): `rate_limits` 포함 페이로드를 15초 쓰로틀링하여 `POST /statusline/claude`로 전송합니다.
   - **Claude Agent View 등록** ([`claude-agent-view/.../hooks/register.js`](file:///Users/youdong-yoon/Library/Application%20Support/orca/claude-agent-view/0c4245cb3f55668b987b/orca-agent-view/hooks/register.js)): `POST /claude/agent-view`로 `paneKey`, `sessionId`, `keybindings`를 등록·유지(5초 체크인 또는 durable 응답 시 중단, 실패 시 1s→60s 지수 백오프)합니다.
   - **Codex 훅** ([`codex-hook.sh`](file:///Users/youdong-yoon/.orca/agent-hooks/codex-hook.sh), [`codex-hook-trust.json`](file:///Users/youdong-yoon/Library/Application%20Support/orca/codex-hook-trust.json)): 동일한 메타데이터 패킹·스풀 구조로 `POST http://127.0.0.1:${ORCA_AGENT_HOOK_PORT}/hook/codex`에 보고합니다.
   - **OMP / Pi 관리형 익스텐션** ([`omp-managed-status-extension/orca-agent-status.ts`](file:///Users/youdong-yoon/Library/Application%20Support/orca/omp-managed-status-extension/orca-agent-status.ts)):
     - `POST http://127.0.0.1:${ORCA_AGENT_HOOK_PORT}/hook/omp` (Pi 런타임 분기 지원)로 `fetch` 전송(타임아웃 1000ms, 재시도 큐, `x-orca-tool-hooks` 응답 헤더로 도구 훅 동적 온/오프).
     - 중요 이벤트(`CRITICAL_ORDERED_EVENTS`: `agent_end`, `tool_approval_requested/resolved`, `plan_review_requested/resolved`, `ui_prompt_start/end`)와 병합 가능 이벤트(`subagents_update`, `message_end`, `tool_execution_start`)를 구분해 순서 보장 큐(`MAX_ORDERED_POSTS = 64`)로 전송합니다.
     - 서브에이전트 로스터(`SubagentRoster`)를 추적하여 활성 자식 에이전트가 남아 있으면 `agent_end` 보고를 보류(`isHeldByChildren()`)하고, 구조화 세션에서는 `nativeChatUi.setStatus('orca-subagents', ...)`로도 상태를 노출합니다.

2. **SQLite WAL 기반 저널·리비전·프레즌스 상태 관리** (`agent-session-domain.db`, `orchestration.db`):
   - 두 DB 모두 `PRAGMA journal_mode = wal`을 사용합니다.
   - `agent-session-domain.db`: `journal_chat_state`(`last_sequence`, `highest_fence`, `queue_revision`), `journal_events`, `journal_items`, `journal_submission_attempts`, `journal_queue_cards`, `journal_provider_activity`, `journal_text_tail` 테이블과 다수의 SQLite 트리거로 세션 상태와 턴 정착(`journal_settlements`)을 원자적으로 추적합니다.
   - `orchestration.db`:
     - **`worker_presence`** 테이블: 워커 상태를 `working` / `resting` / `prompt` / `gone` 4단계와 `generation`, `fence`, `reported_generation`으로 추적합니다.
     - **`worker_dispatches`** 테이블: 디스패치 생애주기를 `starting` → `ready` → `succeeded` / `failed` / `stopping` / `stopped` / `abandoned` (`start_unknown`, `stop_unknown` 포함)으로 상태 머신 관리합니다.
     - **`orchestration_cache_revisions` 및 `worker_dock_revision` 트리거**: `runs`, `tasks`, `worker_dispatches`, `messages`, `decision_gates`, `question_threads`, `worker_dock_facts` 변경 시 SQLite 트리거가 리비전 카운터를 자동 증가시켜 UI/관측자 캐시 무효화를 구동합니다.

### 2.4 멀티에이전트 간 메시지 전달·조율 (로컬 실물 확인분)

`orchestration/SKILL.md` 및 `orchestration.db` 스키마에서 확인되는 Orca의 멀티에이전트 조율 구조는 **코디네이터–워커 오케스트레이션(Task DAG + Mailbox + Decision Gate + Federation)** 중심입니다.

1. **Run / Task DAG / Dispatch 계층** (`orchestration.db`):
   - `runs`: 오케스트레이션 실행 단위(`coordinator_handle`, `coordinator_pane_key`, `coordinator_orca_session_id`, `consumer_generation`).
   - `tasks`: DAG 작업 노드(`parent_id`, `deps` JSON 배열, `status`: `pending`/`ready`/`dispatched`/`completed`/`failed`/`blocked`, `spec`, `result`).
   - `worker_dispatches` & `dispatch_contexts`: 특정 태스크를 워커 터미널/워크트리에 할당한 실행 단위.

2. **타입화된 메일박스(`messages`) 및 배달 보장(`deliveries`)**:
   - `messages` 테이블은 `from_handle` → `to_handle` 간 구조화 메시지를 저장하며, `type` 제약으로 **`status`, `dispatch`, `worker_done`, `merge_ready`, `escalation`, `handoff`, `decision_gate`, `question`, `heartbeat`** 9종을 정의합니다 (`priority`: `normal`/`high`/`urgent`).
   - `deliveries` 테이블은 `(run_id, mailbox_handle, consumer_generation)`별 미확인 배달(`status`: `outstanding`/`acknowledged`/`fenced`)과 `trg_deliveries_one_outstanding` 트리거로 단일 진행 중 배달 및 세대 펜싱을 보장합니다.
   - `messages`에는 `pointer_enter_pending`, `pointer_pty_id`, `pointer_process_incarnation` 컬럼이 존재하며, 이는 PTY 터미널 기반 워커/코디네이터로 메시지 포인터를 주입·전달하는 메커니즘이 DB 스키마에 반영되어 있음을 보여줍니다(실제 PTY 키 입력/주입 구현 코드는 본체 부재로 미확인).

3. **질문 스레드·의사결정 게이트·원격 페더레이션·봇 그룹**:
   - `question_threads`(`pending`/`answered`/`closed`): 워커의 `ask`/질문을 코디네이터 답변과 매칭.
   - `decision_gates`(`pending`/`resolved`/`timeout`): 사용자 또는 상위 의사결정이 필요한 게이트.
   - `remote_dispatches`, `federated_dispatches`, `federation_relay_items`, `paired_server_asks`, `peer_mail_conversations`: 페어링된 원격 Orca 서버 간 워커 배치(`remote_placements`) 및 크로스 서버 에이전트 메시징 스키마가 확인됩니다.
   - `bot_groups`, `bot_group_messages`, `bot_group_mail_reply_wakes`(+ 자동 INSERT/UPDATE 트리거): 봇 그룹 채팅 및 메일 답장 기상(wake) 추적 테이블도 `orchestration.db`에 포함되어 있습니다.

> **미확인 범위 명시**: 위 DB 스키마와 훅 스크립트 외에, Orca 데몬 내부에서 `deliveries`를 소비해 코디네이터/워커를 깨우는 런타임 루프 코드, `orca` CLI 서브커맨드 인자/응답 스키마, 렌더러 UI로의 실시간 푸시 전송 계층(Electron IPC/WS 등), 페어링 서버 간 실제 네트워크 전송 구현은 `Orca.app` / `orca` 바이너리 부재로 직접 검증하지 못했습니다.

---

## 3. Paseo vs Orca 연결·모니터링 아키텍처 비교 요약

| 비교 항목 | Paseo (코어·플러그인 실물 코드 확인) | Orca (로컬 훅·익스텐션·SQLite 스키마·스킬 확인) |
|---|---|---|
| **주 실행·연결 모델** | **프로토콜 직결형(Headless Harness)**: ACP(stdio NDJSON), Claude Agent SDK, Codex App-Server(JSON-RPC), OpenCode(HTTP+SSE), Pi/OMP(JSONL-RPC), 플러그인 프로바이더(forked IPC)로 데몬이 에이전트 세션 프로토콜을 직접 구동 | **터미널/Pane + 구조화 세션 하이브리드**: PTY 터미널 호스트(`Orca Agents.app`, `daemon-v74.sock`)와 셸 래퍼 위에서 CLI 에이전트 실행 + 구조화 세션(`agent-session-domain.db`) 병행 *(내부 런타임 코드는 미설치로 미확인)* |
| **실시간 상태 수집 방식** | 프로바이더 세션 스트림(`session.subscribe`) 직접 수신 → `AgentManager` + `AgentStreamCoalescer`(60ms) → `AgentRunState`. 별도 터미널 내 CLI는 `paseo hooks` → `/api/terminal-activity`로 보조 수집 | 에이전트별 **로컬 루프백 HTTP 훅**(`/hook/claude`, `/hook/codex`, `/hook/omp`, `/statusline/claude`, `/claude/agent-view`)으로 세밀한 도구·권한·서브에이전트·턴 이벤트를 푸시 + 실패 시 JSONL 스풀링. `PreToolUse`/`PermissionRequest`는 동기 HTTP 응답으로 실시간 승인 개입 |
| **클라이언트/UI 실시간 스트리밍** | `VoiceAssistantWebSocketServer` (JSON + 바이너리 프레임 + deflate 청킹 + `ApplicationSocketLease`), `ConnectedHosts` 멀티플렉싱, `@getpaseo/relay` Noise E2EE | *(UI/클라이언트 전송 계층 본체 코드 미확인)* 단, SQLite WAL DB(`agent-session-domain.db`, `orchestration.db`) 내 `journal_events` 및 트리거 기반 `orchestration_cache_revisions` / `worker_dock_revision` 리비전 증분 구조 확인 |
| **영속 저장 및 동시성** | 단일 [`paseo.db`](file:///Users/youdong-yoon/.paseo/paseo.db)(SQLite WAL) + `worker_threads` 기반 `WalCheckpointer`(1초 주기 `PASSIVE` 체크포인트) + 파일 기반 에이전트 JSON/요청 해시 | 목적별 분리된 SQLite WAL DB: `agent-session-domain.db`(세션 저널·큐·체크포인트) + `orchestration.db`(Run/Task/Dispatch/Presence/Mailbox/Federation) + `agent-hooks/last-status.db` |
| **멀티에이전트 조율·메시징** | 루프백 MCP(`/_internal/mcp/agents`) 도구(`create_agent`, `send_agent_prompt`, `subscribe_agent`) + SQLite 영속 큐(`steer`/`interrupt`) + `<paseo-message/>` 봉투 + 반응형 구독 알림(`agent_subscriptions`) + `paseo-bots`의 `ask_bot`/아웃박스 알림 | `orca` CLI 기반 오케스트레이션(`orchestration.db`): `runs` → `tasks`(DAG `deps`) → `worker_dispatches` → `worker_presence`(`working`/`resting`/`prompt`/`gone`) + 타입화 메일박스(`dispatch`/`worker_done`/`question`/`decision_gate`/`handoff`) + 세대 펜싱 `deliveries` + 페어링 서버 페더레이션 |
| **확장성 메커니즘** | 공식 플러그인 런타임(`PluginRuntime`, forked IPC + `ipc://plugin/<id>` `DaemonClient`)으로 커스텀 프로바이더·MCP 도구·라이프사이클 훅(`agent.turn_ended` 등)·UI 패널 확장 (`agent-observatory`, `paseo-bots`, `better-paseo-antigravity` 등) | 로컬에 플러그인 디렉터리(`~/Library/Application Support/orca/plugins`) 및 에이전트 훅/익스텐션 주입 구조(`claude-hook-plugin`, `claude-agent-view`, `omp-managed-status-extension`) 확인 *(플러그인 SDK 전체 구조는 본체 부재로 미확인)* |

### 핵심 구조적 차이 요약
- **Paseo**는 에이전트 실행 프로토콜(ACP, SDK, JSON-RPC, SSE)을 데몬이 **직접 종단(terminate)하여 통합 타임라인 스트림과 WebSocket/MCP 제어면으로 추상화**하는 "프로토콜 허브 + 플러그인 플랫폼" 구조입니다.
- **Orca**는 로컬 확인된 훅/익스텐션과 DB 스키마 기준으로, **PTY/워크트리 기반 워커 실행과 세밀한 루프백 HTTP 훅 인제스천(동기 권한 결정 + 오프라인 스풀링)**을 결합하고, 그 위에 **SQLite 트리거와 세대 펜싱(generation fencing)으로 강하게 정형화된 코디네이터–워커 Task DAG 및 메일박스 오케스트레이션 엔진**을 얹은 구조로 파악됩니다.
