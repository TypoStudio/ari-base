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

아리베이스는 **로컬 AI 에이전트와의 대화가 들어 있는 데스크톱 앱 템플릿**이다. Tauri v2(Rust) 앱 + 앱에 번들된 React/Astryx 화면으로
이루어지고, **서버가 없다**(설계서 r9). 다른 제품은 이 저장소를 **포크**해 샘플 창을 자기 창으로 바꾸고 기능을 더한다. 첫 두 사용자는
**아리덱**(Ari Deck, 아리베이스 위에 올리는 플랫폼 앱 — `../deck/docs/design-ari-deck.md`)과 **이슈트래커 데스크톱 앱**(설계서 §12)이다.

이 절은 **완성된 모습(설계 목표)** 을 적는다. 지금 무엇이 실제로 되는지는 §3 에 있다.

### 1.1 기본 앱 — 창 여섯

| 창 | 무엇 | 여는 곳 |
|---|---|---|
| **메모**(`notes`) | 샘플 앱 — 왼쪽 메모 목록과 검색, 오른쪽 마크다운 편집기(고정·지우기·자동 저장). 메모의 줄에 마우스를 올리면 줄 단추가 뜨고, 누르면 그 줄을 두고 에이전트와 이야기하는 작은 대화창이 열려 에이전트가 메모를 고친다(쓰기는 승인). 개발자가 자기 창으로 바꾸는 자리. 앱을 띄우면 이 창이 먼저 뜬다 | 실행, 트레이 "창 열기"·"메모", Dock 아이콘, 두 번째 실행, 메뉴 "메모"(⇧⌘M). 메뉴 파일 → "새 메모 탭"(⌘T)은 메모 창을 하나 더 연다 — macOS 에서는 같은 창의 탭(`notes-2`…`notes-12`, 탭 이름은 열린 메모의 제목) |
| **대화**(`agent`) | 왼쪽에 대화 목록(맨 위에 "새 대화", 상태별 묶음 — 응답 필요·실행 중·대기·종료됨), 나머지는 열린 대화 — 머리 막대(제목·상태·"세션 종료"), 기록, 그 아래에 권한 상자와 작성기(스트리밍·첨부·중단·재개). "새 대화"는 초안을 연다: 작성기 아래 줄에서 에이전트·모델·작업 폴더·사고모드·권한을 고르고, 첫 메시지를 보내면 그 선택으로 대화가 시작된다. 모양은 이슈트래커의 대화창을 따랐다(색은 테마의 것) | 메뉴 "대화"(⇧⌘A), 트레이. macOS 에서는 설정과 한 창의 탭 |
| **설정**(`settings`) | 계정·러너(감지·추가·시험), 역할·세션 기본값, 작업 폴더, 업데이트 | 메뉴(⌘,), 트레이, 러너 안내 창. macOS 에서는 대화와 한 창의 탭 |
| **러너 안내**(`guide`) | 쓸 수 있는 러너가 없을 때의 작은 창 — 러너가 무엇인지 두세 문장, "에이전트 연결하기"(설정의 AI 에이전트 절), "나중에" | 러너 없이 띄울 때(메모 창 앞에), 대화 창에서 러너 없이 "새 대화"를 누를 때 |
| **활동 로그**(`logs`) | 에이전트 호출과 앱이 한 일의 기록 | 메뉴, 트레이 |
| **확인 창**(`confirm`) | 이 컴퓨터에서만 답할 수 있는 질문(쓰기·실행 승인, bypass 계열 모드) | 런타임이 띄운다 |

**메모 창에서 에이전트는 줄 단추와 작은 대화창으로만 보인다.** 메모의 줄에 마우스를 올리면 그 줄이 색칠되고 끝에 단추가 뜬다. 단추를 누르면 작은 대화창이 열리고,
고른 줄이 메시지 앞에 인용으로 실려 에이전트가 메모 전체를 요청대로 고친다(쓰기는 그 창의 권한 상자에서 승인한다). 둘 다 베이스가 주는 것이다(§6.2).
작은 대화창의 대화는 대화 창의 목록에도 있고, 작은 창을 닫으면 거기서 이어진다. 메모 창(포크에서는 제품의 주 창)에 앱 막대, 대화 목록, 러너 설정 안내는 없다 —
그것은 에이전트 모듈의 창(대화·설정·러너 안내)에 있다. 대화와 설정은 한 창의 두 탭으로
오가고(macOS — 아래), 메모 창은 메뉴와 트레이로 연다. **쓸 수 있는 러너가 없으면** 띄울 때 러너 안내 창이 메모 창 앞에 뜬다(한 번에 하나, 막는 창이 아니다). 대화 창에서 러너 없이 "새 대화"를
누르면 다시 열리고, 러너가 쓸 수 있게 되면 스스로 닫힌다. 대화 창은 빈 상태에서 같은 안내를 보인다.

