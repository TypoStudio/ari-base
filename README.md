# 아리베이스 (Ari Base)

아리베이스는 **로컬 AI 에이전트와의 대화가 들어 있는 데스크톱 앱 템플릿**이다. Tauri v2(Rust) 앱과 앱에 번들된 React + Astryx 화면으로
이루어지고 **서버가 없다**. 앱은 사용자 컴퓨터의 에이전트 러너(Claude Code·Codex·Gemini CLI 같은 CLI, API 키·ollama 같은 HTTP 러너)를 대화로 잇는다.
기본 창은 샘플 **메모** 창(띄우면 먼저 뜬다 — 목록·검색·마크다운 편집의 작은 메모 앱, 포크가 자기 창으로 바꾸는 자리), **대화** 창, **설정** 창, 그리고 활동 로그와 확인 창이다.
앱 화면에는 앱 기능만 둔다 — 쓸 수 있는 러너가 없으면 메모 창 앞에 작은 **러너 안내** 창이 뜨고, 메모의 줄에서 에이전트를 부르면 메모 창 옆에 **작은 대화창**이 뜬다.

서버 모양의 것 — 홈 화면의 서버 목록(`servers`)과 앱이 띄우는 Node 서버·웹(단독버전, `standalone`) — 은 **선택 모듈**로 저장소에 남고 기본 빌드에서 빠진다.
`brand.json` 의 `modules` 로 켠다(설명서 §1.2, §5.5).

제품은 이 저장소를 **포크**해 화면과 기능을 바꿔 쓴다. 제품 식별자(이름, 번들 ID, 키체인 서비스, 릴리스 저장소, 업데이터 공개키 등)는
모두 루트의 `brand.json` 한 파일에서 나온다. 코어(`app/src-tauri`·`packages/agent-client`·`packages/agent-ui`)는 upstream 인 이 저장소에서 받는다.

## 지금 상태

**전환 중이다.** 출발점 코드를 다른 제품에서 떼어 와 단계(P0~P9)별로 바꾸고 있고 릴리스는 하지 않았다. 무엇이 되고 무엇이 안 되는지, 테스트 수치와 남은 사람 확인은 [사용 설명서](docs/public/manual-ari-base.md) §3 "지금 상태"에 있다.
앱을 띄울 때 지킬 두 조건도 그 문서 맨 위에 있다.

## 지원 플랫폼

**macOS 만.** 릴리스는 Apple silicon 과 Intel 을 함께 담는 유니버설 번들로 낸다(`app/scripts/publish-github.sh` 가 두 아키텍처를 모두 요구한다).
설정의 최소 macOS 는 10.15 이고, 단독버전 패키지는 `darwin-arm64`·`darwin-x64` 둘을 만든다. 이 저장소에는 Intel Mac 에서 실행해 확인한 기록이 없다.

Windows·Linux 는 대상이 아니다. Windows 조건부 코드는 남아 있지만, 이 코드를 떼어 낸 뒤 Windows 에서 한 번도 컴파일하지 않았다.

## 준비물

- macOS 와 Xcode 명령줄 도구
- Node 22.18 이상, yarn classic 1.x
- Rust 1.90 이상(릴리스 빌드에는 `aarch64-apple-darwin`·`x86_64-apple-darwin` 두 대상)

자세한 근거는 설명서 §5.1.

## 설치와 테스트

```bash
yarn --mutex network install --frozen-lockfile    # 루트. app, web, packages/* 를 함께 설치

yarn verify                                        # 기본 구성의 모든 검사(화면·패키지·스크립트·브랜드·Rust)

(cd server && npm ci --ignore-scripts)             # 선택 모듈 standalone 의 서버는 작업공간 밖이다
yarn verify:all-modules                            # 모든 선택 모듈을 켠 구성(+ server/·web/ 시험)
```

낱개 명령은 설명서 §5.3.

앱 실행·빌드 명령은 설명서 §5.4, 릴리스는 [`app/README-release.md`](app/README-release.md).

