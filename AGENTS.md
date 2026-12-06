# agent-retro-kit 개발 지침

프로젝트 목표는 [README](README.md)를 참고하고, 구현 범위와 완료 기준은 해당 작업 요청을 따른다. 개발 에이전트의 PR 절차와 `ark` 사용자가 피드백을 승인하는 절차는 별개다.

## 이슈 오케스트레이션

구현 이슈를 맡은 메인 에이전트는 [issue-orchestration](.agents/skills/issue-orchestration/SKILL.md)을 사용한다. 탐색 결과를 작성자에게 넘기고, 구현 후에는 독립된 리뷰어가 변경과 검증 결과를 확인하게 한다. 여러 이슈를 한꺼번에 처리하거나 처리 순서를 정할 때는 [issue-sweep](.agents/skills/issue-sweep/SKILL.md)으로 계획한다.

## 문서 작성

README, CLI 사용 안내, 설계 문서와 PR 설명을 작성하거나 검토할 때는 [기술 문서 작성](.agents/skills/technical-writing/SKILL.md) 기준을 따른다.

`AGENTS.md`, `CLAUDE.md`, `SKILL.md`를 작성하거나 수정할 때는 [에이전트 지침 작성](.agents/skills/agent-instructions/SKILL.md)을 따른다.

## 작업 완료와 PR

- 저장소를 변경한 작업 하나가 끝나면 해당 변경을 검증하고 작업 브랜치에 커밋한 뒤 PR을 연다. 같은 작업의 후속 수정은 같은 PR에 푸시한다.
- PR 제목과 본문은 한국어로 쓴다. 바뀐 동작과 이유, 실행한 검증과 결과를 적고 완료 보고에 PR 링크를 포함한다.
- 문서 변경은 PR diff의 공백 오류와 상대 링크를 확인한다. CLI 동작 변경은 임시 프로젝트에서 해당 명령을 실행해 변경 전후 파일과 제안 상태를 확인한다.
