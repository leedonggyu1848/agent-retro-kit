# agent-retro-kit

Claude Code에서 작업을 마치면 `ark`가 회고를 요청합니다. Claude가 작업에서 확인한 개선점을 기존 프로젝트 지침이나 스킬의 수정안으로 제출하면, 사용자가 검토한 뒤 한 건씩 적용할 수 있습니다.

## 프로젝트에서 회고 켜기

Claude Code 2.1.196 이상과 Node.js 20 이상이 필요합니다. npm 패키지는 Linux 및 macOS의 x64와 arm64를 지원합니다. Linux 바이너리는 glibc 2.35 이상을 사용합니다.

npm 게시 전에는 저장소에서 CLI를 빌드합니다. 빌드한 `ark`를 PATH에 있는 디렉터리에 복사합니다.

```sh
cargo build --locked --release
```

npm 패키지가 게시되면 실제 npm scope를 지정해 설치합니다.

```sh
npm install -g "@${SCOPE}/agent-retro-kit"
```

회고를 켤 프로젝트의 루트에서 다음 명령을 실행합니다.

```sh
ark init
```

표시된 Stop hook을 확인하고 `y`를 입력합니다. `Retrospectives are active`가 표시되면 Claude Code에서 작업을 시작합니다. Claude Code 세션이 이미 열려 있다면 Claude Code를 다시 시작합니다.

`ark` 설치 경로가 바뀌면 `ark init`을 다시 실행합니다. 표시된 이전 경로와 새 경로를 확인한 뒤 `y`를 입력합니다.

## 제안 검토하고 적용하기

작업한 프로젝트나 Git worktree의 루트에서 대기 목록을 열고 제안 ID를 확인합니다.

```sh
ark list
ark show "$PROPOSAL_ID"
```

`ark show`에서 관찰한 문제, 수정 이유, 적용할 diff를 확인합니다. 적용하려면 `merge`를 실행합니다.

```sh
ark merge "$PROPOSAL_ID"
```

제안을 만든 뒤 원본이 바뀌거나 삭제되면 `merge`는 중단되고 제안은 대기 상태로 남습니다. 제안을 거절하려면 `ark reject "$PROPOSAL_ID"`를 실행합니다.

오류에 복구 파일 경로가 표시되면 현재 원본과 복구 파일을 확인합니다. 필요한 편집을 보존한 뒤 복구 파일을 다른 위치로 옮기고 제안을 다시 검토합니다.

제안은 프로젝트의 `.ark/`에 저장됩니다. 수정 대상은 이미 존재하는 루트 `CLAUDE.md`, `AGENTS.md`, 또는 `.claude/skills/<이름>/SKILL.md` 한 곳입니다.

## npm 패키지 준비하기

네 지원 환경에서 같은 소스 버전을 빌드합니다. 첫 게시 전에 npm scope와 접근 수준을 정합니다. 각 환경에서 다음 명령을 실행하면 `npm pack --dry-run` 검사를 거친 메인 패키지와 해당 플랫폼 패키지가 생성됩니다.

```sh
cargo build --locked --release
node npm/pack.mjs "@${SCOPE}" target/release/ark target/npm
```

플랫폼 tarball 네 개를 먼저 게시합니다. 각 지원 환경에서 해당 패키지를 설치할 수 있는지 확인합니다. 메인 tarball 하나를 게시한 뒤 새 npm prefix에서 `npm install -g`와 `ark init`을 실행합니다.

CI는 네 환경에서 Rust 검사와 테스트를 실행합니다. 임시 npm 레지스트리에서 두 버전을 설치하고, 업그레이드 후에 기존 Stop hook을 다시 실행합니다.

라이선스는 [MIT](LICENSE)입니다.
