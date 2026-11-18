# 설계: 아리베이스 (Ari Base) — 에이전트 대화가 들어 있는 데스크톱 앱 템플릿 (첫 번째 앱)

> 상태: 설계 초안 (2026-11-17). 구현 착수 전. 결정 필요 항목은 §10.
> 짝 문서: `../deck/docs/design-ari-deck.md`(두 번째 앱 — 아리덱). 두 앱은 같은 코어를 쓰고, 아리덱은 아리베이스 위에 올린다.
> 출발점: Simple Issue Tracker 의 `desktop/` + `standalone/server/` 에서 이슈트래커 고유기능을 뺀 골격.
> r2: 아리베이스의 목적(에이전트와 앱 기능의 양방향 연결)을 반영 — §1·§2·§5.3~5.5·§6.3 추가/수정.
> r3: 앱을 둘로 나눈다 — 이 문서는 **① 아리베이스**, 짝 문서 `../deck/docs/design-ari-deck.md` 는 **② 아리덱(Ari Deck)**.
> 둘은 같은 코어를 쓰고 ② 는 ① 위에 올린다. 그에 따라 바뀌는 것(r8 에서 본문 반영):
> - UI 는 Astryx(React 19) — `packages/ui-kit` 삭제, `agent-ui` 는 React, 상태 스토어는 프레임워크 무관 TS 로 `agent-client` 에. P0 에 Tauri 웹뷰·한글 입력 확인 단계 추가
> - 러너 설정 → **계정 모델**(구독·종량·로컬, 같은 서비스 여러 계정) — 아리덱 문서 §7
> - 도구 연결을 **`ToolHost`** 인터페이스로(아리덱 문서 §5.4). HTTP 러너용 도구 루프를 코어에 넣는다 — 아래 Q6 의 "v1 제외"는 뒤집힌다
> - 저장소 배치: `core/` 를 두 앱이 함께 쓰는 형태로
> r4: 이 작업의 핵심은 **이슈트래커의 에이전트 대화 기능을 떼어 독립시키는 것**이다. 이슈트래커는 그 뒤 아리베이스 위에 얹는다 —
> 아리베이스가 이슈트래커에 맞추지 않고 **이슈트래커의 에이전트 연동을 아리베이스에 맞게 고친다**(§12). §1 비목표·§5.4·§10 Q2·Q5 수정, Q8~Q11 추가.
> r5: 결정 — Q8 포크, Q9 외부 브라우저 연결·원격 접근·대화 공유를 **없앤다**, Q10 DB 가져오기 도구를 **만들지 않는다**(§12.5 의 수동 절차). §4.3·§12.2·§12.5·§12.6 반영.
> r6: 이름을 **아리베이스(Ari Base)** 로 정하고 문서 이름을 `design-ari-base.md` 로 바꿨다(옛 이름 `design-desktop-app-template.md`). 본문에서 이 앱을 가리키던 "템플릿"도 아리베이스로 바꿨다.
> r7: 결정 — 순서는 **코어 → 아리베이스 → 아리덱**. UI 는 **Astryx(React)** 로 간다.
> **AG-UI 는 아리베이스에 넣지 않는다** — 봉투 프로토콜을 그대로 쓰고 P3 에서 우리 이벤트 ↔ AG-UI 이벤트 대응표만 만든다(아리덱 문서 §11 Q11).
> r8: r3·r7 의 결정을 본문에 반영 — §3 구조, §4.4·§5.3 도구 호스트와 도구 루프, §6.1~6.3 React + Astryx, §6.5 계정 모델(신규), §10 Q6, §11 단계.
> 이 문서는 `ari/base/docs/` 로 옮겼다. 본문의 `desktop/`·`web/`·`api/`·`standalone/`·`docs/…` 경로는 **이슈트래커 저장소**
> (이 저장소 기준 `../../issue-tracker`) 기준이다. 조사 원문은 `docs/research/`.
> 근거 조사: `desktop/src-tauri/src` 전 모듈 분류, `web/src/agent/**`·에이전트 UI 분류, `standalone/server`·`desktop/src`·shell 분류.

## 1. 목표와 범위

> **이름 (2026-11-17 결정)**: 이 앱은 **아리베이스(Ari Base)** — 아리덱과 다른 제품들이 그 위에 올라가는 바탕이다.
> 저장소·slug 는 `ari-base`. 아리베이스 자체의 `brand.json` 기본값은 `productName: "Ari Base"`, `slug: "ari-base"` 이고, 가져간 제품은 이 파일만 바꾼다(§8).
> 상표(KIPRIS)·도메인은 아직 확인 전. "Ari Base" 라는 이름의 제품은 검색에 없었지만 같은 분야에 "Ari" 를 쓰는 제품이 있다 —
> `j35dev/Ari`(에이전트·MCP 데스크톱 앱), Ari Helper(맥 온디바이스 AI 도우미), `ari-os/ari`(플러그인 프레임워크). 이름을 밖에 내기 전에 확인할 것.

`desktop/`(Tauri 앱) + `standalone/server/`(단독버전) 에서 이슈·프로젝트·조직·트리거 같은 도메인을 걷어 내고,
**다른 제품을 같은 모양으로 만들 때 출발점이 되는 템플릿**을 만든다.

**이 아리베이스의 목적**: 핵심 기능만 얹으면 *에이전트가 대화 중에 앱의 기능을 쓰고, 앱이 에이전트를 일꾼으로 쓰는* 제품이
되는 바탕. 예) "AI 를 이용한 개발 테스트" 앱 — 과제를 내주고, 응시자가 AI 와 대화하며 목표물을 만들고, 그 결과를 채점한다.
이 앱이 새로 만들 것은 과제·제출·점수라는 도메인과 도구 몇 개뿐이고, 대화·러너·창·서버·배포는 아리베이스가 준다(§5.5).

대화가 되는 곳은 세 군데다 — **앱 자체 화면**(서버 없이), **내장 서버(단독버전) 화면**, 그리고 나중에 서버 제품으로
배포했을 때의 **원격 서버 화면**(이슈트래커처럼 서버가 계정을 인증한 뒤 연결).

남기는 것:

| # | 기능 | 출처 |
|---|---|---|
| F1 | 앱 ↔ 로컬 AI 에이전트(Claude Code·Codex·Gemini·ACP·HTTP 러너) 대화 | Rust `runtime/`·`transport/`·`crypto/`, 웹 `agent/relay`·`agent/transport`·`AgentLiveDialog` |
| F2 | 에이전트 설정 화면·기능 — **계정**(구독·종량·로컬, 같은 서비스 여러 계정)·러너 감지/테스트/모델·세션 기본값 (§6.5) | `runtime/runners.rs`·`probe.rs`, 웹 `LocalAgentSettings.vue` |
| F3 | 탭이 있는 창 관리 — 탭·세션 복원·확대/축소·창 위치·트레이 | `shell/servers.rs` 의 일반 부분, `placement`·`zoom`·`tab_icon`·`menu`·`tray` |
| F4 | 대시보드(예제) | 신규. 아래 F5·F6 을 쓰는 법을 보여 주는 샘플 화면 |
| F5 | **에이전트 → 앱**: 에이전트가 대화 중에 앱 기능(도구)을 호출 | `runtime/mcp_proxy.rs`(자격 증명을 주입하는 루프백 MCP 프록시), 서버 `/api/mcp` |
| F6 | **앱 → 에이전트**: 화면이 에이전트에게 일회성 작업을 맡기고 결과를 받음 | `runtime/runner_ask.rs`(`runners.ask`) |

뺀 것: 이슈·문서·CRM·배포관리·트리거·개인 작업(job)·빠른 검색의 이슈 도구 루프·사이트 위젯·OAuth(구글/슬랙)·
초안 넘기기(`sitk://draft`)·서버 등록(페어링·임대·기기 토큰)·원격 중계·공유·git 단계 보드·Postgres.

비목표: 이슈트래커의 낱말(이슈·프로젝트·조직·트리거)을 코어에 다시 들이는 것. 아리베이스는 이슈트래커에서 **떼어 낸 뒤 독립**하고,
이슈트래커는 아리베이스로 만든 서버 제품의 하나로 그 위에 올라온다(§12). 방향은 한쪽이다 — 아리베이스가 upstream.

## 2. 핵심 결정 — 대화 UI 를 어디에 두나

조사 결과 가장 큰 사실: **대화·러너 설정 화면은 앱(`desktop/src`)에 없고 서버가 내려주는 웹(`web/`)에 있다.**
앱 창의 웹 페이지가 IPC(`agent_loopback_frame`)로 앱 런타임과 암호 봉투 프로토콜(`/v1/*`)을 주고받는다.
그리고 이 경로는 지금 서버를 반드시 요구한다 — `/api/agent/relay/manifest`, `/api/auth/me`, 기기 등록
(`enrollments` 행), 15초 하트비트 임대(`commands.rs:531` 의 lease gate). 파일만 지우면 대화가 멈춘다.

