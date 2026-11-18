# 아리베이스 사용 설명서

> 대상: 설계서를 읽지 않은 개발자 — 이 저장소를 포크해 제품을 만들 사람, 또는 아리베이스 자체를 고칠 사람.
> 설계서 `docs/design-ari-base.md` 는 "왜 이렇게 만드나"를, 이 문서는 "무엇이 있고, 어떻게 쓰고, 내 것을 어디에 넣나"를 다룬다.
> 둘이 어긋나면 설계서가 정본이다. 이 문서는 설계 이유와 결정 이력을 되풀이하지 않고 절(§)을 가리킨다.
>
> **갱신 규칙**: 단계(P0~P8)가 끝날 때마다 바뀌는 내용은 **§3 지금 상태** 한 곳에만 있다. 단계가 끝나면 §3 만 고치고,
> 나머지 절은 구조가 바뀔 때만 고친다. 다른 절에서 "언제 생기나"는 단계 이름(P3, I1 …)으로만 적는다.

> ### ⚠ 앱을 띄울 때 지킬 것 두 가지
> 식별자는 `brand.json` 의 아리베이스 값으로 바뀌어(§3.3) 이슈트래커 설치본과 데이터 폴더·키체인·업데이트 채널·업데이터 키를 함께 쓰지 않는다.
> 띄워도 되지만, 연결된 페이지가 도구 요청을 스스로 승인하는 문제(보안성 검토 `docs/security-review-ari-base.md` S-01)와
> git 옵션 주입(S-03)이 아직 열려 있어 다음 둘을 지킨다.
> 1. **앱 자체 화면과 자기 단독버전만 연결한다** — 다른 원격 서버를 서버 목록에 넣지 않는다.
> 2. **작업 폴더로는 믿는 저장소만 등록한다.**
>
> 릴리스는 하지 않는다 — `app/scripts/publish-github.sh` 와 `app/README-release.md` 의 절차는 아직 아리베이스 릴리스용이 아니다(§5.4).

---

## 1. 아리베이스가 무엇인가

아리베이스는 **로컬 AI 에이전트와의 대화가 들어 있는 데스크톱 앱 템플릿**이다. Tauri v2(Rust) 앱 + React/Astryx 화면 +
번들 Node 서버로 이루어진다. 다른 제품은 이 저장소를 **포크**해 화면과 기능을 바꿔 쓴다. 첫 두 사용자는
**아리덱**(Ari Deck, 아리베이스 위에 올리는 플랫폼 앱 — `../deck/docs/design-ari-deck.md`)과 **이슈트래커 데스크톱 앱**(설계서 §12)이다.

이 절은 **완성된 모습(설계 목표)** 을 적는다. 지금 무엇이 실제로 되는지는 §3 에 있다.

### 1.1 대화가 되는 세 곳

화면은 어디에 있든 같은 **봉투 프로토콜**(앱과 화면이 주고받는 암호화된 명령·이벤트 메시지 형식. `/v1/*` 경로, 정의는 `protocol/`)로
앱 안의 에이전트 런타임과 말한다. 화면이 어디서 왔는지에 따라 앱이 믿는 정도(신뢰 등급)가 다르다.

| 등급 | 화면 | 조건 | 언제 |
|---|---|---|---|
| **T1** | 앱 자체 화면(앱 번들에 들어 있는 홈·설정·에이전트 탭) | 서버가 없어도 된다 | P2(신뢰 판정)·P6(화면) |
| **T2** | **단독버전** 화면 — 앱이 자식 프로세스로 띄우는 내장 Node 서버(`server/`)가 `127.0.0.1` 에서 내려주는 웹 | 그 화면의 origin 이 앱이 띄운 서버의 origin 과 같을 때만 | P2·P7 |
| **T3** | 원격 서버 화면 — `server/` 를 서버 제품으로 배포했을 때 | 서버가 계정을 인증하고 이 컴퓨터를 그 계정 앞으로 등록한 뒤 | I1(아리베이스 v1 에는 이음매만) |

**origin** 은 `scheme://host:port` 꼴의 웹 출처다. 앱은 대화·작업 폴더·신뢰를 origin 단위로 나눠 저장한다. 앱 자체 화면의 origin 은 `app` 으로 고정이다.
상세: 설계서 §2, §5.1.

### 1.2 아리베이스가 주는 것과 제품이 가져올 것

| 아리베이스가 준다 | 제품이 만든다 |
|---|---|
| 에이전트 대화(F1) — **러너**(대화를 실제로 실행하는 에이전트 프로그램 또는 API: Claude Code·Codex·Gemini CLI·ACP, 그리고 API 키·ollama·lmstudio 같은 HTTP 러너) 연결, 스트리밍, 첨부, 권한 상자(도구 승인), 중단·재개 | 자기 도메인 — 테이블, 서비스 함수, REST, 화면 |
| 에이전트 설정(F2) — **계정 모델**(구독·종량·로컬, 같은 서비스 여러 계정), 러너 감지·테스트·모델 목록, 세션 기본값 | 에이전트가 쓸 **도구** 몇 개(서버의 도구 등록부에) |
| 탭 창(F3) — 탭·세션 복원·확대/축소·창 위치·트레이 | 대화에 붙일 `context`(자기 도메인 객체)와 역할 지침 `instructions` |
| 에이전트 → 앱(F5) — 대화 중 에이전트가 앱 기능을 도구로 호출 | 앱 → 에이전트 작업(F6)에 쓸 프롬프트와 결과 스키마 |
| 앱 → 에이전트(F6) — 화면이 에이전트에게 일회성 작업을 맡김(`agent.ask`·`askJson`) | 제품 식별자 — `brand.json` |
| 단독버전 서버 골격, 저장소(Node 내장 `node:sqlite`), 자동 업데이트·서명·릴리스 도구 | 로그인 UI(원격 배포 때. 아리베이스는 확장점만 둔다) |
| 예제 대시보드(F4) — 메모(notes) 도메인 하나로 위 확장점을 전부 시연 | |

예 — "AI 를 이용한 개발 테스트" 앱(과제를 내고, 응시자가 AI 와 대화하며 목표물을 만들고, 결과를 채점):

| 기능 | 제품이 만드는 것 | 아리베이스가 주는 것 |
|---|---|---|
| 과제 내기 | `assignments` 테이블·REST·화면 | 서버 골격·저장소·탭 창 |
| AI 와 대화하며 목표물 만들기 | 도구 `get_assignment`·`save_goal`, 과제별 `instructions` | 대화 창, `context{kind:'assignment'}`, 도구 연결, 작업 폴더·권한 상자 |
| 채점 | 채점 기준 프롬프트·점수 스키마, `POST /api/assignments/:id/score` | `agent.transcript` + `agent.askJson` |
| 러너 고르기 | 없음 | 에이전트 설정(F2) |

한계: 로컬 에이전트가 낸 점수는 사용자 컴퓨터를 거쳐 서버에 온다. 점수가 평가 근거라면 채점은 서버가 자기 모델 키로 해야 한다(설계서 §5.5).

**비목표**: 코어에 특정 제품의 낱말(이슈·프로젝트·조직·트리거)이나 전용 자리를 들이지 않는다. 제품 고유의 것은 `context`·`instructions`·서버 도구로
밖에서 붙인다. 방향은 한쪽이다 — 아리베이스가 upstream 이다(설계서 §1, §12.1).

---

## 2. 용어

| 용어 | 뜻 |
|---|---|
| 아리베이스 | 이 저장소·이 앱 |
| 아리덱 | 아리베이스 위에 올리는 플랫폼 앱(`../deck`) |
| 아리앱 | 아리덱 위에서 도는 앱 |
| AriUI | 아리앱의 화면 문서 형식 |
| 코어 | 포크한 제품이 손대지 않고 upstream 에서 받는 부분 — `app/src-tauri`(Rust) + `packages/agent-client` + `packages/agent-ui`. 따로 발행하지 않는다 |
| 봉투 프로토콜 | 화면 ↔ 앱 런타임 메시지 형식. 바깥(평문 메타데이터) + 안쪽(암호화된 명령·이벤트). 정의와 예시는 `protocol/` |
| fixture | `protocol/fixtures/*.json` — 메시지 하나의 예시. Rust·TS 구현이 같은 파일을 읽어 서로 맞는지 확인한다 |
| 단독버전 | 앱이 자식 프로세스로 띄우는 내장 서버(`server/`)와 그 화면. "서버 없이 혼자 쓰는" 형태 |
| 실행 계약 | 앱과 단독버전 서버 사이의 약속 — stdout JSON 이벤트(`progress/ready/error/stopped`), stdin `stop`, 종료 코드, 잠금 파일 등. `server/README.md` "실행 계약" |
| 러너 | 대화를 실제로 실행하는 에이전트 프로그램·API. **MCP 러너**(claude·codex·gemini CLI — 도구를 MCP 로 받는다)와 **HTTP 러너**(API 키·ollama 등 — 코어의 도구 루프가 도구를 부른다) |
| origin | 웹 출처 `scheme://host:port`. 신뢰·저장의 단위 |
| T1·T2·T3 | 화면의 신뢰 등급 — §1.1 |
| `ToolHost` | "도구 목록 + 호출" 인터페이스. MCP 러너와 HTTP 러너가 같은 도구를 쓰게 한다(설계서 §4.4) |
| `mcp_proxy` | 앱 안의 루프백 MCP 프록시. 세션마다 `http://127.0.0.1:<port>/mcp/<cap>` 를 주고, 자격 증명을 요청 시점에 붙여 origin 의 `/api/mcp` 로 넘긴다 |
| `context` | 대화에 붙이는 불투명한 도메인 정보 `{ kind, id, title?, meta? }`. 런타임은 해석하지 않는다 |
| 선택 모듈 | cargo feature 로 켜고 끄는 부가 기능(`jobs`·`git`) |
| P0~P8 | 아리베이스 작업 단계(설계서 §11). I1~I6 은 그 뒤 이슈트래커를 아리베이스 위로 옮기는 단계(설계서 §12.6) |

