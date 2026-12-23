WO-20261224-03

# Paseo 리뷰 인박스 · Follow-up · 운영 설정 사실 기반 분석 리포트

- **작업지시서**: `WO-20261224-03` (`~/.paseo-ops/work-orders/active/WO-20261224-03.md`)
- **작성 시각**: 2026-12-24 (KST)
- **대상 워크스페이스 / 브랜치**: `/Users/youdong-yoon/.paseo/worktrees/2wosgiwn/yoshi-report-paseo-ops-guide-20261224` (`yoshi/report-paseo-ops-guide_20261224`)
- **검증 원칙**: 로컬 플러그인 소스(`~/.paseo/plugins/`), 플러그인 설정·상태 데이터(`~/.paseo/plugin-settings/`, `~/.paseo/plugin-data/`), 데몬 설정·SQLite DB(`~/.paseo/config.json`, `~/.paseo/paseo.db`), 운영 디렉터리(`~/.paseo-ops/`), macOS 전원 설정(`pmset -g`), Paseo 앱 번들(`/Applications/Paseo.app/Contents/Resources/`)을 직접 조회한 사실만 기록함 (시크릿·토큰·인증값 일체 미포함).

---

## 요약 매트릭스

| 항목 | 핵심 확인 결과 (로컬 실측 근거) | 권장 조치 |
|---|---|---|
| **1. Review Inbox `리뷰 대기` vs `내 작업`** | `gh api user` 로그인 계정이 `truthrylynn`이며, `paseo/shared/inbox.ts`의 `searchQuery()`는 `is:pr is:open review-requested:@me`, `paseo/shared/tabs.ts`의 `tabQueries()`는 `mine: is:pr is:open author:@me`를 사용함. GitHub 정책상 본인(`truthrylynn`)이 연 PR에는 본인 리뷰 요청이 불가하므로 `inbox-22ee34fa.json`에서 `items: 0건`(`리뷰 대기 0`), `mine: 1건`(`truthrylynn/veritas#3`, `내 작업`)으로 분류됨. | 단기: `~/.paseo/plugin-data/review-inbox/actions.json`에 `groups` 커스텀 검색(`countInBand: true`) 추가 / 중장기: 봇 전용 GitHub 계정 분리 후 `truthrylynn`을 리뷰어로 지정 |
| **2. Follow-up 플러그인 활성화** | `~/.paseo/config.json`에 `pluginsEnabled: true` 및 `plugins["follow-up"].enabled: true`로 로드됨. `scopes.json`에 활성 워크스페이스 5개 추적 중(`state.json` 총 14개 중 미보관 5개). 단, `display.json`에서 `enable_chat_cards: false`, `enable_compass: false` 상태이며 `about.json`에 `Claude returned no reply: Not logged in · Please run /login` 실패 기록(`claude auth status` `loggedIn: false`) 존재. | `claude` CLI `/login` 수행(또는 Follow-up `about` 역할 프로바이더 변경), `display.json`의 `enable_chat_cards` 전환 여부 결정, 필요 시 외부 소스 설정 |
| **3. `/clear` 사용 시 보고 체계 영향** | `/clear`(별칭 `/new`)는 클라이언트 슬래시 명령 `kind: "replace-agent-with-draft"`로 현재 에이전트를 즉시 **아카이브(archive)** 하고 새 초안을 엶. 아카이브 시 데몬이 `paseo.db` `agent_subscriptions`에서 `removeBySubscriber`·`removeByTarget`을 실행해 부모-자식 반응형 알림 구독 엣지와 인메모리 컨텍스트가 끊김. 반면 디스크 파일(`REPORTS.md`, `NEEDS-YOU.md`, `bots/*/MEMORY.md`)은 영속 유지됨. | 동일 작업·워커 조율 중에는 `/clear` 대신 에이전트 ID와 `agent_subscriptions` 구독을 유지한 채 토큰만 압축하는 **`/compact` 사용 권장** |
| **4. 맥 잠자기 / `keep-awake` / 모바일 접속** | `pmset -g` 실측값 `sleep 1`, `networkoversleep 0`, `displaysleep 60`, `tcpkeepalive 1`, `womp 1`. 현재 `caffeinate -i -m -w 6519`가 동작 중이나 `keep-awake` 기본 모드는 `mode: "auto"`(마지막 작업 종료 60초 `RELEASE_GRACE_MS` 뒤 해제)이므로 유휴 시 시스템 Sleep 진입 후 모바일 Relay(`https://app.paseo.sh`) 접속이 끊길 수 있음. | `keep-awake` 모드를 **`Always` (`mode: "always"`)** 로 설정하고, 자리 비움 시 시스템 잠자기 대신 **화면 잠금(`Ctrl+Cmd+Q`)** 만 사용 (MacBook의 경우 클램쉘 덮개 닫기 금지) |
| **5. 작업 중 채팅 대기열(Queue) 기능** | 앱 번들 `app-dist` 및 `@paseo:app-settings` 스키마 확인 결과 `sendBehavior` 기본값은 `"steer"`(`"interrupt" \| "steer" \| "queue"`), `sendShortcut` 기본값은 `"enter"`. `"steer"` 모드에서 실행 중 `Enter`는 현재 턴에 즉시 지시(`sendAndSteer`)하고, **`Command/Ctrl+Enter` 또는 전송 버튼 길게 누르기(`onLongPressSend`)** 가 대기열(`queue`)에 추가함. | 작업 중 메시지가 즉시 개입하지 않고 턴 종료 후 순차 실행되길 원하면 **설정 → 일반 → 전송 → 기본 전송(`defaultSend`)** 을 **`대기열`(`queue`)** 로 변경하거나 `Cmd/Ctrl+Enter`(모바일은 전송 버튼 길게 누르기) 사용 |