| | A. 프로토콜 유지 + 신뢰 모델 교체 (**권장**) | B. 번들 화면 + 직접 IPC |
|---|---|---|
| 대화 UI 위치 | 아리베이스 웹(서버·단독버전이 서빙) **와** 앱 번들 화면 양쪽 | 앱 번들 화면만 |
| 앱↔페이지 통신 | 기존 봉투 프로토콜(`/v1/*`) 그대로, IPC 로 운반 | Tauri `invoke` 로 `CommandCore` 직접 호출, 이벤트는 Tauri emit |
| 버리는 코드 | 서버 등록·임대·원격 중계 | + crypto·transport·agent_window (~10k 줄 더) |
| 새로 쓰는 코드 | `agent_window::check` 신뢰 판정 교체 | 웹 쪽 새 transport(옛 `TauriAgentTransport.ts` 참고) |
| 장점 | 웹 relay 코드(~16k, 테스트 포함)가 이미 도메인 무관하고 fixture 로 검증됨. "서버 웹 페이지가 내 컴퓨터의 에이전트를 쓴다"는 제품 모양이 그대로 남는다. 이슈트래커의 수정을 옮겨 오기 쉽다 | 가장 작다 |
| 단점 | 템플릿치고 무겁다 | 서버 페이지에서 에이전트를 쓰는 모양이 사라진다 — 단독버전을 둘 이유가 약해진다 |

**A 로 정한다(r2).** 요구가 "앱 자체 화면에서도, 내장 서버 화면에서도, 나중에는 인증된 원격 서버 화면에서도 같은 대화"
이므로 세 곳이 한 프로토콜을 써야 한다. B 는 앱 자체 화면에서만 된다. 앱 자체 화면도 A 의 같은 클라이언트로 붙는다(§5.1 T1) —
경로가 둘로 갈리지 않는다.

## 3. 전체 구조

```
ari-base/
├─ brand.json                 # 제품명·번들 ID·키체인 서비스·업데이트 저장소 등 — 유일한 브랜드 정본 (§8)
├─ app/                       # ← desktop/  Tauri v2 + Rust
│  ├─ src-tauri/src/          #   §4
│  └─ src/                    #   앱 번들 화면 (React + Astryx): 홈(서버 선택), 에이전트 탭, 설정(+계정·러너), 로그, 확인 창, 단독버전
├─ packages/
│  ├─ agent-client/           # ← web/src/agent/{relay,transport} + 상태 스토어. 프레임워크 무관 TS (§6.1)
│  └─ agent-ui/               # React + Astryx: 대화 창·세션 목록·권한 상자·계정/러너 설정 (§6.2)
├─ web/                       # 아리베이스 웹 (React + Astryx): 대시보드(F4) + 세션/대화
├─ server/                    # ← standalone/server  Node 단일 프로세스, Postgres 없음 (§6)
├─ protocol/                  # ← desktop/protocol  fixture + check-fixtures.mjs (v2, §5)
└─ scripts/                   # 릴리스·버전·UI 번들·단독버전 패키지 (§9)
```

yarn workspaces 로 `packages/*` 를 `web/` 과 `app/src` 가 함께 쓴다. UI 는 전부 **Astryx(React 19, StyleX)** 이고 테마도 Astryx 테마 하나를
양쪽이 import 한다 — 지금 `desktop/src/theme.css` 를 웹 테마에서 **복사**해 두는 문제(바이트 동일 유지 규칙)가 사라지고, 공용 UI 묶음(`ui-kit`)을 따로 떼어 낼 일도 없다.

**코어** = `app/src-tauri`(Rust) + `packages/agent-client` + `packages/agent-ui`. 따로 크레이트·패키지로 발행하지 않는다 —
아리덱과 이슈트래커 앱은 **이 저장소를 upstream 으로 둔 포크**로 코어를 받는다(§12, Q8). 그래서 코어에는 특정 제품의 자리를 만들지 않는다.

```
 ┌──────────── 앱 (Tauri) ─────────────────────────────────────────┐
 │  탭 창: [홈] [대시보드 @단독버전] [대시보드 @원격서버] [설정]       │
 │     │ IPC agent_loopback_frame (봉투 /v1/*)                      │
 │     ▼                                                            │
 │  agent_window (신뢰 판정 T1~T3) → transport/local → CommandCore   │
 │     → sessions / one-shot runner → CLI·ACP·Codex·HTTP 러너        │
 │  단독버전 Supervisor ──spawn──▶ server/ (node start.js)           │
 └──────────────────────────────────────────────────────────────────┘
```

## 4. 앱(Rust) — 모듈별 처리

현재 88,977 줄. 분류 합계: 유지 ~22.9k · 일반화 ~34.5k · 삭제 ~15.1k · 선택 ~16.6k.
목표는 **~40k 줄**(테스트 제외)이다.

### 4.1 그대로 가져간다
- 러너: `runners.rs`·`probe.rs`·`runner_ask.rs`, `acp.rs`·`codex.rs`, `transports/*`(cli·openai_compat·anthropic·tail·agy_stream)
- 명령/이벤트 코어: `dedupe`·`turns`·`outbox`(EventLog 부분)·`permissions`·`events`·`attachments`·`picked`·`quick_folders`·`confirm_window`·`shellenv`·`vault`
- `crypto/`(records.rs 제외), `transport/{guard,session,envelope,local,mod,routes}`
- `storage/{device,lock}`, `http.rs`·`logbuf.rs`·`metrics.rs`
- shell: `placement`·`zoom`·`tab_icon`·`content_filter`(원격 페이지를 열 때만 필요)
- `updater.rs`·`ui_update.rs`(URL 만 brand 로)
- `runtime/mcp_proxy.rs` — F5 의 핵심. 세션마다 무작위 capability URL(`http://127.0.0.1:<port>/mcp/<cap>`)을 주고, 요청 시점의
  자격 증명으로 `{origin}/api/mcp` 에 전달한다. 에이전트 설정 파일에는 자격 증명이 들어가지 않는다

### 4.2 일반화한다

| 모듈 | 바꾸는 것 |
|---|---|
| `shell/agent_window.rs` | 신뢰 판정을 §5.1 의 T1~T3 로 교체. manifest 는 프로토콜 버전 확인용으로만 남기고, `/api/auth/me`·enrollment·`start_lease_for` 제거. 성공 시 `ApprovedBrowsers::approve_window` 는 그대로 |
| `runtime/commands.rs` | `job.*`·`trigger.*`·`quick.*`(도구 루프)·`draft.take`·`conversation.share`·`attachment.put-remote`·git/task 분기 삭제. lease gate 를 안 건다(기본값 `AlwaysActive`) |
| `runtime/sessions.rs` | `issue_code`·`issue_title`·`job_token`·`job_lease` 제거, `context`(§5.2)로 대체. job 토큰 분기 삭제. MCP 연결 대상은 §5.3 규칙(대화가 속한 origin 의 `/api/mcp`)으로 |
| `runtime/quickchat.rs` | `RuntimeModelRunner`(~400줄)만 떼어 `oneshot.rs` 로 — §4.4. 나머지(`HttpTrackerApi`) 삭제 |
| `runtime/protocol.rs`·`bridge.rs`·`conversations.rs` | §5.2 프로토콜 v2 |
| `runtime/deployments.rs`·`context.rs`·`workspaces.rs`·`projects.rs`·`sandbox.rs` | "deployment" → **origin**. 작업 폴더 키 `(deployment, org_id, project_prefix)` → `(origin, workspace_key)`. 허용 cwd = 등록된 작업 폴더 |
| `runtime/mcp.rs` | 설정 파일 쓰기 도우미(`write_claude_config`·`write_codex_home`·`acp_entry`)만 남김. 토큰 발급·`SERVER_NAME`·`TOKEN_SCOPES` 삭제 |
| `runtime/recovery.rs`·`auth/lifecycle.rs` | "모두 멈춤"만 남김. 트리거 중단·임대 재확인·기기 로그아웃·조직 접근 상실 경로 삭제 |
| `shell/servers.rs` | "서버 목록"을 **탭 대상(origin) 목록**으로. 탭 그룹·세션 복원·제목·창 생성(~2.4k 줄)은 유지. `ServerEntry` 에서 `standalone` 특수 처리는 단독버전 모듈 쪽으로 |
| `shell/window_login.rs` | 커밋된 문서 origin·epoch 게이트는 유지(보안 핵심). 토큰 저장은 단독버전 토큰 하나만 |
| `shell/menu.rs`·`tray.rs`·`state.rs` | 작업(job) 메뉴·"실행 중 작업" 삭제, "실행 중 세션"으로 |
| `commands_settings.rs`·`command_names.rs`·`capabilities.rs` | 배포·브라우저·트리거 명령 삭제, 기능표에서 projects·git·jobs·templates·triggers·widget 삭제 |
| `lib.rs` | 딥 링크(`pair`·`draft`·`oauth`) 배선·임대·트리거·원격 루프 기동 삭제 |
| `storage/db.rs` | §7 스키마 v1 로 새로 시작 |

