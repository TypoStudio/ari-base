# CLAUDE.md — ari-base

**아리베이스(Ari Base)** — 로컬 AI 에이전트와의 대화가 들어 있는 데스크톱 앱 템플릿(Tauri v2 + Rust, React + Astryx). 서버가 없다 — 서버 모양의 것은 선택 모듈이다.
다른 제품이 이 저장소를 포크해 화면과 기능을 바꿔 쓴다. 아리덱(`../deck`)과 이슈트래커 앱이 첫 사용자다.

## 지금 상태
- **P9 앱 우선 끝남**(2026-11-19, 설계서 r9) — 기본 앱은 서버 없이 메모(샘플)·대화·설정 창(+ 활동 로그·확인 창)으로 뜨고, 띄우면 메모 창이 먼저, 러너가 없으면 작은 러너 안내 창(`guide`), 메모의 줄에서 에이전트를 부르면 작은 대화창(창 `chat`). macOS 에서 창은 탭 — 묶음은 둘(앱의 창: 메모와 "새 메모 탭" ⌘T 의 `notes-2`…, 에이전트 모듈의 창: 대화·설정·활동 로그)이고 섞이지 않으며, 대화·설정은 언제나 한 창의 두 탭(`shell/tabs.rs`). **샘플의 핵심 기능은 메모와, 에이전트로 메모를 고치는 것**(설계서 r10·r11·r12) — 메모의 줄에 마우스를 올리면 글 왼쪽 여백에 줄 단추가 뜨고(글을 선택해도 뜬다. 여백은 호스트가 글의 뿌리에 주는 안쪽 여백 — 메모는 `--note-gutter` 40px, 모든 단추가 그 한 열에 서고 줄은 포인터의 높이만으로 고른다), 누르면 그 줄(또는 선택한 글)을 인용으로 실은 작은 대화창(창 `chat` — 메모 창 옆에 뜨는 따로 선 창, 한 번에 하나)이 열려 에이전트가 메모 전체를 요청대로 고친다(쓰기는 그 창의 권한 상자에서 승인). 인용은 메시지 입력란 바로 위에 보인다. **메모 하나에 대화 하나**: 화면이 처음 부를 때 대화 이력 아이디(`newConversationId()`)를 만들어 메모의 봉인 값에 두고(`chatId`, `notes_set_chat`) 부를 때마다 그 아이디를 대므로, 어느 줄에서 불러도·앱을 다시 띄워도 같은 대화가 시간 순으로 이어진다. **메모마다 작업 폴더**(r12): 메모 머리의 폴더 단추 → `workspace.register-root{ key: 'notes/<메모 id>' }`(앱의 폴더 선택 창, 경로는 페이지가 고르지도 보내지도 않는다; 키를 메모로 묶는 것은 페이지의 규칙 — Rust 는 창마다 키를 가리지 않는다) → 작은 대화창에 `workspaceId` → `conversation.start`. 대화는 시작한 폴더에서 일하므로 아이디가 있는 메모의 폴더를 정하거나 바꾸거나 풀면 늘 새 아이디(`notes_set_chat` 의 `replace`, 시작된 줄 알면 먼저 묻는다)와 열린 작은 대화창의 retarget(`api.openChat(topic, true)` — 창을 열거나 앞으로 가져오지 않는다), 에이전트가 일하는 동안 폴더 단추는 꺼지고, 메모를 지우면 그 키의 폴더 등록도 지운다. 대화 창에서 지운 대화는 작은 대화창이 시작 안 한 것으로 보고 같은 아이디로 다시 시작한다(`SessionSummary.lost`). 그 폴더는 CLI 러너만 읽는다 — HTTP 러너는 메모 도구만 받는다(설계서 §10 Q22). 작은 대화창은 첨부·러너·모델·사고모드·권한을 아이콘으로 갖고 입력란을 따라 창이 자란다(`chat_window_grow`, 0~44px). 줄 단추·작은 대화창·그 창은 베이스가 준다(`@ari/agent-ui` 의 `AgentLineButton`·`AgentMiniChat`·`useAgentWorking`, 명령 `open_chat_window` — 요청은 Rust 가 검사해 초기화 스크립트·이벤트로 넘긴다). 권한: 메모 창은 자기 명령(`notes::command_names::COMMANDS`)·`CHAT_NAV`·`AGENT_LOCAL`·`UI_BOOT`(링크 열기 없음 — 에이전트 연결은 에이전트가 일하는 동안 메모를 읽기 전용으로 두는 것과, 자기 대상으로 `registerFolder`·`removeFolder` 만), 작은 대화창은 `AGENT_LOCAL`·`CHAT_WINDOW`·`UI_BOOT` 와 링크 열기. 메모 창에 앱 막대·대화 목록·러너 안내·요약 단추·`APP_NAV` 는 없다(r9 다듬기에서 남은 것). 자기 화면에 다는 법은 개발 가이드 §6.2 "Calling the agent from a screen" 의 안내. 메모 예제는 앱 안 — 목록·검색·고정·Markdown 파일 불러오기(파일마다 메모 하나, 이름이 제목)·마크다운 편집(Astryx 리치 에디터 `@astryxdesign/richtext`(Lexical) — 서식이 보이는 편집, 저장은 마크다운)의 작은 앱, 봉인된 `notes` 표(스키마 v4 — `pinned`), `notes_*` 명령(메모 창의 `notes.html` 에만), 앱 안의 도구 호스트 `AppToolHost`(`list_notes`·`search_notes`·`read_note`·`add_note`·`update_note`, 쓰기는 같은 게이트·같은 승인, 지우기 도구 없음). 호스트는 앱이 origin 으로 정한다. 선택 모듈 `servers`·`standalone`(`standalone` 은 `servers` 필요)은 `brand.json` `modules` → Cargo 기능, 모듈 권한 파일은 `app/src-tauri/modules/<모듈>/capabilities/`(켠 빌드만 실행 때 더함), 끈 모듈의 명령·권한·화면·T2 는 빌드에 없다. 앱 창은 자기 페이지만 연다. 러너 감지는 루프백의 키가 필요한 서버(로컬 API 프록시 `127.0.0.1:8317`)를 "찾음 — 키가 필요합니다"로 내고, 비벤더 Anthropic 기본 주소는 도구를 계정 스위치로 켠다. 화면 번들 api 7. 화면 바탕은 회색 캔버스(테마 body), 카드·패널은 surface. 검사는 `yarn verify`(기본)·`yarn verify:all-modules`, CI 는 기본·`servers`·모든 모듈 세 구성. 열린 결정은 설계서 §10 Q14~Q22.
- **P4 끝남**(2026-11-19) — 도구 호스트 `ToolHost` 와 게이트 하나: `mcp_proxy` 는 전달을 그만두고 MCP 를 직접 끝내고, HTTP 러너의 새 도구 루프(Anthropic·OpenAI 호환·Ollama 방언)도 같은 게이트(목록·스키마·한도·쓰기 승인)를 거친다. 단발 러너도 대화한다 — 묻지 못하는 단발 CLI 는 시작과 프롬프트마다 이 컴퓨터의 확인 창. `instructions` 는 경로마다 적용(argv 로만 받는 러너는 `instructions_unsupported`), `agent.ask` 는 `runners.ask`(claude·HTTP 만, `askJson`·`transcript` 는 agent-client). 계정 모델: 러너 기록 위의 계정(과금은 끌어냄), 관리 계정의 0700 설정 폴더, 비밀은 봉인된 `secrets` 행, `usage` 장부, 설정 창의 `accounts_*` 명령 열넷(모델 읽기·고르기 `accounts_models`·`accounts_set_models`, 기본 사고모드·권한 `accounts_set_defaults`, 환경변수 이름 읽기·바꾸기 `accounts_env`·`accounts_set_env`, 실제 결과를 보이는 `accounts_test` 포함). P6 설정 창이 실제 명령에 이어졌다(저장소 초기화만 없음). 결정: 1차는 macOS 만, `brand.json` `accounts.managedLogin` 은 비움(구독 로그인 꺼짐), 물려받은 API 키는 구독으로 청구되는 모든 CLI 러너의 환경에서 지움, Anthropic 프롬프트 캐시는 요청하지 않음. 수치는 상태 문서 `docs/internal/status-ari-base.md`.
- P3 — 프로토콜 v2 가 앱이 말하는 유일한 프로토콜이다: 명령 33·이벤트 13(P4 는 선택 필드·거절 코드·기능표 행만 더함), `conversation.start{ context?, instructions?, workspaceId? }`, `workspace.register-root{ key }`, 헤더 `x-agent-session`, 페이지가 정하는 id 는 디코드에서 형식을 검사한다. 저장소는 `agent.sqlite3`(지금 스키마 v2, 모든 표가 `origin` 으로 시작, 봉인 AAD 에 열 이름). 작업 폴더는 `(origin, key)` 로 그 origin 만 쓰고 실행할 때마다 다시 판정하며, 기본 폴더는 앱 자체 화면·단독버전만 쓴다. 대화의 실행 경로(상주·단발)는 러너가 정한다. AG-UI 대응표는 `docs/public/protocol-ag-ui-mapping.md`.
- P2 — 신뢰 모델 T1(번들 화면, 가상 origin `app://bundled`)·T2(실행 중인 자기 단독버전의 origin), 그 밖은 `not_trusted`(T3 는 이음매만). 권한 상자(S-01)는 모든 대화 경로에 있다 — 쓰기·실행 승인과 bypass 계열 모드는 이 컴퓨터의 확인 창을 거치고, bypass 허락은 확인 창이 보여 준 모드 하나에 묶인다.
- 사람이 하는 확인은 2026-11-20 에 1차로 끝났다(다시 확인할 때의 점검표로 남긴다): 앱의 첫 실행(한글 입력·WKWebView·빌드된 화면의 CSP·설정 창과 폴더 선택 창·확인 창, 창에서 대화를 보며 승인 누르기), 로그인한 CLI, 유료 API 키, 내려받은 로컬 모델 — 상태 문서 §3.4. 단독버전 창에서 한 턴 대화하는 확인은 남았다. 지금은 macOS 만 본다.
- 보안성 검토: P1 이 S-03·S-27, P2 가 S-10·S-30, P3 이 S-14·S-28·S-29·S-31·S-35, P4 가 S-01·S-11·S-13·S-15·S-16·S-40·S-41 을, P3 검증 조치가 S-42~S-46 을 닫았고 S-47(P3 검증 F7)은 평문 열 셋만 남은 일부 조치, S-48(쓰기·편집 승인에 바뀔 내용 싣기)은 claude 의 Write·Edit 까지 일부 조치이며 S-18(첨부 원본 바이트)·S-36(argv 로만 받는 프리셋)은 일부 조치다. 앱은 띄워도 되지만 두 조건(앱 자체 화면·자기 단독버전만 연결, 믿는 저장소만 작업 폴더)을 지킨다. 릴리스는 하지 않는다.
- P3 검증의 발견을 닫았다(2026-11-19): 지운 대화의 명령 기록을 함께 지우고 하루 지난 제어 기록을 시작 때 지운다(보존 기간은 `protocol/README.md` §3.5), CLI 기록은 기록 줄의 `cwd` 가 작업 폴더와 같은 것만, 홈을 품은 폴더(`/System/Volumes/Data`)와 `/private/etc` 를 거절, 기본·임시 작업 폴더도 링크로 바뀌면 거절, 첨부 한도는 세기와 넣기를 한 잠금 안에서.
- P8 의 이름 정리가 끝났다: 라이브러리 크레이트는 `ari_base_lib`, 딥 링크는 `brand.json` 의 `deepLinkScheme` 을 따르고 null 이면 아무것도 하지 않는다, `yarn check:brand` 는 이유를 적은 허용 목록(`app/scripts/brand-accepted.tsv` — `SITKRELAY-*` 라벨, 크레이트·Cargo 패키지 이름, 포크 방지 값 등) 밖의 이름 0 건. 다음은 P5·P7 의 남은 것(설계서 §11) — 상태 문서 §3.5.
- 단계마다 끝나면 로컬 커밋을 하나 남긴다. 저장소는 지금 GitHub(`TypoStudio/ari-base`, 2026-11-20 올림)에 비공개이고 다 만든 뒤 공개한다. 라이선스는 아리베이스 라이선스 1.0 이다 — 고객사 이름·로컬 경로·서명 키 보관 정보를 쓰지 않는다.

