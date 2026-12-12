# agent-retro-kit

코딩 에이전트가 작업에서 확인한 개선점을 프로젝트 지침이나 스킬의 수정안으로 제출하면, 사용자가 검토한 뒤 한 건씩 적용할 수 있습니다. Claude Code, Codex CLI, Antigravity CLI(`agy`)에서는 작업이 끝날 때 자동으로 회고를 시작합니다. 셸 명령을 실행하고 출력을 읽을 수 있는 다른 에이전트도 `ark retro`로 같은 회고에 참여할 수 있습니다.

## CLI 설치하기

npm 설치에는 Node.js 20 이상이 필요합니다. npm 패키지는 Linux와 macOS의 x64 및 arm64를 지원합니다. Linux 바이너리는 glibc 2.35 이상을 사용합니다.

npm 게시 전에는 저장소에서 CLI를 빌드합니다. 빌드한 `ark`를 PATH에 있는 디렉터리에 복사합니다.

```sh
cargo build --locked --release
```

npm 패키지가 게시되면 아래 명령으로 설치합니다. 설치 후 `ark --version`으로 버전을 확인합니다.

```sh
npm install -g @leedonggyu1848/agent-retro-kit
```

## 프로젝트에서 자동 회고 켜기

프로젝트 루트에서 사용하는 에이전트에 맞는 명령을 실행합니다. 표시된 턴 시작 hook과 Stop hook을 확인하고 `y`를 입력합니다.

| 에이전트 | 설치 명령 | 확인 방법 |
| --- | --- | --- |
| Claude Code 2.1.196 이상 | `ark init` | `.claude/settings.json`에 `UserPromptSubmit` hook과 Stop hook이 등록됩니다. 이미 열려 있는 세션을 다시 시작합니다. |
| Codex CLI | `ark init --agent codex` | 프로젝트를 신뢰한 뒤 Codex의 `/hooks`에서 `.codex/hooks.json`의 `UserPromptSubmit` hook과 Stop hook을 검토하고 신뢰합니다. |
| Antigravity CLI | `ark init --agent agy` | `agy`의 `/hooks`에서 `.agents/hooks.json`의 `ark-retrospective` 그룹에 `PreInvocation` hook과 Stop hook이 있는지 확인합니다. |

회고는 턴이 기준 시간 이상 걸렸을 때만 시작합니다. 기준은 `--min-minutes`로 정합니다.

| 옵션 | 의미 | 기본값 | 0일 때 |
| --- | --- | --- | --- |
| `--min-minutes <N>` | 턴이 N분 이상 걸리면 회고 | 5 | 매 턴 회고 |

```sh
ark init --min-minutes 10
```

- 경과 시간은 사용자가 메시지를 보낸 시각부터 에이전트가 턴을 끝낸 시각까지입니다. 권한 승인을 기다린 시간도 포함됩니다.
- 기준보다 짧은 턴은 작업을 기록하지 않고 회고 없이 끝납니다. hook을 설치한 직후의 첫 턴처럼 시작 시각 기록이 없으면 회고합니다.
- 턴 시작 시각은 세션마다 `.ark/turns/`에 파일 하나로 기록되며, ark는 이 파일을 정리하지 않습니다.
- 설정은 프로젝트의 `.ark/config.json`에 저장됩니다. `init` 출력의 마지막 줄에서 적용된 기준을 확인합니다. 옵션 없이 다시 `init`하면 저장된 값을 유지하고, 처음 설치할 때는 5분을 씁니다.
- Antigravity 서브에이전트 대화에서는 회고하지 않습니다. 같은 턴에서 메인 에이전트가 다시 실행되면 처음 기록한 시작 시각을 사용합니다. 메인 에이전트가 `fullyIdle: true`인 Stop 이벤트를 보내기 전에 턴이 끝나면 다음 사용자 턴에서도 이전 시작 시각을 사용할 수 있습니다.

`ark` 설치 경로가 바뀌면 해당 에이전트의 설치 명령을 다시 실행합니다. 이전 경로와 새 경로를 확인하고 갱신을 승인합니다. Codex에서는 변경된 hook도 검토합니다. Stop hook만 있는 기존 설치에서 다시 `init`하면 턴 시작 hook만 추가되고 Stop hook은 그대로 남습니다.

### 설치 상태 점검하기