### 4.3 지운다
`triggers.rs`·`dispatch.rs`·`jobs.rs`(`ChatMessage` 먼저 이동)·`jobguard.rs`·`gitstatus.rs`·`chat_attachments.rs`·
`logins.rs`·`templates.rs`, `auth/{agent_token,deeplink}.rs`, `shell/{widget,oauth}.rs`.

선택 모듈(기본 제외, §10 Q3): `auth/{pairing,browser_approval,enrollment,lease,disconnect,confirm}.rs`(외부 브라우저 연결),
`transport/{remote,socket}.rs`·`share.rs`·`remote_attachments.rs`·`crypto/records.rs`·`storage/records.rs`(원격 중계),
`gitdiff`·`gitroutes`·`gitwrite`·`filediff`·`tasks`(git 도구).
단, **외부 브라우저가 아닌 "서버 인증" 부분은 나중에 되살린다** — §5.1 의 T3 이음매 참고.
r5: 외부 브라우저 연결(`pairing`·`browser_approval`·`confirm` 의 페어링 부분)과 원격 중계 묶음은 **선택 모듈이 아니라 삭제**다(Q9).
남는 선택 모듈은 `jobs`·`git` 둘이고, `enrollment`·`lease`·`disconnect` 는 T3 로 일반화해 코어에 둔다(§12.4).

`standalone/*.rs` 는 지우지 않고 **다시 쓴다**(§6) — `Supervisor`·`package.rs`·`release.rs`·HS256 서명은 그대로 쓸 수 있다.
VC++ 런타임(`vc_runtime*.rs`, 926줄)은 Postgres 때문에만 필요했으므로 삭제.

### 4.4 러너 경로 통합과 도구 호스트
지금은 상주 세션(claude·codex·gemini)만 `conversation.start` 로 대화하고, 나머지(ollama·anthropic·lmstudio·agy·
cursor-agent·aider)는 `kind:"quick"` → 이슈 도구 루프 안의 `RuntimeModelRunner` 로만 돈다. 도구 루프를 지우면
이 러너들이 대화 경로를 잃는다. 그래서 `RuntimeModelRunner` 를 **one-shot 세션**으로 떼어, `sessions::start` 가
러너 종류에 따라 상주/one-shot 을 고르게 한다. 페이지 입장에서는 러너 종류와 무관하게 같은 대화다.

**도구 호스트(`ToolHost`)** — "도구 목록 + 호출" 인터페이스 하나를 코어에 둔다. 세션은 러너 종류에 따라 두 길로 같은 도구를 쓴다.

```
            ┌── MCP 러너(claude·codex·gemini CLI) ── mcp_proxy(루프백) ──┐
세션 ───────┤                                                          ├─▶ ToolHost ─▶ 서버의 /api/mcp (아리베이스) · 앱 안의 도구 (아리덱)
            └── HTTP 러너(API 키·ollama) ── 코어의 도구 루프 ───────────┘
```

HTTP 러너용 **도구 루프**는 현행 `quickchat.rs` 의 것을 살린다 — 이슈 API 의존(`HttpTrackerApi`·`/agent/intents`)만 떼어 `ToolHost` 를 부르게 한다.
`quick.*` 명령·제안/이동 전용 이벤트는 지운다(보통 대화의 도구 호출·권한 상자로 대체).

**P4 에서 달라진 것**: 도구 루프는 살리지 않고 새로 썼다(`runtime/toolloop.rs`) — 옛 루프는 모델 출력에서 도구 호출을 찾아 그대로 믿어서(보안성 검토 S-13) P3 에서 지웠고,
새 루프는 세 방언(Anthropic·OpenAI 호환·Ollama)의 네이티브 tool-call 필드만 읽는다. `mcp_proxy` 는 서버로 전달하지 않고 MCP 를 직접 끝낸다 —
`initialize`·`tools/list`·`tools/call` 만 답하고, 두 길 모두 게이트(`toolhost/gate.rs`) 하나를 거쳐 `ToolHost` 에 닿는다.
단발 대화의 `set-mode` 는 HTTP 러너면 안전 모드나 `bypassPermissions`(이 컴퓨터의 확인)만 받고, 단발 CLI 면 거절한다(실행 형태가 시작 때 정해진다).
HTTP 대화의 첨부는 텍스트 파일을 합쳐 256 KiB 까지 메시지에 넣고 그 밖은 `attachment_unsupported` 다.

## 5. 신뢰 모델과 프로토콜 v2

### 5.1 신뢰 — 계정·서버 등록 없이 origin 으로

| 등급 | 대상 | 조건 | 저장 |
|---|---|---|---|
| T1 | 앱 번들 화면(설정·홈) | Tauri ACL 이 이미 보장. 바로 연결 | 없음 |
| T2 | 단독버전 | origin 이 살아 있는 자식 프로세스의 `ready.origin` 과 같을 때만(현행 `standalone/mod.rs:120` 규칙) | 없음 |
| T3 | 원격 서버(서버 제품으로 배포한 뒤) | 이슈트래커 방식 — 서버가 계정을 인증하고(`/api/auth/me`), 이 컴퓨터를 그 계정 앞으로 등록(`/api/agent/devices/*`)하고, 임대로 유지 | `enrollments` 행 |

**v1 은 T1·T2 만 구현하고 T3 는 이음매만 남긴다**(§10 Q2). T3 를 붙일 때 다시 설계하지 않도록 지금 지키는 것:
- `origins.trust_kind`(`bundled`·`standalone`·`server`) 컬럼, attach 응답은 세 등급 모두 현행 `PairedDevice` 모양
- `CommandCore` 의 `LeaseGate` 트레이트는 남긴다(v1 은 기본값 `AlwaysActive`)
- `mcp_proxy::Upstream` 은 enum 으로 둔다 — v1 `Standalone`(앱이 서명한 토큰), 나중에 `Account`(기기에 묶인 서버 토큰)
  → P4: 프록시가 전달을 그만둬 `Upstream` 은 없다. 자격 증명은 도구 호스트의 토큰 출처(`mcp_http::TokenSource`, v1 은 단독버전 감독자가 요청마다 서명하는 `McpTokens`)에 있고, T3 의 기기에 묶인 토큰은 그 자리의 다른 구현이다
- `window_login` 의 창별 토큰 저장·문서 origin 게이트는 일반형으로 유지
- 서버 `auth/` 는 미들웨어 인터페이스 + `standalone-token` 구현 하나
- T3 를 붙이는 날 이슈트래커에서 옮겨 올 것: 앱 `auth/{pairing,enrollment,lease,disconnect}.rs`(~4.8k 줄), 서버 `relayDeviceService`·`/api/agent/devices/*`

공통으로 현행 게이트를 유지한다: 서버 창 라벨, 커밋된 최상위 문서 origin, 창 epoch 바인딩, 명령 `seq` 순서.

**위험**: 연결된 페이지는 로컬 에이전트를 몰 수 있다(파일 쓰기·명령 실행). T1·T2 는 앱이 직접 띄운 화면이라 범위가 좁고,
T3 는 서버 인증 뒤에 둔다. 공통 완화: 권한 상자(도구 승인)는 그대로, 작업 폴더 밖 cwd 거부(`sandbox.rs`).
bypass 계열 모드의 허락은 확인 창이 이름을 보여 준 모드 하나와 작업 폴더에 묶이고, 더 안전한 모드로 바꾸면 끝난다(P4).

manifest 는 `GET {origin}/.well-known/<brand.slug>-agent.json` → `{ protocolVersions: [2] }` 하나만 본다
(`relay.enabled`·`deploymentOrigin` 제거).

### 5.2 프로토콜 v2 — 도메인 필드를 불투명 `context` 로

웹 `protocol.ts` ↔ Rust `protocol.rs`(`deny_unknown_fields`) ↔ fixture ↔ `check-fixtures.mjs` 를 **같은 커밋에서** 바꾼다(현행 규칙 2).