---

## 3. 지금 상태 — ★ 단계마다 이 절만 고친다

> **기준일 2026-11-19. 단계: P4 끝남, P3 검증의 발견 조치와 P8 의 이름 정리 끝남. 다음은 P5·P7 의 남은 것(§3.5). 실제 창에서 하는 확인(§3.4)은 사람을 기다린다.**
> 출발점 코드를 이슈트래커 저장소에서 복사해 왔고, 제품 식별자가 `brand.json` 에서 나온다.
> P1 에서 이슈트래커 고유 기능(작업·트리거, 원격 중계·공유, git·작업 도구, 트래커 도우미, 사이트 위젯·OAuth 창)을 지웠다.
> P2 에서 신뢰 모델을 T1(번들 화면)·T2(자기 단독버전)로 바꾸고 페어링·기기 등록·임대·연결 해제를 지웠으며, 권한 상자(보안성 검토 S-01)를 CLI 러너 대화에 넣었다.
> P3 에서 프로토콜을 v2 로 올리고(명령 33·이벤트 13, `context`·`instructions`, `workspace.register-root{key}`, 헤더 `x-agent-session`), 저장소를 새 파일 `agent.sqlite3` 으로 다시 시작했고, 작업 폴더를 `(origin, key)` 로 나눴다.
> P4 에서 도구 호스트와 게이트(MCP 프록시와 HTTP 도구 루프가 함께 쓰는 강제 지점 하나), HTTP 러너의 도구 루프(Anthropic·OpenAI 호환·Ollama 방언), 단발 러너의 대화, 경로마다의 `instructions` 적용, `agent.ask`(`runners.ask`, agent-client 의 `askJson`·`transcript`), 계정 모델(계정·봉인된 비밀·사용량 장부·설정 창의 계정 명령)을 넣었다. 알아 둘 동작 변화는 §3.1 표 아래에 있다.
> P6 화면 전환: 앱은 React + Astryx 여섯 페이지를 쓴다. 설정 창의 계정·러너·역할·작업 폴더 설정은 P4 와 함께 실제 명령에 이어졌고, 저장소 초기화만 아직 쓸 수 없다고 표시하고 IPC 를 보내지 않는다. 실제 앱의 첫 실행은 사람이 확인한다(§3.4).
> P4 뒤에 P3 독립 검증이 찾은 것(보안성 검토 S-41~S-47)을 닫았다 — S-47 은 참고 항목이라 결정을 기다린다. P8 의 마지막인 이름 정리도 끝나 `yarn check:brand` 가 이유를 적은 허용 목록 밖의 템플릿·앞 제품 이름을 찾지 못한다(§3.3).
> P7 의 서버 쪽이 먼저 들어왔다 — `server/` 를 다시 썼고(Postgres 없음, 메모 예제, `/api/mcp`), 앱의 단독버전 쪽을 거기에 맞췄고, 패키지를 이 저장소에서 빌드한다. 도구 연결은 P4 가 했고 사람 확인은 남았다(§3.4). 테스트는 초록이다.

### 3.1 지금 되는 것 / 안 되는 것