---

## 1. Review Inbox `리뷰 대기` vs `내 작업` 원인 분석 및 해결책

### 1.1 로컬 코드 및 캐시 데이터 확인 사실

1. **플러그인 설치 경로 및 한국어 탭 명칭**
   - 경로: `~/.paseo/plugins/review-inbox/3bdbc701-bc51-4a44-9c42-9f3a6ce0ec05/checkout/paseo/`
   - `paseo/shared/locales/ko.ts`:
     - `tabs.review`: ``n => `리뷰 대기 ${n}` ``
     - `tabs.work`: ``n => `내 작업 ${n}` `` (`tabs.mine`: ``n => `내 PR ${n}` ``, `tabs.issues`: ``n => `할당·언급 ${n}` ``)
     - `tabs.browse`: ``n => `둘러보기 ${n}` `` (`tabs.searches`: `'저장한 검색'`, `tabs.activity`: ``n => `GitHub 알림 ${n}` ``)

2. **쿼리 분리 구조 (`inbox.ts` vs `tabs.ts`)**
   - **`리뷰 대기` 탭 (`paseo/shared/inbox.ts`)**:
     ```ts
     export function searchQuery(...scopes: string[]): string {
       return ['is:pr is:open review-requested:@me', ...scopes.map(s => s.trim())].filter(Boolean).join(' ')
     }
     ```
     `INBOX_QUERY` GraphQL 검색에 `is:pr is:open review-requested:@me`를 전달한다.
   - **`내 작업` 탭 (`paseo/shared/tabs.ts`)**:
     ```ts
     export function tabQueries(scope: string) {
       const q = (base: string) => [base, 'sort:updated-desc', scope.trim()].filter(Boolean).join(' ')
       return {
         mine: q('is:pr is:open author:@me'),
         assigned: q('is:issue is:open assignee:@me'),
         mentioned: q('is:open mentions:@me'),
       }
     }
     ```
     `TAB_QUERIES.mine`은 `is:pr is:open author:@me`로 본인이 작성한 열린 PR을 가져와 `TURNS = ['me', 'merge', 'reviewer', 'draft', 'unknown']` 순(`내 차례`, `머지 가능`, `리뷰어 차례`, `초안`)으로 그룹화한다.

3. **현재 로컬 데몬의 GitHub 계정 및 실제 캐시 파일 상태**
   - 데몬 머신 `gh api user --jq '.login'` 실행 결과: `truthrylynn` (`paseo/shared/settings.ts`의 `inboxSettings`에서 `githubUser` 기본값은 `""` → `gh` 활성 계정 사용).
   - `~/.paseo/plugin-data/review-inbox/inbox-22ee34fa.json` 실측 데이터:
     - `items` (`리뷰 대기` 목록): **`0`건**
     - `mine` (`내 작업` → `내 PR` 목록): **`1`건** — `truthrylynn/veritas#3` (`"feat: migrate Rust agent orchestrator to veritas with PLAN.md"`, `axes.turn: "reviewer"`, `axes.next.kind: "wait"`)
     - `issues` (`할당·언급` 목록): **`1`건**

4. **근본 원인**
   - 모든 로컬 봇/워커가 주인님과 동일한 `gh` 인증 계정(`truthrylynn`)으로 `gh pr create --assignee @me`를 실행해 PR을 생성하므로 PR의 `author`가 `truthrylynn`(`@me`)이 된다.
   - **GitHub 플랫폼 제약상 PR 작성자(`author`) 본인을 해당 PR의 Reviewer(`reviewRequests`)로 지정할 수 없다.**
   - 따라서 `truthrylynn` 계정으로 올린 PR은 절대 `review-requested:@me` 조건을 만족할 수 없어 `리뷰 대기` 탭이 항상 비어 있고(`0건`), `author:@me` 조건을 만족하여 `내 작업` 탭 하위에만 표시된다.

### 1.2 해결책 비교 및 적용 방법

`paseo/shared/actions.ts` 및 `paseo/shared/searches.ts`, `paseo/server/store.ts`를 확인한 결과, `~/.paseo/plugin-data/review-inbox/actions.json`은 플러그인이 덮어쓰지 않고 읽기만 하는 사용자 정의 파일(`ACTIONS_FILE = 'actions.json'`)이다. (현재 로컬에 `actions.json` 파일 미존재 확인)