| v1 (이슈트래커) | v2 (아리베이스) |
|---|---|
| `ConversationKind = 'issue' \| 'quick'` | 삭제. 대화는 한 종류 |
| `conversation.start{orgId(필수), projectId, issueCode}` | `conversation.start{ context?: { kind, id, title?, meta? } }` |
| `workspace.register-root{projectPrefix, orgId}` | `workspace.register-root{ key }` |
| `job.*`·`trigger.*`·`quick.*`·`draft.take`·`templates.*`·git 명령의 `issueCode` | 삭제 |
| 헤더 `x-relay-session`·서브프로토콜 `relay.v1` | `x-agent-session` (서브프로토콜은 socket 을 빼면 불필요) |

`context` 는 런타임이 해석하지 않는다 — 대화 제목·세션 목록 표시·첫 프롬프트 머리말에만 쓴다. 이 아리베이스로 만든
다음 제품이 자기 도메인 객체(예: 이슈, 문서, 주문)를 붙이는 **확장점**이다. 대시보드 예제가 이걸 시연한다(§6.3).

추가: `conversation.start{ instructions? }`(그 대화에만 붙는 역할 지침, §5.4), `runners.ask` 는 유지.

`PROTOCOL_VERSION` 을 2 로 올리고 `spike/crypto` 벡터를 다시 만든다(봉투 포맷 자체는 안 바뀌면 벡터도 그대로 — 바뀌는지 확인).

### 5.3 에이전트 → 앱: 도구 (F5)

앱의 기능은 **서버의 도구 등록부** 한 곳에 적는다. 화면이 쓰는 REST 와 에이전트가 쓰는 도구가 같은 서비스 함수를 부른다.

```
server/tools/notes.js
  export default [
    { name: 'list_notes', description, inputSchema, handler: (ctx, args) => notes.list(ctx) },
    { name: 'add_note',   description, inputSchema, write: true, handler: (ctx, args) => notes.add(ctx, args) },
  ]
        │ 등록부가 모아서
        ▼
  POST /api/mcp  (MCP Streamable HTTP)  ◀── ToolHost ◀─┬─ mcp_proxy(자격 증명 주입) ◀── claude / codex / gemini 세션
                                                       └─ 코어의 도구 루프          ◀── HTTP 러너(API 키·ollama) 세션
```

- **연결 규칙**: 대화가 속한 origin 의 manifest 가 `mcp: true` 면 세션을 띄울 때 그 origin 의 `/api/mcp` 를 붙인다.
  앱 자체 화면(T1)의 대화는 서버가 없으므로 **단독버전이 떠 있으면 그쪽 도구를, 없으면 도구 없이** 대화한다.
- **승인**: 러너의 도구 승인 요청은 현행 권한 상자(`permissions.rs` → `PermissionBox`)로 뜬다. `write: true` 도구는 기본 "매번 묻기".
- **화면 반영**: 대화 이벤트 스트림에 도구 호출 이벤트가 이미 실린다(현행 도구 행 표시). `agent-ui` 가
  `onToolDone(name, handler)` 훅을 주고, 화면은 거기서 목록을 다시 읽거나 이동한다. 새 프로토콜 이벤트는 만들지 않는다
  (도구 이벤트에 결과 본문이 어디까지 실리는지는 P3 에서 확인 — 부족하면 화면이 REST 로 다시 읽는다).
- **러너 종류와 무관**: MCP 러너는 `mcp_proxy` 로, HTTP 러너(ollama·anthropic 등)는 코어의 도구 루프로 같은 도구를 쓴다(§4.4).
  작은 로컬 모델은 도구 호출을 자주 틀리므로 인자 스키마 검증 후 오류를 돌려 다시 부르게 한다.

### 5.4 앱 → 에이전트: 작업 의뢰 (F6)

| 쓰임 | 방법 | 바탕 |
|---|---|---|
| 한 번 묻고 답 받기 (요약·분류·채점) | `agent.ask({ prompt, attachments?, runnerId?, model? })` → 텍스트 | 현행 `runners.ask` — 전용 임시 폴더에서 한 번 실행, 240초 제한, 끝나면 폴더 삭제 |
| 구조화된 답 | `agent.askJson({ prompt, schema })` → 검증된 JSON | `agent-client` 에서 스키마 검증 + 실패 시 1회 재요청 (신규, 클라이언트만) |
| 역할이 정해진 대화 열기 | `conversation.start({ context, instructions })` | `instructions` 필드 신규(§5.2) — 그 대화의 첫 지침으로 들어간다 |
| 대화 기록 읽기 | `agent.transcript(conversationId)` | 현행 이벤트 로그 조회 |

- P4: `agent.ask` 의 선로 이름은 `runners.ask` 그대로이고, 도구를 끌 수 있는 러너(claude·HTTP)만 받으며 `runnerId` 가 없으면 역할 기본값을 쓴다.
  `askJson` 과 `transcript` 는 둘 다 `agent-client` 안에서 끝난다 — `transcript` 는 기존 대화 읽기 경로를 넘기며 턴으로 접고, 선로에 새 명령이 없다.
- 호출자는 **화면**이다. 서버는 사용자 컴퓨터의 앱에 먼저 말을 걸 수 없다 — 결과를 서버에 남기려면 화면이 받아서 REST 로 올린다.
- 서버가 시작하는 작업(예약·웹훅으로 에이전트 실행)은 v1 범위 밖이고, **선택 모듈 `jobs`** 로 뒤에 넣는다(§12.3).
  이슈트래커의 개인 트리거 대기열(`triggers.rs` + 서버 작업 큐)에서 트리거·이슈를 뺀 일반형이다.

### 5.5 예: "AI 를 이용한 개발 테스트" 앱을 이 아리베이스로 만들면

| 기능 | 새로 만드는 것 | 아리베이스가 주는 것 |
|---|---|---|
| 과제 내기 | `assignments` 테이블·REST·화면 | 서버 골격·저장소·탭 창 |
| AI 와 대화하며 목표물 만들기 | 도구 `get_assignment`·`save_goal`, 과제별 `instructions` | 대화 창, `context{kind:'assignment'}`, 도구 연결(§5.3), 작업 폴더·권한 상자 |
| 채점 | 채점 기준 프롬프트·점수 스키마, `POST /api/assignments/:id/score` | `agent.transcript` + `agent.askJson`(§5.4) |
| 러너 고르기 | 없음 | 러너 설정(F2) |

**알아 둘 한계 — 채점의 신뢰**: 로컬 에이전트가 낸 점수는 사용자의 컴퓨터와 화면을 거쳐 서버에 온다. 혼자 쓰는 단독버전·연습용으로는
충분하지만, 서버 제품에서 점수가 평가 근거가 된다면 채점(과 가능하면 대화 기록 보관)은 서버가 자기 모델 키로 해야 한다.
아리베이스는 이를 막지 않는다 — 서버 도메인 코드가 모델 API 를 직접 부르면 된다. 다만 아리베이스의 기본 경로(§5.4)는 로컬 실행이다.

## 6. 웹·단독버전 서버

### 6.1 `packages/agent-client` — 프로토콜 클라이언트 + 상태 스토어 (프레임워크 무관 TS)
`agent/relay/{appWindow,client,protocol,socket?,poll,transportShared,tabs,crypto/*}` + `transport/{AgentTransport,LocalRelayTransport,fakeTransport,index}`.
삭제: `draft.ts`, `TauriAgentTransport.ts`(protocol v0), `remoteClient`·`remoteAttachments`·`RemoteRelayTransport`(Q9).
`pairing.ts` 는 타입·`takeKeyGeneration` 만. 일반화: `StartSessionArgs.issueCode`(필수) → `context?`, `ProjectMapping`·
`scanIssue*`·`workspaceFor(issueCode)` 삭제. 테스트 더블(`deviceDouble`·`remoteDouble`)은 `protocol/fixtures` 를 읽는다.

**상태 스토어도 여기에 둔다.** 세션 상태·재연결·전송 실패 되돌리기 같은 로직은 지금 Pinia 스토어에 있다. 이것을 Vue·React 어느 쪽에도
묶이지 않는 순수 TS(`subscribe`/`getSnapshot`)로 옮긴다 — 화면 라이브러리를 바꿔도, 다른 제품(Vue 인 이슈트래커 웹)이 가져가도 그대로 쓴다.

| 스토어 | 출처 | 처리 |
|---|---|---|
| `targetStore` | `agentTargetStore.ts`(1171) | 대상 선택·앱 창 연결 상태. `server` 대상·기기 목록 조회 제거 |
| `sessionStore` | `agentSessionStore.ts`(1528) | 위젯·이슈 보고 제거. `issueViewStore.bringToFront` → 자체 앞 순서 카운터 |
| `askStore` | `agentAskStore.ts`(2223) | `askRelay` 경로만. 서버 모델·로컬 루프 경로, `orgStore`·`issueStore` 의존 제거 |
| `notifyStore` | `agentNotifyStore.ts`(221) | 그대로 |