| 항목 | 지금 | 언제 |
|---|---|---|
| 프로토콜 fixture 검사 `yarn check-fixtures` | **된다** — `OK 46 fixtures, 46 message types, 10 variants`(프로토콜 **v2**, 명령 33·이벤트 13). P4 는 v2 에 선택 필드·거절 코드·기능표 행(`tools`·`accounts`, `instructions` 는 `direct`)을 더했고 버전은 그대로다. 답 본문 픽스처 셋(`runners.list`·`settings.get`·`runners.ask`)과 스키마 사례 `protocol/schema-cases.json` 이 생겼다. 계약은 `protocol/README.md`, AG-UI 대응표는 `docs/protocol-ag-ui-mapping.md` | P4 |
| 봉투 벡터 | **된다** — `app/spike/crypto/vectors.json`(v1, 바이트 그대로)과 v2 봉투 사례 8개 `vectors-v2.json`. `node app/spike/crypto/gen-v2-envelope-cases.mjs --check` 가 v1 을 재현한 뒤 v2 파일을 대조한다. Rust·TS 테스트가 두 파일을 다 재현한다 | P3 |
| agent-client 테스트 `yarn test:relay` | **된다** — 20 파일, 426 통과·건너뜀 0. P3 가 남긴 건너뜀 7개 중 6개는 P5 에서 되살렸고(거절 코드 4개의 전송 쪽, 대상 스토어 2개), 하나는 브라우저 페어링과 함께 지웠다. 대상은 `src/{relay,transport,stores,ask}/**/*.test.ts`. 컴퓨터가 바쁘면 시간에 기대는 테스트가 가끔 하나 실패한다 — 다시 돌리면 지나간다 | P4 |
| agent-client 타입 검사 `yarn workspace @ari/agent-client type-check` | **된다** — `tsc` 오류 0. 패키지 진입점은 `@ari/agent-client`(`src/index.ts`)와 시험용 `@ari/agent-client/testing`(`DeviceDouble`·`FakeAgentTransport`·`FakeTarget`) | P5 |
| Rust 테스트 `cargo test --no-fail-fast` (`app/src-tauri`) | **된다** — 1,254 통과·0 실패·0 무시(26 대상), 컴파일 경고 0. 연달아 세 번 돌려 모두 초록이었다(P3 검증 조치 뒤 1,241 — 부하에서 가끔 실패하던 `instructions` 시험은 가짜 러너가 인자 목록을 한 번에 쓰게 해 고쳤다). `cargo check --all-targets` 도 경고 0(경고는 `CARGO_TERM_COLOR=never` 로 센다). `toolhost` 의 실제 서버 시험은 `server/` 에 `npm ci --ignore-scripts` 가 되어 있어야 돈다. 앱을 띄우지 않고 macOS 에서 돌렸다 | P3 검증 조치 |
| Windows 빌드 | 확인하지 못했다 — P1·P2·P7 을 한 컴퓨터에 Windows 대상이 없었다. P1·P2 는 `#[cfg(windows)]` 블록을 건드리지 않았다. P7 통합은 Windows 전용 코드를 지웠다 — `standalone/vc_runtime_win.rs`(파일째), `standalone/vc_runtime.rs` 의 Windows 블록, `standalone/commands.rs` 의 `#[cfg(windows)]`/`#[cfg(not(windows))]` `runtime_step` 둘, `Cargo.toml` 의 `windows` 크레이트 기능 목록(지금은 기능 없이 `windows = "0.62"`, `shell/content_filter.rs` 가 `windows::core::PWSTR` 만 쓴다). `standalone/server.rs` 의 `creation_flags` 블록은 그대로다 | 다음 Windows 빌드 때 — 기능 목록부터 본다 |
| 스크립트 테스트 | **된다** — 버전 스크립트 17, 릴리스 대상·화면 페이지 집합 검사 78, 프로덕션 React 부팅 사례 6. 앱 화면 `yarn --cwd app test` 66 통과 | P4 |
| Astryx 확인 페이지 | 별도 P0 시험대를 삭제하고 실제 React 화면과 `yarn --cwd app gallery` 로 대체했습니다. 갤러리는 프로덕션 빌드에 들어가지 않습니다 | P6 |
| `brand.json` | **읽는다** — Rust 상수(`build.rs` → `BRAND_*` → `env!`), `tauri.conf.json`(`yarn gen:tauri-conf` 로 생성), 릴리스 스크립트(`jq` 로 `updateRepo`), `server/start.js`(manifest 경로의 `slug`), `server/scripts/build-package.sh`(패키지·archive 이름). 화면도 Vite define 과 HTML 변환으로 읽습니다. 포크 검사도 여기서 한다(§6.1). `accounts.managedLogin`(구독 로그인을 여는 CLI 종류)은 빈 목록으로 나간다. 딥 링크 처리도 `deepLinkScheme` 을 따른다 | 화면 P6, 전체 확인 P8 — `yarn check:brand` 통과(§3.3) |
| 앱 실행 | **된다** — 맨 위 두 조건을 지킨다 | |
| 앱 번들 화면 | `app/src/` 의 React 19 + Astryx 입니다. `home`·`agent`·`settings`·`logs`·`standalone`·`confirm` 여섯 HTML 을 빌드하며 이름은 `brand.json` 에서 읽습니다. UI API 는 4 입니다. 확인 창은 확인 명령 둘과 boot 만 받습니다. 설정 창은 설정 기능 열한 개를 v2 명령(`runners.*`·`settings.*`·`workspace.*`)에, 계정 기능을 Tauri 명령 여덟 개(`accounts_*`)에 잇는다. 저장소 초기화만 아직 없다 | P6·P4 |
| 단독버전 서버 `server/` | **된다** — Node 하나, `node:sqlite`, 실행 의존성 없음. `server/` 에서 `npm test` 37 통과. 앱과의 실행 계약: 첫 실행 폼·계정이 없고(`ready` 는 origin 과 실행 정보만), 설치된 패키지는 앱과 함께 뜬다. 토큰은 앱이 서버를 띄울 때마다 새로 만든 비밀로 서명하고 15분 가며 `aud` 가 창 `web`·도구 호스트 `mcp` 로 나뉜다. 창은 401 을 받으면 `standalone_renew_login` 으로 새 토큰을 받는다. 정적 파일 CSP 는 `style-src 'self' 'unsafe-inline'` 을 더했다(Astryx 의 `<style>`, 스크립트는 `'self'` 만). 패키지: `server/scripts/build-package.sh`(macOS, 서명은 키가 있을 때만), `node server/scripts/run-package.mjs --pkg …` 로 실행 계약 확인 — darwin-arm64 는 압축 26.9 MB, 풀면 140.8 MB(대부분 Node), `web/dist` 를 넣으면 27.2 MB | 공개 릴리스는 P8 |
| 상태 스토어 `packages/agent-client/src/stores` | **있다** — 프레임워크 무관 TS(`subscribe`/`getSnapshot`). 대상(앱 창 연결·다시 붙기·기능표·진단 수치), 세션(목록·실시간 갱신·기록 복원과 이전 기록 넘기기·보낸 말풍선 되돌리기·권한 상자 sent/pending·앱에 없는 대화 표시), 묻기(`runners.ask` 위의 `ask`·`askJson` — 스키마 검사와 1회 재요청, `transcript` — 기존 읽기 경로를 넘기며 턴으로 접는다), 알림. 기본 러너는 클라이언트가 고르지 않고 앱이 역할 기본값으로 정한다 | P5·P4 |
| 대화 UI 패키지 `packages/agent-ui` | **있다** — 컴포넌트에 더해 스토어를 읽는 훅(`useSessions`·`useConversation`·`useTarget`·`useAsk`·`useToasts`)과 뷰 모델 변환, 화면이 쓰는 에이전트 쪽 인터페이스 `AgentSide` 와 그 구현 `createStoreAgent`(스토어 위)·`@ari/agent-ui/fake`(메모리). `yarn workspace @ari/agent-ui test` 174 통과, `tsc` 0 | |
| 웹 `web/` | **된다** — 앱 창에서는 대시보드 타일·러너 상태·세션 목록·대화 화면·메모에서 대화 시작(`context`·`instructions`)·도구 호출 뒤 메모 목록 갱신·요약(`askJson`)이 실제 스토어로 돈다. 일반 브라우저에서는 "앱에서 여십시오" 안내. `yarn test:web` 34 통과(실제 어댑터를 창 IPC 와 `DeviceDouble` 로 끝까지 도는 테스트 5개 포함), `tsc` 0. 설정 창 열기는 서버 화면이 부를 명령이 아직 없어 거절된다 | 사람 확인은 P7 |
| 신뢰 모델 T1·T2 | **있다** — 판정은 `shell/agent_window.rs` `decide` 하나. T1: 번들 화면(창 `main`·`server-*`·`settings`)은 가상 origin `app://bundled` 로 붙는다. T2: 서버 창의 origin 이 실행 중인 단독버전 자식의 origin 과 정확히 같을 때만. 그 밖(원격 서버 포함)은 `not_trusted` — 원격 서버는 서버 목록에 넣고 탭으로 열 수는 있지만 에이전트는 쓸 수 없다. 서버 계정·기기 등록·임대·매니페스트 확인은 없다. 자동 테스트 `tests/trust_attach.rs` 가 T1·T2 각각 창 중계로 세션을 열고 `conversation.start` 까지 보낸다 | T3(원격 서버)는 이음매만 — I1 |
| 권한 상자(보안성 검토 S-01) | **있다** — 페이지 혼자 승인하는 것은 질문(`AskUserQuestion`)과 `TodoWrite` 뿐이다. 다른 도구 승인과 편집 단계 모드는 대화마다 한 번 이 컴퓨터의 확인 창에서 허락받아야 하고(앱 자체 화면 T1 은 처음부터 허락된 것으로 본다), `bypassPermissions`·`dontAsk`·`auto` 같은 모드는 어느 화면이든 확인 창이 묻는다. 허락은 앱을 끝낼 때까지 그 대화에만 있다. 실행 중인 claude 대화를 bypass 계열로 바꾸면 다음 메시지에서 프로세스를 다시 띄운다. 거절한 뒤 60초는 같은 화면이 다시 묻지 못한다. P4 부터 bypass 계열 허락은 확인 창이 이름을 보여 준 모드 하나에 묶이고(다른 bypass 모드는 다시 묻고, 더 안전한 모드로 바꾸면 끝난다), 앱 도구의 쓰기 승인(게이트)과 묻지 못하는 단발 CLI 에도 같은 규칙이 걸린다. 중단·중지·삭제는 기다리던 도구 승인을 취소한다 | P2·P4 |
| `context`·`instructions` | **받는다** — `conversation.start` 의 `context`(`{ kind, id, title?, meta? }`, meta 8 KiB 까지)와 `instructions`(32 KiB 까지)를 디코드에서 검사해 `conversations.context_blob` 에 봉인하고 스냅샷·목록에 `context` 를 돌려준다. `instructions` 는 작업 폴더의 `extraPrompt` 뒤에 붙어 경로마다 적용된다 — claude 는 `--append-system-prompt-file`(0600 파일, 실행마다), codex 는 `developerInstructions`, gemini(ACP)와 stdin·파일로 프롬프트를 받는 단발 CLI 는 첫 프롬프트 앞의 고정 틀, HTTP 러너는 시스템 글. 프롬프트를 argv 로만 받는 단발 CLI(`antigravity`·`cursor-agent`·`q`·`plandex`·`gptme`·사용자 템플릿)는 argv 에 싣지 않으려고 `instructions_unsupported` 로 거절한다(확인 창보다 먼저). 저장된 지시를 읽지 못하면 재개·재실행은 거절되고 단발 CLI·HTTP 턴은 실패하며, 어느 쪽도 아무것도 띄우거나 묻지 않는다(지시 없이 계속하지 않는다). 기능표의 `instructions` 행은 `direct` | P4 |
| 도구 호스트·게이트 | **있다** — `ToolHost` 하나(목록·호출), 첫 구현은 `{origin}/api/mcp` 에 고정된 MCP 클라이언트(요청마다 새 `aud: mcp` 토큰, 리다이렉트를 따라가지 않음). 대화의 호스트는 앱이 정한다 — 앱 자체 화면과 단독버전 자신의 화면은 실행 중인 단독버전의 도구, 그 밖은 없음. 두 길(MCP 러너의 `mcp_proxy`, HTTP 러너의 도구 루프)이 게이트 하나를 거친다: 이름을 목록과 대조하고, 인자를 스키마로 검사하고, 한도(인자 64 KiB, 턴당 24번, 결과 64 KiB, 도구 하나 60초)를 걸고, `readOnlyHint: true` 가 아닌 도구는 권한 상자로 승인을 받는다. `mcp_proxy` 는 더 전달하지 않고 `initialize`·`tools/list`·`tools/call` 만 게이트에서 답한다. claude 가 이 실행의 자기 도구에 대해 묻는 질문은 런타임이 답한다(codex·gemini 는 두 번 묻는다) | P4 |
| HTTP 러너의 도구 루프 | **있다** — 새로 썼다(`runtime/toolloop.rs`). Anthropic·OpenAI 호환·Ollama 세 방언을 스트리밍하고, 호출은 네이티브 tool-call 필드에서만 읽는다. 도구: Anthropic 은 늘, Ollama·LM Studio 는 모델마다 서버에 물어서, 다른 OpenAI 호환 서버는 계정의 도구 스위치를 켰을 때만. 한 단계 8번·12단계. 대화의 모델 이력은 봉인된 `model_messages` 표에 둔다 | P4 |
| 단발 러너의 대화 | **있다** — 상주 세션 프로토콜이 없는 러너(HTTP 러너와 claude·codex·gemini 밖의 CLI)도 같은 `conversation.*` 로 대화한다. 묻지 못하고 행동하는 단발 CLI(지금은 단발 CLI 프리셋 전부와 `custom`)는 시작과 프롬프트마다 이 컴퓨터의 확인 창이 허락해야 돌고, 허락이 없으면 실행 지점에서 다시 거절한다. 중지·삭제·시간 초과·버려진 턴은 CLI 의 프로세스 그룹을 끝내고 턴 폴더를 지운다. 앱이 뜰 때 origin 마다 `scratch/` 를 비운다 | P4 |
| `agent.ask`·`askJson`·`transcript` | **있다** — 선로는 `runners.ask` 그대로. 도구를 끌 수 있는 러너(claude 와 HTTP 러너)만 받고, claude 는 도구·MCP 서버 없이 앱이 정한 argv 로, 프롬프트는 stdin 으로, 앱이 지은 0700 폴더에서 돈다. `runnerId` 가 없으면 역할 기본값(`work` → `chat` → `defaultRunnerId`). 한도: 질문 48 KiB(루프백 전송에서는 64 KiB 본문 한도 때문에 실제로 ASCII 약 47 KiB), 답 1 MiB(넘으면 자르고 `truncated`), origin 마다 동시 2개·분당 30개(`ask_busy`), 묻기마다 사용량 장부 한 줄. HTTP 묻기는 도구를 싣지 않고 첨부를 받지 않는다. `askJson`·`transcript` 는 agent-client 안에서만 돈다 | P4 |
| 계정 모델 | **있다** — 계정은 러너 기록(`runners.json` 형식 2)이고 과금 종류(구독·종량·로컬)는 끌어낸다. 설정 창의 Tauri 명령 여덟 개: `accounts_{add, sign_in, cancel_sign_in, status, remove, set_tools, set_prices, usage}`. 설정 창에서 만든 CLI 계정은 관리 계정이다 — 앱 데이터 아래 0700 설정 폴더로 띄우고 앱 소유 파일을 실행마다 템플릿으로 다시 쓰며, 페이지가 바꾸거나 지울 수 없다(`account_native_only`). 같은 서비스의 계정 여럿은 러너 여럿이다. 비밀 값은 `agent.sqlite3` 의 봉인된 `secrets` 행에 두고, 키체인 항목에는 데이터베이스를 여는 데 필요한 셋만 둔다. 사용량은 턴·묻기마다 `usage` 표에 쌓이고(날짜는 UTC), 비용은 러너가 알려 주거나 사용자가 가격을 넣었을 때만 보인다. 설정 폴더 변수(`CLAUDE_CONFIG_DIR`·`CODEX_HOME`·`HOME`·`XDG_*` 등)는 어느 러너 env 에서도 거부한다. Gemini 로그인은 없다(CLI 에 로그인 명령이 없다) | 구독 로그인은 약관 확인 뒤 |
| 대화의 실행 경로 | `conversation.start` 때 러너로 한 번 정한다(`sessions::start_conversation`) — 상주 세션 프로토콜이 있는 러너는 상주(`resident`), 없으면 프롬프트마다 모델을 한 번 부르는 단발(`oneshot`). `conversations.run_path` 에 남고, 저장된 경로와 러너가 어긋나면 `runner_changed`. 단발 HTTP 턴은 도구 루프를 돌고 단발 CLI 턴은 앱의 도구가 없다. 빠른대화(트래커 도구 루프·제안·이동)는 지웠다 | P4 |
| 저장소 | 새 파일 `agent.sqlite3`(스키마 v2 — P4 가 v1 위에 `model_messages`·`usage`·`secrets` 표를 더하는 이주 하나), origin 별 폴더는 `origins/`. 모든 표가 `origin` 으로 시작하고 봉인 열의 AAD 에 표·열·기본 키가 들어간다. 데이터베이스는 있는데 키체인에 키가 없으면 새 키를 만들지 않고 저장소를 열지 않는다(로그에 이유, 복구는 파일을 지우는 것). P3 전 빌드를 돌린 개발 컴퓨터의 `relay.sqlite3*`·`deployments/` 는 읽지 않는다 — 지워도 된다 | 재설정 버튼은 아직 없다 |
| 작업 폴더 | `workspace.register-root{key}` 하나로 등록한다 — 제목을 앱이 쓰는 폴더 선택 창이 뜨고(한 번에 하나), 고른 폴더는 그 origin 의 `key` 아래에만 등록된다. 다른 origin 은 그 폴더를 쓸 수 없다. 기본 폴더는 앱 자체 화면·단독버전만 쓴다. 폴더는 대화를 시작·재개·재실행할 때마다 다시 판정하고, 등록 뒤 심볼릭 링크로 바뀐 폴더는 거절한다 — 설정한 기본 폴더와 임시 작업 폴더도 같다. 홈·그 조상·홈을 다른 이름으로 품은 폴더(`/System/Volumes/Data`)·표준 폴더(파일 신원으로)·홈의 점 폴더·`~/Library`·앱 데이터 폴더·시스템 폴더(`/private/etc` 같은 정규 경로 포함)는 고를 수 없다. CLI 기록 목록(`workspace.cli-sessions`)은 기록 줄의 `cwd` 가 그 작업 폴더인 것만 낸다. `projects.json` 과 `workspace.pick-folder` 는 없다 | |
| 평문 사본 | CLI 원문 흐름(`stream.jsonl`)은 디스크에 쓰지 않는다 — 대화 기록은 봉인된 `events` 표다. 단발 턴의 출력은 턴마다 만든 폴더에 두고 끝나면(버려지거나 시간이 지나도) 지운다. 첨부 원본은 평문이고(러너가 경로로 연다) 대화를 지우면 함께 지운다. 첨부 파일 이름은 ID 의 SHA-256, 한도는 대화마다(10개·100 MiB)와 origin 마다(200개·500 MiB, 동시에 와도 넘지 않는다). 대화를 지우면 그 대화의 명령 기록(결과 본문)도 지우고, 제어 봉투의 기록·이벤트와 대화가 없어진 기록은 하루 뒤 앱이 뜰 때 지운다(`protocol/README.md` §3.5) | 첨부 원본은 남은 것(보안성 검토 S-18) |
| 서버 도구 등록부 `/api/mcp`, 메모 예제 | **있다** — `list_notes`·`add_note`, 메모는 `summary`·`tags` 를 갖는다. 앱의 도구 호스트가 실행 중인 단독버전의 `/api/mcp` 에 잇는다(요청마다 `Supervisor` 가 서명한 `aud: mcp` 토큰). 자동 테스트가 실제 `server/` 를 node 로 띄워 HTTP 대화의 `add_note` 를 승인까지 돌린다 | P4 |
| 선택 모듈 `jobs`·`git` | 없다 — P1 에서 지웠다(feature 로 남기지 않음). 보안성 검토 S-03(git 옵션 주입)도 함께 사라졌다 | 일반형은 I4 |
| 지운 기능의 명령(`job.*`·`trigger.*`·`templates.*`·`draft.take`·`conversation.share`·`attachment.put-remote`·`browser.register-agreement`·`workspace.git-*`·`workspace.{run-task,create-branch,propose-file-change,pick-folder}`·`quick.*`, 27개) | v2 에서 형식째 없어졌다 — 보내면 안쪽 메시지 디코드에서 403 이고 명령 행도 남지 않는다. 기능표는 14행(P4 가 `tools`·`accounts` 를 더했다)이고 없는 모듈은 행이 없다 | 돌아오는 모듈(`jobs`·`git`)은 자기 행과 함께 — I4 |
| 설정 창 | 개인 트리거 카드·동시 실행 수, 연결된 브라우저 카드, 서버의 원격 접근 옵션, 서버 추가·연결 해제·앱 창 자동 연결, 임대 진단 칸이 없다. 서버 목록에 앱 자체 화면(`app://bundled`, 제품 이름으로 표시)과 단독버전 origin 이 처음 붙을 때 줄로 생긴다. 연결 상태는 연결됨·연결 끊김·일시 정지 셋. P6 의 React 설정 창이 러너 감지·채택·시험, 역할·세션 기본값, 기본 폴더 고르기·지우기, 작업 폴더 등록·수정·삭제, 계정 추가·로그인·상태·삭제·도구 스위치·가격·사용량을 실제 명령으로 한다. 계정 로그인 진행 이벤트는 부른 설정 창만 듣는다 | P6·P4 |
| 외부 링크 창(`ext-*`) | IPC 가 전혀 없다(사이트 위젯 명령을 지웠다). 서버 창의 원격 페이지는 Tauri 이벤트를 들을 수 없다(보안성 검토 S-27) | |