## 먼저 읽을 것
문서는 둘로 나눠 둔다: 공개하는 것은 `docs/public/`(저장소에 싣는다), 내부 설계·기획 문서는 `docs/internal/`(`.gitignore` — 저장소에 싣지 않고 이 컴퓨터에만 둔다). 새 문서도 이 가름을 따른다.
- `docs/internal/design-ari-base.md` — 설계서(정본). 결정 이력은 머리말 r2~r12, 남은 결정은 §10, 작업 순서는 §11, 이슈트래커를 올리는 일은 §12.
- `docs/public/dev-guide-ari-base.md` — 개발 가이드(공개, 영어). 포크해서 자기 앱을 만드는 법 — 무엇이 있고, 어떻게 쓰고, 내 것을 어디에 넣나. 단계·이력·시험 수는 싣지 않는다.
- `docs/internal/status-ari-base.md` — 지금 상태(내부). 되는 것·안 되는 것·단계표·시험 수치·사람 확인·다음 일(§3). 단계가 끝날 때마다 이 문서를 고친다.
- `docs/internal/security-review-ari-base.md` — 보안성 검토. 발견 사항과 상태(§3), 이후 단계가 지킬 규칙(§4), 없애면 안 되는 통제(§6).
- `docs/internal/research/*.md` — 출발점 코드 조사 원문 세 편(모듈별 유지·일반화·삭제 분류, 줄 수, 결합 지점).
- `../deck/docs/design-ari-deck.md` — 아리덱 설계서. 코어에 무엇이 필요한지(도구 호스트·계정 모델)를 볼 때.

