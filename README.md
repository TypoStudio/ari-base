# Ari Base

[한국어](README.ko.md)

Ari Base is a template for desktop apps with AI agent conversations built in. It is a Tauri v2 app (Rust) with React and Astryx screens bundled inside, and it needs no server.
Fork it, replace the sample notes screen with your own, and your app can work with the AI agents already on the user's computer, or with a model that runs inside the app itself.

## What's included

- **Conversations with the agents people already have**: CLI agents such as Claude Code, Codex and Gemini CLI, an API key (Anthropic or OpenAI-compatible), Ollama, or the built-in model.
- **A conversation window that shows the work**: each step the agent takes is a row you can open. A document it writes opens in a panel beside the conversation, and what a sub-agent did stays folded in the row that started it.
- **Your app's own tools for the agent**: your feature gives the agent tools to work with. Every tool call goes through one gate, and changes wait for the person's approval.
- **A sample app**: a small notes app with a list, search and Markdown editing. Ask the agent from any line of a note, and a small chat opens beside the window.
- **Setup without a terminal**: when no agent is ready, a setup window offers the built-in model, the agents already on the computer, and Claude Code's install and sign-in.
- **Windows for conversations, settings and the activity log**, ready to use.
- **Optional modules**: a server list (`servers`) and a bundled Node server with its web pages (`standalone`). They are off in the default build; turn them on with `modules` in `brand.json`.

## Screenshots

The app's own screens in English, with made-up sample notes and conversations.

![The notes window with a product launch plan](docs/public/screenshots/01-notes.png)