P4 에서 알아 둘 동작 변화:
- 앱이 환경에서 물려받은 API 키(`ANTHROPIC_API_KEY` 같은 것)는 구독으로 청구되는 모든 CLI 러너의 환경에서 지운다 — 관리 계정이든 아니든 그렇다. 셸에서 키를 내보내 두고 설치된 CLI 가 그 키로 돌던 사람에게는 동작이 바뀐다.
- 구독 로그인은 꺼진 채로 나간다 — `brand.json` 의 `accounts.managedLogin` 이 비어 있어 설정 창에서 구독 계정을 더하면 `ACCOUNT_LOGIN_NOT_OFFERED` 다. 키를 넣은 CLI 계정과 HTTP 계정은 된다.
- 설정 창에서 만든 HTTP 계정은 관리 계정이 아니다 — 연결된 페이지가 `runners.update` 로 그 모델·키를 여전히 고칠 수 있다.
- Anthropic 의 프롬프트 캐시를 더는 요청하지 않는다(옛 전송의 `cache_control` 표시를 새 방언에 옮기지 않았다) — 옛 전송보다 비용이 더 들 수 있다.
- 단발 대화의 `conversation.set-mode`: HTTP 러너는 안전 모드(빈 값·`default`·`plan`)나 이 컴퓨터의 확인 창을 거친 `bypassPermissions` 만 받고, 단발 CLI 는 모든 변경을 거절한다(실행 형태가 시작 때 정해진다).
- HTTP 대화의 첨부: 텍스트 파일(`text/*`·JSON·XML·YAML·TOML·JavaScript·셸 스크립트, NUL 없는 UTF-8)을 합쳐 256 KiB 까지 입력 앞에 펼쳐 넣고, 그 밖은 `attachment_unsupported` 다. 요청에 로컬 경로는 싣지 않는다. 단발 CLI 와 상주 세션은 전처럼 경로를 넘긴다.
- 구독 계정의 한도 줄은 단발 CLI 턴과 묻기에서만 알아본다(`limited`, 다음 성공한 턴에서 풀린다). 상주 세션의 한도 줄은 아직 읽지 않는다.

