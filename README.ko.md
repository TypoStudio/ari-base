# 아리베이스 (Ari Base)

[English](README.md)

아리베이스는 **AI 에이전트와의 대화가 들어 있는 데스크톱 앱 템플릿**입니다. Rust 로 만든 Tauri v2 앱에 React·Astryx 화면이 함께 들어 있고, 서버가 필요 없습니다.
이 저장소를 포크해 샘플 메모 화면을 내 앱의 화면으로 바꾸면, 내 앱이 사용자 컴퓨터에 이미 있는 AI 에이전트나 앱 안에서 도는 내장 모델과 함께 일하게 됩니다.

## 들어 있는 것

- **이미 쓰고 있는 에이전트와 대화**: Claude Code·Codex·Gemini CLI 같은 CLI 에이전트, API 키(Anthropic 또는 OpenAI 호환), Ollama, 그리고 내장 모델.
- **하는 일이 보이는 대화 창**: 에이전트가 거친 단계가 줄마다 나오고 눌러서 펼칠 수 있습니다. 에이전트가 쓴 문서는 대화 옆 패널에 열리고, 하위 에이전트가 한 일은 그것을 시작한 줄 하나에 접혀 있습니다.
- **에이전트가 쓰는 내 앱의 도구**: 내 기능이 에이전트에게 도구를 줍니다. 모든 도구 호출은 한 관문을 거치고, 무언가를 바꾸는 호출은 사용자의 승인을 기다립니다.
- **샘플 앱**: 목록·검색·마크다운 편집이 되는 작은 메모 앱. 메모의 아무 줄에서나 에이전트를 부르면 창 옆에 작은 대화창이 열립니다.
- **터미널 없는 설정**: 쓸 수 있는 에이전트가 없으면 안내 창이 내장 모델, 이 컴퓨터에 이미 있는 에이전트, Claude Code 설치와 로그인을 보여 줍니다.
- **대화·설정·활동 로그 창**이 처음부터 들어 있습니다.
- **선택 모듈**: 서버 목록(`servers`)과, 앱이 띄우는 Node 서버·웹 화면(`standalone`). 기본 빌드에서는 꺼져 있고 `brand.json` 의 `modules` 로 켭니다.

## 화면

앱의 실제 화면입니다(영어, 메모와 대화는 예시로 만든 것).

![제품 출시 계획이 열린 메모 창](docs/public/screenshots/01-notes.png)

| | |
|:-:|:-:|
| ![메모의 한 줄에서 에이전트를 부른 모습: 메모 창 옆 작은 대화창이 바뀐 내용을 보여 주고 승인을 기다린다](docs/public/screenshots/02-ask-from-a-line.png) | ![대화 창: 에이전트가 메모를 검색하고 읽은 뒤 할 일을 새 메모로 저장한다](docs/public/screenshots/03-conversations.png) |
| **줄에서 묻기.** 에이전트가 작은 대화창에서 메모를 고치고, 바뀐 내용은 승인을 기다립니다. | **대화.** 에이전트가 앱의 도구로 일하고 단계마다 보여 줍니다. |
| ![하위 에이전트가 한 일이 한 줄에 접혀 있고, 에이전트가 쓴 요약 문서가 옆 패널에 열린 대화 창](docs/public/screenshots/07-documents.png) | ![설정의 AI 에이전트: Claude Code, Codex, 내장 모델, Ollama, API 계정](docs/public/screenshots/04-ai-agents.png) |
| **문서.** 에이전트가 쓴 문서가 대화 옆에 열리고, 하위 에이전트가 한 일은 한 줄에 모입니다. | **AI 에이전트.** 구독으로 쓰는 CLI 에이전트, API 키, Ollama, 내장 모델. |
| ![안내 창: 내장 모델과 이 컴퓨터에 이미 있는 에이전트](docs/public/screenshots/05-setup.png) | ![다크 모드의 같은 메모와 작은 대화창](docs/public/screenshots/06-ask-from-a-line-dark.png) |
| **안내.** 내장 모델이나 이미 있는 에이전트를 한 번 눌러 바로 씁니다. | **다크 모드.** 같은 메모와 작은 대화창입니다. |