스토어 테스트(`relay-*` 스토어 테스트 16개 안팎, `docs/research/web-agent-ui-inventory.md` §6)는 Pinia 준비 코드만 걷어 내고 따라온다.

### 6.2 `packages/agent-ui` — React + Astryx

Vue 컴포넌트는 **옮기지 않는다.** 동작 명세로만 읽고 Astryx 컴포넌트로 새로 짠다. 옮기는 것은 §6.1 의 스토어 로직과 테스트다.

| 컴포넌트 | Astryx 로 짜는 방법 | 동작 참고 |
|---|---|---|
| `AgentChatWindow` | `Chat` 묶음(`ChatLayout`·`ChatMessageList`·`ChatMessage`·`ChatToolCalls`·`ChatComposer`) + `Markdown`·`CodeBlock` | `AgentLiveDialog.vue`(2849) — 스트리밍, 첨부, 러너·모델 고르기, 중단. 이슈 헤더·이슈 사이드 패널·댓글·플러그인 패널은 버린다 |
| `SessionList` | `List`·`Item`·`StatusDot`·`Badge`·`Timestamp`·`MoreMenu` | `AgentSessionsView.vue`(1314) 와 `design-agent-session-list-layout.md` 의 상태 그룹(응답 필요·실행 중·대기·종료). 보드·git 단계·배포 규칙은 버린다 |
| `PermissionBox` | `Card`·`Button`·`CodeBlock` + 변경 비교는 자체 컴포넌트(`DiffLines.vue` 로직 이식) | `AgentPermissionBox.vue`(521) |
| `AccountSettings` | `FormLayout`·`Field`·`TextInput`·`Selector`·`Switch`·`Table`·`Dialog` | `LocalAgentSettings.vue`(2579) 의 러너·감지된 러너·세션 기본값·MCP 섹션. 프로젝트 매핑 → "작업 폴더" 목록, 배포 규칙·다음 단계·템플릿은 버린다. 계정 모델은 §6.5 |
| `TargetStatusChip`·`Toasts` | `Badge`·`StatusDot`·`Toast` | 같은 이름의 Vue 컴포넌트 |
| 훅 | `useSyncExternalStore` 로 §6.1 스토어를 읽는 얇은 훅(`useSessions`·`useTarget`·`useAsk`) | — |

- **떠 있는 대화 창**(끌기·크기 조절·여러 창 겹침)은 Astryx `Dialog`·`Resizable` 로 되는지 P0 에서 확인한다. 안 되면 `dialogWindows.ts`·`edgeResize.ts` 의 로직만 TS 로 가져온다.
- **문구**: ko·en 사전을 패키지에 둔다. Astryx 내장 문구의 한국어는 `InternationalizationProvider` 로 넣는다(제공 범위는 P0 에서 확인).
- **P0 확인 항목**(통과 못 하면 UI 결정을 다시 본다): Tauri 웹뷰(macOS WKWebView·Windows WebView2)에서 `AppShell`·`Chat` 렌더, `ChatComposer` 의 한글 조합 입력, 긴 스트리밍 응답의 스크롤 성능, 번들 크기.

설정은 **컴퓨터 단위**라서 **앱 설정 창(T1)에 둔다**. 웹 쪽에는 "앱 설정에서 계정·러너 관리" 링크만 둔다.

**앱 자체 화면의 대화**: 앱 번들에 "에이전트" 탭(`SessionList` + `AgentChatWindow`)을 둔다. 서버가 하나도 없어도 열리고,
웹과 같은 `agent-ui`·`agent-client` 를 쓴다(T1 로 연결). 대화의 origin 은 `app` 으로 고정.

### 6.3 `web/` — 아리베이스 웹
React + Astryx(`AppShell`·`SideNav`). 라우트 세 개: `/`(대시보드), `/sessions`, `/sessions/:id`. 로그인 화면 없음(§6.4).

**대시보드 예제(F4)** — 메모(notes)라는 작은 도메인 하나로 확장점을 전부 보여 준다:
1. **세션 타일**: 응답 필요 / 실행 중 / 오늘 끝남 개수(`sessionStore` 집계), 누르면 `/sessions?state=`
2. **러너 상태**: 등록 러너별 감지 결과(`runners.probe`) + "설정 열기"(앱 설정 창 IPC)
3. **메모 카드** — 서버 예제 API(`/api/notes`, node:sqlite)
   - 행의 "에이전트와 이야기" → `conversation.start({ context: { kind: 'note', id, title }, instructions })` (도메인 붙이기)
   - 대화 중 에이전트가 `add_note` 도구를 부르면 `onToolDone` 으로 목록이 갱신된다 (**F5**: 에이전트 → 앱)
   - "요약" 버튼 → `agent.askJson({ prompt, schema: { summary, tags[] } })` 결과를 메모에 저장 (**F6**: 앱 → 에이전트)
4. 앱 밖(일반 브라우저)에서 열면 `appWindow` 탐지가 `no` → 타일·러너 카드 대신 "앱에서 여세요" 안내

### 6.4 `server/` — 단독버전 겸 원격 배포용 서버
현행 `start.js`(651줄)에서 Postgres·knex·`ensureAdmin`·`local-s3.js`·DynamoDB 더미·VC++ 런타임 검사 제거.

남기는 것: 실행 계약(stdout JSON 이벤트 `progress/ready/error/stopped`, stdin `stop`, 종료 코드, `server.lock`,
`server.json` 의 고정 포트(20000–40000, origin 이 데이터에 남으므로), Host 헤더 검사 421, 로그 회전).

| 구성 | 내용 |
|---|---|
| 정적 | `web/dist` + SPA fallback |
| API | `GET /api/health`, `GET /.well-known/<slug>-agent.json`, `/api/notes` CRUD(예제), **`POST /api/mcp`**(도구 등록부 `server/tools/*`, §5.3) |
| 구조 | `services/`(도메인 함수) ← `routes/`(REST) · `tools/`(MCP) 가 함께 부른다. 새 기능 = 서비스 + 라우트 + 도구 세 파일 |
| 저장 | Node 내장 `node:sqlite`, `STANDALONE_DATA_DIR/app.db`. 마이그레이션은 파일 번호순 SQL 몇 개 |
| 인증 | 단독버전: 앱이 서명한 HS256 토큰(현행 그대로, 비밀은 키체인). 원격 배포: `AUTH_MODE=none\|token` 환경변수 — 아리베이스는 **확장점만** 두고 로그인 UI 는 만들지 않는다 |
| 첫 실행 | 이름·조직·이메일 폼 삭제. `ready.admin` 대신 `ready{origin}` 만 |

패키지: 고정 Node 바이너리 + `start.js` + `web/` + API. Postgres 가 빠져 **~140MB → ~40MB 예상**(Node 가 대부분).
`build-package.sh` 의 PG·`lipo`·dylib 정리·Windows import 검사 단계 삭제, 폰트 번들·외부 자산 검사·서명·고정 이름
manifest(`standalone-<platform>-<arch>.json`)·`runContract`/`appVersionRange` 호환 검사는 유지.

같은 `server/` 를 Docker 로 띄우면 원격 배포 서버가 된다(T3 의 대상).

### 6.5 계정 모델 — 에이전트 설정 (코어, 정본)

설정은 앱에 한 번 한다. 아리덱에서는 모든 아리앱이 이 설정을 함께 쓴다.

```
제공자(Provider)   claude-code · codex · gemini-cli · anthropic-api · openai 호환 · ollama · lmstudio …
계정(Account)      { id, 제공자, 이름표, 과금: 구독 | 종량 | 로컬, 인증, 모델 목록 }
역할 기본값        대화용 · 화면 생성용(빠른 모델, 아리덱) · 작업용  → 각각 (계정, 모델)
```

| 과금 | 인증 | 구현 |
|---|---|---|
| 구독 (Claude·ChatGPT·Gemini 구독) | 공식 CLI 의 로그인 | 계정마다 **분리된 설정 폴더**로 CLI 를 띄운다. 토큰을 꺼내 쓰지 않는다 |
| 종량 (API 키) | 키체인의 키 | HTTP 러너 |
| 로컬 (ollama·lmstudio) | 없음(주소) | HTTP 러너 |

- **같은 서비스 여러 계정**: 현행 러너 모델(`CliRunner.env`, 러너별 키체인 비밀 `SecretScope::App`)로 이미 표현된다 — 같은 종류의 러너를
  env 만 달리해 여러 개 둔다. 저장 형식(`runners.json`)은 그대로 두고 `account` 표시 필드(이름표·과금 종류)만 더한다.
  새로 만드는 것은 "계정 추가" 흐름(설정 폴더 생성 → CLI 로그인 창, 현행 `runners_authenticate` 확장)과 화면이다.