프로젝트 루트에서 `ark doctor`를 실행하면 파일을 바꾸지 않고 현재 설치 상태를 점검합니다.

```sh
ark doctor
```

문제가 없으면 종료 코드 `0`으로 끝나며 `No problems found.`(경고가 있으면 `No problems found (<N> warning(s)).`)가 출력됩니다. 문제가 하나라도 있으면 해결 명령을 안내하고 0이 아닌 코드로 종료합니다.

- 에이전트별 설정(`.claude/settings.json`, `.codex/hooks.json`, `.agents/hooks.json`)에서 턴 시작 hook(`UserPromptSubmit` / `PreInvocation`)과 Stop hook 등록 여부, Stop hook만 있는 0.1.x 형식, 등록된 `ark` 경로와 현재 실행 파일 일치 여부, `ark-retrospective` 그룹 비활성(`enabled: false`), Claude의 `disableAllHooks: true`(설치된 경우 문제로 표시하고, 미설치 시 Claude 설치 안내에 선행 조건으로 표시), JSON 손상을 확인합니다. 설치하지 않은 에이전트는 `not installed`로 표시되며, 세 에이전트가 모두 미설치일 때만 문제로 봅니다.
- 확인 가능한 경우 각 에이전트 CLI 버전(`claude --version`, `codex --version`, `agy --version`)을 2초 시간 제한 안에 조회합니다. 설치된 에이전트의 CLI가 없거나 실행이 실패·시간 초과하면 경고로만 표시하고 점검을 계속합니다. 설치하지 않은 에이전트의 CLI 누락·실패는 `cli: not found` 또는 `cli: unavailable (...)`로 표시되며 경고 합계에는 들지 않습니다. Claude Code hook이 설치된 프로젝트에서 버전이 2.1.196 미만이면 문제로 표시합니다.
- `.ark/config.json`의 기준 시간과 손상 여부, `.ark/proposals/`에 `applying` 상태로 남은 제안과 복구 파일 존재 여부를 확인합니다.

### 진단 로그 저장하기

`ark`는 명령과 hook 실행 오류, 손상된 상태에서 복구하며 계속할 때의 경고, `doctor`가 찾은 문제를 표준 오류(stderr)에 기록합니다. 파일에 모으려면 셸에서 표준 오류를 리디렉션합니다.

```sh
ark doctor 2>> ark-diagnostics.log
```

`doctor`의 점검 보고서는 터미널에서 확인하고, 같은 실행의 진단은 `ark-diagnostics.log`에서 확인합니다. `ark ui`의 진단을 저장하려면 실행할 때 같은 방식으로 리디렉션합니다.

### 자동 회고 끄기

`ark init`을 실행한 프로젝트 디렉터리에서 설치에 사용한 에이전트로 제거 명령을 실행합니다.

| 에이전트 | 제거 명령 |
| --- | --- |
| Claude Code | `ark uninstall` 또는 `ark uninstall --agent claude` |
| Codex CLI | `ark uninstall --agent codex` |
| Antigravity CLI | `ark uninstall --agent agy` |

표시된 hook을 확인하고 `y`를 입력합니다. 제거가 완료되었다는 메시지가 나오면 에이전트의 설정에서 ark hook이 사라졌는지 확인합니다. Stop hook만 있는 기존 설치도 제거할 수 있습니다. 다른 hook과 설정, `.ark/`의 회고 기록과 설정은 유지됩니다. 생성 기록이 없는 이전 설치에서는 기존 빈 설정 객체와 배열이 남을 수 있습니다.

## 다른 에이전트에서 회고 시작하기

작업을 마친 에이전트에 다음 지시를 전달합니다. 매 작업에 적용하려면 해당 에이전트가 읽는 프로젝트 지침에 추가합니다.

> 작업을 끝내기 전에 프로젝트 루트에서 `ark retro`를 한 번 실행하고, 출력된 지시에 따라 이 작업을 회고한다. 개선 근거가 있으면 수정안을 제출하고 사용자 검토를 기다린다.

`ark retro`는 별도 설정 없이 현재 디렉터리에 작업을 기록하고 회고 지시를 표준 출력으로 반환합니다. 다른 도구에서 호출할 때는 이 출력을 작업 내용을 알고 있는 에이전트의 대화에 전달합니다. 작업 종료 이벤트를 재전송할 수 있는 도구라면 프로젝트에서 고유한 작업 키를 지정합니다.