P6 화면 검증: `yarn --cwd app test` 49 통과, `tsc --noEmit`·프로덕션/갤러리 빌드가 통과했습니다. P4 통합 뒤에는 59, 지금은 66 통과다(설정 창의 명령 연결 시험 8 포함).
빌드는 기존 공유 UI 청크의 크기 안내만 출력합니다. WebKit 19개 화면 사례에서 콘솔 오류·외부 요청·가로 넘침은 없었습니다.
전체 브랜드 검사 `yarn check:brand` 는 이제 허용 목록 밖 0 건으로 통과한다(§3.3).
화면만의 브랜드 검사와 다른 제품명으로 여섯 페이지를 실제 빌드하는 검사는 통과했습니다.

### 3.2 단계표

각 단계가 끝나면 무엇을 쓸 수 있게 되는지. 단계 내용과 검증 방법의 정본은 설계서 §11·§12.6.

| 단계 | 끝나면 쓸 수 있는 것 | 상태 |
|---|---|---|
| P0 | 복사한 코드의 테스트가 초록(`cargo test`, agent-client vitest). `brand.json`·생성 스크립트. Astryx 가 Tauri 웹뷰에서 렌더·한글 입력·스트리밍 표시가 되는지 확인 | **끝남** — 창에서 직접 확인만 남음(§3.4) |
| P1 | 이슈트래커 고유 모듈(트리거·작업·초안·git 등) 삭제. 크레이트 경고 0 | **끝남** — `src/` 89,355 → 69,780 줄, `tests/` 28,427 → 16,080 줄 |
| P2 | 신뢰 모델 T1·T2(T3 는 이음매), 페어링·기기 등록·임대 제거, 권한 상자(S-01) | **끝남** — `src/` 69,780 → 62,551 줄, `tests/` 16,080 → 15,560 줄. 사람이 단독버전 창에서 한 턴 대화하는 확인은 P7 로, 앱 자체 화면에서의 확인은 P6 으로 미뤘다(아래 §3.5) |
| P3 | 프로토콜 v2 — `context`, `workspace.register-root{key}`, 헤더 `x-agent-session`. AG-UI 이벤트 대응표(문서만) | **끝남** — Rust `src/` 61,594 → 58,221 줄, `tests/` 15,992 → 15,114 줄, `protocol/README.md` 894 → 544 줄. 저장소 재시작(`agent.sqlite3`), 작업 폴더 `(origin, key)`, 보안성 검토 S-14·S-28·S-29·S-31·S-35 조치, S-18 일부 |
| P4 | one-shot 러너 통합(ollama·anthropic 등도 같은 대화), `ToolHost`·도구 루프, `instructions`, `agent.ask`/`askJson`/`transcript`, 계정 모델 | **끝남**(2026-11-19) — 도구 호스트·게이트, 세 방언의 도구 루프, 단발 러너의 대화, 계정·봉인된 비밀·사용량, 설정 창 연결. 보안성 검토 S-01·S-11·S-13·S-15·S-16·S-40 조치, S-36 일부. 실제 CLI·API 키·로컬 모델로 하는 확인은 사람이 한다(§3.4) |
| P5 | `packages/agent-client`(상태 스토어 포함) 정리, `packages/agent-ui`(React + Astryx), `web/` 대시보드·세션 화면 | **TS 쪽 끝남** — 스토어 넷, 훅과 `AgentSide`, 웹의 실제 어댑터. `transcript` 는 P4 가 채웠고 기본 러너는 앱이 역할로 정한다 |
| P6 | 앱 번들 화면(React) — 홈·에이전트 탭·설정(계정·러너)·로그·단독버전. 서버 없이 앱 자체 화면에서 대화 | **화면 전환·P4 연결 끝남** — 설정 창의 계정·러너·역할·폴더 설정이 실제 명령에 이어졌다. 저장소 초기화만 없다. 실제 앱 실행은 사람이 확인한다 |
| P7 | `server/` 재작성(Postgres 없음) — 서비스·라우트·도구 등록부 `/api/mcp`, 메모 예제, 단독버전 패키지 | **서버 쪽 먼저 끝남** — 서버 재작성, 앱 쪽 통합(첫 실행 폼·VC++ 런타임 삭제, 토큰 S-17, 되돌리기 막기 S-33), 패키지 빌드·실행. 도구 연결은 P4 가 했다. 남은 것: 단독버전 창에서 한 턴 대화하는 사람 확인 |
| P8 | 릴리스 스크립트가 `brand.json` 을 읽음. 다른 `brand.json` 으로 빌드했을 때 옛 식별자 0 건 | **끝남**(이름) — 릴리스 스크립트는 `brand.json` 을 읽고, `yarn check:brand` 는 허용 목록 밖 0 건(§3.3). 실제 서명 릴리스는 하지 않았다 |
| I1~I6 | 이슈트래커를 아리베이스 위로 — T3 서버 계약(I1), 이슈트래커 웹의 v2 경로(I2), 원격 MCP(I3), 선택 모듈 `jobs`·`git`(I4), 이슈트래커 `brand.json` 으로 배포(I5), 옛 코드 삭제(I6) | P8 뒤 |

### 3.3 식별자 — 이슈트래커에서 분리된 것과 남은 이름

2026-11-18 에 파일에서 확인했다. 앱이 데이터 폴더·키체인·업데이트로 이슈트래커와 겹치는 값은 이제 없다. Rust 경로는 `app/src-tauri/src` 기준이다.

| 무엇 | 지금 값 | 어디서 나오나 |
|---|---|---|
| 번들 ID(데이터 폴더·단일 인스턴스) | `kr.typostudio.ari-base` | `brand.json` → `tauri.conf.json` `identifier` |
| 키체인 서비스 | `ari-base` | `brand.json` → `storage/secrets.rs` `KEYCHAIN_SERVICE` |
| 업데이트 주소 | `TypoStudio/ari-base-desktop` 의 릴리스 | `brand.json` → `updater.rs` `UPDATE_BASE`·`UI_UPDATE_BASE` |
| 업데이터 공개키 | 아리베이스 전용 키 | `brand.json` → `tauri.conf.json` `plugins.updater.pubkey` |
| 단독버전 릴리스·패키지 이름 | `TypoStudio/ari-base-standalone`, `ari-base-standalone` | `brand.json` → `standalone/release.rs` `RELEASE_BASE`, `package.rs` `PACKAGE_NAME` |
| 딥 링크 | 없음(`null`) — OS 에 스킴을 등록하지 않고, 코드도 아무 인자를 링크로 읽지 않으며 처리기를 달지 않는다 | `brand.json` → `tauri.conf.json` 에 `plugins.deep-link` 가 없다, `build.rs` → `BRAND_DEEP_LINK_PREFIX`(빈 값) → `lib.rs` `DEEP_LINK_SCHEME` |
| 이름·창 묶음 | `Ari Base`, `ari-base-tab` | `brand.json` → `productName`, `shell/servers.rs` `TABBING_IDENTIFIER` |
| MSI 업그레이드 코드 | `2aeff3e4-…` | `brand.json` → `tauri.conf.json` `bundle.windows.wix.upgradeCode` |
| Cargo 패키지(개발 빌드 실행 파일 이름) | `ari-base-desktop` | `app/src-tauri/Cargo.toml` |

남겨 둔 이름 — `yarn check:brand` 는 다른 `brand.json` 으로 바꾼 사본에서 템플릿과 앞 제품의 이름을 찾고, 아래 이름만
이유와 함께 받아들인다(정본은 `app/scripts/brand-accepted.tsv`, 검사 출력에 줄 수와 함께 나온다). 그 밖의 것이 하나라도 나오면 실패한다.

| 이름 | 어디 | 남긴 이유 |
|---|---|---|
| `SITKRELAY-*` | 앱의 `crypto/wire.rs`·`transport/session.rs`·`storage/db.rs`, agent-client, 벡터 스파이크, `protocol/README.md` | 프로토콜과 저장소의 도메인 분리 라벨 — 바꾸면 서명·키 유도·테스트 벡터가 모두 바뀐다(`protocol/README.md` §2.1) |
| `sitk-relay-spike-vectors-seed-01` | `app/spike/crypto` | 커밋한 테스트 벡터의 고정 시드 |
| `sitk-relay` | agent-client `identityStore` | 페이지의 IndexedDB 이름(origin 마다, 보이지 않음). 바꾸면 저장된 키를 옮겨야 한다 |
| `ari_base_lib` | 라이브러리 크레이트 | Rust 안의 이름. 번들·창·전송 어디에도 나가지 않는다 |
| `ari-base-desktop` | `Cargo.toml`·`Cargo.lock` | Cargo 패키지 이름. User-Agent 와 식별자는 `brand.json` 에서 나오지만, 번들 안 실행 파일 이름이 이것이다 |
| 템플릿의 `brand.json` 값 | `build.rs` | 포크 방지(S-06)가 템플릿 값과 비교하려면 그 값을 갖고 있어야 한다 |