## 내장 모델

모든 빌드에 이 컴퓨터에서만 도는 모델이 들어 있습니다. 구독·API 키·Ollama 가 없어도 대화하고 앱의 도구를 쓸 수 있습니다.
llama.cpp(`b13409`, Windows x64 는 Vulkan 엔진)로 돌고, Apple silicon 에서는 Ollama 모델을 위한 MLX 엔진도 씁니다.

- **모델 선택**: 추천 목록에서 고르거나, Hugging Face 전체를 검색하거나(이름 또는 `owner/name` ID), Ollama·LM Studio·Hugging Face 캐시에 이미 있는 모델을 그대로 씁니다. 목록에는 이 컴퓨터의 메모리에 맞는 모델만 나오고, 4비트가 먼저, 그다음 5·6·8비트가 나옵니다. 다운로드는 일시 정지할 수 있고 앱을 다시 켜도 이어집니다. 모델 파일은 이 컴퓨터의 모든 Ari 앱이 함께 씁니다.
- **LoRA 어댑터**: llama.cpp 모델 하나에 8개까지, Hugging Face 검색이나 컴퓨터에 있는 GGUF 파일에서 추가합니다. 앱이 그 모델에 맞는 어댑터인지 확인합니다. 어댑터마다 대화의 모델 목록에 따로 나와서, 대화에서 골라 씁니다.
- **여러 모델 동시 실행**: 모델마다 샌드박스 안의 서버가 따로 돌고, 메모리가 허락하는 만큼 함께 돕니다. 메모리가 모자라면 가장 오래 안 쓴 모델부터 멈춥니다.
- **긴 대화**: 모델과 메모리가 허락하면 64K 또는 32K 토큰 문맥으로 돕니다. 그래도 요청이 길면 맞게 줄여 다시 보내고, 저장된 대화는 그대로 둡니다.
- **작업 폴더에서 코딩**: 대화에 작업 폴더를 정하면 모델이 그 폴더의 파일을 목록·검색·읽기·수정·쓰기하고 명령을 실행할 수 있습니다. 수정과 명령 실행은 대화의 권한 모드를 따릅니다. macOS 에서는 명령이 실수를 막는 샌드박스 안에서 돕니다.
- **하위 에이전트**: 모델이 따로 떼어 낼 일을 하위 에이전트에 맡길 수 있습니다. 하위 에이전트는 새 문맥에서 시작해 같은 도구를 같은 승인 아래 쓰고, 결과를 보고합니다. 도구를 쓰는 API 키·Ollama 모델도 됩니다.
- **적은 메모리, 빠른 재개**: KV 캐시를 8비트로 두어 16비트의 절반쯤만 씁니다. 다시 여는 대화는 앱을 다시 켠 뒤에도 기록을 처음부터 읽지 않고 저장된 상태를 불러옵니다. M5 Pro 의 26B 모델에서 4,800토큰 대화가 4.7초 대신 0.46초 만에 답하기 시작했습니다.

## 상태

아직 출시하지 않았습니다. 다른 제품에서 떼어 낸 코드를 계속 다듬는 중입니다.
포크해서 내 앱을 만들려면 [개발 가이드](docs/public/dev-guide-ari-base.md)(영어)부터 보세요. 앱을 실행할 때 지킬 두 가지가 가이드 맨 앞에 있습니다.

## 지원 플랫폼

- **macOS**: 릴리스는 Apple silicon·Intel 을 함께 담은 유니버설 번들입니다(`app/scripts/publish-github.sh` 가 둘 다 요구합니다). 최소 버전은 macOS 10.15 이고, Intel Mac 에서는 아직 확인하지 않았습니다.
- **Windows x64**: 빌드·실행·테스트가 됩니다. 릴리스 스크립트의 Windows 부분은 아직 확인하지 않았습니다.

Linux 는 지원하지 않습니다. 관련 코드는 남아 있지만 빌드한 적이 없습니다.

## 준비물

- macOS 와 Xcode 명령줄 도구, 또는 Windows x64 와 Microsoft C++ 빌드 도구·WebView2
- Node 22.18 이상, yarn classic 1.x
- Rust 1.90 이상(macOS 릴리스 빌드에는 `aarch64-apple-darwin`·`x86_64-apple-darwin` 타깃이 둘 다 필요)