- CLI 마다 설정 폴더를 바꾸는 환경변수가 무엇인지는 구현 전에 확인한다(Claude Code·Codex 는 있음, Gemini CLI 는 확인 필요).
- **사용량**: 종량 계정은 턴마다 토큰·추정 비용을 계정별로 적는다. 구독 계정은 한도 도달 여부만(러너가 알려 줄 때).
- **구독 계정의 약관**: 다른 제품·아리앱이 사용자의 구독을 쓰게 되는 구조라 제공자별 약관을 확인한다. 안 되는 제공자는 종량·로컬만 연다.
- **P4 에서 달라진 것**: 과금 종류는 표시 필드로 저장하지 않고 러너에서 끌어낸다 — CLI 는 자격 증명 환경변수가 있으면 종량, 없으면 구독, HTTP 는 키가 있으면 종량, 없으면 주소와 상관없이 로컬.
  키는 키체인 항목이 아니라 `agent.sqlite3` 의 봉인된 `secrets` 행에 두고, 키체인 항목에는 데이터베이스를 여는 데 필요한 셋만 둔다.
  설정 창에서 만든 CLI 계정은 관리 계정이다 — 앱이 만든 0700 설정 폴더로 띄우고 앱 소유 파일을 실행마다 템플릿으로 다시 쓴다. 구독 로그인은 `brand.json` `accounts.managedLogin` 이 빈 채로 나간다(약관 확인 전).

## 7. 앱 저장소 스키마 v1 (새로 시작)

이슈트래커 v16 을 이어받지 않는다 — 번들 ID·키체인 서비스가 달라 같은 DB 를 볼 일이 없다.

| 테이블 | 비고 |
|---|---|
| `schema_migrations` | |
| `origins` | 현행 `deployments` 개명. `remote_enabled` 삭제 |
| `trusted_origins` | T3 승인 기록 (origin, approved_at) — `enrollments`·`window_auto_connect_off` 대체 |
| `conversations` | `project_id`·`issue_id`·`kind`·`shared`·`account_user_id` 삭제, `context_blob`(봉인) 추가 |
| `events`·`commands`·`permissions`·`attachments` | 그대로 |
| `outbox` | EventLog 부분만 |
| `workspaces` | 유일키 `(origin, key)` |

봉인(업무 필드·비밀·작업 폴더 루트를 키체인 저장용 키로 봉인, 테이블명·PK 를 AAD 로) 원칙과 "보호 저장소를 못 쓰면 거부"는 그대로.
`settings.json`·`runners.json` 파일 위치·구조도 그대로(러너 비밀은 키체인 `SecretScope::App`).

## 8. 브랜드 파라미터화 — `brand.json` 하나

지금은 제품 식별자가 Rust 상수·HTML·스크립트·CI 에 흩어져 있고, 변형 메커니즘은 tauri.conf 레이어링(고객사 변형은
identifier 만 덮음)뿐이다. 아리베이스는 정본 한 파일에서 전부 나오게 한다.

```json
{
  "productName": "My Agent App",
  "slug": "my-agent-app",
  "identifier": "com.example.my-agent-app",
  "keychainService": "my-agent-app",
  "deepLinkScheme": null,
  "tabbingId": "my-agent-app-tab",
  "updateRepo": "owner/my-agent-app-desktop",
  "standaloneRepo": "owner/my-agent-app-standalone",
  "msiUpgradeCode": "<새 UUID>",
  "standaloneLabel": { "ko": "내 컴퓨터", "en": "My Computer" }
}
```

| 소비자 | 방법 |
|---|---|
| Rust 상수(`KEYCHAIN_SERVICE`·`UPDATE_BASE`·`RELEASE_BASE`·`TABBING_IDENTIFIER`·`TRAY_ID`·창 제목·`PACKAGE_NAME`·`DB 파일명`) | `build.rs` 가 읽어 `env!` 로 주입 |
| `tauri.conf.json`(productName·identifier·updater pubkey·WiX upgradeCode·아이콘) | `scripts/gen-tauri-conf.mjs` 가 생성(레이어링은 고객사 변형용으로 유지) |
| 번들 화면·`web/`·`server/` | Vite `define` / HTML transform, server 는 `brand.json` 직접 읽기 |
| 릴리스 스크립트·CI | `brand.json` 을 `jq` 로 |

`deepLinkScheme` 기본값은 `null` — 페어링·초안·OAuth 를 다 뺐으므로 딥 링크가 필요 없다(macOS 에서 `yarn dev` 로
못 만지는 문제도 함께 사라진다). `sitk://open` 이 필요해지면 켠다.

## 9. 릴리스 도구
그대로 가져가 이름만 `brand.json` 으로: `updater.rs`, `ui_update.rs`(서명된 화면 번들 + 부팅 실패 롤백), `bump-version.sh`
(앱 버전 세 파일 일치), `build-ui-bundle.sh`, `publish-github.sh`(앱 릴리스 + 고정 `ui` 태그), `dev-sign-run.sh`(Apple Development
서명으로 키체인 확인 창 방지), `.github/workflows/desktop-windows.yml`(이슈트래커 feature 브랜치 트리거 제거).
삭제: `publish-release.sh`(S3·DynamoDB `desktopApp`), `dev-bundle.sh`(딥 링크 전용). 서명 키 하나가 앱·화면 번들·단독버전 패키지를 모두 서명한다.

## 10. 결정 필요

| # | 질문 | 권장 |
|---|---|---|
| Q1 | ~~§2 A vs B~~ | **A 로 결정(r2)** |
| Q2 | 원격 서버 인증(T3)을 v1 에 넣나, 이음매만 남기나 | v1 은 이음매만(§5.1), **v1 바로 다음 단계(I1)에 넣는다**(r4). 첫 사용자가 이슈트래커로 정해졌으므로 "언젠가"가 아니다. 서버 쪽은 아리베이스가 계약만 정하고 구현은 각 서버 제품이 한다(§12.4) |
| Q3 | 선택 모듈 — 외부 브라우저 연결(페어링), 원격 중계, git 도구 | 모두 제외. git 변경 보기(`gitdiff`·`filediff`·`DiffLines`)만 대화 창 부가기능으로 고려 |
| Q6 | ~~HTTP 러너(ollama 등)에도 도구를 줄까~~ | **결정(r3·r8): 준다.** 코어의 도구 루프 + `ToolHost`(§4.4). 아리덱이 로컬 모델로 화면 도구를 써야 해서다 |
| Q12 | ~~UI 라이브러리~~ | **결정(r7): Astryx(React 19).** P0 확인 항목(§6.2)을 통과 못 하면 다시 본다 |
| Q13 | ~~AG-UI 를 먼저 적용하나~~ | **결정(r7): 넣지 않는다.** P3 에서 대응표만 만든다 |
| Q7 | 예제 도메인 — 메모(notes) vs 처음부터 "개발 테스트" 과제·채점 | 메모. 아리베이스는 중립으로 두고 개발 테스트 앱은 그 위의 첫 제품으로 |
| Q4 | 저장소 위치, 공개 여부 (이름은 `ari-base` 로 결정, r6) | 별도 저장소. 공개면 커밋 작성자 규칙(TypoStudio)을 따름 |
| Q5 | ~~이슈트래커와의 관계 — 스냅샷 vs 역리팩터~~ | **r4 로 결정**: 아리베이스가 upstream, 이슈트래커가 그 위에 올라온다(§12). 이슈트래커의 `desktop/`·`web/src/agent` 는 끝에 지운다 |
| Q8 | ~~이슈트래커 앱을 아리베이스에서 어떻게 받나~~ | **r5 로 결정: 포크.** 아리베이스 저장소를 upstream 으로 두고 차이는 `brand.json` 과 선택 모듈 목록뿐으로 유지한다 |
| Q9 | ~~외부 브라우저 연결(페어링)·원격 접근·대화 공유를 이슈트래커에 남기나~~ | **r5 로 결정: 없앤다.** 에이전트는 앱 창에서만 쓴다. 선택 모듈로도 두지 않는다 — 코드는 이슈트래커 git 이력에 남는다 |
| Q10 | ~~이슈트래커 앱의 기존 DB(v16)~~ | **r5 로 결정: 가져오기 도구를 만들지 않는다.** 새 스키마로 새로 시작하고, 필요한 것은 한 번 수동으로 다시 맞춘다(§12.5) |
| Q11 | 과도기에 옛 앱(프로토콜 v1)과 새 앱(v2)을 어떻게 같이 받나 | **웹이 과도기에만 두 벌을 가진다.** 앱 하나가 배포 시점이 다른 여러 서버(고객사 A·고객사 B·로컬)에 붙으므로 앱과 서버를 한날에 맞출 수 없고, 아리베이스에 v1 을 넣을 수는 없다. 웹이 앱의 프로토콜 버전을 보고 옛 `web/src/agent` 와 `agent-client` 중에 고르고, 옛 것은 I6 에서 지운다 |