| 구분 | 방안 A: `actions.json` 커스텀 검색 그룹 (`groups`) 활용 | 방안 B: 봇 전용 GitHub 계정 분리 (예: `veritas-bot`) |
|---|---|---|
| **동작 원리** | `paseo/shared/actions.ts`의 `parseActions()`와 `searches.ts`의 `searchGroups()`가 `~/.paseo/plugin-data/review-inbox/actions.json`의 `groups` 배열(최대 `MAX_GROUPS = 15`)을 읽어 `둘러보기(Browse) → 저장한 검색` 및 상단 밴드 카운트(`countInBand: true` 시 `bandSearchCount`)에 노출 | 워커/봇이 별도 GitHub 계정으로 PR을 생성하고 `--reviewer truthrylynn`을 요청하여 `truthrylynn`의 `review-requested:@me`에 정식 유입 |
| **장점** | 추가 GitHub 계정·토큰·권한 관리 불필요, JSON 파일 1개 생성만으로 즉시 적용 가능, `review/20261224` 등 타겟 브랜치·라벨별 세분화 가능 | Review Inbox의 **핵심 기능(`리뷰 대기` 탭 유입, Claude 자동 요약 `summaryPrompt`, 자동 리뷰 `autoReview`의 Pending Review 생성, `Post and Approve` 직접 액션)** 을 100% 원래 설계대로 사용 가능 |
| **단점** | `리뷰 대기` 탭(`review-requested:@me` 하드코딩) 자체가 아니라 `둘러보기 → 저장한 검색` 탭과 상단 요약 밴드(`저장한 검색 N`)에 표시되며, 본인 PR이므로 GitHub `APPROVE` 판정 제출은 여전히 불가 | 별도 GitHub 계정 생성, `truthrylynn/veritas` Collaborator 초대, 봇 실행 환경의 `GH_TOKEN`/계정 분리 관리 필요 |
| **적합 상황** | 단일 계정(`truthrylynn`)을 유지하면서 봇이 올린 검토 대상 PR을 빠르게 모아 보고 싶을 때 | 주인님(`truthrylynn`)이 실제 Reviewer로서 승인(`APPROVE`)/변경요청(`REQUEST_CHANGES`) 및 Auto Review 기능을 완전히 활용하고 싶을 때 |

#### 적용 방법 A: `~/.paseo/plugin-data/review-inbox/actions.json` 작성 예시
`paseo/shared/actions.ts`의 `parseActions` 스키마(`id`, `name`, `query`, `scope: 'prs' | 'issues'`, `countInBand?: boolean`) 및 `searches.ts`의 `BUILT_IN_GROUPS`(`involves-me`, `reviewed-by-me`, `my-open-issues`) 병합 규칙에 맞춘 설정 파일:

```json
{
  "groups": [
    {
      "id": "bot-prs-to-review",
      "name": "봇 작업 PR (리뷰 대기)",
      "scope": "prs",
      "query": "repo:truthrylynn/veritas is:open author:truthrylynn -is:draft",
      "countInBand": true
    }
  ],
  "buttons": [
    {
      "id": "review-my-bot-pr",
      "name": "봇 PR 코드 리뷰",
      "scope": "pr",
      "prompt": "{{.PrUrl}} 변경사항을 `gh pr diff {{.PrUrl}}`로 읽고 버그·성능·테스트 누락 여부를 리뷰해 줘."
    }
  ]
}
```
> 참고: `scope: "pr"` 버튼을 함께 등록하면 `내 작업` 탭의 본인 PR 카드에서도 원클릭으로 에이전트 컴포저에 리뷰 프롬프트를 채울 수 있다(`paseo/shared/actions.ts` `VARIABLES`: `RepoName`, `PrNumber`, `PrUrl`, `PrTitle`, `HeadRefName`, `BaseRefName` 등 지원).

#### 적용 방법 B: 봇 전용 GitHub 계정 운영 절차
1. 봇 전용 GitHub 계정을 생성하고 `truthrylynn/veritas` 저장소에 Write 권한 Collaborator로 초대.
2. Paseo 데몬의 기본 `gh` 로그인은 `truthrylynn`으로 유지(Review Inbox의 `githubUser`가 `truthrylynn` 기준으로 `review-requested:@me` 조회).
3. 봇/워커가 PR을 올릴 때만 봇 계정 자격증명으로 푸시 및 `gh pr create --reviewer truthrylynn` 실행.

---

## 2. Follow-up 플러그인 현재 상태 및 활성화 방안

### 2.1 로컬 설정 및 데이터 파일 실측 결과

1. **데몬 플러그인 로드 상태 (`~/.paseo/config.json`)**
   - `pluginsEnabled: true`
   - `plugins["follow-up"]`:
     - `source`: `"directory"`
     - `path`: `"/Users/youdong-yoon/.paseo/plugins/follow-up/3b0db5ea-69b8-4b0b-8561-f21ed3b6ef7e/node_modules/paseo-follow-up"`
     - `enabled`: `true`

2. **표시 및 기능 스위치 (`~/.paseo/plugin-settings/follow-up/display.json`)**
   - 현재 켜져 있는 주요 키(`true`):
     - `enable_header_button`, `enable_composer_pill`, `enable_inbox`, `enable_inbox_pr_closed`, `enable_brief_nudge`, `enable_overseer`, `enable_new_sidebar_row`, `enable_catch_up_sidebar_row`, `enable_dispatch`, `enable_prs`, `enable_prs_sidebar_row`, `enable_dock_beside_chat`, `enable_cards`, `enable_chat_questions`, `enable_summaries`
   - 현재 꺼져 있는 키(`false`):
     - **`enable_chat_cards: false`**: `shared/display.ts` 주석 기준, `false`일 때 Follow-up 워커가 에이전트 채팅창 하단에 턴 종료 요약 카드·수리/답변/완료 카드를 덧붙이지 않음(`plugin-settings.before-switch/display.json` 백업본에서는 `true`였으나 이후 `false`로 전환됨). 단, Needs you 인박스·Home·컴포저 Pill에는 정상 집계됨.
     - **`enable_compass: false`**: Compass(일일 브리프 방향성/플랜 기능) 비활성화.
     - **`enable_issues: false`**: Pull requests 페이지 내 Issue triage 탭 비활성화(기본값 `false`).
     - **`enable_workspace_view_beta: false`**: 실험적 인덱스/리더 워크스페이스 뷰 비활성화(기본값 `false`).

