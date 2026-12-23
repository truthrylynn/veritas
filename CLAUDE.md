# CLAUDE.md

## Git Flow 필수 규칙

이 저장소에서 작업하는 모든 AI 에이전트(Bot)와 워커는 [GIT_FLOW.md](./GIT_FLOW.md)를 **강제 규칙**으로 준수해야 합니다.

- **작업 브랜치**: 독립된 Git worktree에서 `{bot-name}/{작업내용}_{yyyymmdd}` (또는 장애 대응 시 `production` 기준 `hotfix/{작업내용}_{yyyymmdd}`) 브랜치를 생성해 작업합니다.
- **커밋 컨벤션**: `feat:`, `fix:`, `refactor:`, `chore:`, `docs:`, `perf:`, `ci:` 등 Conventional Commits를 준수합니다.
- **상위 브랜치 보호**: `production`, `staging`, `review` 브랜치에 직접 커밋하거나 `git push --force`를 실행하지 않습니다.
- **승인 없는 병합 금지**: 작업 완료 후 변경 요약·테스트 결과를 보고하고, 사용자 승인 없이 `review` 이상 상위 브랜치로 자동 병합하지 않습니다.
- **충돌 시 중단**: 병합/리베이스 중 충돌이 발생하면 임의로 덮어쓰지 않고 즉시 중단 후 충돌 파일과 원인을 보고합니다.