| | |
|:-:|:-:|
| ![Asking the agent from a line of a note: the small chat beside the notes window shows the change and waits for approval](docs/public/screenshots/02-ask-from-a-line.png) | ![The conversations window: the agent searches and reads notes, then saves the action items as a new note](docs/public/screenshots/03-conversations.png) |
| **Ask from a line.** The agent edits the note from a small chat, and the change waits for approval. | **Conversations.** The agent works through the app's own tools and shows each step. |
| ![A conversation with a sub-agent's work folded in one row, and the summary the agent wrote open in a panel beside it](docs/public/screenshots/07-documents.png) | ![Settings, AI agents: Claude Code, Codex, a built-in model, Ollama and an API account](docs/public/screenshots/04-ai-agents.png) |
| **Documents.** What the agent writes opens beside the conversation, and a sub-agent's work stays in one row. | **AI agents.** CLI agents on a subscription, an API key, Ollama, or the built-in model. |
| ![The setup window: the built-in model and the agents already on this computer](docs/public/screenshots/05-setup.png) | ![The same notes and small chat in dark mode](docs/public/screenshots/06-ask-from-a-line-dark.png) |
| **Setup.** The built-in model, or an agent already on this computer, in one press. | **Dark mode.** The same notes and small chat. |

## Built-in model

Every build includes a model that runs only on this computer, so people without a subscription, an API key or Ollama can still chat and use your app's tools.
It runs on llama.cpp (`b13409`, with the Vulkan engine on Windows x64), and on Apple silicon also on an MLX engine for Ollama models.

- **Find a model**: choose from the recommended list, search all of Hugging Face (by name or by an `owner/name` id), or use a model already on the computer from Ollama, LM Studio or the Hugging Face cache. The lists show only models that fit this computer's memory, 4-bit first, then 5-, 6- and 8-bit. Downloads can be paused, and they resume after a restart. All Ari apps on the computer share the same model files.
- **LoRA adapters**: add up to eight to a llama.cpp model, from a Hugging Face search or from a GGUF file on the computer. The app checks that the file is an adapter made for that model. Each adapter shows up as a model of its own in the conversation's model list.
- **Several models at once**: each model runs in its own sandboxed server, as many as memory allows. When memory runs short, the model used longest ago stops first.
- **Long conversations**: a model runs with a 64K or 32K token context when the model and memory allow it. A request that is still too long is shortened to fit and sent again, and the saved conversation stays whole.
- **Coding in a work folder**: when a conversation has a work folder, the model can list, search, read, edit and write its files and run commands. Edits and commands follow the conversation's permission mode. On macOS, commands run in a sandbox that guards against accidents.
- **Sub-agents**: the model can hand a separate piece of work to a sub-agent, which starts with a fresh context, uses the same tools under the same approvals, and reports back. An API-key or Ollama model with tools can do this too.
- **Less memory, quicker restarts**: the KV cache is kept in 8 bits, about half the memory of 16 bits. A conversation taken up again, even after a restart, loads its saved state instead of reading its history again. On a 26B model on an M5 Pro, a 4,800-token conversation started answering in 0.46 s instead of 4.7 s.

## Status

Ari Base has not been released yet. The code was taken out of another product and is still being reworked.
To fork it and build your own app, start with the [development guide](docs/public/dev-guide-ari-base.md). The two rules to follow when you run the app are at the top of that guide.

## Supported platforms

- **macOS**: releases are universal bundles for Apple silicon and Intel (`app/scripts/publish-github.sh` requires both). The minimum version is macOS 10.15. It has not been tested on an Intel Mac yet.
- **Windows x64**: the app builds, runs and passes its tests. The Windows parts of the release scripts have not been tested yet.

Linux is not supported. Its code paths are still there, but they have never been built.

## Prerequisites

- macOS with the Xcode command line tools, or Windows x64 with the Microsoft C++ build tools and WebView2
- Node 22.18 or later, yarn classic 1.x
- Rust 1.90 or later (macOS release builds need both the `aarch64-apple-darwin` and `x86_64-apple-darwin` targets)

Details: development guide §5.1.

## Install and test

```bash
yarn --mutex network install --frozen-lockfile    # at the root; installs app, web and packages/* together

yarn verify                                        # every check of the default build (screens, packages, scripts, brand, Rust)

(cd server && npm ci --ignore-scripts)             # the server of the optional module standalone is outside the workspace
yarn verify:all-modules                            # every check with all optional modules on (+ server/ and web/ tests)
```

Single commands: development guide §5.3. Running and building the app: §5.4. Releasing: [`app/README-release.md`](app/README-release.md).

## Start your own app

1. Fork this repository.
2. Put your product's values in `brand.json`: the name, `slug`, `identifier`, keychain service, the two release repositories, a new MSI upgrade code (a UUID), and the public key of a new updater key pair. If a template value is left, the build stops and names it.
3. Run `yarn gen:tauri-conf` to regenerate `app/src-tauri/tauri.conf.json`.
4. Run `yarn check:brand` to find template names left behind. Names the template keeps on purpose, such as protocol labels, are listed with reasons in `app/scripts/brand-accepted.tsv`.
5. Build your feature: one Rust module (data, screen commands and agent tools) and one window. The notes sample (`app/src-tauri/src/notes/`, `app/src/notes/`) shows how. The base lives under `base/` and never refers to the sample, so you can delete `notes/` or copy it as a starting point.
   Name your feature in `appFeature` in `brand.json`, fill in its `AppFeature` value in Rust, mount your screen with `mount(name, page)`, and change only the assembly points (`lib.rs`, `build.rs`, capability files, HTML entry pages; development guide §6.2). `yarn check:base` confirms that no sample name is left in the base.
6. If you need a server, turn on an optional module with `modules` in `brand.json` (development guide §2.3, §5.5).

## Documents

- [Development guide](docs/public/dev-guide-ari-base.md): how to fork and build your own app, what the base gives you, and where your code goes
- [Release procedure](app/README-release.md)
- Code comments that cite "설계서 §…" (design document) or security findings such as "S-01" refer to internal documents that are not in this repository.

## Sponsor

If Ari Base helps you, you can support its development.

- [Sponsor on fairy.hada.io](https://fairy.hada.io/@ari-base)

<a href="https://buymeacoffee.com/typ0s2d10"><img src="https://cdn.buymeacoffee.com/buttons/v2/default-yellow.png" alt="Buy Me a Coffee" height="44"></a>

## License

[Apache License 2.0](LICENSE) ([NOTICE](NOTICE); Korean summary: [LICENSE.ko.md](LICENSE.ko.md)). You may use, modify, distribute and sell Ari Base and apps built on it.
Keep the license and the NOTICE file with every copy, and mark the files you changed. The license gives no right to use the Ari names or logos (section 6).

Notices for third-party code shipped in releases: [release procedure §5](app/README-release.md#5-license-and-third-party-notices).