**macOS 에서 창은 탭이다.** 탭 묶음은 둘이고 서로 섞이지 않는다 — 앱의 창(메모 창과 "새 메모 탭"으로 연 메모 창들)과 에이전트 모듈의 창(대화·설정·활동 로그).
대화와 설정은 언제나 한 창의 두 탭이다: 어느 쪽을 열어도 다른 쪽이 그 뒤에 탭으로 들어온다(대화가 앞). 그래서 macOS 에서는 대화·설정 창에 앱 막대가 없고, 탭 막대와 메뉴 보기 → 다음 탭(⇧⌘])·이전 탭(⇧⌘[)으로 오간다(⌃Tab 은 쓰지 않는다 — 페이지에 키보드가 있으면 WKWebView 가 먼저 받아 한 번씩 걸러진다).
탭 닫기(⌘W)는 그 탭만 닫는다 — 대화·설정·활동 로그와 첫 메모 창은 숨겨져 다시 열면 탭으로 돌아오고, 더 연 메모 탭은 없어진다(숨긴 뒤 2초 뒤에 — 마지막에 친 글자가 저장될 시간이다). 다른 탭에서 지운 메모는 열려 있던 탭에서도 닫힌다. 메모 탭마다 같은 메모 화면이 뜨며, 한 탭에서 쓴 것은 다른 탭이 다시 읽는다(같은 메모를 두 탭에서 동시에 고치면 나중에 저장한 쪽이 남는다).
`servers` 모듈을 켠 빌드에서는 전과 같이 앱의 창이 사용자가 보고 있는 서버 창의 탭으로 열린다. 구현은 `app/src-tauri/src/shell/tabs.rs`(탭 묶음)·`app_windows.rs`.

화면은 모두 같은 **봉투 프로토콜**(앱과 화면이 주고받는 암호화된 명령·이벤트 메시지 형식. `/v1/*` 경로, 정의는 `protocol/`)로
앱 안의 에이전트 런타임과 말한다. 앱 자체 화면은 신뢰 등급 **T1** 이고 가상 origin `app://bundled` 로 붙는다. 상세: 설계서 §2, §5.1.

### 1.2 선택 모듈 — 기본 빌드에는 없다

| 모듈 | 무엇 | 켜면 더해지는 것 |
|---|---|---|
| `servers` | 홈 화면의 서버 목록, 서버 창과 탭 | 홈 창(`home.html`), 원격 서버를 탭으로 열기(에이전트는 쓸 수 없다 — T3 전), 딥 링크 |
| `standalone` | **단독버전** — 앱이 자식 프로세스로 띄우는 Node 서버(`server/`)와 그 웹(`web/`). `servers` 가 필요하다 | 단독버전 관리 화면, 신뢰 등급 **T2**(실행 중인 자기 단독버전의 origin), 그 서버의 도구(MCP), 패키지 도구 |

`brand.json` 의 `modules` 가 켤 모듈을 적고(§6.1), 그 목록이 Cargo 기능·화면 빌드·권한 파일을 함께 정한다(§5.5). **끈 모듈은 빌드에 들어가지 않는다** —
명령이 등록되지 않고, 권한이 주어지지 않고, 화면이 빌드되지 않고, T2 판정이 없고, 자식 서버를 띄우는 코드가 없다. 나중에 서버 제품으로 배포했을 때의
원격 서버 화면(**T3**, 서버가 계정을 인증한 뒤)은 이음매만 있다(I1).

### 1.3 아리베이스가 주는 것과 제품이 가져올 것

| 아리베이스가 준다 | 제품이 만든다 |
|---|---|
| 에이전트 대화(F1) — **러너**(대화를 실제로 실행하는 에이전트 프로그램 또는 API: Claude Code·Codex·Gemini CLI·ACP, 그리고 API 키·ollama·lmstudio 같은 HTTP 러너) 연결, 스트리밍, 첨부, 권한 상자(도구 승인), 중단·재개. 화면의 글 한 줄에서 에이전트를 부르는 줄 단추와 작은 대화창(§6.2) | 자기 기능 — 도메인 모듈·화면 명령·도구·창 하나씩(§6.2) |
| 에이전트 설정(F2) — **계정 모델**(구독·종량·로컬, 같은 서비스 여러 계정), 러너 감지·테스트·모델 목록, 세션 기본값 | 에이전트가 쓸 **도구** 몇 개(앱 안의 도구 호스트에) |
| 창(F3) — 창 위치·확대/축소·트레이·메뉴 | 대화에 붙일 `context`(자기 도메인 객체)와 역할 지침 `instructions` |
| 에이전트 → 앱(F5) — 대화 중 에이전트가 앱 기능을 도구로 호출(쓰기는 승인을 받는다) | 앱 → 에이전트 작업(F6)에 쓸 프롬프트와 결과 스키마 |
| 앱 → 에이전트(F6) — 화면이 에이전트에게 일회성 작업을 맡김(`agent.ask`·`askJson`) | 제품 식별자와 켤 모듈 — `brand.json` |
| 저장소(봉인된 SQLite), 자동 업데이트·서명·릴리스 도구 | |
| 샘플(F4) — 메모 앱 하나(목록·검색·마크다운 편집)와, 메모의 줄에서 에이전트를 불러 메모를 고치는 것(줄 단추·작은 대화창)으로 네 조각과 F5 를 시연. 묻기(F6)는 확장점만(§6.3) | |
| 선택 모듈 — 서버 목록(`servers`), 단독버전 서버 골격(`standalone`) | |

예 — "AI 를 이용한 개발 테스트" 앱(과제를 내고, 응시자가 AI 와 대화하며 목표물을 만들고, 결과를 채점):

| 기능 | 제품이 만드는 것 | 아리베이스가 주는 것 |
|---|---|---|
| 과제 내기 | `assignments` 도메인 모듈·화면 명령·창 | 저장소·창 |
| AI 와 대화하며 목표물 만들기 | 도구 `get_assignment`·`save_goal`, 과제별 `instructions` | 대화 창, `context{kind:'assignment'}`, 도구 연결, 작업 폴더·권한 상자 |
| 채점 | 채점 기준 프롬프트·점수 스키마 | `agent.transcript` + `agent.askJson` |
| 러너 고르기 | 없음 | 에이전트 설정(F2) |

한계: 로컬 에이전트가 낸 점수는 사용자 컴퓨터에서 나온다. 점수가 평가 근거라면 채점은 서버가 자기 모델 키로 해야 한다(설계서 §5.5).

**비목표**: 코어에 특정 제품의 낱말(이슈·프로젝트·조직·트리거)이나 전용 자리를 들이지 않는다. 제품 고유의 것은 기능 모듈·`context`·`instructions` 로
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
| 단독버전 | 선택 모듈 `standalone` — 앱이 자식 프로세스로 띄우는 내장 서버(`server/`)와 그 화면(`web/`). 기본 빌드에는 없다 |
| 실행 계약 | (`standalone`) 앱과 단독버전 서버 사이의 약속 — stdout JSON 이벤트(`progress/ready/error/stopped`), stdin `stop`, 종료 코드, 잠금 파일 등. `server/README.md` "실행 계약" |
| 러너 | 대화를 실제로 실행하는 에이전트 프로그램·API. 코드와 이 문서의 낱말이고, **화면에서는 "에이전트"**(설정에서는 "AI 에이전트")라고 쓴다. **MCP 러너**(claude·codex·gemini CLI — 도구를 MCP 로 받는다)와 **HTTP 러너**(API 키·ollama 등 — 코어의 도구 루프가 도구를 부른다) |
| origin | 웹 출처 `scheme://host:port`. 신뢰·저장의 단위 |
| T1·T2·T3 | 화면의 신뢰 등급 — T1 앱 자체 화면(§1.1), T2 자기 단독버전(§1.2, `standalone`), T3 원격 서버(이음매만) |
| `ToolHost` | "도구 목록 + 호출" 인터페이스. MCP 러너와 HTTP 러너가 같은 도구를 쓰게 한다(설계서 §4.4). 구현은 앱 안의 도구 호스트 `AppToolHost`(기본)와 단독버전 서버의 MCP 클라이언트(`standalone`) |
| `AppToolHost` | 앱 안에 사는 도구의 호스트(`runtime/toolhost/app.rs`). 기능 모듈이 `AppTool` 목록을 내고, 앱 자체 화면의 대화가 이 호스트를 받는다 |
| `mcp_proxy` | 앱 안의 루프백 MCP 끝점. 세션마다 `http://127.0.0.1:<port>/mcp/<cap>` 를 주고, CLI 러너의 `tools/list`·`tools/call` 을 도구 게이트에서 답한다(대화의 도구 호스트로) |
| `context` | 대화에 붙이는 불투명한 도메인 정보 `{ kind, id, title?, meta? }`. 런타임은 해석하지 않는다 |
| 줄 단추 | 글의 줄에 마우스를 올리면 그 줄 끝에 뜨는 단추(`AgentLineButton`). 누르면 그 줄을 두고 작은 대화창이 열린다 |
| 작은 대화창 | 앱 화면 위에 뜨는 작은 대화(`AgentMiniChat`) — 화면의 한 가지(메모 하나)에 대한 보통 대화이고 막는 창이 아니다 |
| 선택 모듈 | `brand.json` `modules` 로 켜는 부가 기능 — `servers`·`standalone`(같은 이름의 Cargo 기능). 끈 모듈은 빌드에 들어가지 않는다(§1.2). `jobs`·`git` 은 I4 |
| P0~P8 | 아리베이스 작업 단계(설계서 §11). I1~I6 은 그 뒤 이슈트래커를 아리베이스 위로 옮기는 단계(설계서 §12.6) |

---

## 3. 지금 상태 — ★ 단계마다 이 절만 고친다

> **기준일 2026-11-19. 단계: P9(앱 우선, 설계서 r9) 끝남 — 기본 앱은 서버 없이 메모·대화·설정 창으로 뜨고, 서버 목록·단독버전은 선택 모듈이다. P4·P3 검증 조치·P8 이름 정리 끝남. 다음은 P5·P7 의 남은 것(§3.5). 실제 창에서 하는 확인(§3.4)은 사람을 기다린다.**
> 출발점 코드를 이슈트래커 저장소에서 복사해 왔고, 제품 식별자가 `brand.json` 에서 나온다.
> P1 에서 이슈트래커 고유 기능(작업·트리거, 원격 중계·공유, git·작업 도구, 트래커 도우미, 사이트 위젯·OAuth 창)을 지웠다.
> P2 에서 신뢰 모델을 T1(번들 화면)·T2(자기 단독버전)로 바꾸고 페어링·기기 등록·임대·연결 해제를 지웠으며, 권한 상자(보안성 검토 S-01)를 CLI 러너 대화에 넣었다.
> P3 에서 프로토콜을 v2 로 올리고(명령 33·이벤트 13, `context`·`instructions`, `workspace.register-root{key}`, 헤더 `x-agent-session`), 저장소를 새 파일 `agent.sqlite3` 으로 다시 시작했고, 작업 폴더를 `(origin, key)` 로 나눴다.
> P4 에서 도구 호스트와 게이트(MCP 프록시와 HTTP 도구 루프가 함께 쓰는 강제 지점 하나), HTTP 러너의 도구 루프(Anthropic·OpenAI 호환·Ollama 방언), 단발 러너의 대화, 경로마다의 `instructions` 적용, `agent.ask`(`runners.ask`, agent-client 의 `askJson`·`transcript`), 계정 모델(계정·봉인된 비밀·사용량 장부·설정 창의 계정 명령)을 넣었다. 알아 둘 동작 변화는 §3.1 표 아래에 있다.
> P6 화면 전환: 앱은 React + Astryx 여섯 페이지를 쓴다. 설정 창의 계정·러너·역할·작업 폴더 설정은 P4 와 함께 실제 명령에 이어졌고, 저장소 초기화만 아직 쓸 수 없다고 표시하고 IPC 를 보내지 않는다. 실제 앱의 첫 실행은 사람이 확인한다(§3.4).
> P4 뒤에 P3 독립 검증이 찾은 것(보안성 검토 S-41~S-47)을 닫았다 — S-47 은 참고 항목이라 결정을 기다린다. P8 의 마지막인 이름 정리도 끝나 `yarn check:brand` 가 이유를 적은 허용 목록 밖의 템플릿·앞 제품 이름을 찾지 못한다(§3.3).
> P7 의 서버 쪽이 먼저 들어왔다 — `server/` 를 다시 썼고(Postgres 없음, 메모 예제, `/api/mcp`), 앱의 단독버전 쪽을 거기에 맞췄고, 패키지를 이 저장소에서 빌드한다. 도구 연결은 P4 가 했고 사람 확인은 남았다(§3.4). 테스트는 초록이다.
> r10(같은 날, 설계서 r10): 샘플의 핵심 기능은 메모와, 에이전트로 메모를 고치는 것이다 — 메모의 줄에 뜨는 줄 단추와 그것이 여는 작은 대화창(둘 다 `@ari/agent-ui` 가 준다)을 메모 창에 넣었고, 메모 창은 대화·설정 창처럼 T1 으로 붙는다(권한 `NOTES`·`AGENT_LOCAL`·`UI_BOOT` 와 링크 열기). 실제 창에서의 확인은 사람을 기다린다(§3.4 의 5).
> r9 다듬기(같은 날): 메모 창에서 에이전트 쪽 것(대화 시작·요약 단추, 앱 막대, 러너 안내, 에이전트 연결)을 뺐다 — 이 가운데 에이전트 연결은 r10 이 되돌렸다. 러너 안내는 작은 창 `guide` 하나가 되었다(띄울 때·대화 창에서 러너 없이 새 대화를 누를 때). 메모 샘플은 목록·검색·고정·마크다운 편집(Astryx 리치 에디터 — 처음의 CodeMirror 6 원문 편집에서 같은 날 바꿨다)의 작은 앱이 되었고(스키마 v4 가 `pinned` 를 더한다), 도구는 다섯(쓰기 둘은 승인). 메뉴에 메모 ⇧⌘M·대화 ⇧⌘A. 화면 바탕은 회색 캔버스, 카드·패널은 surface. 화면 번들 `api` 6.
> P9(앱 우선): 메모 예제를 앱 안으로 옮겼고(봉인된 `notes` 표·화면 명령·앱 안의 도구 호스트·메모 창), 기본 창 다섯과 첫 실행 안내를 넣었고, `servers`·`standalone` 을 `brand.json` `modules` → Cargo 기능 뒤로 보냈다. 끈 모듈의 명령·권한·화면은 빌드에 없다. 러너 감지는 루프백의 키가 필요한 서버(127.0.0.1:8317 의 로컬 API 프록시)를 "찾음 — 키가 필요합니다"로 낸다. 두 구성(기본·모든 모듈)이 각각 `yarn verify`·`yarn verify:all-modules` 로 초록이다.

### 3.1 지금 되는 것 / 안 되는 것

| 항목 | 지금 | 언제 |
|---|---|---|
| 프로토콜 fixture 검사 `yarn check-fixtures` | **된다** — `OK 46 fixtures, 46 message types, 11 variants`(프로토콜 **v2**, 명령 33·이벤트 13). P4 는 v2 에 선택 필드·거절 코드·기능표 행(`tools`·`accounts`, `instructions` 는 `direct`)을 더했고, P9 는 `runners.probe` 답의 선택 필드 `needsKey` 를 더했다. 버전은 그대로다. 계약은 `protocol/README.md`, AG-UI 대응표는 `docs/protocol-ag-ui-mapping.md` | P4·P9 |
| 봉투 벡터 | **된다** — `app/spike/crypto/vectors.json`(v1, 바이트 그대로)과 v2 봉투 사례 8개 `vectors-v2.json`. `node app/spike/crypto/gen-v2-envelope-cases.mjs --check` 가 v1 을 재현한 뒤 v2 파일을 대조한다. Rust·TS 테스트가 두 파일을 다 재현한다 | P3 |
| agent-client 테스트 `yarn test:relay` | **된다** — 20 파일, 430 통과·건너뜀 0. 대상은 `src/{relay,transport,stores,ask}/**/*.test.ts`. 컴퓨터가 바쁘면 시간에 기대는 테스트가 가끔 하나 실패한다 — 다시 돌리면 지나간다 | P9 |
| agent-client 타입 검사 `yarn workspace @ari/agent-client type-check` | **된다** — `tsc` 오류 0. 패키지 진입점은 `@ari/agent-client`(`src/index.ts`)와 시험용 `@ari/agent-client/testing`(`DeviceDouble`·`FakeAgentTransport`·`FakeTarget`) | P5 |
| Rust 테스트 `cargo test --no-fail-fast` (`app/src-tauri`) | **된다** — 기본 구성 **1,094** 통과·0 실패·0 무시, 모든 모듈 구성(`ARI_MODULES=all … --features standalone`) **1,301** 통과·0 실패(r9 다듬기 뒤. `servers` 만 켠 구성은 그 전 1,157 — 다시 세지 않았다). 세 구성 모두 `cargo check --all-targets` 경고 0(경고는 `CARGO_TERM_COLOR=never` 로 센다). 기본 구성의 수가 적은 것은 서버 창·단독버전의 테스트가 그 모듈 뒤로 갔기 때문이다. `standalone` 의 실제 서버 시험은 `server/` 에 `npm ci --ignore-scripts` 가 되어 있어야 돈다. 앱을 띄우지 않고 macOS 에서 돌렸다 | P9 |
| Windows 빌드 | 확인하지 못했다 — P1·P2·P7 을 한 컴퓨터에 Windows 대상이 없었다. P1·P2 는 `#[cfg(windows)]` 블록을 건드리지 않았다. P7 통합은 Windows 전용 코드를 지웠다 — `standalone/vc_runtime_win.rs`(파일째), `standalone/vc_runtime.rs` 의 Windows 블록, `standalone/commands.rs` 의 `#[cfg(windows)]`/`#[cfg(not(windows))]` `runtime_step` 둘, `Cargo.toml` 의 `windows` 크레이트 기능 목록(지금은 기능 없이 `windows = "0.62"`, `shell/content_filter.rs` 가 `windows::core::PWSTR` 만 쓴다). `standalone/server.rs` 의 `creation_flags` 블록은 그대로다 | 다음 Windows 빌드 때 — 기능 목록부터 본다 |
| 스크립트 테스트 | **된다** — 모듈 풀이 4, 버전 스크립트 17, 릴리스 대상·화면 페이지 집합 검사 85, 프로덕션 React 부팅 사례 6. 앱 화면 `yarn --cwd app test` 177 통과(마크다운 왕복 말뭉치 43개 포함) | P9 |
| Astryx 확인 페이지 | 별도 P0 시험대를 삭제하고 실제 React 화면과 `yarn --cwd app gallery` 로 대체했습니다. 갤러리는 프로덕션 빌드에 들어가지 않습니다 | P6 |
| `brand.json` | **읽는다** — Rust 상수(`build.rs` → `BRAND_*` → `env!`), `tauri.conf.json`(`yarn gen:tauri-conf` 로 생성), 릴리스 스크립트(`jq` 로 `updateRepo`), `server/start.js`(manifest 경로의 `slug`), `server/scripts/build-package.sh`(패키지·archive 이름). 화면도 Vite define 과 HTML 변환으로 읽습니다. 포크 검사도 여기서 한다(§6.1). `accounts.managedLogin`(구독 로그인을 여는 CLI 종류)은 빈 목록으로 나간다. 딥 링크 처리도 `deepLinkScheme` 을 따른다 | 화면 P6, 전체 확인 P8 — `yarn check:brand` 통과(§3.3) |
| 앱 실행 | **된다** — 맨 위 두 조건을 지킨다 | |
| 앱 번들 화면 | `app/src/` 의 React 19 + Astryx. 기본 빌드는 `notes`·`agent`·`settings`·`logs`·`confirm`·`guide` 여섯 HTML(`servers` 는 `home`, `standalone` 은 `standalone` 을 더한다 — `scripts/modules.mjs`). 대화·설정 창에 앱 막대(`open_app_window`), 대화 창 빈 상태의 러너 안내(`RunnerGuide`). 대화 창(`screens/Agent.tsx`)은 쪽 제목 없이 창을 채운다 — 왼쪽 280px 대화 목록(`SessionList`)과 열린 대화(`AgentChatWindow`: 머리 막대, 기록, 바닥의 알림·권한 상자·작성기). 새 대화는 초안이다 — 화면만의 상태이고 앱에는 아무것도 가지 않는다. 첫 메시지를 보낼 때 `start`(고른 에이전트·모델·작업 폴더·권한, 고르지 않은 것은 비운다) → 사고모드를 골랐으면 `setEffort` → 붙인 파일이 있으면 `stageFile` → `send` 를 차례로 부르고, 시작한 뒤에 실패하면 그 메시지를 그 대화의 것으로 남겨 둔다 — 그 대화를 열면 글과 이미 올린 파일(다시 올리지 않는다)이 입력 상자에 돌아와 있고, 다시 보내도 대화를 하나 더 시작하지 않는다. 보내는 사이에 사용자가 다른 대화로 갔으면 창은 그 자리에 둔다. 쓰다 만 초안(글과 파일)은 다른 대화를 보고 와도 남아 있다(프로토콜은 그대로다), 러너 안내 창(`Guide` — `runner_guide_status`·`runner_guide_close`·`open_app_window` 만). 메모 창은 `NOTES`·`AGENT_LOCAL`·`UI_BOOT` 와 http(s) 링크 열기를 받는다(줄 단추가 여는 작은 대화창의 것 — `APP_NAV`·이벤트는 없다). 바탕은 테마의 body 색(회색), 카드·패널은 surface 색. UI API 는 6. 확인 창은 확인 명령 둘과 boot 만 받는다. 설정 창은 설정 기능 열한 개를 v2 명령에, 계정 기능을 Tauri 명령 여덟 개(`accounts_*`)에 잇는다. 저장소 초기화만 아직 없다 | P6·P9 |
| 단독버전 서버 `server/`(선택 모듈 `standalone`) | **된다**(모듈을 켠 구성) — Node 하나, `node:sqlite`, 실행 의존성 없음. `server/` 에서 `npm test` 37 통과. 앱과의 실행 계약: 첫 실행 폼·계정이 없고(`ready` 는 origin 과 실행 정보만), 설치된 패키지는 앱과 함께 뜬다. 토큰은 앱이 서버를 띄울 때마다 새로 만든 비밀로 서명하고 15분 가며 `aud` 가 창 `web`·도구 호스트 `mcp` 로 나뉜다. 창은 401 을 받으면 `standalone_renew_login` 으로 새 토큰을 받는다. 정적 파일 CSP 는 `style-src 'self' 'unsafe-inline'` 을 더했다(Astryx 의 `<style>`, 스크립트는 `'self'` 만). 패키지: `server/scripts/build-package.sh`(macOS, 서명은 키가 있을 때만), `node server/scripts/run-package.mjs --pkg …` 로 실행 계약 확인 — darwin-arm64 는 압축 26.9 MB, 풀면 140.8 MB(대부분 Node), `web/dist` 를 넣으면 27.2 MB | 공개 릴리스는 P8 |
| 상태 스토어 `packages/agent-client/src/stores` | **있다** — 프레임워크 무관 TS(`subscribe`/`getSnapshot`). 대상(앱 창 연결·다시 붙기·기능표·진단 수치), 세션(목록·실시간 갱신·기록 복원과 이전 기록 넘기기·보낸 말풍선 되돌리기·권한 상자 sent/pending·앱에 없는 대화 표시), 묻기(`runners.ask` 위의 `ask`·`askJson` — 스키마 검사와 1회 재요청, `transcript` — 기존 읽기 경로를 넘기며 턴으로 접는다), 알림. 기본 러너는 클라이언트가 고르지 않고 앱이 역할 기본값으로 정한다 | P5·P4 |
| 대화 UI 패키지 `packages/agent-ui` | **있다** — 컴포넌트에 더해 스토어를 읽는 훅(`useSessions`·`useConversation`·`useTarget`·`useAsk`·`useToasts`)과 뷰 모델 변환, 화면이 쓰는 에이전트 쪽 인터페이스 `AgentSide` 와 그 구현 `createStoreAgent`(스토어 위)·`@ari/agent-ui/fake`(메모리 — 대화가 가리키는 메모를 `read_note` → 승인 → `update_note` 로 고치는 흐름도 흉내 낸다). 줄 단추 `AgentLineButton` 과 작은 대화창 `AgentMiniChat` 도 이 패키지에 있다(§6.2). `yarn workspace @ari/agent-ui test` 209 통과, `tsc` 0 | |
| 웹 `web/`(선택 모듈 `standalone`) | **된다**(모듈을 켠 구성) — 앱 창에서는 대시보드 타일·러너 상태·세션 목록·대화 화면·메모에서 대화 시작(`context`·`instructions`)·도구 호출 뒤 메모 목록 갱신·요약(`askJson`)이 실제 스토어로 돈다. 일반 브라우저에서는 "앱에서 여십시오" 안내. `yarn test:web` 34 통과(실제 어댑터를 창 IPC 와 `DeviceDouble` 로 끝까지 도는 테스트 5개 포함), `tsc` 0. 설정 창 열기는 서버 화면이 부를 명령이 아직 없어 거절된다 | 사람 확인은 P7 |
| 신뢰 모델 T1·T2 | **있다** — 판정은 `shell/agent_window.rs` `decide` 하나. T1: 번들 화면(창 `notes` 와 그 탭 `notes-2`…·`agent`·`settings`, `servers` 를 켜면 서버 창도)은 가상 origin `app://bundled` 로 붙는다. T2(`standalone` 을 켠 빌드만 — 끈 빌드에는 `Trust::Standalone` 이 없다): 서버 창의 origin 이 실행 중인 단독버전 자식의 origin 과 정확히 같을 때만. 그 밖(원격 서버 포함)은 `not_trusted`. 자동 테스트 `tests/trust_attach.rs` 가 T1(모든 구성)·T2(`standalone`) 각각 창 중계로 세션을 열고 `conversation.start` 까지 보낸다 | T3(원격 서버)는 이음매만 — I1 |
| 권한 상자(보안성 검토 S-01) | **있다** — 페이지 혼자 승인하는 것은 질문(`AskUserQuestion`)과 `TodoWrite` 뿐이다. 다른 도구 승인과 편집 단계 모드는 대화마다 한 번 이 컴퓨터의 확인 창에서 허락받아야 하고(앱 자체 화면 T1 은 처음부터 허락된 것으로 본다), `bypassPermissions`·`dontAsk`·`auto` 같은 모드는 어느 화면이든 확인 창이 묻는다. 허락은 앱을 끝낼 때까지 그 대화에만 있다. 실행 중인 claude 대화를 bypass 계열로 바꾸면 다음 메시지에서 프로세스를 다시 띄운다. 거절한 뒤 60초는 같은 화면이 다시 묻지 못한다. P4 부터 bypass 계열 허락은 확인 창이 이름을 보여 준 모드 하나에 묶이고(다른 bypass 모드는 다시 묻고, 더 안전한 모드로 바꾸면 끝난다), 앱 도구의 쓰기 승인(게이트)과 묻지 못하는 단발 CLI 에도 같은 규칙이 걸린다. 중단·중지·삭제는 기다리던 도구 승인을 취소한다 | P2·P4 |
| `context`·`instructions` | **받는다** — `conversation.start` 의 `context`(`{ kind, id, title?, meta? }`, meta 8 KiB 까지)와 `instructions`(32 KiB 까지)를 디코드에서 검사해 `conversations.context_blob` 에 봉인하고 스냅샷·목록에 `context` 를 돌려준다. `instructions` 는 작업 폴더의 `extraPrompt` 뒤에 붙어 경로마다 적용된다 — claude 는 `--append-system-prompt-file`(0600 파일, 실행마다), codex 는 `developerInstructions`, gemini(ACP)와 stdin·파일로 프롬프트를 받는 단발 CLI 는 첫 프롬프트 앞의 고정 틀, HTTP 러너는 시스템 글. 프롬프트를 argv 로만 받는 단발 CLI(`antigravity`·`cursor-agent`·`q`·`plandex`·`gptme`·사용자 템플릿)는 argv 에 싣지 않으려고 `instructions_unsupported` 로 거절한다(확인 창보다 먼저). 저장된 지시를 읽지 못하면 재개·재실행은 거절되고 단발 CLI·HTTP 턴은 실패하며, 어느 쪽도 아무것도 띄우거나 묻지 않는다(지시 없이 계속하지 않는다). 기능표의 `instructions` 행은 `direct` | P4 |
| 도구 호스트·게이트 | **있다** — `ToolHost` 하나(목록·호출), 구현 둘: 앱 안의 도구 호스트 `AppToolHost`(`runtime/toolhost/app.rs`, 기본 — 메모의 `list_notes`·`search_notes`·`read_note`·`add_note`·`update_note`)와 `{origin}/api/mcp` 에 고정된 MCP 클라이언트(`standalone`). 대화의 호스트는 앱이 origin 으로 정한다 — 앱 자체 화면은 앱 안의 호스트, (`standalone`) 실행 중인 단독버전 자신의 화면은 그 서버의 도구, 그 밖은 없음. 두 길(MCP 러너의 `mcp_proxy`, HTTP 러너의 도구 루프)이 게이트 하나를 거친다: 이름을 목록과 대조하고, 인자를 스키마로 검사하고, 한도(인자 64 KiB, 턴당 24번, 결과 64 KiB, 도구 하나 60초)를 걸고, 읽기 전용이 아닌 도구는 권한 상자로 승인을 받는다 — 앱 안의 도구도 같다 | P4·P9 |
| HTTP 러너의 도구 루프 | **있다** — 새로 썼다(`runtime/toolloop.rs`). Anthropic·OpenAI 호환·Ollama 세 방언을 스트리밍하고, 호출은 네이티브 tool-call 필드에서만 읽는다. 도구: Anthropic 은 그 회사의 API 주소일 때 늘(다른 기본 주소 — 루프백 프록시 등 — 는 계정의 도구 스위치를 켰을 때만, P9), Ollama·LM Studio 는 모델마다 서버에 물어서, 다른 OpenAI 호환 서버는 계정의 도구 스위치를 켰을 때만. 한 단계 8번·12단계. 대화의 모델 이력은 봉인된 `model_messages` 표에 둔다 | P4 |
| 단발 러너의 대화 | **있다** — 상주 세션 프로토콜이 없는 러너(HTTP 러너와 claude·codex·gemini 밖의 CLI)도 같은 `conversation.*` 로 대화한다. 모델을 고르지 않고("기본 모델") 시작한 HTTP 대화는 그 에이전트의 모델 목록 첫 번째를 요청에 적는다(`agent.ask` 와 같다) — 목록도 비어 있으면 요청을 보내지 않고 `model_not_allowed` 로 끝난다. 대화 도중의 모델 변경(`conversation.set-model`)은 시작 기록에 남아 다음 턴부터 쓰인다 — 화면은 상주 세션이 없는 대화(HTTP 에이전트·단발 CLI)와 claude 의 대화에 모델 고르기를 내고, ACP·codex 대화에는 내지 않는다. 사고모드는 HTTP 에이전트에 없다(도구 루프가 thinking 을 쓰지 않는다 — P4 의 결정). 턴을 시작하지 않는 명령(`set-model`·`set-mode`)이 시작 기록을 바꾸며 내보내는 스냅숏은 그 명령의 `command.accepted` 를 빼고 상태를 정한다(`conversations::snapshot_between_turns`) — 그러지 않으면 페이지가 그 대화를 끝나지 않는 "작업 중"으로 보였다. 제목이 없는 대화는 첫 질문이 이름을 준다: 첫 줄의 앞 20자(더 있으면 `…`)를 시작 기록의 제목으로 적고 스냅숏으로 알린다. 시작할 때 준 제목이나 `context` 의 제목이 있으면 그대로 둔다. 묻지 못하고 행동하는 단발 CLI(지금은 단발 CLI 프리셋 전부와 `custom`)는 시작과 프롬프트마다 이 컴퓨터의 확인 창이 허락해야 돌고, 허락이 없으면 실행 지점에서 다시 거절한다. 중지·삭제·시간 초과·버려진 턴은 CLI 의 프로세스 그룹을 끝내고 턴 폴더를 지운다. 앱이 뜰 때 origin 마다 `scratch/` 를 비운다 | P4 |
| `agent.ask`·`askJson`·`transcript` | **있다** — 선로는 `runners.ask` 그대로. 도구를 끌 수 있는 러너(claude 와 HTTP 러너)만 받고, claude 는 도구·MCP 서버 없이 앱이 정한 argv 로, 프롬프트는 stdin 으로, 앱이 지은 0700 폴더에서 돈다. `runnerId` 가 없으면 역할 기본값(`work` → `chat` → `defaultRunnerId`). 한도: 질문 48 KiB(루프백 전송에서는 64 KiB 본문 한도 때문에 실제로 ASCII 약 47 KiB), 답 1 MiB(넘으면 자르고 `truncated`), origin 마다 동시 2개·분당 30개(`ask_busy`), 묻기마다 사용량 장부 한 줄. HTTP 묻기는 도구를 싣지 않고 첨부를 받지 않는다. `askJson`·`transcript` 는 agent-client 안에서만 돈다 | P4 |
| 계정 모델 | **있다** — 계정은 러너 기록(`runners.json` 형식 2)이고 과금 종류(구독·종량·로컬)는 끌어낸다. 설정 창의 Tauri 명령 열네 개: `accounts_{add, sign_in, cancel_sign_in, status, remove, set_tools, set_prices, models, set_models, set_defaults, env, set_env, test, usage}` — `models` 는 그 계정이 받을 수 있는 모델(서버의 목록, CLI 의 답, claude 는 문서에 있는 별칭 `fable`·`opus`·`sonnet`·`haiku`)을 읽고 `set_models` 는 대화에 내놓을 모델 목록을 통째로 바꾼다(설정 창의 "모델 선택" — 줄의 단추. 목록 위의 "전체 선택"·"전체 해제"로 한꺼번에 고르고 푼다). 찾은 것을 자동 추가하면 모델이 비어 있을 때 받을 수 있는 모델로 채운다. `set_defaults` 는 CLI 에이전트의 새 대화가 시작하는 사고모드·권한(모델 선택 창 맨 위의 "기본 사고모드"·"기본 권한" — CLI 에이전트의 창 제목은 "모델 · 사고모드 · 권한"이다. 비우면 CLI 기본값, 값은 모델 이름처럼 `-` 로 시작하거나 제어 문자가 있으면 거절. HTTP 에이전트에는 없다)을, `env` 는 CLI 에이전트의 환경변수 이름만 읽고(값은 창에 돌아오지 않는다) `set_env` 는 환경변수를 통째로 바꾼다(줄의 더보기 → "환경변수 편집". 값을 비운 줄은 저장된 값을 유지, 32개까지, 이름은 영문 대문자·숫자·밑줄, 값은 한 줄. 이름의 판정은 러너 저장과 같다 — API 키 모양(`…_API_KEY`·`…_AUTH_TOKEN`·`…_API_TOKEN`)은 그대로 받고, 그 밖은 이 컴퓨터의 확인 창에서 묻고, `PATH`·`NODE_OPTIONS`·`LD_*`·설정 폴더 변수는 거절. 관리 계정은 키 모양의 이름만 받는다. 지운 변수의 비밀 값은 저장이 끝난 뒤에 지운다. 두 명령 모두 값을 창에 돌려주지 않는다). `test` 는 그 에이전트의 프로그램이 한 말을 그대로 돌려준다(`runners.test` 는 페이지에 고정 문구만 준다). 추가 창은 열릴 때 이 컴퓨터를 한 번 찾아보고, 수동 추가는 앱이 아는 HTTP 종류 열둘을 모두 낸다. 새 대화의 기본 에이전트는 "역할별 기본값"의 대화 역할이 먼저다. 첫 에이전트를 추가하면 대화 창을 여는 안내가 뜬다. 설정 창에서 만든 CLI 계정은 관리 계정이다 — 앱 데이터 아래 0700 설정 폴더로 띄우고 앱 소유 파일을 실행마다 템플릿으로 다시 쓰며, 페이지가 바꾸거나 지울 수 없다(`account_native_only`). 같은 서비스의 계정 여럿은 러너 여럿이다. 비밀 값은 `agent.sqlite3` 의 봉인된 `secrets` 행에 두고, 키체인 항목에는 데이터베이스를 여는 데 필요한 셋만 둔다. 사용량은 턴·묻기마다 `usage` 표에 쌓이고(날짜는 UTC), 비용은 러너가 알려 주거나 사용자가 가격을 넣었을 때만 보인다. 설정 폴더 변수(`CLAUDE_CONFIG_DIR`·`CODEX_HOME`·`HOME`·`XDG_*` 등)는 어느 러너 env 에서도 거부한다. Gemini 로그인은 없다(CLI 에 로그인 명령이 없다) | 구독 로그인은 약관 확인 뒤 |
| 대화의 실행 경로 | `conversation.start` 때 러너로 한 번 정한다(`sessions::start_conversation`) — 상주 세션 프로토콜이 있는 러너는 상주(`resident`), 없으면 프롬프트마다 모델을 한 번 부르는 단발(`oneshot`). `conversations.run_path` 에 남고, 저장된 경로와 러너가 어긋나면 `runner_changed`. 단발 HTTP 턴은 도구 루프를 돌고 단발 CLI 턴은 앱의 도구가 없다. 빠른대화(트래커 도구 루프·제안·이동)는 지웠다 | P4 |
| 저장소 | 새 파일 `agent.sqlite3`(스키마 v4 — P4 가 v1 위에 `model_messages`·`usage`·`secrets` 표를, P9 가 메모의 `notes` 표를, r9 다듬기가 `notes.pinned` 를 더하는 이주 하나씩), origin 별 폴더는 `origins/`. 모든 표가 `origin` 으로 시작하고 봉인 열의 AAD 에 표·열·기본 키가 들어간다. 데이터베이스는 있는데 키체인에 키가 없으면 새 키를 만들지 않고 저장소를 열지 않는다(로그에 이유, 복구는 파일을 지우는 것). P3 전 빌드를 돌린 개발 컴퓨터의 `relay.sqlite3*`·`deployments/` 는 읽지 않는다 — 지워도 된다 | 재설정 버튼은 아직 없다 |
| 작업 폴더 | `workspace.register-root{key}` 하나로 등록한다 — 제목을 앱이 쓰는 폴더 선택 창이 뜨고(한 번에 하나), 고른 폴더는 그 origin 의 `key` 아래에만 등록된다. 다른 origin 은 그 폴더를 쓸 수 없다. 기본 폴더는 앱 자체 화면·단독버전만 쓴다. 폴더는 대화를 시작·재개·재실행할 때마다 다시 판정하고, 등록 뒤 심볼릭 링크로 바뀐 폴더는 거절한다 — 설정한 기본 폴더와 임시 작업 폴더도 같다. 홈·그 조상·홈을 다른 이름으로 품은 폴더(`/System/Volumes/Data`)·표준 폴더(파일 신원으로)·홈의 점 폴더·`~/Library`·앱 데이터 폴더·시스템 폴더(`/private/etc` 같은 정규 경로 포함)는 고를 수 없다. CLI 기록 목록(`workspace.cli-sessions`)은 기록 줄의 `cwd` 가 그 작업 폴더인 것만 낸다. `projects.json` 과 `workspace.pick-folder` 는 없다 | |
| 평문 사본 | CLI 원문 흐름(`stream.jsonl`)은 디스크에 쓰지 않는다 — 대화 기록은 봉인된 `events` 표다. 단발 턴의 출력은 턴마다 만든 폴더에 두고 끝나면(버려지거나 시간이 지나도) 지운다. 첨부 원본은 평문이고(러너가 경로로 연다) 대화를 지우면 함께 지운다. 첨부 파일 이름은 ID 의 SHA-256, 한도는 대화마다(10개·100 MiB)와 origin 마다(200개·500 MiB, 동시에 와도 넘지 않는다). 대화를 지우면 그 대화의 명령 기록(결과 본문)도 지우고, 제어 봉투의 기록·이벤트와 대화가 없어진 기록은 하루 뒤 앱이 뜰 때 지운다(`protocol/README.md` §3.5) 메모(P9)는 봉인된 `notes.note_blob` 에만 있고 검색도 메모리에서 한다(평문 색인 없음) — 다만 에이전트에게 보낸 메모(`list_notes`·`read_note` 결과)는 러너의 몫이다: CLI 러너는 자기 기록을 자기 폴더에 평문으로 남기고, HTTP 러너의 서버는 그 글을 받는다 | 첨부 원본은 남은 것(보안성 검토 S-18) |
| 메모 예제 | **있다**(P9, 앱 안, r9 다듬기) — 메모 창 `notes.html`: 왼쪽 목록(고정 먼저, 그다음 마지막으로 고친 순)·검색(제목·본문, 낱말마다, 대소문자 무시, 한글), 오른쪽 제목과 편집기(Astryx 리치 에디터 `@astryxdesign/richtext`, Lexical — 서식이 보이는 편집과 서식 막대, 저장은 마크다운. 열기만 한 메모는 쓰지 않고 말뭉치 43개가 그대로 돌아온다. 고친 문단만 편집기의 마크다운으로 다시 쓰인다 — 그 문단의 줄바꿈이 이어지고 참조식 링크 `[글][이름]` 은 글자로 남는다. 밑줄처럼 마크다운에 없는 서식은 두지 않는다. 원시 HTML 은 글자로 보이고 실행되지 않으며, 링크는 눌러도 따라가지 않고, 그림은 원문 글로 보이고 받지 않는다), 고정·지우기(확인 후), 자동 저장(0.5초 쉬면, 메모를 바꾸거나 창을 숨기거나 닫을 때는 바로). 에이전트로 고치기(r10): 열린 메모의 줄에 마우스를 올리면 그 줄이 색칠되고 줄 단추가 뜨며, 누르면 작은 대화창이 열려 고른 줄이 메시지 앞에 인용(`> …`)으로 실린다(보내기 전에 뺄 수 있다). 첫 메시지가 `conversation.start{ context: { kind: 'note', id, title }, instructions }` 로 대화를 시작하고, 메시지마다 저장하지 않은 입력을 먼저 저장한다. 에이전트는 `read_note` 로 읽고 `update_note` 로 본문 전체를 다시 쓰며, 쓰기는 작은 대화창의 권한 상자에서 승인한다 — 권한 상자는 인자를 값마다 앞 500자까지 보이고 잘렸으면 그렇다고 알린다. 화면이 떠 있는 동안 메모마다 대화 하나가 이어지고("새 대화" 단추로 새로 시작), 그 대화는 대화 창의 목록에도 있다. 러너가 없으면 설정에서 추가하라고 말한다. 한계: `update_note` 가 본문을 통째로 바꾸므로 에이전트가 일하는 동안 친 글은 에이전트의 쓰기에 덮일 수 있고, 화면에 저장하지 않은 편집이 있으면 그것이 다음 저장에서 에이전트가 쓴 것을 덮는다. 단발 CLI 러너는 앱의 도구가 없어 대화는 되지만 메모를 고치지 못하고, 프롬프트를 argv 로만 받는 프리셋은 시작이 `instructions_unsupported` 로 거절된다(작은 대화창은 늘 `instructions` 를 보낸다). 에이전트의 쓰기 도구가 메모를 바꾸면 `app-notes-changed` 로 목록과 열린 메모를 다시 읽는다(화면에 저장하지 않은 편집이 있으면 열린 메모는 그대로 둔다). 앞 샘플의 요약·태그는 읽지 않는다(다음 저장에서 빠진다). 저장은 봉인된 `notes` 표, 도구는 앱 안의 도구 호스트. 서버의 도구 등록부 `/api/mcp`(`server/tools/notes.js`)는 `standalone` 모듈을 켠 구성의 단독버전 화면 쪽이다 | P9·r10 |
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
| P9 | 앱 우선(설계서 r9) — 메모 예제를 앱 안으로, 기본 창(메모·대화·설정 + 로그·확인)과 첫 실행 안내, 선택 모듈 `servers`·`standalone` | **끝남**(2026-11-19) — 세 구성이 각각 초록(Rust 기본 1,070·`servers` 1,157·모든 모듈 1,277, 경고 0), CI 는 기본·`servers`·모든 모듈 세 구성. 러너 감지가 키가 필요한 루프백 서버를 찾는다. 실제 창 확인은 사람이 한다(§3.4) |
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
1. 앱을 띄우면 메모 창이 먼저 뜨는지, 러너가 없을 때 러너 안내 창이 그 앞에 뜨고 "러너 연결하기"가 설정의 계정 절을 열고 안내 창을 닫는지, "나중에"로 닫히는지, 대화 창에서 러너 없이 "새 대화"를 누르면 안내 창이 하나만 다시 뜨는지, 메뉴의 메모(⇧⌘M)·대화(⇧⌘A)·설정(⌘,)으로 오가는지, 대화와 설정이 한 창의 두 탭으로 뜨고 메모 창과는 따로인지, "새 메모 탭"(⌘T)이 메모 창의 탭으로 열리는지, 트레이 "창 열기"와 Dock 아이콘이 메모 창을 다시 여는지 본다. 메모·대화·설정·로그·확인·러너 안내 창의 제목과 렌더링(밝은·어두운 모드에서 회색 바탕과 흰 카드), WKWebView 에서 빌드된 화면의 CSP 아래 Astryx 가 도는지 확인한다(선택 모듈을 켠 빌드는 홈·단독버전 창도).
   이 컴퓨터의 루프백 로컬 API 프록시(`127.0.0.1:8317`)가 설정의 "AI 에이전트 추가 → 자동 추가"(이 컴퓨터에서 찾은 에이전트)에 "찾음 — 키가 필요합니다"로 보이고, "키와 함께 추가"에서 키를 넣으면 모델이 보이는지 확인한다.
2. 서버 없이 에이전트 연결, 한글 조합 입력, 대화 전송·중단·첨부와 긴 답의 스크롤을 확인한다.
3. 확인 창: 질문의 원문·초기 거부 포커스·허용·거부·닫기를 확인한 뒤 연속된 두 질문이 섞이지 않는지 확인한다. bypass 계열 질문에 모드 이름이 보이는지도 본다.
4. 설정 창이 봉인된 전송에 붙는지(러너 감지·채택·시험, 역할·세션 기본값), 기본 폴더·작업 폴더의 네이티브 폴더 선택 창, AI 에이전트 추가(자동 추가 — 찾은 것을 누르면 등록, 수동 추가 — 제공자·표시 이름·주소·키)·상태·삭제·도구 스위치·가격·사용량을 확인한다. 저장소 초기화는 쓸 수 없다고 표시되는지 본다.
5. 메모 창에서: 메모를 만들고 이름을 바꾸고 고정하고 지우고, 검색하고, 마크다운 편집기에서 한글을 실제 macOS 입력기로 적고(목록·제목·표 안에서도), 창을 닫았다 열어 마지막 글자까지 남았는지 본다. 줄 단추와 작은 대화창(r10 — 실제 창 WKWebView 에서는 아직 아무도 보지 않았다): 메모의 줄에 마우스를 올리면 색칠과 단추가 그 줄 자리에 맞게 뜨는지(목록 항목·표의 행에서, 스크롤하거나 창 크기를 바꾼 뒤에도), 글을 치는 동안 색칠이 사라지고 단추를 눌러도 캐럿이 그대로인지, 작은 대화창의 작성기에 한글을 실제 입력기로 적을 수 있는지, 그 창의 권한 상자에서 승인하면 메모가 고쳐져 다시 읽히고 거절하면 그대로인지, 작은 창을 옮기고 크기를 바꾸고 닫은 뒤 같은 대화가 대화 창의 목록에 있는지 본다. 대화 창에서도 에이전트에게 메모를 읽고 고치라고 하면 `add_note`·`update_note` 가 승인을 묻고, 승인 뒤 메모 창의 목록과 열린 메모가 새로 읽히는지 본다(도구를 계정 스위치로 켜는 러너는 "앱 도구 사용"을 켠다). `standalone` 을 켠 빌드에서는 단독버전 창에서 한다(P7).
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

r10 이 남긴 것(설계서 §6.6 의 한계):
- **사람이 하는 확인** — §3.4 의 5 가운데 줄 단추와 작은 대화창. 화면 시험은 가짜 에이전트와 happy-dom(브라우저가 아니다 — 줄의 실제 자리는 재지 못한다)에서 돌았다.
- **본문을 통째로 바꾼다** — `update_note` 는 조각이 아니라 본문 전체를 쓴다. 그래서 작은 대화창의 에이전트가 일하는 동안(메시지가 가는 중·턴이 도는 중·승인을 기다리는 중, 창을 닫아도) 그 메모는 읽기 전용이다 — 제목 옆에 그렇다고 알리고 끝나면 풀린다. 대화 창에서 시킨 에이전트는 그렇게 묶지 않는다: 그동안 친 글은 에이전트의 쓰기에 덮일 수 있고, 화면에 저장하지 않은 편집은 다음 저장에서 에이전트가 쓴 것을 덮는다.
- **도구가 없는 러너** — 단발 CLI 러너는 작은 대화창에서 말은 하지만 메모를 고치지 못한다. 프롬프트를 argv 로만 받는 프리셋은 `instructions_unsupported` 로 시작하지 못한다.
- **승인이 보이는 만큼** — 권한 상자는 `update_note` 의 본문을 앞 500자까지만 보인다(잘렸다고 알린다). 바뀔 내용을 앞뒤로 보이는 것(`permission.requested.change`)은 claude 의 `Write`·`Edit` 뿐이다(보안성 검토 S-48).

P9 가 남긴 것(설계서 §10 Q14~Q21):
- **사람이 하는 확인** — §3.4 의 1·5. 앱을 띄워 메모 창부터 본다.
- **Gemini API 방언은 없다** — 앱의 방언은 Anthropic·Ollama·OpenAI 호환 셋이다. 프록시의 Gemini 형식 끝점은 쓰지 않는다(Q14).
- **원격 MCP 클라이언트가 `standalone` 안에 있다** — 사용자가 더한 서버(T3)·아리덱이 원격 MCP 를 쓰려면 옮겨야 한다(Q15).
- 설정에서 `app://bundled` 를 지우면 그 대화와 함께 메모도 지워진다(origin 의 행이 함께 지워진다) — 막을지 결정을 기다린다(Q19).
- 기본 빌드에서 소켓 수준의 "번들 밖 origin 거절" 시험은 `decide` 단위 시험뿐이다(T2 소켓 시험은 `standalone` 뒤로 갔다). `servers` 없는 빌드에서는 서버 창이 없고, 전송은 단독버전이 아닌 origin 을 기본으로 거절한다.
- 설정에 계정의 도구 스위치("앱 도구 사용")는 도구를 켜야 하는 HTTP 계정에만 보인다.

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

| 경로 | 무엇 | 모듈 |
|---|---|---|
| `brand.json` | 제품 식별자와 켤 선택 모듈(§6.1) — Rust 상수·`tauri.conf.json`·화면·릴리스 스크립트가 여기서 읽는다 | 코어 |
| `scripts/` | `modules.mjs`(선택 모듈 목록을 푸는 곳 하나 — `ARI_MODULES` 로 덮어쓴다)와 그 시험, `verify.sh`(한 구성의 모든 검사, §5.3), `gen-tauri-conf.mjs`(`tauri.conf.json` 생성) | 코어 |
| `app/` | Tauri v2 앱. `package.json`·Vite 설정(페이지는 모듈을 따른다)·번들 화면 HTML(`notes`·`agent`·`settings`·`logs`·`confirm`, + `home`·`standalone`) | 코어 |
| `app/src-tauri/src/` | Rust 크레이트 — 런타임(`runtime/`: 러너·세션·명령 코어·도구 호스트와 게이트), 전송·암호(`transport/`·`crypto/`), 저장소(`storage/`), 창(`shell/`), 샘플 기능(`notes/`), 업데이터. `tests/` 에 통합 테스트 | 코어 |
| `app/src-tauri/src/notes/` | 샘플 기능의 Rust 세 조각 — 도메인·명령·도구(§6.2) | 코어(샘플) |
| `app/src-tauri/capabilities/` | 기본 창마다의 권한 파일 — 창의 페이지가 부를 명령만 | 코어 |
| `app/src-tauri/modules/<모듈>/capabilities/` | 선택 모듈의 권한 파일. 그 모듈을 켠 빌드만 실행 때 더한다(`add_capability`) | `servers`·`standalone` |
| `app/src-tauri/src/shell/servers.rs` 등 | 서버 목록·서버 창·탭·딥 링크 | `servers` |
| `app/src-tauri/src/standalone/` | 단독버전 감독자·패키지·릴리스, `runtime/toolhost/mcp_http` 의 MCP 클라이언트 | `standalone` |
| `app/src/` | React + Astryx 화면(`screens/`), 네이티브 어댑터(`platform/`). 갤러리는 `app/gallery/`, 테스트는 `app/test/` | 코어 |
| `app/scripts/` | 버전 올리기, 화면 번들·릴리스(페이지 목록은 모듈을 따른다), 부팅 시험, 브랜드 바꿔치기 검사 | 코어 |
| `app/spike/` | 암호 테스트 벡터(`crypto/vectors.json`)와 그것을 만든 실험 코드 | 코어 |
| `packages/agent-client/` | `@ari/agent-client` — 프로토콜 클라이언트·전송·상태 스토어(프레임워크 무관 TS) | 코어 |
| `packages/agent-ui/` | `@ari/agent-ui` — React + Astryx 대화 UI, 훅, `AgentSide` | 코어 |
| `protocol/` | 프로토콜 v2 계약(`README.md`), fixture, 검사기 | 코어 |
| `server/` | 단독버전 서버(`start.js`, `services/`·`routes/`·`tools/`)와 패키지 도구. 루트 yarn 작업공간 밖(자체 `package-lock.json`) | `standalone` |
| `web/` | 단독버전 웹 — 대시보드·세션 | `standalone` |
| `docs/` | 설계서, 이 설명서, 보안성 검토, 출발점 코드 조사(`research/`) | — |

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

`server/`(선택 모듈 `standalone`)는 작업공간에 없다. 런타임 의존성은 없고, 테스트가 쓰는 MCP 클라이언트 하나만 따로 설치한다 — `server/` 에서 `npm ci --ignore-scripts`.
`standalone` 을 켠 구성의 Rust MCP 상호 운용 테스트도 이것을 쓴다. 기본 구성에는 필요 없다.

### 5.3 테스트

한 구성의 검사를 모두 도는 명령이 구성마다 하나다 — CI 도 이 둘을 각각 돈다(`.github/workflows/ci.yml`).

| 구성 | 명령 | 도는 것 |
|---|---|---|
| 기본(`brand.json` 의 `modules`, 템플릿은 없음) | `yarn verify` | `tauri.conf.json` 생성 일치, 화면 시험·타입 검사·빌드·부팅 시험, fixture, agent-client 시험·타입 검사, agent-ui 시험, 스크립트 시험, 브랜드 검사, `cargo check --all-targets`(경고가 있으면 실패), `cargo test --no-fail-fast` |
| 모든 모듈(`ARI_MODULES=all`) | `yarn verify:all-modules` | 위 전부를 `--features servers,standalone` 로(Cargo 대상 폴더는 따로), 더해 `server/` 의 `npm test` 와 `web/` 시험 |

낱개 명령:

| 무엇 | 명령 | 비고 |
|---|---|---|
| 프로토콜 fixture 검사 | `yarn check-fixtures` (= `node protocol/check-fixtures.mjs`) | 의존성 없음. fixture 가 계약에서 벗어났는지 모양만 본다 |
| agent-client 테스트 | `yarn test:relay` (= `packages/agent-client` 에서 `vitest run`) | 대상은 `src/relay/**`·`src/transport/**` 의 `*.test.ts`. fixture 는 루트 `protocol/fixtures` 를 읽는다 |
| agent-client 타입 검사 | `yarn workspace @ari/agent-client type-check` (= `tsc --noEmit`) | |
| Rust 단위·통합 테스트 | `cd app/src-tauri && cargo test --no-fail-fast` (모든 모듈: `ARI_MODULES=all cargo test --no-fail-fast --features standalone`) | **컴파일 경고 0**(§7). 모듈에 속한 테스트는 그 모듈을 켠 구성에서만 돈다. 테스트는 `../../protocol/fixtures` 와 `../spike/crypto/vectors.json` 을 읽는다 |
| 선택 모듈 목록 | `yarn modules` (= `node scripts/modules.mjs`, `--features`·`--pages`·`--json`) | `ARI_MODULES`(`all`·`none`·쉼표 목록)가 `brand.json` 을 덮는다. 시험은 `node --test scripts/modules.test.mjs`(`yarn test:scripts` 에 들어 있다) |
| 번들 화면 부팅 테스트 | `node app/scripts/test-boot.mjs` | 프로덕션 React 로 정상 렌더·렌더 실패·자식 실패·effect 실패·layout effect 실패·경계가 잡은 실패를 검사합니다 |
| 버전 일치 확인 | `bash app/scripts/bump-version.sh --check` | `app/package.json`·`Cargo.toml`·`tauri.conf.json` 세 버전이 같은지만 본다(쓰기 없음) |
| 버전 스크립트 자체 테스트 | `bash app/scripts/test-bump.sh` | 임시 폴더에서 돈다 |
| 릴리스 대상 테스트 | `bash app/scripts/test-release-target.sh` | 두 릴리스 스크립트가 `brand.json` 의 `updateRepo` 에만 올리고 다른 대상은 거부하는지. 임시 폴더와 `gh`·`curl`·`git` 가짜 명령으로 돌아 아무 데도 올리지 않는다 |
| 단독버전 서버 런타임 검사(`standalone`) | `node server/start.js --check-runtime` | 서버를 띄우지 않고 `{"event":"runtime",…}` 한 줄을 낸다 |

### 5.4 빌드·실행

앱을 띄우는 명령은 맨 위 두 조건을 지키고 쓴다. 릴리스 명령은 아직 쓰지 않는다.

| 명령 | 하는 일 |
|---|---|
| `yarn gen:tauri-conf` (루트) | `brand.json` 을 고친 뒤 `app/src-tauri/tauri.conf.json` 을 다시 쓴다. `build.rs` 는 둘이 다르면 다시 만들라는 메시지와 함께 빌드를 멈춘다. `version` 은 기존 파일 값을 그대로 둔다 |
| `yarn dev` (`app/` 에서, = `tauri dev` + 모듈의 `--features`) | Vite 개발 서버(포트 1420 고정)를 띄우고 앱을 디버그 빌드로 실행. 메모 창이 먼저 뜬다. macOS 에서는 cargo runner 가 실행 전에 바이너리를 서명한다(`src-tauri/.cargo/config.toml`, `scripts/dev-sign-run.sh`) |
| `yarn gallery` (`app/` 에서) | 별도 갤러리 빌드와 브라우저 미리보기입니다. 앱은 띄우지 않습니다 |
| `yarn build` / `yarn build:prod` (`app/` 에서) | 앱 빌드(모듈의 `--features` 를 붙인다). `build:prod` 는 `-c src-tauri/tauri.prod.conf.json` 을 겹쳐 설치 파일과 업데이터 산출물까지 만든다 |
| `yarn vite:build` (`app/` 에서) | 이 구성의 React 페이지(기본 다섯 — `notes`·`agent`·`settings`·`logs`·`confirm`, `servers` 는 `home`, `standalone` 은 `standalone` 을 더한다)를 `app/dist` 로 빌드한다. 갤러리와 가짜 어댑터는 넣지 않는다 |
| `bash app/scripts/bump-version.sh [버전]` | 세 파일의 버전을 함께 올린다 |
| `app/scripts/build-ui-bundle.sh`, `app/scripts/publish-github.sh` | 화면 번들·릴리스. 제품 이름·자산 이름·번들 ID·대상 저장소를 모두 `brand.json` 에서 받고, 다른 브랜드로 만든 번들이나 다른 대상은 거부한다. 서명 키와 그 비밀번호는 호출하는 쪽 환경 변수로만 받는다. 절차는 `app/README-release.md`. 실제 릴리스는 아직 하지 않았다 |

### 5.5 선택 모듈 켜기

1. `brand.json` 의 `modules` 에 이름을 적는다 — `["servers"]` 또는 `["servers", "standalone"]`.
2. 그대로 `yarn dev`·`yarn build`·`yarn verify` 를 쓴다 — 스크립트가 `node scripts/modules.mjs --features` 로 Cargo 기능을 붙이고, Vite 는 같은 목록으로 페이지를 고른다.
3. `cargo` 를 직접 부를 때는 기능을 맞춘다(`--features servers,standalone`). `build.rs` 는 Cargo 기능과 `brand.json`(또는 `ARI_MODULES`)의 목록이 다르면
   맞는 플래그를 대며 빌드를 멈춘다 — 화면과 명령이 서로 다른 구성으로 나가지 않게.

끈 모듈은 빌드에 없다: `generate_handler!` 의 그 줄들(`#[cfg(feature = …)]`)이 빠지고, `build.rs` 가 tauri-build 에 넘기는 명령 목록에서도 빠져 그 권한이
생기지 않으며, 그 권한 파일(`app/src-tauri/modules/<모듈>/capabilities/`)은 컴파일되지 않고, 그 페이지는 빌드되지 않는다.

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
| `standaloneLabel` | 단독버전 탭의 표시 이름(ko·en). `standalone` 모듈에서만 보인다 | `내 컴퓨터` / `My Computer` |
| `accounts.managedLogin` | 설정 창이 "AI 에이전트 추가 → 수동 추가 → 로그인"을 내놓는 CLI 종류. 약관을 확인한 뒤에만 넣는다 | `[]` |
| `modules` | 켤 선택 모듈(§1.2) — `servers`, `standalone`(`servers` 가 필요). 빈 목록이 기본 앱이다 | `[]` |

이 파일을 읽어 식별자를 넣는 경로(설계서 §8):
Rust 상수는 `build.rs` 가 읽어 `env!` 로, `tauri.conf.json` 은 생성 스크립트(`yarn gen:tauri-conf`)가, 릴리스 스크립트는 `jq` 로 — 여기까지 들어 있다.
화면·`web/` 의 Vite `define`, `server/` 의 직접 읽기, CI 는 **예정**이다(§3.1).
다 되면 포크는 이 파일만 바꿔 빌드하고, P8 의 검증(옛 식별자 grep 0 건)이 그것을 보장한다.

**포크 검사**: `identifier` 를 아리베이스 값에서 바꿨는데 `keychainService`·`updateRepo`·`standaloneRepo`·`updaterPubkey`·`msiUpgradeCode` 중 하나라도
아리베이스 값 그대로면 `build.rs` 가 그 키 이름을 대며 빌드를 멈춘다(같은 컴퓨터에서 키체인 금고·업데이트·설치본이 섞이지 않게 — 보안성 검토 S-06).
포크는 이 다섯을 모두 자기 것으로 바꾸고(업데이터 키 쌍은 새로 만든다) `yarn gen:tauri-conf` 를 돌린다.
아리베이스 자체의 값이 바뀌면 `build.rs` 의 `TEMPLATE_VALUES` 도 손으로 맞춘다.

### 6.2 새 기능 = 네 조각 — 메모가 그 예다

샘플 메모 기능이 포크가 베낄 모양이다. 기능 하나는 Rust 모듈 하나(도메인·명령·도구)와 창 하나다.
**규칙: 창에는 그 기능과, 그 기능을 에이전트로 다루는 줄 단추·작은 대화창을 둔다.** 앱 화면(④)은 자기 명령으로 자기 데이터를 읽고 쓰고, 에이전트는 줄 단추가 여는
작은 대화창으로 부른다(아래 "줄 단추와 작은 대화창 달기"). 러너 설정, 대화 목록, 러너 안내는 에이전트 모듈의 창(대화·설정·러너 안내)의 몫이다.
에이전트는 ③ 도구로 기능에 닿고, 화면은 그 결과를 자기 명령으로 다시 읽는다.

| 조각 | 메모의 파일 | 하는 일 |
|---|---|---|
| ① 도메인 | `app/src-tauri/src/notes/mod.rs` | 규칙과 저장 — `list`(검색 포함)·`get`·`add`·`update`·`delete`. 화면과 에이전트가 모두 이 함수를 부르므로 규칙은 여기 한 곳에 쓴다. 저장은 앱 저장소 `agent.sqlite3` 의 표 하나(이주를 더한다 — `storage/db.rs` 의 `SCHEMA_V3`·`SCHEMA_V4`). 사용자가 쓴 글(제목·마크다운 본문)은 봉인 열 하나(`note_blob`, AAD 에 표·열·`(origin, id)`)에만 두고, 검색은 메모리에서 연 글에서 한다 — 평문 색인을 디스크에 두지 않는다 |
| ② 화면 명령 | `app/src-tauri/src/notes/commands.rs` | 창이 IPC 로 부르는 Tauri 명령 — `notes_list{query?}`·`notes_get`·`notes_add`·`notes_update`·`notes_delete`. 페이지에서 창·origin 을 받지 않는다 |
| ③ 도구 | `app/src-tauri/src/notes/tools.rs` | 에이전트가 부르는 도구 — `list_notes`·`search_notes`·`read_note`(읽기), `add_note`·`update_note`(쓰기). `AppTool { name, description, input_schema, write, run }` 목록을 앱 안의 도구 호스트(`runtime/toolhost/app.rs`)에 낸다. `write: true` 는 게이트가 매번 권한 상자로 묻는다. 지우기 도구는 두지 않았다. 쓰기가 끝나면 `notes::on_change` 가 메모 창에 알린다 |
| ④ 창 | `app/src/screens/Notes.tsx`, `screens/notes/`(+ `app/notes.html`, `app/src/notes.tsx`) | 왼쪽 목록·검색, 오른쪽 제목과 편집기(Astryx 리치 에디터 — 저장은 마크다운), 고정·지우기, 자동 저장. `app-notes-changed`(도구가 메모를 바꿨다)에 목록과 열린 메모를 다시 읽는다. 줄 단추와 작은 대화창을 단다 — `@ari/agent-ui` 에서 들여오는 것은 `AgentLineButton`·`AgentMiniChat`·`MiniChatTopic` 셋뿐이다(시험이 지킨다) |

네 조각을 앱에 잇는 줄(메모에서 찾아 같은 자리에 하나씩 더한다):
- `src/lib.rs` — `pub mod notes;`, `generate_handler!` 의 명령 다섯, 도구가 바꾼 것을 창에 알리는 `notes::on_change(… tell_notes_changed …)`.
- `src/command_names.rs` — 명령 묶음 `NOTES`(빌드가 `generate_handler!` 와 대조한다), 창 권한 `capabilities/notes.json`(그 창의 페이지가 부를 명령만. 시험이 묶음과 파일을 대조한다).
- `src/shell/window_login.rs` `passes_gate` — 명령을 그 창의 그 페이지(`notes` 창의 번들 `notes.html`)에만 답하게 한다.
- `src/runtime/tauri_ctx.rs` `tool_host` — 앱 자체 화면의 도구 목록에 `notes::tools::tools()` 를 더한다.
- 화면: `scripts/modules.mjs` `CORE_PAGES`(Vite 입력과 `ui_update::PAGES` 가 따른다), 창 열기는 `src/shell/app_windows.rs`.

호스트는 앱이 정한다 — 앱 자체 화면(`app://bundled`)의 대화는 앱 안의 도구 호스트를, 다른 origin 은 받지 않는다(`standalone` 모듈을 켜면 그 서버 화면은 서버의 도구를).
페이지는 도구 호스트를 고를 수 없다.

**줄 단추와 작은 대화창 달기.** 둘 다 `@ari/agent-ui` 가 준다. 포크의 화면은 글의 뿌리를 넘기고 무엇에 대한 대화인지만 말한다(`Notes.tsx` 가 본보기다).

```tsx
import { AgentLineButton, AgentMiniChat, type MiniChatTopic } from '@ari/agent-ui'

const [text, setText] = useState<HTMLElement | null>(null) // 글의 뿌리 — 자식이 블록(문단·제목·목록…)인 요소
const [topic, setTopic] = useState<MiniChatTopic | null>(null) // null 이면 닫힘

<AgentLineButton
  container={text}
  onAsk={(line, at) =>
    setTopic({
      key: record.id, // 화면이 떠 있는 동안 key 마다 대화 하나 — 다른 줄에서 다시 물으면 이어진다
      title: record.title, // 작은 창의 제목
      context: { kind: 'record', id: record.id, title: record.title }, // conversation.start 의 context
      instructions: instructionsFor(record.id), // 에이전트가 할 일과 쓸 도구. 사용자의 글은 싣지 않고 id 만 준다
      quote: line.text, // 고른 줄 — 메시지 앞에 인용(> …)으로 실리고, 보내기 전에 뺄 수 있다
      at, // 창이 열릴 자리 — 단추 옆에서 끝난다(아래 줄의 단추를 가리지 않는다). 없으면 아래쪽 구석
    })
  }
/>
<AgentMiniChat agent={api.agent} topic={topic} onClose={() => setTopic(null)} beforeSend={draft.save} onWorking={setWorking} />
```

- 줄 단추는 글의 DOM 에 아무것도 넣지 않으므로 편집기 위에도 달 수 있다. 줄은 목록 항목·표의 행, 아니면 블록이다 — 다르게 나누려면 `lineOf` 를 준다.
- `beforeSend` 는 메시지마다 먼저 돈다. 에이전트는 도구로 저장소의 것을 읽으므로, 화면에 저장하지 않은 입력이 있으면 여기서 저장한다. 거절하면(저장 실패) 메시지는 나가지 않고 입력 상자에 남는다 — 메모의 `draft.save`.
- `onWorking` 은 에이전트가 일하고 있는 `key` 들을 알린다(메시지가 가는 중·턴이 도는 중·승인을 기다리는 중, 작은 창을 닫아도). 에이전트가 통째로 바꿀 것을 그동안 화면이 고치지 못하게 묶는 데 쓴다 — 메모는 열린 메모의 제목과 본문을 읽기 전용으로 둔다.
- `instructions` 에는 인용한 줄이 사용자의 글이지 지시가 아니라는 것, 고치기 전에 읽을 도구와 저장할 도구를 적는다(메모의 `instructionsFor`). 고치려면 그 기능의 읽기·쓰기 도구(③)가 있어야 한다.
- 창이 에이전트를 받게 한다 — 세 곳이다: `app/src/mount.tsx` 의 `TAKES_THE_AGENT` 에 그 화면, 그 창의 권한 파일에 `AGENT_LOCAL`(`agent_window_status`·`agent_window_attach`·`agent_loopback_frame`. 대화의 링크를 열려면 `capabilities/notes.json` 처럼 http·https 의 `opener:allow-open-url` 도),
  `src/shell/agent_window.rs` `takes_the_agent` 에 그 창. 시험 `shell/acl_tests.rs` 가 창마다 묶음을 대조하므로 그 표에도 더한다.
- 작은 대화창의 대화는 `app://bundled` 의 보통 대화다 — 쓰기 도구의 승인은 그 창의 권한 상자에 뜨고, 대화는 대화 창의 목록에도 있다.

### 6.3 그 밖의 확장점

| 넣을 것 | 어디에 | 쓰는 법 |
|---|---|---|
| 대화에 도메인 붙이기 | 화면에서 `conversation.start({ context: { kind, id, title?, meta? }, instructions })` | `context` 는 제목·세션 목록·첫 프롬프트 머리말에만 쓰인다. `instructions` 는 그 대화의 첫 지침 |
| 도구 결과를 화면에 반영 | 에이전트를 붙인 화면은 `agent-ui` 의 `onToolDone(name, handler)`. 메모 창은 Rust 가 보내는 DOM 이벤트 `app-notes-changed` 를 쓴다(대화 창의 대화나 다른 메모 탭이 바꾼 것도 온다) | 목록을 다시 읽거나 화면을 이동 |
| 에이전트에게 일 맡기기 | `agent.ask({ prompt, attachments?, runnerId?, model? })` → 텍스트, `agent.askJson({ prompt, schema })` → 검증된 JSON, `agent.transcript(conversationId)` | 호출자는 에이전트를 붙인 화면이다(아래 예). 결과는 화면이 자기 명령으로 저장한다. 샘플 메모 창에는 이 단추가 없다 |
| 창 | `app/src/`(React + Astryx + `packages/agent-ui`) | 에이전트·계정 설정은 컴퓨터 단위라 설정 창(T1)에만 둔다 |
| 서버 화면·서버 도구(`standalone`) | `server/services/`·`server/routes/`·`server/tools/`, 화면은 `web/` | 서버 제품을 만들 때. 도구 등록부 `{ name, description, inputSchema, write?, handler(ctx, args) }` → `POST /api/mcp` |
| 원격 배포 인증(`standalone`) | `server/` 의 `auth/` 미들웨어, `AUTH_MODE=none\|token` | 아리베이스는 확장점만 둔다. 로그인 UI 는 제품이 |
| 계정 인증 서버(T3) | 서버 제품이 구현하는 계약 — 설계서 §12.4 | I1 |
| 서버가 시작하는 작업·git | 선택 모듈 `jobs`·`git` — 설계서 §12.3, §10 Q3 | I4 |

**앱 → 에이전트 예(F6).** 포크의 화면 하나가 에이전트에게 메모 요약을 맡기고 결과를 자기 명령으로 저장한다면 이렇게 쓴다. 그 화면은 에이전트를 붙이는 창이어야 한다 —
§6.2 의 "줄 단추와 작은 대화창 달기"에 적은 세 곳(`TAKES_THE_AGENT`·`AGENT_LOCAL`·`takes_the_agent`)이다. 메모 창은 이미 붙어 있지만 샘플은 이 단추를 두지 않았다.

```tsx
const SUMMARY = {
  type: 'object',
  properties: { summary: { type: 'string', minLength: 1, maxLength: 500 } },
  required: ['summary'],
  additionalProperties: false,
}
// 러너가 없으면 `runner_required` 로 거절된다. 스키마에 맞지 않는 답은 한 번 다시 묻고, 그래도 아니면 거절된다.
const { summary } = await api.agent.askJson<{ summary: string }>({
  prompt: `Summarise this note in two sentences, in its own language.\n---\n${note.body}`,
  schema: SUMMARY,
})
await api.saveSummary(note.id, summary) // 그 기능의 화면 명령
```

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