## 11. 작업 순서 (각 단계 끝에 검증)

크레이트는 **매 단계 컴파일·경고 0** 을 유지한다(현행 규칙 1).

| 단계 | 내용 | 검증 |
|---|---|---|
| P0 | 새 저장소, `desktop/`·`standalone/server`·`web/src/agent` 복사, `brand.json`·생성 스크립트. **Astryx 확인**: Tauri 창에 `AppShell`·`Chat` 을 띄운다(§6.2 의 P0 확인 항목) | `cargo test`·`yarn test:relay` 가 복사 직후 그대로 초록. macOS·Windows 웹뷰에서 한글 입력·스트리밍 표시 확인 |
| P1 | §4.3 삭제 + `commands.rs`·`lib.rs` 의 해당 분기 삭제 | `cargo test --no-fail-fast` 초록, 경고 0 |
| P2 | 신뢰 모델 T1~T3, pairing·enrollment·lease 제거 | 서버 없이 단독버전 창에서 claude 러너와 한 턴 대화 (수동) |
| P3 | 프로토콜 v2 + fixture + 웹 클라이언트, 우리 이벤트 ↔ AG-UI 이벤트 **대응표** | `check-fixtures.mjs`, Rust fixture 왕복 테스트, `LocalRelayTransport.test.ts` |
| P4 | one-shot 러너 통합·**`ToolHost`·도구 루프** (§4.4), `instructions`, `agent.ask`/`askJson`/`transcript` (§5.4), **계정 모델** (§6.5) | ollama·anthropic HTTP 러너 대화와 도구 호출, `askJson` 스키마 검증 단위 테스트, 같은 제공자 계정 2개로 번갈아 대화 |
| P5 | `packages/agent-client`(스토어 포함) 정리, `packages/agent-ui`(React + Astryx) 작성, `web/` 대시보드·세션 | 이관한 vitest(코어·스토어) 초록, 새 컴포넌트 테스트, `tsc` 클린 빌드 |
| P6 | 앱 번들 화면(React) — 홈·**에이전트 탭**·설정(계정·러너)·로그·단독버전 | 서버 없이 앱 자체 화면에서 대화, 설정 창에서 계정 추가→감지→테스트 |
| P7 | `server/` 재작성(서비스·라우트·**도구 등록부 `/api/mcp`**), `mcp_proxy` 를 단독버전에 연결, 패키지 빌드·설치 흐름 | `run-package.mjs` 로 실행 계약 e2e, 대화 중 `add_note` 호출 → 목록 갱신(F5), "요약" 버튼(F6), 패키지 크기 측정 |
| P8 | 릴리스 스크립트 파라미터화, 아리베이스 README·CLAUDE.md | 다른 `brand.json` 으로 빌드해 식별자 grep 이 0 건 |

예상 규모: Rust ~89k → ~40k, 웹 에이전트 코드 ~16k(코어, 테스트 포함) + UI ~8k, 서버 ~650 → ~400 줄.

## 12. 이슈트래커를 아리베이스 위에 올린다 (r4)

### 12.1 방향

이 작업의 본체는 **이슈트래커 안에 묻혀 있는 에이전트 대화 기능을 떼어 독립 제품(아리베이스)으로 세우는 것**이다. 이슈트래커는
그 뒤 "아리베이스로 만든 서버 제품" 가운데 하나가 된다. 그래서 맞추는 쪽은 이슈트래커다.

- 코어에 이슈트래커 전용 자리를 만들지 않는다. 이슈트래커에만 필요한 것은 **웹·서버 쪽으로 옮기거나**(`context`·`instructions`·MCP 도구),
  어느 제품에나 쓸 수 있는 **선택 모듈**로 일반화한다(작업 대기열·git 도구).
- 아리베이스에 없는 기능은 이슈트래커가 모양을 바꾸거나 버린다(§12.5).
- 아리덱 문서(`../deck/docs/design-ari-deck.md`) §6.2 의 "이슈트래커 아리앱"과는 다른 일이다. 그쪽은 아리덱 안에 핵심 흐름만 새로 만드는 작은 아리앱이고,
  여기는 **지금의 이슈트래커 제품(서버 + 웹 전체)** 이 아리베이스를 자기 데스크톱 앱으로 쓰는 것이다.

끝난 뒤의 이슈트래커 저장소:

```
api/                 그대로. 에이전트 쪽은 아리베이스의 서버 계약(§12.4)을 구현
web/                 Vue 그대로. web/src/agent/** 삭제 → 아리베이스의 agent-client 패키지
standalone/server/   그대로. 아리베이스의 실행 계약을 지키는 서버 패키지 (api + Postgres + web)
desktop/             삭제 → 아리베이스 app/ 을 이슈트래커의 brand.json 으로 빌드 (Q8)
```

웹은 React 로 옮기지 않는다. 서버 탭에 뜨는 화면은 그 서버의 웹이고, `agent-client` 는 프레임워크와 무관한 TS 다(r3).
이슈트래커의 대화 창(`AgentLiveDialog.vue`)은 이슈 헤더·댓글·확장기능 패널이 붙은 고유 화면이라 Vue 로 남는다.

### 12.2 기능별 대응

| 이슈트래커의 지금 기능 | 지금 구현 | 아리베이스에 맞춘 모양 | 고치는 곳 |
|---|---|---|---|
| 이슈에서 에이전트 작업 시작 | `conversation.start{orgId, projectId, issueCode}` — 앱이 이슈 코드·제목을 안다 | `context{ kind:'issue', id:'IST-1', title, meta:{orgId, projectId} }` + `instructions`. 이슈 본문·규칙은 웹이 조립해 넘긴다 | 웹 스토어 |
| 프로젝트 ↔ 작업 폴더 | 키 `(서버, orgId, projectPrefix)` | `workspace.register-root{ key }` — 키 문자열은 웹이 정한다(`<orgId>/<prefix>`) | 웹 설정 화면 |
| 에이전트가 이슈 도구를 쓴다 | 기기 승인 때 받은 토큰(범위 셋)으로 `/api/mcp`. 범위 상수가 앱과 서버 두 곳에 있다 | `ToolHost` 의 원격 MCP — 그 origin 의 `/api/mcp`, 자격 증명은 T3 가 준 것. 범위는 **서버에만** 남는다 | 서버(토큰 발급), 앱의 `TOKEN_SCOPES` 사본 삭제 |
| 빠른 대화(빠른 검색의 도구 루프) | 전용 명령 `quick.*` + 앱 안의 `HttpTrackerApi` 가 `/agent/intents` 를 부른다. 제안·승인·화면 이동이 전용 이벤트 | **보통 대화 하나**. 도구 루프는 코어의 것(r3), 도구는 `/api/mcp`, 쓰기 승인은 권한 상자, 화면 이동은 `onToolDone` | 서버(intents 가 MCP 도구로 다 나오는지), 웹 `agentAskStore` |
| 개인 트리거 — 서버가 만든 작업을 트레이가 가져와 실행 | `triggers.rs`·`dispatch.rs`·`jobs.rs`, 명령 `job.*`·`trigger.*` | 선택 모듈 **`jobs`** — 일반형 작업 대기열(§12.3) | 서버(대기열 계약), 웹 작업 화면 |
| 프롬프트 템플릿 | 앱이 서버별 파일로 저장(`templates.*`) | 앱에 두지 않는다. 서버(조직·개인 설정)에 두고 `instructions` 로 넘긴다 | 서버·웹 |
| git 변경 보기·커밋·브랜치·단계 보드·작업 실행 | `workspace.git-*`·`run-task`·`create-branch` | 선택 모듈 **`git`**(§10 Q3). 브랜치 이름에 이슈 코드를 넣는 규칙은 웹이 인자로 넘긴다 | 거의 없음 |
| 서버 로그인 뒤 앱 창 연결 | manifest + `/api/auth/me` + 기기 등록 + 15초 임대 | T3 — 아리베이스가 정한 서버 계약(§12.4) | 서버 어댑터 |
| 외부 브라우저 연결·원격 접근·대화 공유 | 페어링(`sitk://pair`)·원격 중계·기록 봉투 | **없앤다**(Q9). 에이전트는 앱 창에서만 | 서버 `relayService`·`relayAttachmentService`, 웹 `relayPairing`·`relayShare`·`remoteClient`, 연결 안내 화면 삭제 |
| 초안 넘기기(`sitk://draft`)·사이트 위젯 | 딥 링크 + `draft.take` — 본문을 앱 메모리에 10분 보관 | 일반 딥 링크 `open` 하나. 본문은 **서버가** 보관하고 주소에는 id 만 싣는다 | 서버·위젯 |
| 단독버전 | api + Postgres 패키지. VC++ 런타임 검사는 앱이 한다 | 실행 계약을 지키면 어떤 서버 패키지든 된다. VC++ 검사는 패키지의 `start.js` 로 옮긴다 | `standalone/server` |
| 앱 식별자·자동 업데이트 | Rust 상수·tauri.conf | `brand.json` 에 지금 값(번들 ID·`sitk`·키체인 서비스명·MSI 업그레이드 코드) — 설치된 앱이 업데이트로 넘어온다 | 없음 |
| 앱 DB | 스키마 v16 | 아리베이스 스키마로 새로 시작. 가져오기 없음(Q10) | 없음 — 사용자가 §12.5 의 수동 절차를 한 번 |

