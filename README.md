# 아리베이스 (Ari Base)

아리베이스는 **로컬 AI 에이전트와의 대화가 들어 있는 데스크톱 앱 템플릿**이다. Tauri v2(Rust) 앱, React + Astryx 화면,
앱이 띄우는 Node 서버(단독버전)로 이루어진다. 앱은 사용자 컴퓨터의 에이전트 러너(Claude Code·Codex·Gemini CLI 같은 CLI, API 키·ollama 같은 HTTP 러너)를
대화로 잇고, 화면은 앱 번들 안·단독버전 서버·(나중에) 원격 서버 어디에 있든 같은 프로토콜로 앱과 말한다.

제품은 이 저장소를 **포크**해 화면과 기능을 바꿔 쓴다. 제품 식별자(이름, 번들 ID, 키체인 서비스, 릴리스 저장소, 업데이터 공개키 등)는
모두 루트의 `brand.json` 한 파일에서 나온다. 코어(`app/src-tauri`·`packages/agent-client`·`packages/agent-ui`)는 upstream 인 이 저장소에서 받는다.

## 지금 상태

**전환 중이다.** 출발점 코드를 다른 제품에서 떼어 와 단계(P0~P8)별로 바꾸고 있어, 화면 일부와 프로토콜은 아직 옛 모양이고
릴리스는 하지 않았다. 무엇이 되고 무엇이 안 되는지, 테스트 수치와 남은 사람 확인은 [사용 설명서](docs/manual-ari-base.md) §3 "지금 상태"에 있다.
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
(cd server && npm ci --ignore-scripts)             # 단독버전 서버는 작업공간 밖이다

yarn check-fixtures                                # 프로토콜 fixture
yarn test:relay                                    # packages/agent-client
yarn workspace @ari/agent-ui test
yarn workspace @ari/web test
(cd server && npm test)
yarn test:scripts                                  # 릴리스 스크립트
(cd app/src-tauri && cargo test --no-fail-fast)    # Rust
```

앱 실행·빌드 명령은 설명서 §5.4, 릴리스는 [`app/README-release.md`](app/README-release.md).

## 포크로 제품 시작하기

1. 이 저장소를 포크한다.
2. `brand.json` 을 자기 제품 값으로 바꾼다 — 이름·`slug`·`identifier`·키체인 서비스·릴리스 저장소 둘, 새 MSI 업그레이드 코드(UUID),
   새로 만든 업데이터 키 쌍의 공개키. 템플릿 값을 하나라도 남기면 빌드가 그 키 이름을 대며 멈춘다.
3. `yarn gen:tauri-conf` 로 `app/src-tauri/tauri.conf.json` 을 다시 만든다.
4. `yarn check:brand` 로 템플릿의 이름이 남은 곳을 본다. 템플릿이 일부러 남긴 이름(프로토콜 라벨 등)은 이유와 함께
   `app/scripts/brand-accepted.tsv` 에 있고, 그 밖의 것이 하나라도 나오면 실패한다.
5. 제품 코드는 코어 밖 — `server/`(도메인·REST·에이전트 도구), `web/`, 앱 자체 화면 — 에 넣는다. 확장점은 설명서 §6.

## 문서

- [사용 설명서](docs/manual-ari-base.md) — 무엇이 있고, 어떻게 쓰고, 내 것을 어디에 넣나
- [설계서](docs/design-ari-base.md) — 왜 이렇게 만드나(정본)
- [보안성 검토](docs/security-review-ari-base.md) — 발견 사항과 상태, 이후 단계가 지킬 규칙
- [릴리스 절차](app/README-release.md)

## 라이선스

MIT — [`LICENSE`](LICENSE). 배포물에 들어가는 제3자 코드의 고지는 [릴리스 절차 §5](app/README-release.md#5-라이선스와-제3자-고지).

---

## English

Ari Base is a template for desktop apps that come with conversations with local AI agents: a Tauri v2 (Rust) app, React + Astryx
screens, and a bundled Node server. Products fork this repository and take their identity from a single file, `brand.json`.

**The project is mid-conversion** from the code it was carved out of; see section 3 of the [manual](docs/manual-ari-base.md) (Korean)
for what works today. No release has been made. **macOS only**: releases are universal (Apple silicon and Intel) bundles; Intel
has not been verified on hardware, and Windows has not been compiled since the code was carved out.

Prerequisites: macOS with the Xcode command line tools, Node 22.18+, yarn 1.x, Rust 1.90+. Install with
`yarn --mutex network install --frozen-lockfile` and `(cd server && npm ci --ignore-scripts)`; the test commands are listed above.
To start a product, fork, edit `brand.json` (your own keys and repositories — the build refuses the template's), run
`yarn gen:tauri-conf`, and check with `yarn check:brand`.

Licensed under the MIT License — see [`LICENSE`](LICENSE).
