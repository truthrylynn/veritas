# Git Flow Guide (for Paseo Multi-Agent Workflow)

이 문서는 Paseo 환경에서 여러 AI 에이전트(Bot)가 Git worktree 기반으로 병렬 작업할 때 준수해야 하는 브랜치 전략 및 병합 규칙을 정의합니다.

---

## 1. 브랜치 구조 및 역할

| 계층 | 브랜치명 | 역할 | 직접 커밋 / Push |
| :--- | :--- | :--- | :--- |
| **1. 운영** | `production` | 실제 서비스 운영 및 저장소 기본 브랜치 (최종 배포 기준, `main` 미사용) | ❌ 금지 (PR/병합만 허용) |
| **2. 테스트** | `staging` | 운영 배포 전 통합 테스트 및 QA 검증 브랜치 | ❌ 금지 (PR/병합만 허용) |
| **3. 당일 병합** | `review/{yyyymmdd}` | 당일(KST) 완료된 기능 및 수정 작업의 1차 병합 브랜치 (예: `review/20261224`, 없으면 `staging`에서 생성) | ❌ 금지 (에이전트 PR만 허용) |
| **4. 기능 통합** | `feature/{기능명}` | 단위 기능별 작업 내용을 모으는 중간 병합 브랜치 | ❌ 금지 (하위 작업 브랜치 병합) |
| **5. 봇 작업** | `{bot-name}/{작업내용}_{yyyymmdd}` | 개별 AI 에이전트가 실제 코드를 수정·테스트하는 격리 브랜치 | ✅ 허용 (Worktree 전용) |
| **6. 긴급 수정** | `hotfix/{작업내용}_{yyyymmdd}` | `production` 운영 장애 긴급 대응용 격리 브랜치 | ✅ 허용 (Worktree 전용) |

> **기본 브랜치 안내**: 이 저장소의 기본 브랜치는 `production`이며, `main` 브랜치는 사용하지 않습니다.

---

## 2. 브랜치 네이밍 규칙

### 에이전트 작업 브랜치
모든 봇은 지정된 형식에 맞춰 새 브랜치(및 worktree)를 생성해야 합니다.

```text
{bot-name}/{작업내용}_{yyyymmdd}
```

- `{bot-name}`: 소문자 영문 (예: `yoshi`, `theo`, `usagi`, `sui`, `antigravity`, `claude`)
- `{작업내용}`: 하이픈(`-`)으로 연결한 간결한 영문 케밥 케이스(kebab-case)
- `{yyyymmdd}`: 작업 시작 기준 8자리 날짜 (KST)

**예시**
- `yoshi/fix-redis-pool_20261223`
- `theo/add-invoice-parser_20261223`
- `usagi/refactor-bl-table_20261224`

### 기능 통합 브랜치
- `feature/{기능명}` (예: `feature/carrier-invoice-scraping`, `feature/kream-pda-barcode`)

### 당일 병합(Review) 브랜치
- `review/{yyyymmdd}` (예: `review/20261224`)
- `{yyyymmdd}`: 당일 날짜 8자리 (KST)
- 당일(KST) `review/{yyyymmdd}` 브랜치가 아직 없으면 `staging`에서 생성합니다.

### 긴급 수정(Hotfix) 브랜치
- `hotfix/{작업내용}_{yyyymmdd}` (예: `hotfix/fix-auth-token-crash_20261223`)
- 반드시 `production` 브랜치에서 직접 분기합니다.

---

## 3. 작업 및 병합 흐름 (Workflow)

### 일반 개발 흐름

```text
{bot-name}/{작업내용}_{yyyymmdd}
        │
        ▼ (1. 단위 기능 PR & 검수)
feature/{기능명}  (또는 독립 작업 시 review/{yyyymmdd} 직행)
        │
        ▼ (2. 당일 완료분 병합 & 충돌 해결)
review/{yyyymmdd}
        │
        ▼ (3. 일일 검토 후 통합 테스트 배포)
staging
        │
        ▼ (4. QA 통과 및 최종 승인 후 운영 배포)
production
```

1. **브랜치 생성 (Start)**
   - 기본 기준점: `feature/{기능명}` (해당 기능 브랜치가 없다면 당일 `review/{yyyymmdd}` 또는 `staging`에서 분기하며, 당일(KST) `review/{yyyymmdd}` 브랜치가 아직 없으면 `staging`에서 생성)
   - Paseo에서 각 에이전트는 독립된 Git worktree에서 `{bot-name}/{작업내용}_{yyyymmdd}` 브랜치를 체크아웃해 작업합니다.
2. **작업 및 검증 (Work & Verify)**
   - 작업 범위를 최소화하고, 변경 사항에 대한 빌드/린트/테스트를 통과한 뒤 커밋합니다.
   - 커밋 메시지 컨벤션: `feat:`, `fix:`, `refactor:`, `chore:`, `docs:`, `perf:`, `ci:` 등 **Conventional Commits** 준수.
3. **기능 병합 (→ `feature/*`)**
   - 동일한 기능에 속한 여러 봇의 작업 브랜치는 먼저 `feature/{기능명}`에 병합합니다.