3. **워크스페이스 추적 범위 (`~/.paseo/plugin-data/follow-up/scopes.json` & `state.json`)**
   - `state.json`: 총 **14개** 워크스페이스 등록(`enable_tracking: true`), 이 중 9개는 `archived: true`, **5개가 활성(`archived: false`)**.
   - `scopes.json`: `workflows: "github"`, `dispositions: "dry-run"`, 활성 메인 에이전트 **5개** 정상 매핑됨:
     - `wks_647b6e5a0e8001fc` (`88bd8667-...`)
     - `wks_761968c6a372f004` (`8fb479c1-...`)
     - `wks_99cd73acdc92fcb6` (`a177994f-...`, `paseo-progress` `runFile` 연동 포함)
     - `wks_9dc07f8f05a4a848` (`75aacfeb-...`, 현재 `WO-20261224-03` 워크스페이스)
     - `wks_ebd3dabbdb8714fb` (`c077dc71-...`)

4. **요약(Summaries) 오류 및 `claude` CLI 미로그인 (`~/.paseo/plugin-data/follow-up/about.json`)**
   - `about.json` 실측 내용:
     - `entries`: `{}` (생성 성공한 한 줄 요약 0건)
     - `daily`: `{"date": "2026-12-24", "count": 19}`
     - `failures`: `wks_761968c6a372f004` → `"Claude returned no reply: Not logged in · Please run /login"`
   - 원인 교차 확인:
     - 로컬 터미널에서 `claude auth status` 실행 결과 `{"loggedIn": false, "authMethod": "none", "apiProvider": "firstParty"}` 확인.
     - `shared/agent-settings.ts`의 `ROLE_DEFAULTS`를 보면 Follow-up의 5개 특수 역할(`about`, `overseer`, `recovery`, `ranker`, `dispatch`) 기본 프로바이더가 모두 `provider: "claude"`(`about`은 `claude`/`haiku`, `ranker`는 `claude`/`sonnet`)로 지정되어 있으며, 현재 `~/.paseo/plugin-data/follow-up/agents.json` 오버라이드 파일이 존재하지 않아 기본값인 headless `claude` CLI를 호출하다가 실패함. (참고: Review Inbox의 PR 요약 기능 역시 `paseo/OVERVIEW.md` 기준 데몬 머신의 `claude` CLI 로그인에 의존함.)

5. **외부 소스 온보딩 상태 (`~/.paseo/plugin-data/follow-up/source-setup.json` & `morning-brief.json`)**
   - `source-setup.json`: `startedAt: null`, `finishedAt: null`, `everOnAt: null`, `tested: {}`, `applied: {}`, `freshOff: true` (`2026-12-23T11:01:24.856Z`), `inviteAt: "2026-12-23T11:02:26.513Z"`.
   - `morning-brief.json`: `sources.on: {}` — 최초 설치 시 외부 MCP 소스(Linear, Slack, Mail, Calendar 등)가 기본 Off(`freshOff: true`)로 설정된 뒤 아직 온보딩 마법사(`Set up`)를 실행하지 않은 상태임.

### 2.2 Follow-up 완전 활성화 체크리스트

- [ ] **1단계: `claude` CLI 로그인 또는 Follow-up 보조 에이전트(Roles) 프로바이더 변경**
  - 방법 1 (권장 — Review Inbox 요약까지 동시 해결): 데몬 Mac 터미널에서 `claude` 실행 후 `/login`(또는 `claude auth login`)을 완료하여 `claude auth status`의 `loggedIn`을 `true`로 전환.
  - 방법 2 (`claude` 구독 미사용 시): Paseo 좌측 사이드바 **Follow-up → Settings → Agents**에서 `Summaries (about)`, `Assistant (overseer)`, `Recovery`, `New work (dispatch)` 역할을 현재 활성화된 프로바이더(예: `antigravity` / `better-paseo-antigravity` 또는 `codex`)로 변경하여 `~/.paseo/plugin-data/follow-up/agents.json` 생성 (`shared/agent-settings.ts` 기준 `ranker`는 `guardedProvider`인 `claude`/`codex`/`pi`/`opencode`에서만 실행 가능).
- [ ] **2단계: 채팅 내 Follow-up 상태 카드 표시 여부 결정 (`display.json`)**
  - 에이전트 채팅 타임라인 하단에도 Follow-up 요약/결정 카드를 표시하려면 Follow-up **Settings → Chats & display**에서 채팅 카드 옵션을 켜거나 `~/.paseo/plugin-settings/follow-up/display.json`의 `"enable_chat_cards": true`로 변경 (깔끔한 기본 채팅 UI를 선호해 의도적으로 끈 경우 `false` 유지; Needs you 인박스와 사이드바는 `false`여도 정상 동작).