자세한 것은 개발 가이드 §5.1.

## 설치와 검사

```bash
yarn --mutex network install --frozen-lockfile    # 루트에서 — app, web, packages/* 를 한 번에 설치

yarn verify                                        # 기본 빌드의 모든 검사(화면, 패키지, 스크립트, 이름, Rust)

(cd server && npm ci --ignore-scripts)             # 선택 모듈 standalone 의 서버는 워크스페이스 밖에 있다
yarn verify:all-modules                            # 모든 선택 모듈을 켠 검사(+ server/·web/ 테스트)
```

명령 하나씩 돌리기: 개발 가이드 §5.3. 앱 실행과 빌드: §5.4. 릴리스: [`app/README-release.md`](app/README-release.md).

## 내 앱 만들기

1. 이 저장소를 포크합니다.
2. `brand.json` 에 내 제품의 값을 넣습니다: 이름, `slug`, `identifier`, 키체인 서비스, 릴리스 저장소 두 곳, 새 MSI 업그레이드 코드(UUID), 새로 만든 업데이터 키 쌍의 공개키. 템플릿 값이 남아 있으면 빌드가 멈추고 그 항목을 알려 줍니다.
3. `yarn gen:tauri-conf` 로 `app/src-tauri/tauri.conf.json` 을 다시 만듭니다.
4. `yarn check:brand` 로 남은 템플릿 이름을 찾습니다. 템플릿이 일부러 남기는 이름(프로토콜 라벨 등)은 이유와 함께 `app/scripts/brand-accepted.tsv` 에 있습니다.
5. 기능을 만듭니다: Rust 모듈 하나(데이터, 화면 명령, 에이전트 도구)와 창 하나. 메모 샘플(`app/src-tauri/src/notes/`, `app/src/notes/`)이 본보기입니다. 베이스는 `base/` 아래에 있고 샘플을 전혀 참조하지 않으므로, `notes/` 를 삭제하거나 복사해서 시작하면 됩니다.
   `brand.json` 의 `appFeature` 에 기능 이름을 적고, Rust 의 `AppFeature` 값을 채우고, `mount(name, page)` 로 화면을 붙이고, 조립 지점(`lib.rs`, `build.rs`, 권한 파일, HTML 진입 페이지 — 개발 가이드 §6.2)만 고칩니다. `yarn check:base` 가 베이스에 샘플 이름이 남지 않았는지 확인합니다.
6. 서버가 필요하면 `brand.json` 의 `modules` 로 선택 모듈을 켭니다(개발 가이드 §2.3, §5.5).

## 문서

- [개발 가이드](docs/public/dev-guide-ari-base.md)(영어): 포크해서 내 앱을 만드는 법, 베이스가 주는 것, 내 코드를 둘 곳
- [릴리스 절차](app/README-release.md)
- 코드 주석의 "설계서 §…"나 "S-01" 같은 보안 검토 번호는 이 저장소에 없는 내부 문서를 가리킵니다.

## 후원

아리베이스가 도움이 되었다면 후원으로 개발을 응원해 주세요.

- [fairy.hada.io 에서 후원하기](https://fairy.hada.io/@ari-base)

<a href="https://buymeacoffee.com/typ0s2d10"><img src="https://cdn.buymeacoffee.com/buttons/v2/default-yellow.png" alt="Buy Me a Coffee" height="44"></a>

## 라이선스

[Apache License 2.0](LICENSE)([NOTICE](NOTICE), 한국어 요약: [LICENSE.ko.md](LICENSE.ko.md)). 아리베이스와 이것으로 만든 앱을 쓰고, 고치고, 배포하고, 판매할 수 있습니다.
모든 사본에 라이선스와 NOTICE 파일을 함께 두고, 고친 파일에는 고쳤다고 표시하세요. 라이선스는 Ari 이름이나 로고를 쓸 권리를 주지 않습니다(6조).

릴리스에 들어가는 외부 코드의 고지: [릴리스 절차 §5](app/README-release.md#5-license-and-third-party-notices).
