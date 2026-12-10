# agent-retro-kit 개발 지침

프로젝트 목표는 [README](README.md)에 있다. 개발 에이전트의 PR 절차와 `ark` 사용자가 피드백을 승인하는 절차는 별개다.

## 스킬

- 구현 이슈 하나: [issue-orchestration](.agents/skills/issue-orchestration/SKILL.md)
- 여러 이슈의 순서와 배정: [issue-sweep](.agents/skills/issue-sweep/SKILL.md)
- 중복 제거와 공통화 후보를 이슈로 등록: [refactor-scan](.agents/skills/refactor-scan/SKILL.md)
- README, CLI 안내, 설계 문서, PR 설명: [technical-writing](.agents/skills/technical-writing/SKILL.md)
- `AGENTS.md`, `CLAUDE.md`, `SKILL.md`: [agent-instructions](.agents/skills/agent-instructions/SKILL.md)

## 작업 완료와 PR

- 작업 하나가 끝나면 검증하고 작업 브랜치에 커밋한 뒤 PR을 연다. 같은 작업의 후속 수정은 같은 PR에 푸시한다.
- 커밋 메시지는 `feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `ci:`, `chore:` 중 하나로 시작하고 뒤에 한국어 요약을 쓴다. 예: `docs: 커밋 메시지 prefix 규칙 추가`
- PR 제목과 본문은 한국어로 쓰고 바뀐 동작과 이유, 검증과 결과를 적는다. 완료 보고에 PR 링크를 넣는다.
- 문서 변경은 공백 오류와 상대 링크를 확인한다. CLI 동작 변경은 임시 프로젝트에서 명령을 실행해 변경 전후 파일과 제안 상태를 확인한다.