- [ ] **3단계: GitHub CLI(`gh`) 연동 확인 및 리뷰어 기본값 점검**
  - `gh` 로그인(`truthrylynn`)은 이미 정상이므로 PR 페이지(`enable_prs: true`)는 즉시 동작함. 자동 리뷰어 추천을 쓰려면 Follow-up 설정에서 `reviewers.json` 기본 리뷰어를 지정.
- [ ] **4단계: 외부 소스(Linear/Slack 등) 연동 또는 초대 배너 정리 (`source-setup.json`)**
  - 외부 MCP 소스를 브리프/우선순위에 연동하려면 Follow-up Home의 `"Set up"` 배너에서 스캔·연결 진행(`everOnAt` 기록 시 배너 자동 종료).
  - GitHub과 로컬 워크스페이스 추적만 사용할 경우 Home의 소스 설정 초대 행에서 **Remove**를 눌러 `inviteRemovedAt`을 기록하고 경고 배너를 숨김.

---

## 3. `/clear` 사용 시 보고 체계 영향 및 `/compact` 권장 근거

### 3.1 로컬 코드·DB·파일 실측 구조

1. **Paseo에서 `/clear`의 실제 동작 (`app-dist` 및 `paseo-bots` 컴포저 코드)**
   - `/Applications/Paseo.app/Contents/Resources/app-dist/_expo/static/js/web/index-f2a8ccc8a7d26ad200ae10a32da58571.js` 및 `@oliexe/paseo-bots/client/chat/composer/logic.ts` 확인 결과:
     ```ts
     {
       name: "clear",
       aliases: ["new"],
       description: "Archive this agent and start a fresh draft",
       kind: "replace-agent-with-draft",
       execution: "immediate"
     }
     ```
   - 한국어 번역(`ko-c47207047d41a214ecd8290267006de5.js`): `clientCommands.freshDraft: "이 에이전트를 보관하고 새 초안을 시작합니다"`.
   - 즉, Paseo의 `/clear`는 기존 에이전트의 대화 기록만 비우는 명령이 아니라, **기존 에이전트(`agentId`)에 대해 `archiveAgent({ serverId, agentId })`를 호출해 보관(종료) 처리하고, 완전히 새로운 초안(새 `agentId` 발급 예정)으로 교체하는 클라이언트 즉시 실행 명령**이다.

2. **`~/.paseo/paseo.db`의 `agent_subscriptions` 스키마 및 아카이브 시 정리 로직**
   - `sqlite3 ~/.paseo/paseo.db ".schema agent_subscriptions"` 확인 결과 (현재 14개 구독 행 존재):
     ```sql
     CREATE TABLE agent_subscriptions (
       id TEXT PRIMARY KEY,
       subscriber_agent_id TEXT NOT NULL,
       target_agent_id TEXT NOT NULL,
       target_server_id TEXT,
       bound_to_parent INTEGER NOT NULL CHECK (bound_to_parent IN (0, 1)),
       last_notified_turn_id TEXT,
       created_at TEXT NOT NULL,
       updated_at TEXT NOT NULL
     );
     ```
   - 실제 DB 행 예시: 코디네이터 `9cba101e-...`(요시)가 워커 `75aacfeb-...`(본 리포트 워커)를 `bound_to_parent = 1`로 구독(`c44acb84-...`), `a177994f-...`(설기)가 하위 워커들을 `bound_to_parent = 1`로 구독, 팀/상위 에이전트 `9bc49dec-...`가 코디네이터들을 `bound_to_parent = 0`으로 구독 중.
   - `/Applications/Paseo.app/Contents/Resources/app.asar` 내 데몬 구독 관리자 코드 확인 결과, 에이전트가 아카이브/삭제되면 다음 정리가 즉시 실행된다:
     1. `deps.store.removeBySubscriber(input.agentId)`: 해당 에이전트가 하위 워커들을 감시하던 **모든 발신 구독(`subscriber_agent_id = agentId`)을 `DELETE`하고 감시 워처(`stopWatch`)를 중단**함.
     2. `deps.store.removeByTarget(input.agentId, null)`: 다른 에이전트가 이 에이전트를 감시하던 **모든 수신 구독(`target_agent_id = agentId`)을 `DELETE`** 함.

