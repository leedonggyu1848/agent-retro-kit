---
name: issue-orchestration
description: agent-retro-kit 구현 이슈를 맡은 메인 에이전트가 탐색, 작성, 독립 리뷰를 조율하고 검증된 변경을 PR로 전달할 때 사용한다.
---

# 구현 이슈 조율

1. **탐색.** 탐색 에이전트에 범위와 완료 기준을 넘긴다. 탐색자는 파일을 바꾸지 않고 수정 지점, 영향받는 호출부, 검증 방법을 반환한다.
2. **작성.** 작성 에이전트에 탐색 결과와 완료 기준을 넘긴다. 작성자는 `git worktree add`로 이슈마다 워크트리와 작업 브랜치를 만들고, 그 안에서 구현하고 검증한 뒤 PR을 연다.
3. **리뷰.** 새 리뷰 에이전트에 PR diff와 완료 기준을 넘긴다. 리뷰어는 사용자 파일과 제안 상태가 보존되는지 확인한다. 예: 설치 변경은 기존 hook이 있는 프로젝트에서 재실행하고, 적용 변경은 대기 중인 제안 두 개 중 하나만 승인한다.
4. **수정.** 지적 사항과 재현 조건을 같은 작성자에게 넘겨 같은 PR에 고치게 한다. 리뷰어가 수정을 재확인하면 PR 링크와 검증 결과를 보고하고, PR이 머지되면 워크트리를 지운다.

## AI와 모델 선택

1. **사용 가능 확인.** `command -v claude codex agy gemini`로 설치를, `agy models`, `codex exec -m`, Agent 도구의 `model`, `gemini -m`으로 모델을 확인한다. 최근 한도 오류가 난 AI는 뺀다. 남은 한도는 토큰을 쓰지 않는 아래 명령으로 본다.
   - Claude: `claude -p /usage`
   - agy: `agy -p /usage --output-format json --print-timeout 20s`
   - Codex: `{ printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"probe","version":"0"}}}' '{"jsonrpc":"2.0","method":"initialized"}' '{"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":{}}'; sleep 4; } | timeout 15 codex app-server | grep '"id":2'`
2. **역할별 등급.** 탐색은 가벼운 모델, 작성은 중간, 리뷰는 강한 모델을 쓴다. 탐색은 변경이 여러 모듈에 걸칠 때, 작성은 hook 등록·파일 교체·제안 적용처럼 사용자 파일을 바꿀 때 한 단계 높인다.
3. **동시 작성.** 서로 다른 파일을 바꾸는 작성은 기다리지 말고 3개까지 동시에 시작한다. 같은 파일을 바꾸는 작성자는 동시에 실행하지 않는다.