`cargo test` 는 키체인·앱 데이터 폴더에 닿지 않는다 — 테스트 바이너리는 메모리 안의 비밀 저장소와 임시 폴더를 쓴다
(`app/src-tauri/Cargo.toml` 의 `test-support` 주석, `app/src-tauri/scripts/dev-sign-run.sh`).

### 3.4 실제 창에서 사람이 확인할 것

P4 까지 데스크톱 앱을 띄우지 않았다. 화면은 Playwright WebKit 으로 빌드된 여섯 페이지와 갤러리를 실제 CSP 응답 헤더 아래에서 봤고(P6), 런타임은 가짜 모델 서버·가짜 CLI·node 로 띄운 `server/` 로 돌렸다(`examples/live_toolloop.rs` 도 가짜 Ollama 로만 돌았다).
이것은 Tauri 의 네이티브 창·권한·키체인, 로그인한 CLI, 유료 API, 내려받은 모델을 대신하지 않는다. 아래는 macOS 에서 사람이 한다. Windows 는 대상이 아니다.

앱의 첫 실행:
1. 홈·에이전트·설정·로그·단독버전·확인 창의 제목과 렌더링, WKWebView 에서 빌드된 화면의 CSP 아래 Astryx 가 도는지 확인한다.
2. 서버 없이 에이전트 연결, 한글 조합 입력, 대화 전송·중단·첨부와 긴 답의 스크롤을 확인한다.
3. 확인 창: 질문의 원문·초기 거부 포커스·허용·거부·닫기를 확인한 뒤 연속된 두 질문이 섞이지 않는지 확인한다. bypass 계열 질문에 모드 이름이 보이는지도 본다.
4. 설정 창이 봉인된 전송에 붙는지(러너 감지·채택·시험, 역할·세션 기본값), 기본 폴더·작업 폴더의 네이티브 폴더 선택 창, 계정 추가·상태·삭제·도구 스위치·가격·사용량을 확인한다. 저장소 초기화는 쓸 수 없다고 표시되는지 본다.
5. 창에서 대화를 보며 승인을 눌러 본다 — 단독버전을 띄운 채 앱 자체 화면의 대화에서 `add_note` 를 승인하고, 단독버전 창에서 한 턴 대화한다(P7).
6. 네이티브 메뉴의 업데이트 항목, 단독버전 설치·시작·중지·열기, 다운로드한 UI 의 boot 실패 시 내장 화면 복귀를 확인한다.

로그인한 CLI(사람의 로그인을 쓴다):
7. 로그인한 claude·codex 의 실제 세션이 MCP 프록시를 거쳐 앱의 도구를 부르는지. gemini(ACP)의 쓰기·편집 권한 요청에 실린 `diff` 가 파일 전체의 앞뒤인지 바뀐 조각인지도 이때 본다 — 확인되기 전에는 `permission.requested.change` 로 옮기지 않는다. claude 는 질문이 한 번만 뜨는지, codex·gemini 는 이 실행의 도구를 어떤 이름으로 묻는지(미리 답할 필드)와 각 CLI 의 MCP 시간 한도를 이때 적는다.
8. claude 의 `--append-system-prompt-file` 로 `instructions` 가 들어가는지.
9. 실제 `runners.ask` 한 번을 첨부 없이, 한 번을 첨부와 함께(`--tools Read`). 묻기 플래그는 `claude --help` 로만 확인했다.

유료 API 키:
10. Anthropic 스트리밍과 도구 사용 — `printf '%s\n' "$KEY" | app/scripts/live-toolloop.sh --runner anthropic --model <모델>`(키는 stdin 으로만, 몇 센트 든다).

로컬 모델:
11. `/api/show` 가 `tools` 를 보여 주는 모델을 사람이 골라 내려받은 뒤 `app/scripts/live-toolloop.sh --runner ollama --model <모델>`(수 GB, 내려받기는 사람이 정한다).
12. LM Studio 서버를 띄우고 도구용으로 학습된 모델을 올린 뒤 `--runner lmstudio --model <모델>`.

P0 시험대와 환경 변수 스위치는 삭제했다.

### 3.5 다음

P3 검증이 찾은 보안 발견 다섯(지운 대화의 데이터 보존, 다른 폴더의 CLI 기록, 너무 넓은 폴더 거절의 빈틈, 기본 폴더의 링크 검사, 첨부 한도의 경쟁 조건)은 닫았다(보안성 검토 S-42~S-46). S-47 은 확인 창 글의 서식 문자·시작 제목 한도·첨부 해시 형식·오류 로그 이스케이프를 고쳤고, 평문 열 셋(`defaultCwd`·`permissions.options_json`·`tool_name`)은 스키마 변경이라 남겼다. 쓰기·편집 승인은 이제 바뀔 내용(`permission.requested.change`)을 보인다 — claude 의 `Write`·`Edit` 만(S-48).

다음은 설계서 §11 순서로 P5·P7 의 남은 것이다 — P5 는 TS 쪽이 끝났고, P7 은 서버 쪽이 끝나 단독버전 창에서 한 턴 대화와 대화 중 `add_note` → 목록 갱신(F5)·"요약"(F6)을 사람이 확인하는 일이 남았다. P8 은 이름 정리까지 끝났고 실제 릴리스는 하지 않는다.

P4 가 남긴 것:
- **사람이 하는 확인** — §3.4 의 7~12.
- **검토에서 열어 둔 것** — CLI 출력을 읽는 쪽이 도구 목록 캐시(30초)가 비었을 때 호스트를 기다려 그 세션의 출력이 늦을 수 있다. 승인 질문에 만료가 없어 기다리는 프록시 호출은 답이나 닫힘까지 이벤트 구독을 쥔다. 매개변수 없는 도구에 `arguments: ""` 를 보내는 OpenAI 호환 서버는 잘못된 JSON 으로 거절된다. `conversation.remove` 뒤에도 단발 러너의 메모리 안 재생 기록·네이티브 ID 는 앱을 끌 때까지 남는다.
- **계정** — 계정 폴더 어디든 링크가 있으면 그 계정은 실행되지 않는다(`account_dir_unavailable`). 그런 계정도 지울 수 있다(링크는 따라가지 않는다). 같은 계정으로 새로 띄우면 템플릿을 다시 쓰면서 아직 도는 세션의 CLI 임시 파일(`todos/` 등)을 지운다. `CLAUDE_CONFIG_DIR`·`CODEX_HOME` 을 갖고 있던 러너는 읽을 때 그 변수를 잃고 기본 로그인으로 돈다. `settings.json` 은 아직 0600 으로 쓰지 않는다.
- **프롬프트가 argv 에 남는 러너** — `antigravity`·`cursor-agent`·`q`·`plandex`·`gptme`·사용자 템플릿(보안성 검토 S-36). 단발 CLI 의 제한 형태는 하나도 확인하지 않아 모든 프리셋이 확인 창을 거치는 제한 없는 형태다.
- Anthropic 프롬프트 캐시, OpenAI 자체 API 의 Responses 방언은 넣지 않았다.

P2 가 남긴 것 중 아직 열린 것:
- 번들 에이전트 화면은 URL 쿼리·해시·`postMessage`·`window.name` 을 입력으로 쓰지 않는다(보안성 검토 §4.2).
- 설정 쓰기(`settings.*`·`runners.*`)를 번들 화면으로 좁히는 것은 I1. 루프백 TCP 리스너를 닫는 것도 그 뒤다(창 중계가 이미 프로세스 안에서 돈다).

P7 의 서버 쪽이 남긴 것:
- 사람이 하는 확인: 단독버전 창에서 한 턴 대화, 토큰이 15분을 넘긴 뒤에도 창이 끊기지 않는지(401 → `standalone_renew_login` → 다시 보내기는 웹 클라이언트가 해야 한다).
- 단독버전 패키지의 첫 설치는 옛 서명본을 막지 못한다(보안성 검토 S-33 의 남은 것). Windows 패키지는 빌드만 할 수 있고 돌려 보지 않았다.

---

## 4. 저장소 둘러보기