```sh
ark retro --task-key "$TASK_KEY"
```

같은 키로 다시 호출하면 종료 코드 0과 빈 출력이 반환됩니다. 키를 생략하면 호출할 때마다 새 작업을 기록합니다. 증거가 있어 수정안을 제출했을 때만 `ark list`에 제안이 나타납니다.

## 제안 검토하고 적용하기

작업한 프로젝트나 Git worktree의 루트에서 대기 목록을 열고 제안 ID를 확인합니다.

```sh
ark list
ark show "$PROPOSAL_ID"
```

`ark list --target <경로>`는 그 대상 파일의 제안만 보여 줍니다. 경로는 `ark list`에 표시되는 프로젝트 루트 기준 경로이며 앞의 `./`와 끝의 `/`는 무시합니다. 경로 대신 스킬 이름(예: `docs`)을 주면 `.agents/skills/docs/SKILL.md`와 예전 경로 `.claude/skills/docs/SKILL.md`를 대상으로 한 제안을 보여 줍니다. `AGENTS.md`처럼 그 자체가 대상 파일 경로인 이름은 스킬 이름으로 보지 않습니다. 절대 경로나 `..`가 들어간 경로는 오류로 거부합니다. 해당 제안이 없으면 `No pending proposals for <경로>.`를 출력합니다.

`ark show`에서 관찰한 문제, 수정 이유, 적용할 diff를 확인합니다. 적용하려면 `merge`를 실행합니다.

`show`, `edit`, `merge`, `rebase`, `reject`에는 전체 ID 대신 ID 앞부분을 4자 이상 입력해도 됩니다(예: `ark show 7f6c`). 앞부분은 `ark list`에 표시되는 하이픈 포함 형식과 비교하고, 대소문자는 구분하지 않습니다. 후보에는 대기 중인 제안뿐 아니라 이미 처리한 제안과 아직 제출하지 않은 초안도 들어갑니다. 앞부분이 여러 제안과 일치하면 후보 ID를 보여 주고 아무 제안도 바꾸지 않으므로, 더 길게 입력합니다.

```sh
ark merge "$PROPOSAL_ID"
```

제안을 만든 뒤 원본이 바뀌어도, 서로 다른 줄의 수정임을 확인할 수 있으면 `merge`는 두 변경을 함께 보존합니다. 같은 줄을 고쳤거나 같은 위치에 삽입한 경우, 반복 줄 등으로 위치가 모호한 경우에는 파일을 바꾸지 않고 제안을 대기로 남깁니다. 원본이 삭제된 경우에도 제안은 대기로 남습니다. 직접 결합해 적용한 뒤에는 `ark show`로 교체 직전 파일에 반영한 diff를 확인할 수 있습니다. 제안을 거절하려면 `ark reject "$PROPOSAL_ID"`를 실행합니다.

오류에 복구 파일 경로가 표시되면 현재 원본과 복구 파일을 확인합니다. 필요한 편집을 보존한 뒤 복구 파일을 다른 위치로 옮기고 제안을 다시 검토합니다.

