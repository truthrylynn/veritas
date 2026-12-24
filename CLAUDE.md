# CLAUDE.md

## Git Flow 필수 규칙

이 저장소에서 작업하는 모든 AI 에이전트(Bot)와 워커는 [GIT_FLOW.md](./GIT_FLOW.md)를 **강제 규칙**으로 준수해야 합니다.

- **기본 브랜치**: 저장소 기본 브랜치는 `production`이며 `main` 브랜치는 사용하지 않습니다.
- **작업 브랜치**: 독립된 Git worktree에서 `{bot-name}/{작업내용}_{yyyymmdd}` (또는 장애 대응 시 `production` 기준 `hotfix/{작업내용}_{yyyymmdd}`) 브랜치를 생성해 작업합니다. 당일(KST) `review/{yyyymmdd}` 브랜치(예: `review/20261224`)가 아직 없으면 `staging`에서 생성합니다.
- **커밋 컨벤션**: `feat:`, `fix:`, `refactor:`, `chore:`, `docs:`, `perf:`, `ci:` 등 Conventional Commits를 준수합니다.
- **Rebase Merge 원칙**: 모든 PR·브랜치 병합은 `rebase merge`(`gh pr merge --rebase --delete-branch` 또는 `git rebase` 후 fast-forward)로 수행하여 merge commit을 남기지 않습니다.
- **병합 완료 브랜치 즉시 삭제**: 병합이 완료된 `{bot-name}/*`, `feat/*`, `feature/*`, `hotfix/*` 브랜치와 worktree는 로컬·원격(`origin`) 모두 즉시 삭제합니다.
- **상위 브랜치 보호**: `production`, `staging`, `review/{yyyymmdd}` 브랜치에 직접 커밋하거나 `git push --force`를 실행하지 않습니다.
- **승인 없는 병합 금지**: 작업 완료 후 변경 요약·테스트 결과를 보고하고, 사용자 승인 없이 `review/{yyyymmdd}` 이상 상위 브랜치로 자동 병합하지 않습니다.
- **충돌 시 중단**: 병합/리베이스 중 충돌이 발생하면 임의로 덮어쓰지 않고 즉시 중단 후 충돌 파일과 원인을 보고합니다.

## 저장소 및 협업 필수 원칙

- **별도 로컬 폴더 임의 생성 금지**: `veritas` 저장소 외부에 별도 로컬 폴더나 독립 프로젝트를 임의로 생성하지 않습니다.
- **`veritas` 단일 저장소 작업**: 모든 코드·문서·실험 작업은 `veritas` 단일 저장소 내 지정된 worktree와 브랜치에서만 수행합니다.
- **Issue/PR 필수**: 모든 작업은 GitHub Issue 및 Pull Request를 통해 추적·검수하며, 임의의 로컬 반영으로 절차를 생략하지 않습니다.
