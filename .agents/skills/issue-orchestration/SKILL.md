---
name: issue-orchestration
description: agent-retro-kit 구현 이슈를 맡은 메인 에이전트가 탐색, 작성, 독립 리뷰를 조율하고 검증된 변경을 PR로 전달할 때 사용한다.
---

# 구현 이슈 조율

1. **탐색.** 탐색 에이전트에 이슈의 범위와 완료 기준을 전달한다. 담당자는 파일을 변경하지 않고 수정 지점, 영향을 받는 호출부, 재현 또는 검증 방법을 짧게 반환한다.
2. **작성.** 메인 에이전트는 브리프와 완료 기준을 작성 에이전트에 넘긴다. 작성자는 작업 브랜치에서 구현하고 영향받는 동작을 검증한 뒤 저장소의 PR 지침에 따라 PR을 연다. 여러 이슈를 동시에 진행하면 작성자마다 브랜치와 워크트리를 분리한다.
3. **리뷰.** 새 리뷰 에이전트에 PR diff와 완료 기준을 전달한다. 변경된 경로에서 사용자 파일과 제안 상태가 의도대로 보존되는지 확인한다. 예를 들어 설치 변경은 기존 hook이 있는 프로젝트에서 재실행하고, 적용 변경은 대기 중인 두 제안 중 하나만 승인해 확인한다.
4. **수정과 인계.** 메인 에이전트는 발견한 문제와 재현 조건을 같은 작성자에게 전달한다. 작성자는 수정과 검증 결과를 같은 PR에 추가한다. 리뷰어가 지적한 문제와 수정으로 영향받은 경로를 재확인하면 메인 에이전트가 PR 링크와 검증 결과를 보고한다.

## AI와 모델 선택

메인 에이전트는 작업 시작 시 사용 가능한 AI를 확인하고, 각 AI 안에서 역할에 맞는 등급의 모델을 고른다.

1. **사용 가능 확인.** `command -v claude codex agy gemini`로 설치를 보고, 모델 목록을 확인한다(`agy models`, `codex exec -m`의 기본값과 설정, Agent 도구의 `model` 선택지, `gemini -m`). 최근 한도 오류(429, usage limit)가 난 AI는 제외한다. 남은 한도는 아래 명령으로 본다. 모델을 호출하지 않으므로 토큰을 쓰지 않는다.
   - Claude: `claude -p /usage`
   - agy: `agy -p /usage --output-format json --print-timeout 20s`
   - Codex: `codex app-server`에 `initialize`, `initialized`, `account/rateLimits/read`를 차례로 보낸다. `{ printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"probe","version":"0"}}}' '{"jsonrpc":"2.0","method":"initialized"}' '{"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":{}}'; sleep 4; } | timeout 15 codex app-server | grep '"id":2'`
2. **역할별 등급.** 각 AI의 모델 목록에서 아래 등급의 모델이나 effort를 고른다.

| 역할 | 등급 | 높이는 경우 |
| --- | --- | --- |
| 탐색 | 가벼움 | 변경이 여러 모듈에 걸칠 때 |
| 작성 | 중간 | hook 등록, 파일 교체, 제안 적용처럼 사용자 파일을 바꾸는 경로 |
| 리뷰 | 강함 | 항상 강함 |

3. **동시 작성.** 동시에 실행하는 작성 에이전트는 3개까지 둔다. 같은 파일을 바꾸는 작성자는 동시에 실행하지 않는다.
