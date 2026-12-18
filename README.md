# Ari Base (아리베이스)

## 소개

아리베이스는 **로컬 AI 에이전트와의 대화가 들어 있는 데스크톱 앱 템플릿**이다. Tauri v2(Rust) 앱과 앱에 번들된 React + Astryx 화면으로
이루어지고 **서버가 없다**. 앱은 사용자 컴퓨터의 에이전트 러너(Claude Code·Codex·Gemini CLI 같은 CLI, API 키·ollama 같은 HTTP 러너)를 대화로 잇는다.
기본 창은 샘플 **메모** 창(띄우면 먼저 뜬다 — 목록·검색·마크다운 편집의 작은 메모 앱, 포크가 자기 창으로 바꾸는 자리), **대화** 창, **설정** 창, 그리고 활동 로그와 확인 창이다.
앱 화면에는 앱 기능만 둔다 — 쓸 수 있는 러너가 없으면 메모 창 앞에 작은 **러너 안내** 창이 뜨고, 메모의 줄에서 에이전트를 부르면 메모 창 옆에 **작은 대화창**이 뜬다.

서버 모양의 것 — 홈 화면의 서버 목록(`servers`)과 앱이 띄우는 Node 서버·웹(단독버전, `standalone`) — 은 **선택 모듈**로 저장소에 남고 기본 빌드에서 빠진다.
`brand.json` 의 `modules` 로 켠다.
눌러서 다운로드하는 내장 로컬 모델(`localmodel`)은 선택 모듈이 아니라 모든 빌드에 들어 있다 (`modules` 에 적어도 무시된다).

제품은 이 저장소를 **포크**해 화면과 기능을 바꿔 쓴다. 제품 식별자(이름, 번들 ID, 키체인 서비스, 릴리스 저장소, 업데이터 공개키 등)는
모두 루트의 `brand.json` 한 파일에서 나온다. 코어(`app/src-tauri`·`packages/agent-client`·`packages/agent-ui`)는 upstream 인 이 저장소에서 받는다.

## Screenshots

The app's own screens in English, with made-up sample notes and conversations.

![The notes window with a product launch plan](docs/public/screenshots/01-notes.png)

| | |
|:-:|:-:|
| ![Asking the agent from a line of a note: the small chat beside the notes window shows the change and waits for approval](docs/public/screenshots/02-ask-from-a-line.png) | ![The conversations window: the agent searches and reads notes, then saves the action items as a new note](docs/public/screenshots/03-conversations.png) |
| **Ask from a line.** The agent edits the note from a small chat, and the change waits for approval. | **Conversations.** The agent works through the app's own tools and shows each step. |
| ![Settings, AI agents: Claude Code, Codex, a built-in model, Ollama and an API account](docs/public/screenshots/04-ai-agents.png) | ![The setup window: the built-in model and the agents already on this computer](docs/public/screenshots/05-setup.png) |
| **AI agents.** CLI agents on a subscription, an API key, Ollama, or the built-in model. | **Setup.** The built-in model, or an agent already on this computer, in one press. |

![The same notes and small chat in dark mode](docs/public/screenshots/06-ask-from-a-line-dark.png)

## Status

**Mid-conversion.** The code was carved out of another product and is still being reworked; no release has been made.
The [development guide](docs/public/dev-guide-ari-base.md) explains how to fork it and build your own app. The two conditions to keep
when you run the app are at the top of that guide.

## Supported platforms

**macOS and Windows x64.**

- **macOS**: releases are universal bundles for Apple silicon and Intel (`app/scripts/publish-github.sh` requires both architectures).
  The minimum macOS in the settings is 10.15, and the standalone package is built for `darwin-arm64` and `darwin-x64`. Running on an Intel Mac
  has not been verified.
- **Windows x64**: the app builds and runs, and its tests run. The built-in model uses llama.cpp's Vulkan engine (GPU when there is one, else CPU).
  The Windows branches of the release scripts have not been verified.

Linux is not a target. Its conditional code is still there, but it has not been built.

## Built-in model

A local model that runs only on this computer is in every build (`localmodel`: llama.cpp `b13409`; on Apple silicon also an MLX engine for Ollama models).