모든 에이전트는 회고 중 프로젝트 루트의 `AGENTS.md`와 관련 `.agents/skills/<이름>/SKILL.md`를 확인합니다. 수정안은 그중 이미 존재하는 파일 한 곳을 대상으로 하며 프로젝트의 `.ark/`에 저장됩니다. 맞는 파일이 없고 같은 절차가 반복된 근거가 있으면 새 스킬을 제안할 수 있습니다. [새 스킬 제안 적용하기](#새-스킬-제안-적용하기)를 참고합니다.

예전 경로(`CLAUDE.md`, `GEMINI.md`, `.claude/skills/<이름>/SKILL.md`)를 대상으로 제출한 제안은 계속 조회하고 거절할 수 있습니다. 새 수정이 필요하면 `ark retro`로 새 작업을 시작해 공통 경로의 파일을 대상으로 제안을 작성합니다. 중단된 적용은 원래 대상에 수정안이 이미 반영된 경우 완료로 기록됩니다.

### 새 스킬 제안 적용하기

새 스킬 제안은 아직 없는 `.agents/skills/<이름>/SKILL.md` 하나를 만듭니다. `ark list`는 이런 제안의 줄 끝에 `new file` 열을 붙이고, `ark show`는 상태를 `[pending, new file]`로 표시하며 diff를 `--- /dev/null`로 시작합니다. 기존 파일을 고치는 제안의 출력은 그대로입니다.

```text
7f6c0d2e-...	Add release check skill	.agents/skills/release-check/SKILL.md	new file
```

- 이름은 소문자, 숫자, 하이픈으로 1~64자이며 하이픈으로 시작하거나 끝나거나 연달아 쓸 수 없습니다. 예전 경로인 `.claude/skills/`에는 만들 수 없습니다.
- 내용은 `---` frontmatter로 시작하고 디렉터리 이름과 같은 `name`, 비어 있지 않은 `description`이 있어야 합니다. 제출과 `ark edit` 저장 때 확인하며, 맞지 않으면 저장하지 않습니다.
- `ark merge`는 없는 디렉터리(`.agents`, `.agents/skills`, 스킬 디렉터리)를 만들고 `SKILL.md`를 `644` 권한으로 만듭니다. 심볼릭 링크인 디렉터리는 따라가지 않고 거부합니다.
- 제안을 만든 뒤 같은 이름의 `SKILL.md`가 생기면 `merge`는 중단되고 그 파일을 덮어쓰지 않습니다. 같은 스킬을 만드는 제안 두 개 중 하나를 적용했을 때도 마찬가지입니다. 제안은 대기 상태로 남으며, 오류에 안내된 대로 `ark reject`로 거절한 뒤 필요하면 기존 스킬을 고치는 제안을 새로 받습니다.
- 새 스킬 제안에 `ark rebase`를 실행하면 파일이 아직 없을 때 `No changes.`를 출력하고, 파일이 생겼으면 `merge`와 같은 오류로 중단합니다.

### 원본이 바뀐 제안 갱신하기

`ark rebase`를 실행하려면 Git이 설치되어 있고 `git` 명령을 `PATH`에서 찾을 수 있어야 합니다. 기존 파일의 변경을 `merge`로 결합할 수 없으면 아래 명령으로 새 기준에서 제안을 검토합니다.

```sh
ark rebase "$PROPOSAL_ID"
ark show "$PROPOSAL_ID"
```

`rebase`는 `git merge-file`로 현재 원본, 제안의 기준 내용, 제안 내용을 3-way merge합니다. 충돌 없이 병합할 내용이 있으면 `Rebased <ID>.`를 출력하고 제안을 새 기준으로 저장합니다. `show`에서 `[pending]` 또는 `[pending, edited]` 상태와 새 diff를 확인한 뒤 `ark merge "$PROPOSAL_ID"`로 적용합니다. 원본이 기존 기준과 같으면 `No changes.`를 출력합니다.

충돌하면 `current target`, `base`, `proposal` 표시가 포함된 병합 결과를 표준 오류에 출력하고 종료 코드 1을 반환합니다. 대상 파일과 제안은 그대로 남습니다. 갱신 결과가 현재 원본과 같으면 제안은 그대로 남고 `ark reject "$PROPOSAL_ID"`로 거절할 수 있습니다.

적용이 중단된 제안, 이미 처리한 제안, 초안, 예전 경로의 제안, 삭제된 파일을 대상으로 한 제안은 갱신할 수 없습니다.

### 여러 제안을 한 번에 적용하거나 거절하기

`merge`와 `reject`에 ID를 여러 개 주면 입력한 순서대로 처리합니다. 같은 제안을 두 번 적으면 한 번만 처리합니다.

```sh
ark merge "$PROPOSAL_ID" "$OTHER_ID"
ark reject --target docs
ark reject --all --yes
```

`--all`은 대기 중인 제안 전체를, `--target <경로>`는 `ark list --target`과 같은 기준으로 고른 대기 제안을 `ark list` 순서(ID 순)대로 처리합니다. 두 옵션을 함께 주면 `--target`으로 고른 제안만 처리하며, ID와 함께 쓸 수 없습니다. 실행 전에 `Selected <N> proposals:`와 고른 목록을 출력하고 `[y/N]` 확인을 받습니다. `y`가 아니면 `No proposals were merged.`(거절은 `rejected.`)를 출력하고 아무것도 바꾸지 않습니다. 표준 입력이 터미널이 아니면 확인할 수 없으므로 `--yes`(`-y`)를 주지 않으면 종료 코드 1로 끝나고 아무것도 바꾸지 않습니다. 확인을 기다리는 동안에는 `.ark/`를 잠그지 않습니다.

제안은 하나씩 따로 처리합니다. 성공하면 ID 하나일 때와 같은 `Merged <ID> into <경로>.` 또는 `Rejected <ID>.`를 출력합니다. 이미 처리한 제안, 없는 ID, 여러 제안과 일치하는 앞부분처럼 처리할 수 없는 제안은 표준 오류에 이유를 출력하고 나머지 제안을 계속 처리합니다. 하나라도 실패하면 마지막에 `<N> of <M> proposals were not merged: <ID>, ...`를 출력하고 종료 코드 1을 반환합니다. 이미 처리한 제안의 상태는 그대로 기록되어 있습니다.

같은 파일의 제안도 하나씩 현재 내용과 비교합니다. 세 제안 중 앞의 두 개가 같은 줄을 고치면 첫 번째는 적용되고 두 번째는 대기로 남습니다. 세 번째가 다른 줄을 고쳤고 위치가 명확하면 이어서 적용됩니다. `--all`과 `--target`은 확인 전에 같은 파일을 대상으로 한 제안 수를 표시합니다. 충돌한 제안은 `ark rebase "$PROPOSAL_ID"`로 갱신한 뒤 `ark show`로 확인합니다.

### 제안을 고친 뒤 적용하기

방향은 맞지만 문구나 범위를 고치고 싶으면 적용하기 전에 `edit`로 제안 내용을 수정합니다. 환경 변수 `VISUAL` 또는 `EDITOR`에 편집기 명령을 지정해야 하며, 둘 다 있으면 `VISUAL`을 씁니다. `code --wait`처럼 인수가 있는 명령도 쓸 수 있습니다.

```sh
EDITOR=vim ark edit "$PROPOSAL_ID"
```

편집기에는 제안을 적용했을 때의 대상 파일 전체 내용이 대상과 같은 이름의 임시 파일로 열립니다. 저장하고 닫으면 `Updated <ID>.`가 출력되고 제안 내용만 바뀝니다. 대상 파일은 `merge`할 때 바뀝니다. `ark show`의 상태가 `[pending, edited]`로 바뀌고 diff에 편집한 내용이 보이면 `ark merge`로 적용합니다.

- 바꾸지 않고 닫으면 `No changes.`를 출력하고 제안을 그대로 둡니다. 새 스킬 제안을 빈 파일로 저장하면 저장하지 않으므로 그 제안은 거절합니다. 편집기가 0이 아닌 코드로 끝나도 제안을 바꾸지 않습니다.
- 대기 중인 제안만 편집할 수 있습니다. 적용하거나 거절한 제안, 적용이 중단된 제안, 예전 경로를 대상으로 한 제안은 거부합니다.
- 편집한 시각은 `.ark/proposals/<ID>/proposal.json`의 `edited_at`에 남습니다. `edit`, `rebase` 또는 겹치지 않는 변경의 `merge`로 제안 내용이 처음 바뀔 때 에이전트가 제출한 내용은 `submitted_contents`에 보존됩니다.
- 편집기가 열려 있는 동안 `.ark/`를 잠그지 않으므로 에이전트의 회고 hook은 기다리지 않습니다. 그 사이 같은 제안이 적용되거나 거절되면 편집을 저장하지 않고, 편집한 임시 파일의 경로를 오류에 표시합니다. 편집 결과가 제안을 만들 때의 대상 파일과 같을 때도 저장하지 않으므로 그 제안은 거절합니다.
- `merge`는 편집해 저장한 내용으로 현재 대상 파일과의 겹침을 판정합니다.

### 처리한 제안과 대상별 통계 보기

적용하거나 거절한 제안은 `ark list`에서 빠집니다. 처리한 순서대로 보려면 `history`를, 대상 파일별 제안 수와 적용률을 보려면 `stats`를 실행합니다.

```sh
ark history
ark stats
ark history --target AGENTS.md
```

`history`는 한 줄에 처리 시각(UTC), 상태(`merged` 또는 `rejected`), 제안 ID, 제목, 대상 파일을 탭으로 구분해 출력합니다.

```text
2026-12-10T03:04:05Z	merged	8b1bb513-4970-5cfe-aa70-cc8af78e74a4	Document cargo test	AGENTS.md
```

처리 시각은 이 기능이 추가된 버전부터 `merge`와 `reject`가 기록합니다. 그 전에 처리한 제안은 시각이 `unknown`으로 표시되고 목록 맨 앞에 나옵니다. 조회 명령은 기존 기록을 고치지 않습니다.

`stats`는 대상 파일마다 제출된 제안 수, 대기, 적용, 거절 수와 적용률, 거절률을 출력합니다. 비율은 처리한(적용 또는 거절한) 제안 중 비율이며, 처리한 제안이 없으면 `-`로 표시합니다. 제출하지 않은 초안은 세지 않습니다.

`--target <경로>`를 붙이면 `ark list --target`과 같은 기준으로 고른 대상만 보여 줍니다. 경로 대신 스킬 이름을 줄 수 있습니다. 두 명령 모두 `.ark/`를 읽는 동안만 잠그고 파일을 바꾸지 않습니다.

### 브라우저에서 제안 검토하고 적용하기

`ark init` 또는 `ark retro`를 실행한 프로젝트나 Git worktree의 루트에서 `ark ui`를 실행합니다. 출력된 주소를 브라우저에서 열면 대기 중인 제안과 프로젝트 스킬이 표시됩니다.

```sh
ark ui
ark ui --port 8765
```

| 옵션 | 의미 | 기본값 |
| --- | --- | --- |
| `--port <N>` | `127.0.0.1`의 N번 포트에서 대기 | OS가 고른 빈 포트 |

- **Pending proposals**에서 제안 제목을 누르면 수정 이유, 대상 경로, 제안을 만들 때의 원본을 기준으로 한 diff가 표시됩니다. **Merge**로 적용하거나 **Reject**로 거절합니다. 화면에서 처리 결과를 확인할 수 있고 목록은 자동으로 갱신됩니다.
- **Submitted (UTC)**에서 제안 제출 시각을 확인합니다. 시각 기록이 없는 제안에는 `unknown`이 표시됩니다. 새 스킬 제안의 상세 화면에는 `new file`이 표시됩니다.
- **Merge**는 CLI와 같은 기준으로 겹치지 않는 변경을 함께 적용합니다. 겹치거나 위치가 모호해 충돌 오류가 표시되면 안내된 `ark rebase <ID>`로 갱신한 뒤 화면을 새로 고쳐 diff를 다시 확인합니다. 제안 문구를 직접 고치려면 `ark edit <ID>`를 실행합니다.
- 서버는 `127.0.0.1`에만 바인딩하고, 실행할 때마다 새 토큰을 만들어 주소에 넣습니다. 적용과 거절 요청에는 세션 토큰과 현재 페이지의 `Origin`이 필요합니다. 주소를 다른 사람과 공유하지 않습니다.
- **Project skills**에서 `.agents/skills/*/SKILL.md`와 예전 경로인 `.claude/skills/*/SKILL.md`의 이름, 설명, 파일 경로를 확인합니다. 행을 펼치면 Markdown 본문을 원문으로 읽을 수 있습니다. Frontmatter의 `name`과 `description`은 한 줄씩 `key: value`로 작성합니다. 읽거나 해석할 수 없는 항목에는 경로와 오류가 표시됩니다.
- 서버는 요청을 처리할 때만 `.ark/`를 잠그므로, 실행 중에도 에이전트의 회고 hook이 제안을 제출할 수 있습니다. 새로 고치면 새 제안이 보입니다.
- `Ctrl+C`로 서버를 종료합니다.

## npm 패키지 준비하기

네 지원 환경에서 같은 소스 버전을 빌드합니다. 첫 게시 전에 npm 패키지의 접근 수준을 정합니다. 각 환경에서 다음 명령을 실행하면 `npm pack --dry-run` 검사를 거친 메인 패키지와 해당 플랫폼 패키지가 생성됩니다.

```sh
cargo build --locked --release
node npm/pack.mjs @leedonggyu1848 target/release/ark target/npm
```

플랫폼 tarball 네 개를 먼저 게시합니다. 각 지원 환경에서 해당 패키지를 설치할 수 있는지 확인합니다. 메인 tarball 하나를 게시한 뒤 새 npm prefix에서 `npm install -g`와 `ark init`을 실행합니다.

CI는 네 환경에서 Rust 검사와 테스트를 실행합니다. 임시 npm 레지스트리에서 두 버전을 설치하고, 업그레이드 후에 기존 Stop hook을 다시 실행합니다.

라이선스는 [MIT](LICENSE)입니다.