| 경로 | 무엇 | 어디서 왔나 | 앞으로 |
|---|---|---|---|
| `brand.json` | 제품 식별자 정본(§6.1) | 신규 | Rust 상수·`tauri.conf.json`·릴리스 스크립트가 여기서 읽는다. 화면 P6, `server/` P7 |
| `scripts/` | `gen-tauri-conf.mjs` — `brand.json` 과 `app/src-tauri/tauri.conf.template.json` 으로 `tauri.conf.json` 을 쓴다(`yarn gen:tauri-conf`) | 신규 | 유지 |
| `app/` | Tauri v2 앱. `package.json`·Vite 설정·번들 화면 HTML | 이슈트래커 `desktop/` | 유지 |
| `app/src-tauri/` | Rust 크레이트 — 런타임(러너·세션·명령 코어), 전송·암호, 저장소, 창 관리(`shell/`), 단독버전 관리(`standalone/`), 업데이터. `tests/` 에 통합 테스트 | 이슈트래커 `desktop/src-tauri/` | P1~P4 에서 ~89k 줄 → ~40k 줄. 모듈별 처리는 설계서 §4, 원문 `docs/research/rust-core-classification.md` |
| `app/src/` | React + Astryx 앱 번들 화면, 네이티브 어댑터·공유 대화 스토어 연결 | P6 | 갤러리는 `app/gallery/`, 테스트는 `app/test/`, 통합 설명은 `app/src/README.md` 입니다 |
| `app/scripts/` | 버전 올리기(`bump-version.sh`)와 그 테스트(`test-bump.sh`), 화면 번들(`build-ui-bundle.sh`), 릴리스(`publish-github.sh`)와 대상 저장소 테스트(`test-release-target.sh`), 트레이 아이콘 생성, 부팅 테스트(`test-boot.mjs`), 개발 서명 준비(`dev-signing-setup.sh`) | 이슈트래커 `desktop/scripts/` | 릴리스 대상은 이미 `brand.json` `updateRepo` 에서 읽는다. 남은 이름은 P8. `publish-release.sh`·`dev-bundle.sh` 는 지웠다(설계서 §9) |
| `app/spike/` | 암호 테스트 벡터(`crypto/vectors.json`)와 그것을 만든 실험 코드, 루프백 실험 | 이슈트래커 `desktop/spike/` | `vectors.json` 은 Rust·TS 테스트가 읽는다. P3 에서 봉투 포맷이 바뀌면 다시 만든다 |
| `packages/agent-client/` | 작업공간 패키지 `@ari/agent-client` — 프로토콜 클라이언트(`src/relay/`)·전송(`src/transport/`) TS 와 그 테스트(vitest) | 이슈트래커 `web/src/agent/` (`src/utils/agentPermission.ts` 는 `web/src/utils/`) | P5 — 프레임워크 무관 TS 패키지 + 상태 스토어. 원격·페어링·초안 파일은 삭제(설계서 §6.1) |
| `packages/agent-ui/` | (없음) React + Astryx 대화 UI | — | P5 |
| `web/` | (없음) 아리베이스 웹 — 대시보드·세션 | — | P5 |
| `protocol/` | 프로토콜 계약 문서(`README.md`, 지금은 v1), fixture, 검사기 `check-fixtures.mjs` | 이슈트래커 `desktop/protocol/` | P3 에서 v2 |
| `server/` | 단독버전 서버(`start.js`)와 패키지 빌드·실행 계약 도구(`scripts/`) | 이슈트래커 `standalone/server/` | P7 에서 재작성. 루트 yarn 작업공간에 들어 있지 않다(자체 `package-lock.json`) |
| `docs/` | 설계서, 이 설명서, 출발점 코드 조사(`research/`) | — | — |

복사해 온 파일의 주석·README 에 나오는 `desktop/…`·`web/…`·`docs/design-browser-desktop-agent.md` 같은 경로는 **이슈트래커 저장소** 기준이고
이 저장소에는 없다. 출발점 저장소: `../../issue-tracker`(이 저장소 기준, 읽기만 한다 — §7).

완성된 저장소의 모양은 설계서 §3.

---

## 5. 설치·빌드·테스트

명령은 저장소 루트에서 실행한다(따로 적은 경우만 예외). 어느 명령이 **지금** 초록인지는 §3.1 에 있다.

### 5.1 준비물

| 도구 | 버전 | 근거 |
|---|---|---|
| Node | 22.18 이상(TS 파일을 바로 실행). 단독버전 패키지는 26.13.0 을 고정해 싣는다 | `app/scripts/test-boot.mjs` 머리말, `server/package.json` `standalone.nodeVersion`. `engines`·`.nvmrc` 는 없다 |
| yarn | classic 1.x (`yarn.lock` 이 lockfile v1) | `yarn.lock` |
| Rust | 1.90 이상 | `app/src-tauri/Cargo.toml` `rust-version`. `rust-toolchain` 파일은 없다 |
| Tauri CLI | `@tauri-apps/cli` ^2.12 — `app` 의 devDependency 로 설치된다 | `app/package.json` |
| 그 밖 | Tauri v2 가 요구하는 OS 별 빌드 도구(macOS Xcode 명령줄 도구, Windows WebView2·MSVC) | Tauri 문서 |

### 5.2 설치

```bash
yarn --mutex network install --frozen-lockfile   # 루트. 작업공간 app, packages/* 의 의존성을 함께 설치한다
```

루트 `.yarnrc` 에 `ignore-scripts true` 가 있어 의존성의 설치 스크립트(`postinstall` 등)는 돌지 않는다 — 필요한 의존성이 없다(보안성 검토 S-39).
`yarn <스크립트>` 실행에는 영향이 없다. `--frozen-lockfile` 은 `yarn.lock` 과 다르면 설치를 멈춘다. 의존성을 바꿀 때만 이 플래그 없이 설치해 `yarn.lock` 을 함께 고친다.

`server/` 는 작업공간에 없다. 지금 `server/` 의 의존성(`embedded-postgres`)은 P7 에서 빠지므로 설치하지 않는다.

### 5.3 테스트

| 무엇 | 명령 | 비고 |
|---|---|---|
| 프로토콜 fixture 검사 | `yarn check-fixtures` (= `node protocol/check-fixtures.mjs`) | 의존성 없음. fixture 가 계약에서 벗어났는지 모양만 본다 |
| agent-client 테스트 | `yarn test:relay` (= `packages/agent-client` 에서 `vitest run`) | 대상은 `src/relay/**`·`src/transport/**` 의 `*.test.ts`. fixture 는 루트 `protocol/fixtures` 를 읽는다 |
| agent-client 타입 검사 | `yarn workspace @ari/agent-client type-check` (= `tsc --noEmit`) | |
| Rust 단위·통합 테스트 | `cd app/src-tauri && cargo test` | P1 부터는 `cargo test --no-fail-fast` 로 전부 돌리고 **컴파일 경고 0**(§7). 테스트는 `../../protocol/fixtures` 와 `../spike/crypto/vectors.json` 을 읽는다 |
| 번들 화면 부팅 테스트 | `node app/scripts/test-boot.mjs` | 프로덕션 React 로 정상 렌더·렌더 실패·자식 실패·effect 실패·layout effect 실패·경계가 잡은 실패를 검사합니다 |
| 버전 일치 확인 | `bash app/scripts/bump-version.sh --check` | `app/package.json`·`Cargo.toml`·`tauri.conf.json` 세 버전이 같은지만 본다(쓰기 없음) |
| 버전 스크립트 자체 테스트 | `bash app/scripts/test-bump.sh` | 임시 폴더에서 돈다 |
| 릴리스 대상 테스트 | `bash app/scripts/test-release-target.sh` | 두 릴리스 스크립트가 `brand.json` 의 `updateRepo` 에만 올리고 다른 대상은 거부하는지. 임시 폴더와 `gh`·`curl`·`git` 가짜 명령으로 돌아 아무 데도 올리지 않는다 |
| 단독버전 서버 런타임 검사 | `node server/start.js --check-runtime` | 서버를 띄우지 않고 `{"event":"runtime",…}` 한 줄을 낸다 |

### 5.4 빌드·실행

앱을 띄우는 명령은 맨 위 두 조건을 지키고 쓴다. 릴리스 명령은 아직 쓰지 않는다.

| 명령 | 하는 일 |
|---|---|
| `yarn gen:tauri-conf` (루트) | `brand.json` 을 고친 뒤 `app/src-tauri/tauri.conf.json` 을 다시 쓴다. `build.rs` 는 둘이 다르면 다시 만들라는 메시지와 함께 빌드를 멈춘다. `version` 은 기존 파일 값을 그대로 둔다 |
| `yarn dev` (`app/` 에서, = `tauri dev`) | Vite 개발 서버(포트 1420 고정)를 띄우고 앱을 디버그 빌드로 실행. macOS 에서는 cargo runner 가 실행 전에 바이너리를 서명한다(`src-tauri/.cargo/config.toml`, `scripts/dev-sign-run.sh`) |
| `yarn gallery` (`app/` 에서) | 별도 갤러리 빌드와 브라우저 미리보기입니다. 앱은 띄우지 않습니다 |
| `yarn build` / `yarn build:prod` (`app/` 에서) | 앱 빌드. `build:prod` 는 `-c src-tauri/tauri.prod.conf.json` 을 겹쳐 설치 파일과 업데이터 산출물까지 만든다 |
| `yarn vite:build` (`app/` 에서) | 여섯 React 페이지를 `app/dist` 로 빌드합니다. 갤러리와 가짜 어댑터는 포함하지 않습니다 |
| `bash app/scripts/bump-version.sh [버전]` | 세 파일의 버전을 함께 올린다 |
| `app/scripts/build-ui-bundle.sh`, `app/scripts/publish-github.sh` | 화면 번들·릴리스. 대상 저장소는 `brand.json` 의 `updateRepo` 이고 다른 대상은 거부한다. 서명 키와 그 비밀번호는 호출하는 쪽 환경 변수로만 받는다. `publish-github.sh` 는 제품·실행 파일 이름이 아직 이슈트래커 것이라 아리베이스 빌드로는 중간에 멈춘다(P8). `app/README-release.md` 는 이슈트래커 기준 문서다. 첫 릴리스 전에 정할 것은 보안성 검토 S-05 |