4. **당일 작업 병합 (→ `review/{yyyymmdd}`)**
   - 당일 작업이 완료된 `feature/{기능명}`(또는 단발성 작업 브랜치)은 당일(KST) `review/{yyyymmdd}` 브랜치(예: `review/20261224`)로 PR/병합합니다. 당일 브랜치가 아직 없으면 `staging`에서 먼저 생성합니다.
   - 사용자(리뷰어)는 퇴근 전 또는 작업 마무리 시점에 `review/{yyyymmdd}` 브랜치 기준으로 전체 당일 변경점을 한 번에 검수합니다.
5. **테스트 배포 (`review/{yyyymmdd}` → `staging`)**
   - `review/{yyyymmdd}` 검수가 끝난 내용을 `staging`으로 병합하여 운영 배포 전 통합 테스트를 진행합니다.
6. **운영 배포 (`staging` → `production`)**
   - `staging` 검증이 완료되고 최종 승인이 떨어진 경우에만 `production`으로 **Squash Merge** (`gh pr merge --squash` — 1 릴리스 = 1 커밋)로 병합하고, Annotated SemVer 태그(`vX.Y.Z`) 및 GitHub Release(`gh release create vX.Y.Z`)를 생성합니다.

### 병합 및 브랜치 정리 원칙

- **개발·검수 계층 Rebase Merge (`{bot-name}/*` → `review/{yyyymmdd}` → `staging`)**: 작업 브랜치의 PR·병합은 `rebase merge` (`gh pr merge --rebase --delete-branch`)로 수행하여 merge commit 없이 선형 이력을 유지합니다.
- **운영 배포 계층 Squash Merge (`staging` → `production`)**: `production` 브랜치로의 릴리스 병합은 **Squash Merge** (`gh pr merge --squash`)를 사용하여 버전별 단일 릴리스 커밋으로 관리하고, 즉시 SemVer 태그(`vX.Y.Z`)와 GitHub Release를 발행합니다.
- **머지된 브랜치 즉시 삭제**: 병합이 완료된 `{bot-name}/*`, `feat/*`, `feature/*`, `hotfix/*` 브랜치와 worktree는 로컬·원격(`origin`) 모두 즉시 삭제합니다.

### 긴급 수정(Hotfix) 흐름

```text
production
        │
        ▼ (분기: 장애 대응 worktree)
hotfix/{작업내용}_{yyyymmdd}
        │
        ├─▶ (1. 검증 후 승인 병합 & 태그 vX.Y.Z) ──▶ production
        │
        └─▶ (2. 역병합으로 수정 사항 동기화) ─────▶ staging ──▶ review/{yyyymmdd}
```

1. **분기**: `origin/production` 최신 커밋에서 `hotfix/{작업내용}_{yyyymmdd}` 브랜치(및 worktree)를 생성합니다.
2. **수정 및 검증**: 최소 범위로 수정하고 빌드/린트/테스트를 통과한 뒤 `fix:` 또는 `hotfix:` Conventional Commit으로 커밋합니다.
3. **운영 반영**: `production` 대상으로 PR을 생성하고, 사용자 최종 승인 후 `production`에 병합 및 패치 태그(`vX.Y.Z`)를 생성합니다.
4. **역병합(Back-merge)**: 운영 수정 사항이 누락되지 않도록 `staging`과 당일 `review/{yyyymmdd}`에도 동일 변경 사항을 순차 병합해 동기화합니다.

---

## 4. AI 에이전트(Bot) 필수 준수 사항

1. **기본 브랜치 `production` 사용**: 저장소의 기본 브랜치는 `production`이며 `main` 브랜치는 사용하지 않습니다.
2. **상위 브랜치 보호**: 에이전트는 어떤 경우에도 `production`, `staging`, `review/{yyyymmdd}` 브랜치에 직접 커밋하거나 `git push --force`를 실행할 수 없습니다.
3. **승인 없는 병합 금지**: 작업 완료 시 변경 사항 요약과 테스트 결과를 보고하고, 사용자의 명시적 승인 없이 `review/{yyyymmdd}` 이상의 상위 브랜치로 자동 병합하지 않습니다.
4. **계층별 병합 원칙**: 개발·검수 계층(`{bot-name}/*` → `review/{yyyymmdd}` → `staging`)은 `rebase merge`, 운영 릴리스(`staging` → `production`)는 **`squash merge` + 버전 태그(`vX.Y.Z`) & GitHub Release 발행**을 따릅니다.
5. **충돌 처리**: 병합 또는 리베이스 중 충돌(Conflict)이 발생하면 임의로 코드를 덮어쓰지 않고 즉시 작업을 중단한 뒤 충돌 파일과 원인을 보고합니다.
6. **병합 완료 브랜치 즉시 삭제**: 병합이 완료된 `{bot-name}/*`, `feat/*`, `feature/*`, `hotfix/*` 브랜치와 worktree는 로컬·원격(`origin`) 모두 즉시 삭제합니다 (`gh pr merge --rebase --delete-branch` 활용, 필요 시 `git worktree remove`, `git branch -d`, `git push origin --delete <branch>`).
7. **히스토리 오염 방지**: 작업 중 다른 에이전트의 브랜치나 관련 없는 파일을 임의로 수정하지 않습니다.