## 출발점 코드
이슈트래커 저장소(이 저장소 기준 `../../issue-tracker`)의 `desktop/`·`standalone/server/`·`web/src/agent/`·`desktop/protocol/`.
설계서와 조사 문서의 `desktop/…`·`web/…` 경로는 그 저장소 기준이다. 그 저장소는 읽기만 한다 — 이 작업으로 고치지 않는다.

## 정해진 것 (설계서가 정본, 여기는 요약)
- 순서: 코어 → 아리베이스 → 아리덱.
- **앱 우선(r9, 2026-11-19 결정)**: 기본 앱은 Tauri + 에이전트 대화 모듈 + 번들 화면, 서버 없음. 기본 창은 메모(샘플 — 개발자의 창, 실행하면 먼저 뜬다)·대화·설정 셋과 활동 로그·확인 창. 쓸 수 있는 러너가 없으면 안내를 보인다.
- 메모 예제는 앱 안에 있다 — 봉인된 `notes` 표(스키마 v4), 화면 명령, 앱 안의 도구 호스트 `AppToolHost`. 새 기능 = 도메인·명령·도구(`app/src-tauri/src/notes/`) + 창 하나(`app/src/notes/`). 창에는 그 기능과, 그 기능을 에이전트로 넘기는 줄 단추(베이스 제공, r10)를 둔다 — 대화는 줄 단추가 여는 작은 대화창(창 `chat`, 베이스 제공, r11)에서 하고, 다루는 것 하나마다 대화 이력 아이디 하나를 그것과 함께 둔다. 대화 목록·러너 설정·러너 안내는 에이전트 모듈의 창(대화·설정·러너 안내)에 둔다.
- **베이스는 샘플을 모른다**(설계서 r13): 베이스의 소스는 `base/`, 메모 샘플은 `notes/` 아래 — 앱 화면(`app/src/`)·Rust(`app/src-tauri/src/`)·서버(`server/`)·웹(`web/src/`)과 그 테스트 모두. 의존은 `notes/` → `base/` 한 방향이고, `base/` 폴더와 `packages/*/src`·베이스의 권한 파일 어디에도 샘플의 이름(가져오기·식별자·창·페이지·명령·도구·표·글·주석)이 없다 — `yarn check:base`(`yarn verify` 의 한 단계, 예외는 `scripts/base-apart-accepted.tsv`)가 지킨다. 기능은 `AppFeature`(`base/feature.rs`) 하나로 건네고, 둘을 함께 부르는 것은 조립하는 자리뿐이다: `app/src-tauri/src/lib.rs`(`APP_FEATURE`·명령 목록·바뀜 알림)·`build.rs`·`capabilities/<기능>.json`·`src/acl_tests.rs`·기능의 페이지와 그 곁의 진입 모듈(`app/src/<기능>/<페이지>.html`·`main.tsx` 의 `mount(name, page)` — 베이스의 페이지는 `app/src/base/<페이지>.html`, 앱이 여는 주소는 그대로 `/<페이지>.html`)·`scripts/modules.mjs`·`app/gallery/main.tsx`·`server/start.js`·`web/src/main.tsx`. 문서에서 `shell/tabs.rs`·`runtime/dedupe.rs:6` 처럼 줄여 쓴 Rust 경로는 `app/src-tauri/src/base/` 기준이다.
- 선택 모듈 `servers`(서버 목록·서버 창·탭)·`standalone`(단독버전 서버·웹·T2, `servers` 필요)은 저장소에 남고 기본 빌드에서 빠진다 — `brand.json` `modules` → Cargo 기능, 끈 모듈의 명령·권한·화면은 빌드에 없다. 두 구성 모두 `yarn verify`·`yarn verify:all-modules` 로 초록을 유지한다.
- 대화는 기본으로 앱 자체 화면(T1)에서, `standalone` 을 켜면 단독버전 화면(T2)에서도, (나중에) 인증된 원격 서버 화면에서도 — 모두 **기존 봉투 프로토콜**로. AG-UI 는 넣지 않고 대응표만.
- UI 는 Astryx(React 19). P0 에서 Tauri 웹뷰·한글 입력을 확인한다. Vue 컴포넌트는 옮기지 않고 스토어 로직과 테스트만 옮긴다.
- 상태 스토어는 프레임워크 무관 TS 로 `packages/agent-client` 에.
- 도구는 `ToolHost` 하나로(MCP 러너는 `mcp_proxy`, HTTP 러너는 코어의 도구 루프), 게이트 하나를 거친다. 앱 자체 화면의 대화는 앱 안의 도구 호스트를 받는다 — 호스트는 앱이 origin 으로 정한다.
- 에이전트 설정은 계정 모델(구독·종량·로컬, 같은 서비스 여러 계정).
- 단독버전 서버(`standalone`)는 Postgres 없이 Node + `node:sqlite`.
- 제품 식별자는 `brand.json` 하나에서 나온다.
- 라이선스는 아리베이스 라이선스 1.0(2026-11-20 결정, MIT 에서 바꿈) — MIT 조건에 더해, 아리베이스 자체나 겉만 바꾼 것(이름·브랜드·아이콘·설정·`brand.json`·샘플)을 돈 받고 팔거나 유료 제품·서비스로 내는 것은 금지. 자기 기능을 더한 2차 저작물은 어떤 조건으로든 팔 수 있다. OSI 오픈소스는 아니다.
- 1차 버전은 macOS 만 대상으로 한다(2026-11-18 결정). Windows·Linux 조건부 코드는 지우지 않되 검증하지 않는다 — Windows 는 떼어 낸 뒤 한 번도 컴파일하지 않았다.

## 용어
아리베이스(이 앱) · 아리덱(플랫폼 앱) · 아리앱(아리덱 위의 앱) · AriUI(아리앱의 화면 문서 형식). "미니앱"·"템플릿 앱"이라고 쓰지 않는다.