3. **디스크 기반 운영 보고 체계 파일(`~/.paseo-ops/`)의 영속성**
   - `~/.paseo-ops/work-orders/REPORTS.md` (7,369 bytes): 설기·우사기·테오 등 모든 봇의 완료 보고가 최신순으로 누적 기록되는 마크다운 파일.
   - `~/.paseo-ops/work-orders/NEEDS-YOU.md` (959 bytes): 주인님 결재·병합·설정 대기 체크리스트(`WO-20261224-01` PR #3 병합 대기 등).
   - `~/.paseo-ops/work-orders/active/WO-*.md`: 작업지시서별 진행 로그 및 `## 8. 재개 카드`.
   - `~/.paseo-ops/bots/bot-{sui,usagi,yoshi,theo,antigravity}/MEMORY.md` ( 및 `SOUL.md`): 각 봇의 역할, 작업 저장소, Git Flow 원칙을 담은 영구 메모리 파일.

### 3.2 `/clear` vs `/compact` 영향 비교표

| 비교 축 | `/clear` (별칭 `/new`) 실행 시 | `/compact` 실행 시 |
|---|---|---|
| **에이전트 세션 ID (`agentId`)** | 기존 `agentId` **아카이브(보관)** 후 새 초안(새 `agentId`) 생성 | **기존 `agentId` 그대로 유지** |
| **`paseo.db` `agent_subscriptions`** | `removeBySubscriber` 및 `removeByTarget` 호출로 **기존 구독 행 영구 삭제** → 실행 중이던 하위 워커가 완료되어도 새 채팅으로 자동 완료 알림(reactive wakeup)이 오지 않음 | **구독 테이블 행 100% 보존** (`last_notified_turn_id`에 `acp:auto-compact:...` 형태로 이어지며 워커 완료 알림 정상 수신) |
| **Follow-up `scopes.json` 매핑** | 기존 `mainAgentId`가 아카이브 처리되어 워크스페이스 메인 에이전트 추적 연결 재설정 필요 | `mainAgentId` 유지, 워크스페이스 목표·PR·할 일 추적 연속성 유지 |
| **대화 컨텍스트 (RAM/타임라인)** | 완전히 빈 상태로 초기화 (직전 지시 맥락·미기록 변수 소실) | 이전 턴 핵심 맥락을 요약문으로 압축해 컨텍스트 윈도우 확보 (`ko.js`: `"컨텍스트가 수동으로 압축되었습니다"`) |
| **로컬 파일 (`REPORTS.md`, `NEEDS-YOU.md`, `WO-*.md`, `MEMORY.md`)** | 디스크 파일이므로 **영향 없음 (보존됨)** | 디스크 파일이므로 **영향 없음 (보존됨)** |

### 3.3 운영 지침 (`/compact` 권장 근거)
- **진행 중인 작업·워커 조율 중에는 반드시 `/compact`를 사용한다**: 코디네이터 봇(스이·우사기·요시·테오·Antigravity)이 하위 워커를 띄워 두고 결과를 기다리는 도중 `/clear`를 실행하면 `agent_subscriptions` 레코드가 삭제되어 **하위 워커의 완료 보고 이벤트가 유실(고아 워커화)** 된다. 반면 `/compact`(및 설치된 `paseo-auto-compact`, `agy-auto-compact` 플러그인)는 동일 `agentId`와 DB 구독 엣지를 유지하므로 보고 체계가 끊기지 않는다. (`paseo.db`의 `254259f6-...` 행에서 실제 `acp:auto-compact:...` 턴 ID로 구독이 유지된 것이 실측됨.)
- **`~/.paseo-ops/bot-modes/README.md` 8절(컨텍스트 30% 규칙) 준수**: 컨텍스트 사용량이 30%를 넘기면 먼저 `WO-YYYYMMDD-NN.md`의 `## 진행 로그`·`## 재개 카드`, 완료 건은 `REPORTS.md` / `NEEDS-YOU.md`, 장기 규칙은 `MEMORY.md`에 기록한 뒤, **이어지는 업무면 `/compact`**, **완전히 무관한 새 업무이고 대기 중인 하위 워커가 없을 때만 `/clear`(또는 새 채팅)** 로 전환한다.

---

## 4. 맥 잠자기 / `keep-awake` / 모바일 접속 운영 가이드

### 4.1 `pmset -g` 및 프로세스 실측값

로컬 데몬 머신(Mac)에서 `pmset -g` 및 `ps aux`를 실행해 확인한 실제 전원 상태:

| `pmset -g` 키 | 현재 실측값 | 의미 및 모바일 접속 영향 |
|---|---|---|
| `sleep` | `1 (sleep prevented by powerd, caffeinate)` | 유휴 시스템 잠자기 타이머가 **1분**(최소 단위)으로 매우 짧게 설정되어 있음. 현재는 실행 중인 에이전트가 있어 `caffeinate`가 막고 있으나, Hold가 풀리면 곧바로 시스템 Sleep 진입 가능 |
| `displaysleep` | `60` | 디스플레이 꺼짐 60분 |
| `disksleep` | `10` | 디스크 절전 10분 |
| `networkoversleep` | `0` | 잠자기 중 네트워크 유지 비활성화 |
| `tcpkeepalive` | `1` | TCP KeepAlive 활성화 (단, 시스템 Sleep 진입 시 Paseo 데몬 프로세스 스케줄링이 멈춰 WebSocket/Relay 응답 불가) |
| `womp` | `1` | Wake on Magic Packet (동일 LAN 매직패킷 깨우기만 허용; 외부 모바일 LTE/5G에서 Paseo Relay `https://app.paseo.sh` 경유 접속은 잠든 Mac을 깨울 수 없음) |
| `powernap` / `ttyskeepawake` | `1` / `1` | Power Nap 및 활성 TTY 세션 시 깨어 있음 유지 |

- 현재 실행 중인 프로세스 실측:
  ```text
  caffeinate -i -m -w 6519
  ```

### 4.2 `keep-awake` 플러그인 코드 및 `OVERVIEW.md` 확인 사실

- **플러그인 경로**: `~/.paseo/plugins/keep-awake/0062342b-00f6-49e6-b7ac-be7c17eb36d7/node_modules/paseo-keep-awake/` (`~/.paseo/config.json`에서 `enabled: true`)
- **호스트 명령 생성 (`server/command.ts` `suppressionCommand`)**:
  - macOS(`platform === "darwin"`)에서 기본 실행 인자: **`caffeinate -i -m -w <watchPid>`** (`-i`: 시스템 유휴 잠자기 방지, `-m`: 디스크 유휴 잠자기 방지, `-w`: 플러그인 호스트 PID 종료 시 자동 해제).
  - `keepDisplayAwake: true` 설정 시에만 `-d`(디스플레이 잠자기 방지) 플래그가 추가됨 (기본값 `false`).
- **모드 및 유예 시간 (`shared/settings.ts`, `index.server.ts`, `server/suppressor.ts`)**:
  - `KEEP_AWAKE_MODES = ["off", "auto", "always"]`, 기본값은 **`mode: "auto"` (UI 표기: `While an agent is working`)**.
  - 현재 `~/.paseo/plugin-settings/keep-awake` 디렉터리가 없어 기본값(`mode: "auto"`, `keepDisplayAwake: false`)으로 동작 중임.
  - `mode: "auto"`일 때는 활성 에이전트·서브에이전트·백그라운드 작업이 모두 끝난 뒤 **`RELEASE_GRACE_MS = 60_000`(1분)** 후 `caffeinate` 프로세스를 종료(`SIGTERM`)한다.
- **`OVERVIEW.md`에 명시된 주요 한계점**:
  1. 이미 잠든 머신을 원격에서 깨울 수는 없음 (*"It prevents sleep but can't wake a machine that is already asleep"*).
  2. **Heartbeat 전용 백그라운드 작업**은 호스트를 깨어 있게 붙잡지 않음 (*"Heartbeat-only background work doesn't hold the host awake... Use **Always** if you rely on one to run unattended"*).
  3. **예약 실행(Scheduled runs)** 으로 새 에이전트를 띄우는 작업은 실행 전까지 플러그인에 보이지 않으므로, 실행 시각 전에 Mac이 잠들 수 있음 (*"Scheduled runs that start new agents aren't visible to the plugin, so the host can sleep before one fires unless the mode is **Always**"*).
  4. Apple Silicon MacBook의 경우 **노트북 덮개(Lid)를 닫으면 `caffeinate`로도 클램쉘 잠자기를 막을 수 없음**.

### 4.3 화면 잠금(`Ctrl+Cmd+Q`) vs 실제 Sleep 차이 및 `Always` 권장 근거

| 구분 | 화면 잠금 (`Ctrl + Cmd + Q`) + `keep-awake: Always` | 실제 시스템 Sleep (애플 메뉴 → 잠자기 / `auto` 유휴 해제 후 `sleep 1` 발동) |
|---|---|---|
| **디스플레이 및 보안** | 화면 즉시 잠금 및 잠시 후 모니터 전원만 절전(`keepDisplayAwake: false` 시 `-d` 미사용으로 모니터는 정상 꺼짐) | 화면 및 시스템 전체 절전 |
| **CPU · 디스크 · 네트워크** | `caffeinate -i -m`이 시스템·디스크 유휴 잠자기를 막아 Paseo 데몬(`127.0.0.1:6767`) 및 Relay(`daemon.relay.enabled: true`) 상시 연결 유지 | 프로세스 동결 + `networkoversleep 0`으로 Relay 연결 끊김 (`hostOffline`) |
| **모바일 접속 (`app.paseo.sh`)** | 외부에서 스마트폰으로 언제든 접속해 새 작업 지시·봇 호출·리뷰 인박스 확인 가능 | 모든 에이전트가 쉬는 순간 1분(`RELEASE_GRACE_MS`) + `sleep 1` 뒤 Mac이 잠들어 **모바일에서 접속 및 새 작업 시작 불가** |
| **스케줄 / Heartbeat / 봇 루틴** | 정시 실행 보장 | 실행 전 호스트가 잠들면 깨어날 때까지 누락·지연 |

- **권장 설정**:
  1. Paseo 워크스페이스 상단 헤더의 **Keep Awake 아이콘**(또는 Command Center / Settings → Keep Awake)에서 모드를 **`Always`** 로 변경 (`keepDisplayAwake`는 `Off`로 두어 모니터 번인·전력 낭비 방지).
  2. 외출·퇴근 시 절대 애플 메뉴의 `잠자기(Sleep)`를 누르지 말고 **`Ctrl + Cmd + Q`(화면 잠금)** 만 실행.

---

## 5. 작업 중 채팅 대기열(Queue) 기능 및 설정 가이드

### 5.1 `app-dist` 번들 내 코드 및 설정 키 실측

`/Applications/Paseo.app/Contents/Resources/app-dist/_expo/static/js/web/` 하위의 메인 번들(`index-f2a8ccc8a7d26ad200ae10a32da58571.js`), 설정 화면 번들(`settings-screen-acaf3d7160705de6f99f726d6922daf4.js`), 한국어 로케일 번들(`ko-c47207047d41a214ecd8290267006de5.js`), 그리고 이를 미러링하는 `@oliexe/paseo-bots/client/chat/composer/{storage.ts,logic.ts}`에서 확인한 정확한 심볼과 동작은 다음과 같다.

1. **저장소 키 및 스키마**
   - 클라이언트 설정 스토리지 키: `APP_SETTINGS_KEY = "@paseo:app-settings"` (Web은 `localStorage`, 모바일/네이티브는 `RNCAsyncStorage`).
   - 설정 필드 및 기본값:
     - **`sendBehavior`**: `z.enum(["interrupt", "steer", "queue"]).catch("steer")` — **기본값 `"steer"`** (과거 `"interrupt"` 설정값도 마이그레이션을 통해 `"steer"`로 전환됨).
     - **`sendShortcut`**: `z.enum(["enter", "mod-enter"]).catch("enter")` — **기본값 `"enter"`**.

2. **기본 액션 vs 대체(Alternate) 액션 분기 로직 (`index-*.js` 모듈 `3618`)**
   - `runDefaultSendAction` (일반 전송):
     ```js
     function runDefaultSendAction(n) {
       "queue" === n.defaultSendBehavior && n.isAgentRunning && n.onQueue
         ? n.handleQueueMessage()
         : n.handleSendMessage();
     }
     ```
   - `resolveAlternateSendAction` & `runAlternateSendAction` (보조 전송):
     ```js
     function resolveAlternateSendAction(n) {
       return n.isAgentRunning && n.onQueue
         ? ("queue" === n.defaultSendBehavior ? "send" : "queue")
         : null;
     }
     ```
   - `resolveActiveSendBehavior` (권한 프롬프트 대기 중 예외 처리):
     ```js
     resolveActiveSendBehavior = function(behavior, hasPendingPermission, canQueue) {
       return "queue" !== behavior ? behavior : hasPendingPermission ? "interrupt" : canQueue ? "queue" : "steer";
     }
     ```
     > 에이전트가 도구 권한 승인(Permission prompt)을 기다리는 중에는 대기열에 넣으면 영구 블로킹되므로 `"queue"` 모드여도 자동으로 `"interrupt"`로 전환해 즉시 전달한다.

### 5.2 에이전트 실행 중(`isAgentRunning === true`) 입력 방식별 동작 표

#### A. `전송 단축키(sendShortcut)`가 기본값 `Enter`일 때 (`ko.js` `settings.general.defaultSend.descriptions` 실측)

| `기본 전송` (`sendBehavior`) | 한국어 옵션명 | `Enter` 또는 전송 버튼 짧게 클릭 (`onDefaultSendAction`) | `Command/Ctrl + Enter` 또는 전송 버튼 **길게 누르기** (`onLongPressSend` / `runAlternateSendAction`) | `Shift + Enter` |
|---|---|---|---|---|
| **`"steer"` (기본값)** | **지시** | **현재 실행 중인 턴에 즉시 지시 추가** (`보내고 지시 추가` / `Send and steer`) | **대기열에 추가** (`길게 눌러 대기열에 추가` / `Queue message`) — 현재 턴이 끝난 뒤 자동 전송 | 줄바꿈 |
| **`"queue"`** | **대기열** | **대기열에 추가** (`메시지 대기열에 추가` / `Queue message`) — 현재 턴이 끝난 뒤 순차 전송 | **즉시 제출(개입)** (`길게 눌러 지금 보내기` / `Send now`) | 줄바꿈 |
| **`"interrupt"`** | **중단** | **현재 턴을 중단하고 새 메시지 전송** (`보내고 중단` / `Send and interrupt`) | **대기열에 추가** (`길게 눌러 대기열에 추가` / `Queue message`) | 줄바꿈 |

#### B. `전송 단축키(sendShortcut)`를 `Command/Ctrl + Enter` (`"mod-enter"`)로 바꾼 경우 (`commandEnterDescriptions` 실측)
- `resolveMessageInputEnterAction`에서 `"mod-enter" === n.sendShortcut`이면 `Enter`는 항상 **줄바꿈**만 수행하고, `Command/Ctrl + Enter`가 선택된 `sendBehavior`의 **기본 동작(`default-send`)** 을 수행한다 (`"queue"`면 대기열 추가, `"steer"`면 현재 턴 지시, `"interrupt"`면 중단).
- 이 경우에도 전송 버튼을 **길게 누르기(`onLongPressSend`)** 하면 반대 동작(`"steer"`/`"interrupt"`일 때는 대기열 추가, `"queue"`일 때는 즉시 전송; 터치 기기에서는 `ImpactFeedbackStyle.Medium` 햅틱 발생)을 실행할 수 있다.

### 5.3 대기열 관리 UI 및 설정 변경 방법

1. **대기열에 들어간 메시지 관리 (`ko.js` `composer.queue`)**
   - 컴포저 상단 `대기열에 있는 메시지` 영역에서 대기 중인 각 항목에 대해 **편집(`edit`)**, **지금 보내기(`sendNow`)**, **취소(`cancel`)** 가 가능하며, 에이전트를 수동 중지한 경우 사용자가 다음 메시지를 보낼 때까지 대기열 자동 소진(drain)이 일시 중지(`paused`)된다.
2. **설정 변경 경로**
   - Paseo 앱 **설정(Settings) → 일반(`general.title`: "일반") → 전송(`general.sending`: "전송")** 섹션 이동:
     - **전송 단축키** (`settings.general.sendShortcut.label`): `Enter` 또는 `⌘/Ctrl+Enter` 선택
     - **기본 전송** (`settings.general.defaultSend.label`): `지시`(`steer`), `대기열`(`queue`), `중단`(`interrupt`) 중 선택
   - 참고: `paseo-bots` 플러그인 채팅창(`@oliexe/paseo-bots/client/chat/composer/storage.ts`의 `useSendBehavior()`)도 `@paseo:app-settings`의 `sendBehavior` 값을 실시간 구독(포커스/스토리지 이벤트 및 5초 폴링)하므로 Paseo 일반 설정에서 한 번 바꾸면 일반 에이전트 채팅과 봇 채팅 모두에 동일하게 반영된다.