---

## 6. 포크해서 제품 만들기

제품은 아리베이스 저장소를 upstream 으로 둔 **포크**다. 포크와 upstream 의 차이는 `brand.json`, 켤 선택 모듈 목록,
그리고 코어 밖의 제품 코드뿐으로 유지한다. 코어(`app/src-tauri`·`packages/agent-client`·`packages/agent-ui`)를 고쳐야 하면
제품 낱말이 없는 일반형으로 upstream 에 고친다(설계서 §3, §10 Q8, §12.1).

### 6.1 제품의 이름 — `brand.json`

| 필드 | 뜻 | 아리베이스 값 |
|---|---|---|
| `productName` | 제품명(앱 이름·창 제목) | `Ari Base` |
| `slug` | 짧은 이름. manifest 경로 `/.well-known/<slug>-agent.json` 등에 쓴다 | `ari-base` |
| `identifier` | 번들 ID — 데이터 폴더와 단일 인스턴스를 가른다 | `kr.typostudio.ari-base` |
| `keychainService` | OS 키체인 서비스 이름 | `ari-base` |
| `deepLinkScheme` | 딥 링크 스킴. 필요 없으면 `null` | `null` |
| `tabbingId` | macOS 창 탭 묶음 ID | `ari-base-tab` |
| `updateRepo` | 앱·화면 번들 업데이트를 받는 GitHub 저장소 | `TypoStudio/ari-base-desktop` |
| `standaloneRepo` | 단독버전 패키지 릴리스 저장소 | `TypoStudio/ari-base-standalone` |
| `msiUpgradeCode` | Windows 설치 파일 업그레이드 코드. **포크마다 새 UUID** | `2aeff3e4-…` |
| `updaterPubkey` | 업데이트·화면 번들 서명을 검사하는 minisign 공개키(base64). **제품마다 자기 키 쌍** | 아리베이스 전용 키 |
| `standaloneLabel` | 단독버전 탭의 표시 이름(ko·en) | `내 컴퓨터` / `My Computer` |

선택 모듈을 켜는 `modules` 필드(예: `["jobs", "git"]`)는 I4 에서 생긴다.

이 파일을 읽어 식별자를 넣는 경로(설계서 §8):
Rust 상수는 `build.rs` 가 읽어 `env!` 로, `tauri.conf.json` 은 생성 스크립트(`yarn gen:tauri-conf`)가, 릴리스 스크립트는 `jq` 로 — 여기까지 들어 있다.
화면·`web/` 의 Vite `define`, `server/` 의 직접 읽기, CI 는 **예정**이다(§3.1).
다 되면 포크는 이 파일만 바꿔 빌드하고, P8 의 검증(옛 식별자 grep 0 건)이 그것을 보장한다.

**포크 검사**: `identifier` 를 아리베이스 값에서 바꿨는데 `keychainService`·`updateRepo`·`standaloneRepo`·`updaterPubkey`·`msiUpgradeCode` 중 하나라도
아리베이스 값 그대로면 `build.rs` 가 그 키 이름을 대며 빌드를 멈춘다(같은 컴퓨터에서 키체인 금고·업데이트·설치본이 섞이지 않게 — 보안성 검토 S-06).
포크는 이 다섯을 모두 자기 것으로 바꾸고(업데이터 키 쌍은 새로 만든다) `yarn gen:tauri-conf` 를 돌린다.
아리베이스 자체의 값이 바뀌면 `build.rs` 의 `TEMPLATE_VALUES` 도 손으로 맞춘다.

### 6.2 내 것을 넣는 곳 (확장점)

| 넣을 것 | 어디에 | 쓰는 법 | 생기는 단계 |
|---|---|---|---|
| 도메인 기능 | `server/services/`(도메인 함수) + `server/routes/`(REST) + `server/tools/`(에이전트 도구) — 새 기능 = 세 파일 | 화면의 REST 와 에이전트 도구가 같은 서비스 함수를 부른다. 저장은 `node:sqlite`(`STANDALONE_DATA_DIR/app.db`), 마이그레이션은 번호순 SQL | P7 |
| 에이전트가 쓸 도구 | `server/tools/*.js` 의 등록부 `{ name, description, inputSchema, write?, handler(ctx, args) }` → `POST /api/mcp` | origin 의 manifest 가 `mcp: true` 면 그 origin 의 대화에 붙는다. `write: true` 는 기본 "매번 묻기". 러너 종류와 무관하게 같은 도구(`ToolHost`) | `ToolHost` P4, 등록부 P7 |
| 대화에 도메인 붙이기 | 화면에서 `conversation.start({ context: { kind, id, title?, meta? }, instructions })` | `context` 는 제목·세션 목록·첫 프롬프트 머리말에만 쓰인다. `instructions` 는 그 대화의 첫 지침 | `context` P3, `instructions` P4 |
| 도구 결과를 화면에 반영 | `agent-ui` 의 `onToolDone(name, handler)` | 목록을 다시 읽거나 화면을 이동 | P5 |
| 에이전트에게 일 맡기기 | `agent.ask({ prompt, attachments?, runnerId?, model? })` → 텍스트, `agent.askJson({ prompt, schema })` → 검증된 JSON, `agent.transcript(conversationId)` | 호출자는 **화면**이다. 서버는 사용자 컴퓨터의 앱에 먼저 말을 걸 수 없다 — 결과는 화면이 REST 로 올린다 | P4 |
| 화면 | 서버 화면은 `web/`, 앱 자체 화면은 `app/src/` | 둘 다 React + Astryx + `packages/agent-ui`. 에이전트·계정 설정은 컴퓨터 단위라 앱 설정 창(T1)에만 둔다 | `web/` P5, 앱 화면 P6 |
| 원격 배포 인증 | `server/` 의 `auth/` 미들웨어, `AUTH_MODE=none\|token` | 아리베이스는 확장점만 둔다. 로그인 UI 는 제품이 | P7 |
| 계정 인증 서버(T3) | 서버 제품이 구현하는 계약 — manifest `auth:'account'`, 계정 확인, 기기 등록, 임대, 등록 해제 | 설계서 §12.4 | I1 |
| 서버가 시작하는 작업 | 선택 모듈 `jobs` — 서버 대기열의 목록·가져가기·임대 연장·결과 보고 | 설계서 §12.3 | I4 |
| git 변경 보기·커밋 | 선택 모듈 `git` | 설계서 §10 Q3 | I4 |

예제는 메모(notes) 대시보드다(`web/`, P5·P7) — 메모 행의 "에이전트와 이야기"(`context`), 에이전트의 `add_note` 도구 호출 뒤 목록 갱신(F5),
"요약" 버튼의 `askJson`(F6)을 한 화면에서 보여 준다(설계서 §6.3).

---

## 7. 어느 단계에서나 지키는 규칙

1. **크레이트는 매 단계 컴파일되고 경고가 0 이다.** 경고를 남긴 채 다음 단계로 가지 않는다(설계서 §11).
2. **프로토콜은 네 곳을 같은 커밋에서 바꾼다** — Rust `app/src-tauri/src/runtime/protocol.rs`(모르는 필드를 거부한다), TS `packages/agent-client/src/relay/protocol.ts`,
   `protocol/fixtures/`, `protocol/check-fixtures.mjs`(설계서 §5.2).
3. **출발점 저장소(`issue-tracker`)는 읽기만 한다.** 이 작업으로 그 저장소를 고치지 않는다.
4. **앱을 띄울 때는 맨 위 두 조건을 지킨다** — 앱 자체 화면과 자기 단독버전만 연결하고, 믿는 저장소만 작업 폴더로 등록한다. 릴리스 스크립트는 돌리지 않는다(§5.4).
5. 앱 버전은 `app/package.json`·`app/src-tauri/Cargo.toml`·`app/src-tauri/tauri.conf.json` 세 곳이 같아야 한다 — `bump-version.sh` 로만 바꾼다.
6. 코어에 제품 낱말을 들이지 않는다(§1.2 비목표). 용어는 §2 를 따른다 — "미니앱"·"템플릿 앱"이라고 쓰지 않는다.

---

## 8. 더 읽을 것

| 알고 싶은 것 | 설계서 절 |
|---|---|
| 대화 UI 를 왜 프로토콜로 잇나 | §2 |
| Rust 모듈별로 무엇을 남기고 지우나 | §4 (원문 `docs/research/rust-core-classification.md`) |
| 신뢰 모델·프로토콜 v2·도구·작업 의뢰 | §5 |
| agent-client·agent-ui·web·server·계정 모델 | §6 (원문 `docs/research/web-agent-ui-inventory.md`, `standalone-shell-inventory.md`) |
| 앱 DB 스키마 v1 | §7 |
| `brand.json` 소비자 | §8 |
| 릴리스 도구 | §9 |
| 남은 결정 | §10 |
| 작업 순서 | §11 |
| 이슈트래커를 올리는 일 | §12 |
| 아리덱이 코어에 바라는 것(도구 호스트·계정 모델) | `../deck/docs/design-ari-deck.md` §5.4·§7 |