## 포크로 제품 시작하기

1. 이 저장소를 포크한다.
2. `brand.json` 을 자기 제품 값으로 바꾼다 — 이름·`slug`·`identifier`·키체인 서비스·릴리스 저장소 둘, 새 MSI 업그레이드 코드(UUID),
   새로 만든 업데이터 키 쌍의 공개키. 템플릿 값을 하나라도 남기면 빌드가 그 키 이름을 대며 멈춘다.
3. `yarn gen:tauri-conf` 로 `app/src-tauri/tauri.conf.json` 을 다시 만든다.
4. `yarn check:brand` 로 템플릿의 이름이 남은 곳을 본다. 템플릿이 일부러 남긴 이름(프로토콜 라벨 등)은 이유와 함께
   `app/scripts/brand-accepted.tsv` 에 있고, 그 밖의 것이 하나라도 나오면 실패한다.
5. 기능은 네 조각으로 더한다 — Rust 모듈 하나(도메인·화면 명령·에이전트 도구)와 창 하나. 샘플 메모(`app/src-tauri/src/notes/`, `app/src/notes/`)가
   그 예다(설명서 §6.2). 코드베이스마다 베이스는 `base/`, 샘플은 `notes/` 아래에 있고 베이스는 샘플을 모른다. 포크는 `notes/` 를 지우거나 복사해
   자기 기능으로 바꾸고, Rust 의 `AppFeature` 를 채우고, 화면을 `mount(name, page)` 로 올리고, 조립하는 자리(`lib.rs`·`build.rs`·권한 파일·
   HTML 진입점·`scripts/modules.mjs` 등 — 설명서 §6.2)만 고친다. `yarn check:base` 가 베이스에 샘플의 이름이 남지 않았는지 본다.
   서버가 필요하면 `brand.json` 의 `modules` 로 선택 모듈을 켠다.

## 문서

- [사용 설명서](docs/public/manual-ari-base.md) — 무엇이 있고, 어떻게 쓰고, 내 것을 어디에 넣나
- 설계서·보안성 검토·출발점 코드 조사는 내부 문서다(`docs/internal/` — 저장소에 싣지 않는다). 문서와 주석이 "설계서 §…"·"S-01" 로 가리키는 것이 그 문서들이다
- [릴리스 절차](app/README-release.md)

## 라이선스

MIT — [`LICENSE`](LICENSE). 배포물에 들어가는 제3자 코드의 고지는 [릴리스 절차 §5](app/README-release.md#5-라이선스와-제3자-고지).

---

## English

Ari Base is a template for desktop apps that come with conversations with local AI agents: a Tauri v2 (Rust) app with bundled
React + Astryx screens and no server. Its default windows are a sample notes window (what a fork replaces with its own; shown at
launch, with a guide when no agent runner is set up), the conversation window and settings, plus an activity log, a native
confirm window, and a small chat window that a line of a note opens beside the notes window. The server list and the bundled Node server with its web dashboard are optional modules, off by default
(`brand.json` `modules`). Products fork this repository and take their identity from a single file, `brand.json`.

**The project is mid-conversion** from the code it was carved out of; see section 3 of the [manual](docs/public/manual-ari-base.md) (Korean)
for what works today. No release has been made. **macOS only**: releases are universal (Apple silicon and Intel) bundles; Intel
has not been verified on hardware, and Windows has not been compiled since the code was carved out.

Prerequisites: macOS with the Xcode command line tools, Node 22.18+, yarn 1.x, Rust 1.90+. Install with
`yarn --mutex network install --frozen-lockfile`; `yarn verify` runs every check of the default build and `yarn verify:all-modules`
every check with all optional modules on (that one also needs `(cd server && npm ci --ignore-scripts)`).
To start a product, fork, edit `brand.json` (your own keys and repositories — the build refuses the template's), run
`yarn gen:tauri-conf`, and check with `yarn check:brand`.

Licensed under the MIT License — see [`LICENSE`](LICENSE).