- **Download in place, or use what is already here**: pinned models, a fitting list from Hugging Face, or models found from Ollama, LM Studio and the Hugging Face cache. Model files are shared by every Ari app on the computer.
- **Several models at once**, each in its own sandboxed server, within a RAM budget.
- **8-bit KV cache**: about half the memory for the same context. A model or device that cannot use it starts with the 16-bit cache.
- **Disk prompt cache**: a conversation taken up again, after a restart too, loads its saved state instead of reading its history through. On a 26B model on an M5 Pro, a 4,800-token conversation started answering in 0.46 s instead of 4.7 s. On Windows only prompts already dropped from RAM are kept across a restart.

## Prerequisites

- macOS with the Xcode command line tools, or Windows x64 with the Microsoft C++ build tools and WebView2
- Node 22.18 or later, yarn classic 1.x
- Rust 1.90 or later (macOS release builds need both `aarch64-apple-darwin` and `x86_64-apple-darwin` targets)

Details: development guide §5.1.

## Install and test

```bash
yarn --mutex network install --frozen-lockfile    # at the root; installs app, web and packages/* together

yarn verify                                        # every check of the default build (screens, packages, scripts, brand, Rust)

(cd server && npm ci --ignore-scripts)             # the server of the optional module standalone is outside the workspace
yarn verify:all-modules                            # every check with all optional modules on (+ server/ and web/ tests)
```

Single commands: development guide §5.3. Running and building the app: §5.4. Releasing: [`app/README-release.md`](app/README-release.md).

## Start a product from a fork

1. Fork this repository.
2. Change `brand.json` to your product's values: name, `slug`, `identifier`, keychain service, the two release repositories, a new MSI
   upgrade code (UUID), and the public key of a newly made updater key pair. If any template value is left, the build stops and names that key.
3. Regenerate `app/src-tauri/tauri.conf.json` with `yarn gen:tauri-conf`.
4. Run `yarn check:brand` to find places where the template's names remain. Names the template keeps on purpose (protocol labels and so on)
   are listed with reasons in `app/scripts/brand-accepted.tsv`; anything else fails the check.
5. Add features in four pieces: one Rust module (domain, screen commands, agent tools) and one window. The sample notes feature
   (`app/src-tauri/src/notes/`, `app/src/notes/`) is the example (development guide §6.2). In every codebase the base lives under `base/`
   and the sample under `notes/`, and the base does not know the sample. Delete `notes/` or copy it into your own feature, name it in
   `brand.json` `appFeature` (its window, page and capability file), fill in the Rust `AppFeature`, mount your screen with
   `mount(name, page)`, and change only the assembly points (`lib.rs`, `build.rs`, capability files, HTML entry points and so on —
   development guide §6.2). `yarn check:base` checks that no sample name is left in the base.
   If you need a server, turn on an optional module with `modules` in `brand.json` (§2.3, §5.5).

## Documents

- [Development guide](docs/public/dev-guide-ari-base.md) — how to fork and build your own app: what is there, how to use it, and where your code goes
- [Release procedure](app/README-release.md)
- Code comments that cite "설계서 §…" (design document) or security findings such as "S-01" refer to internal documents that are not published in this repository.

## Sponsor (후원)

If Ari Base helps you, you can support its development. 아리베이스가 도움이 되었다면 후원으로 개발을 응원해 주세요.

- [fairy.hada.io 에서 후원하기](https://fairy.hada.io/@ari-base)

<a href="https://buymeacoffee.com/typ0s2d10"><img src="https://cdn.buymeacoffee.com/buttons/v2/default-yellow.png" alt="Buy Me a Coffee" height="44"></a>

## License

[Apache License 2.0](LICENSE) ([NOTICE](NOTICE); Korean summary: [LICENSE.ko.md](LICENSE.ko.md)). You may use, modify, distribute and sell Ari Base and works built on it.
Keep the license and the NOTICE file with every copy, and mark the files you changed. The license gives no right to use the Ari names or logos (section 6).

Notices for third-party code shipped in releases: [release procedure §5](app/README-release.md#5-license-and-third-party-notices).