선택 모듈은 cargo feature 로 가르고, 켤 목록은 `brand.json` 의 `modules` 에 적는다(예: 이슈트래커 `["jobs", "git"]`).
모듈은 자기 명령·테이블·메뉴 항목을 들고 오며, 꺼져 있으면 기능표(`capabilities.get`)에도 안 나온다.

### 12.3 선택 모듈 `jobs` — 서버가 시작하는 작업

아리베이스 v1 은 "항상 화면이 시작한다"(§5.4). 이슈트래커의 개인 트리거는 그 규칙의 유일한 예외다 — 창이 닫혀 있어도
트레이가 서버의 대기열에서 작업을 가져와 실행한다. 이슈트래커만의 요구가 아니므로(예약 실행·웹훅은 어느 서버 제품에나 생긴다)
트리거·이슈라는 낱말을 뺀 일반형으로 코어 옆에 둔다.

| | 내용 |
|---|---|
| 서버 계약 | 목록·가져가기(claim)·임대 연장·결과 보고 네 개. 작업 한 건 = `{ jobId, context, instructions, prompt, workspaceKey?, runnerHint? }` |
| 앱이 하는 일 | T3 로 연결된 origin 마다 대기열을 보고, 작업을 대화로 열어 실행하고, 끝남·실패·요약을 보고한다. `context` 는 해석하지 않는다 |
| 서버가 하는 일 | 무엇이 작업이 되는지(트리거 조건·쿨다운·소유자당 동시 1건)는 전부 서버 몫 — 이슈트래커는 이미 서버에 있다(`agentJobService`) |
| 출처 | `triggers.rs`(2,034)·`dispatch.rs`(558)·`jobs.rs`(520). 줄어드는 것은 이슈 필드와 트리거 종류 분기 |

### 12.4 T3 — 서버 제품이 구현하는 계약

T3 는 아리베이스가 **계약만** 정한다. 구현은 서버 제품마다 한다 — 아리베이스의 예제 서버에는 계정이 없으므로 넣지 않는다.

| 계약 | 뜻 | 이슈트래커의 지금 것 |
|---|---|---|
| manifest `{ protocolVersions, mcp, auth:'account' }` | 이 서버는 계정 인증 뒤에 연결한다 | `/api/agent/relay/manifest` |
| 계정 확인 — 창의 로그인으로 호출, `{ accountId, displayName }` | 확인 창에 "이 서버 · 이 계정"을 보이고 `trusted_origins` 에 적는다 | `/api/auth/me` |
| 기기 등록 → `{ deviceId, toolToken }` | 이 컴퓨터를 그 계정 앞으로 등록. `toolToken` 이 `/api/mcp` 의 자격 증명 | `/api/agent/devices/*` |
| 임대(짧은 주기로 갱신) | 서버에서 회수·탈퇴·권한 상실이 일어나면 앱이 멈춘다 | 15초 주기·60초 임대 |
| 등록 해제 | "이 서버 연결 해제" | 기기 키로 서명한 `DELETE` |

앱 쪽은 이슈트래커의 `auth/{enrollment,lease,disconnect}.rs` 를 일반형으로 옮긴다(§5.1 에 남긴 이음매 — `LeaseGate`·`Upstream::Account`·
`origins.trust_kind`). 이슈트래커 서버는 `relayDeviceService` 위에 이 계약의 얇은 어댑터를 둔다. 경로 이름은 계약을 쓸 때 정한다 —
지금 이름(`relay`)을 그대로 쓸지는 그때 본다.

### 12.5 이슈트래커 쪽에서 달라지는 것

**코드**
- 웹: `web/src/agent/**`(~16k, 테스트 포함)가 패키지 의존으로 바뀐다. 스토어 10개(~6.9k) 가운데 `agentTarget`·`agentSession`·`agentNotify`·`agentAsk` 는
  `agent-client` 의 스토어를 감싸는 얇은 Pinia 래퍼가 되고, `relayPairing`·`relayShare` 는 지운다(Q9).
- 서버: `relayDeviceService`(1,270)·`agentJobService`(946)·`agentRoutes` 는 계약 어댑터로. `relayService`(915)·`relayAttachmentService`(348)는
  지운다(Q9). `/api/mcp` 는 그대로.
- 앱: `desktop/` 전체(Rust ~89k)가 사라지고 `brand.json` 과 모듈 목록만 남는다.

**사용자가 느끼는 변화** — 올리기 전에 알려야 할 것
- 빠른 대화의 "제안 → 승인" 전용 화면이 일반 권한 상자로 바뀐다.
- 프롬프트 템플릿을 고치는 곳이 앱에서 서버 설정으로 옮겨 간다(서버에 저장되므로 컴퓨터를 바꿔도 따라온다).
- 외부 브라우저(크롬 등)에서는 내 컴퓨터의 에이전트를 못 쓴다. 원격 접근·대화 공유도 없어진다(Q9). 브라우저의 "이 컴퓨터 연결" 은 "앱에서 열기" 안내로 바뀐다.
- 앱을 업데이트하면 앱 DB 가 새로 시작된다(Q10). **한 번 수동으로 다시 맞추는 것**:
  - 서버마다 로그인 뒤 확인 창 한 번
  - 프로젝트별 작업 폴더 다시 지정
  - 앱이 갖고 있던 대화 목록·도구 호출 기록은 넘어오지 않는다. Claude Code·Codex 가 자기 폴더에 남긴 대화는 작업 폴더를 다시 지정하면
    `workspace.cli-sessions` 목록에 나와 이어서 할 수 있다. HTTP 러너(ollama 등)와의 대화는 사라진다
  - 옛 DB 파일(`relay.sqlite3`)은 지우지 않고 그대로 둔다 — 새 앱은 다른 파일 이름을 쓴다. 러너·설정 파일은 같은 자리·같은 구조라 그대로 읽는 것을 목표로 한다(I5 에서 확인)

### 12.6 순서 — 아리베이스 P0~P8 뒤

| 단계 | 내용 | 검증 |
|---|---|---|
| I1 | T3 서버 계약 문서 + 앱 `auth` 일반형 + 이슈트래커 서버 어댑터 | 아리베이스로 로컬 도커 이슈트래커에 로그인 → 확인 창 → 대화 한 턴. 서버에서 기기를 회수하면 60초 안에 멈춤 |
| I2 | 이슈트래커 웹에 `agent-client`(프로토콜 v2) 경로 추가 — 옛 경로는 남긴다(Q11) | 이관한 vitest 초록. 아리베이스에서는 v2 로, 현행 앱에서는 v1 로 이슈 작업 시작·재개·권한 응답 |
| I3 | 원격 MCP 연결, 빠른 대화를 일반 대화로, 프롬프트 템플릿을 서버로 | 대화 중 이슈 조회·댓글 작성, 쓰기 도구에서 권한 상자, HTTP 러너(ollama)로도 같은 도구 |
| I4 | 선택 모듈 `jobs`·`git` | 창을 닫은 채 개인 트리거가 실행되고 결과가 서버에 보고됨. git 변경 보기·커밋 |
| I5 | 이슈트래커 `brand.json` 으로 빌드, 단독버전 패키지 실행 계약 확인, 수동 전환 안내문 | 설치된 현행 앱이 자동 업데이트로 넘어오고, 러너·설정이 남아 있고, 작업 폴더를 다시 지정하면 CLI 대화가 목록에 나옴(macOS·Windows) |
| I6 | 이슈트래커 저장소에서 `desktop/`·`web/src/agent`·옛 프로토콜 경로 삭제, 문서 갱신 | 클린 빌드, 식별자·옛 경로 grep 0 건 |

I1~I4 동안 이슈트래커의 현행 앱은 그대로 배포된다. 앱이 갈아타는 시점은 I5 한 번이다. 서버마다 배포 시점이 다르므로
I2 부터 I6 까지 웹은 두 프로토콜을 다 말한다(Q11) — I5 는 **모든 서버가 I2~I4 를 배포한 뒤**에 낸다.
