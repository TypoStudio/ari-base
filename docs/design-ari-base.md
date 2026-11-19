# 설계: 아리베이스 (Ari Base) — 에이전트 대화가 들어 있는 데스크톱 앱 템플릿 (첫 번째 앱)

> 상태: 설계 초안 (2026-11-17), r12 개정 (2026-11-19). 구현 중 — 단계별 상태의 정본은 설명서(`docs/manual-ari-base.md`) §3.2, 결정 필요 항목은 §10.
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
> r9 (2026-11-19): 결정 — 아리베이스는 **앱 우선**이다. 기본 빌드는 러스트(Tauri) + 에이전트 대화 모듈 + 번들 웹 화면이고 서버가 없다.
> 기본 창은 샘플(메모)·대화·설정 셋에 활동 로그 창과 이 컴퓨터의 확인 창. 앱은 개발자의 창(템플릿은 메모)을 먼저 띄우고, 쓸 수 있는 러너가 없으면 러너를 잇는 안내를 보인다.
> 메모 예제는 앱 안에 둔다 — 앱 저장소의 봉인된 표(스키마 v3)·화면 명령·앱 안의 도구 호스트(`AppToolHost`, `ToolHost` 의 둘째 구현)·번들 화면 하나(§6.6).
> 로컬 서버(`server/`)·웹(`web/`)·단독버전 감독자와 홈 화면의 서버 목록은 저장소에 남되 **선택 모듈** `standalone`·`servers` 로 기본 빌드에서 빠진다
> (`brand.json` `modules` → Cargo 기능, §3.1·§3.2). 로그는 남는다. 주인의 말은 §1 에 그대로 옮겼다.
> 뒤집힌 것(본문에 줄을 그어 남겼다): 대화가 되는 곳이 기본으로 셋이라는 것(§1), 탭 창이 기본 창이라는 것(F3), 서버 대시보드 예제(F4·§6.3 → 앱의 메모 창 §6.6),
> 앱 기능을 서버의 도구 등록부에 적는다는 것과 앱 자체 화면의 대화가 단독버전의 도구를 빌린다는 것(§5.3), P6·P7 의 범위(§11), Q7(예제 도메인의 자리).
> 그대로인 것: §2 의 A(r9 에서 다시 봤다 — §2 끝), 신뢰 모델 T1~T3, 프로토콜 v2, 계정 모델, 이슈트래커를 서버 제품으로 올리는 일(§12 — `servers` 위에 선다). 전 절 반영, §10 에 Q14~Q21 추가.
> r9 다듬기 (2026-11-19, 같은 결정 안에서): 주인의 말 — "앱화면은 완전 앱기능만 넣어라", 메모앱은 "좌측 메모 목록. 관리 기능. 검색 기능. 내부 형식은 마크다운.
> 편집은 마크다운 편집기", "카드 말고 페이지 배경을 회색으로". 그래서 **샘플 창(앱의 주 창)에는 에이전트 모듈의 것이 하나도 없다** — 대화 시작·요약 단추,
> 앱 막대, 러너 안내가 빠지고 메모 창은 에이전트 연결도 `APP_NAV` 도 받지 않는다(권한은 `NOTES`·`UI_BOOT` 뿐). 러너 안내는 작은 창 `guide`(§3) 하나가 되어
> 러너 없이 띄울 때와 대화 창에서 러너 없이 새 대화를 누를 때 열린다. 메모 샘플은 목록·검색·고정·마크다운 편집(Astryx 리치 에디터 — 서식이 보이는 편집, 저장은 마크다운. 처음의 CodeMirror 6 원문 편집에서 같은 날 바꿨다)의 작은 앱이 되고
> 스키마 v4 가 `pinned` 를 더한다(§6.6, §7). 에이전트 → 앱(F5)은 도구 다섯으로 보여 주고(쓰기는 승인), 앱 → 에이전트(F6)는 메모 창에 단추를 두지 않고
> 확장점으로만 남는다(§5.4). 화면 바탕은 테마의 body 색(회색 캔버스), 카드·패널은 surface 색이다.
> r10 (2026-11-19): 결정 — 샘플의 핵심 기능은 **메모와, 에이전트로 메모를 고치는 것**이다. 주인의 말 — "샘플 메모앱은 핵심기능이 메모와 에이전트를 이용해 메모를 수정하는 것이다.
> 메모의 문장에 마우스를 올리면 해당 줄이 하이라이트 되면서 에이전트 작은 대화창을 호출하는 버튼이 나오고, 해당 줄을 맥락으로 같이 넘기면서 맥락을 포함해 메모 전체의 수정을
> 요구대로 할 수 있도록 한다. 에이전트 작은 대화창은 베이스 앱이 제공하는 기본 기능. 버튼도." 그래서 줄 단추(`AgentLineButton`)와 작은 대화창(`AgentMiniChat`)이
> `packages/agent-ui` 에 들어왔고(§6.2), 메모 창이 그 둘을 자기 화면에 잇는다(§6.6). 메모 창은 대화·설정 창처럼 T1 으로 붙고(`agent_window::takes_the_agent`),
> 권한은 `NOTES`·`AGENT_LOCAL`·`UI_BOOT` 와 http(s) 링크 열기다.
> 뒤집힌 것(본문에 줄을 그어 남겼다): r9 다듬기의 "샘플 창에는 에이전트 모듈의 것이 하나도 없다"와 메모 창이 에이전트 연결을 받지 않는다는 것(§3·§5.2·§5.3·§6.6, 권한이 `NOTES`·`UI_BOOT` 뿐이라는 것),
> 에이전트 쪽을 도구로만 보여 준다는 것(F4), 앱 → 에이전트가 메모 창에서는 확장점으로만 남는다는 것(§5.4 — 역할이 정해진 대화는 이제 샘플이 연다. 묻기 `agent.ask` 단추는 여전히 없다).
> 그대로인 것: 메모 창에는 앱 막대, 대화 목록, 러너 안내, 요약 단추와 대화 창으로 넘어가는 단추가 없고 `APP_NAV`(`open_app_window`)·이벤트 권한도 없다. 러너 안내는 작은 창 `guide` 다.
> 도구 다섯과 게이트·승인(지우기 도구 없음), 스키마 v4, 프로토콜 v2, 화면 번들 `api` 6 은 바뀌지 않았다.
> r11 (2026-11-19, r10 의 첫 구현을 본 뒤): 결정 — **작은 대화창은 앱의 창 밖으로 나가는 따로 선 창이고, 다루는 것 하나의 대화는 하나로 이어진다.** 주인의 말 —
> "긴 글에서는 아이콘이 글과 겹쳐보인다. 대화창은 창 밖으로 나가는 외부창이면 좋겠다. 작은 창의 대화는 이 메모의 세션에 시간 순으로 이어져야한다. 내부적으로 앱이 대화창을 부를 때
> 처음에 앱내부에서 쓰는 대화창 이력 아이디를 생성하게 하고 그걸로 계속 유지해서 부를 수 있도록 해. 그래야 하나의 문서의 편집의 맥락이 이어지지",
> "선택된 맥락은 맨 위가 아니라 메시지 입력란 위로 보이게 해라.", "대화창 호출 아이콘을 왼쪽에 표시하게 해라. 텍스트를 선택하면 나오게도 해라. 에이전트로 맥락을 넘기고 대화창을 호출 하는 등의
> 동작에 대한 설명이 잘 되어있어야 한다. 그래야 개발자들이 잘 쓰지", 그리고 편집기를 두고 "왜 편집기의 너비가 반쪽이냐".
> 그래서 작은 대화창은 일곱 번째 코어 페이지이자 창 `chat`(`chat.html`, 420×600)이 되어 메모 창 옆에 뜨고, 메모 창만 부를 수 있는 명령 `open_chat_window`(묶음 `CHAT_NAV`)가
> Rust 에서 검사한 요청(`ChatRequest`)을 초기화 스크립트·이벤트로 그 페이지에 넘긴다(§3·§6.6). 화면은 다루는 것 하나마다 **대화 이력 아이디**(대화 id 그 자체 — `newConversationId()`)를 한 번 만들어
> 그것과 함께 두고 부를 때마다 댄다 — 메모는 봉인 값 안의 `chatId`(§6.2·§6.6). 줄 단추는 줄의 왼쪽(글의 뿌리에 둔 여백)에 뜨고 글을 선택해도 뜬다. 고른 글은 메시지 입력란 바로 위에 보인다
> (`AgentChatWindow` 의 `aboveComposer`). 메모 편집기는 디자인 시스템이 글에 두는 680px 한도를 풀어 메모 칸을 다 쓴다. 개발자를 위한 안내는 설명서 §6.2 에 있다.
> 뒤집힌 것(본문에 줄을 그어 남겼다): 작은 대화창이 호스트 화면 위에 뜨는 `FloatingWindow` 이고 메모 창이 그 대화를 담는다는 것(§3·§6.2·§6.6), `topic` 의 `key`·`at` 과
> "호스트가 붙어 있는 동안 `key` 마다 대화 하나"·"새 대화" 단추(→ 대화 이력 아이디), `beforeSend`·`onWorking`(→ 부르기 전에 저장, `useAgentWorking`), 인용이 제목 아래 띠에 보인다는 것,
> 단추가 줄 끝에 뜬다는 것, 메모 창의 권한이 `NOTES`·`AGENT_LOCAL`·`UI_BOOT` 라는 것(→ `CHAT_NAV` 가 더해졌다), 화면 번들 `api` 6(→ 7, §9).
> 그대로인 것: r10 의 결정(샘플의 핵심 기능, 줄 단추와 작은 대화창은 베이스가 준다), 메모 창이 T1 으로 붙는다는 것(이제 에이전트가 일하는지 지켜보는 데만 쓴다),
> 메모 창에 앱 막대·대화 목록·러너 안내·`APP_NAV`·이벤트 권한이 없다는 것, 도구 다섯과 게이트·승인, 스키마 v4(대화 이력 아이디는 봉인 값 안이라 열을 더하지 않는다),
> 프로토콜 v2(대화 id 를 페이지가 내는 것은 v2 에 이미 있었다).
> r12 (2026-11-19, r11 을 다듬으며): 결정 — **줄 단추는 글의 왼쪽 여백 한 열에 서고, 메모마다 작업 폴더를 둘 수 있으며, 작은 대화창은 대화 창의 기본 기능을 아이콘으로 갖는다.**
> 줄 단추: 여백은 호스트의 것이다 — 글의 뿌리(`container`)의 시작 쪽 안쪽 여백(`padding-inline-start`, 단추의 24px 이상, 40px 을 권한다). 모든 단추가 줄의 들여쓰기와 상관없이 그 한 열의 가운데에 서고,
> 줄은 포인터의 높이만으로 고른다 — 여백에서든 목록의 들여쓰기에서든 짧은 줄의 끝 너머에서든 그 높이의 줄이므로, 단추로 가는 길에 줄을 잃지 않는다. 줄은 자기 행이 그 높이에 걸칠 때만 줄이다(`rowsOf`) —
> 목록 항목 사이의 틈(안쪽 목록이든 아니든)과 안쪽 목록만 든 항목에는 줄이 없다. 포인터가 멈춘 채 글이 스크롤되면 기억한 높이에서 다시 고른다. 긴 인용은 코드 포인트로 자른다. 메모는 `--note-gutter: 40px`(`app/src/styles.css`)(§6.2).
> 메모 머리: 고정·지우기는 아이콘 단추, 저장 상태는 제목 바로 뒤, 그리고 작업 폴더 아이콘 단추. **메모의 작업 폴더**: 메모 머리에서 이미 있는 작업 폴더 장치로 고른다 — `workspace.register-root{ key: 'notes/<메모 id>' }`, 앱의 폴더 선택 창.
> 경로는 페이지가 고르지도 보내지도 않는다(로컬 페이지가 받는 답에는 루트가 있고, 뷰 모델이 마지막 이름만 남긴다). 작은 대화창에 `workspaceId` 로 넘어가 첫 메시지의 `conversation.start` 에 쓰인다.
> 대화는 시작한 폴더에서 일하므로, 대화 이력 아이디가 있는 메모의 폴더를 정하거나 바꾸거나 풀면 늘 새 아이디를 준다(`notes_set_chat` 의 선택 인자 `replace`) — 그 대화가 시작된 것을 이 창이 알면 먼저 묻는다(바꾸기와 풀기는 묻는 글이 다르다).
> 바꾸면 앞의 대화는 대화 창의 목록에 남고, 풀면 그 작업 폴더가 없어져 앞의 대화는 읽기만 할 수 있다. 바꾼 뒤 그 메모를 보이던 작은 대화창은 새 대화로 돌아선다(`api.openChat(topic, retarget)` — 아무 창도 열거나 앞으로 가져오지 않는다).
> 에이전트가 그 메모를 고치는 동안 폴더 단추는 꺼진다. 부를 때 메모와 폴더 목록을 다시 읽는다(다른 메모 탭). 메모를 지우거나 폴더를 풀면 그 키의 등록을 지우고, 처음 고르기를 취소하면 앱이 남긴 빈 등록을 지운다.
> 그래서 메모 창은 이제 지켜보기만 하지 않는다 — 자기 대상(target)을 만들어 설정 기능 가운데 `registerFolder`·`removeFolder` 둘만 쥔다(§6.6). 키를 `notes/<메모 id>` 로 묶는 것은 화면의 규칙이다 — Rust 는 창마다 키를 가리지 않는다(설정 창과 같은 origin). 폴더를 읽는 것은 CLI 러너(claude·codex·ACP·단발 CLI)다 —
> 그 폴더를 작업 디렉터리로 돌며 자기 파일 도구로 읽는다. HTTP 러너(Anthropic·OpenAI 호환·Ollama, 코어의 도구 루프)는 앱 안의 메모 도구 다섯만 받아 파일을 읽지 못한다(§5.3, §10 Q22).
> 작은 대화창: 첨부·러너·모델·사고모드·권한을 아이콘만으로 두고(값은 툴팁과 접근 이름에), 시작 전에 고른 것은 `agent.start` 로, 시작한 대화에서 고른 것은 `setModel`·`setEffort`·`setMode` 로 간다.
> 첨부는 보낼 때 올린다. 첫 메시지의 사고모드·첨부 단계가 실패하면 그 창에 알리고, 보내지 못한 글은 그 대화의 입력란에 돌려놓는다. 대화 창에서 지운 대화(`SessionSummary.lost`)는 시작하지 않은 것으로 보여, 다음 메시지가 같은 id 로 다시 시작한다(지난 기록은 비운다).
> 작업 폴더를 보이고, 인용은 세 줄까지 보인다. 창은 입력란을 따라 자란다 — 명령 `chat_window_grow(extra)`(0~44 논리 px, 창 `chat` 만, 앱이 이미 더한 것과의 차이만큼,
> 화면 아래 끝에서 멈춘다), 명령 묶음 `CHAT_WINDOW`, `capabilities/chat.json` 의 `allow-chat-window-grow`. `ChatRequest` 에 `workspaceId`(`wks_` id 형식을 검사한다)가, `open_chat_window` 에 선택 인자 `retarget` 이 더해졌다(§6.2·§6.6).
> 뒤집힌 것(본문에 줄을 그어 남겼다): 줄 단추가 달려 있는 동안 글의 뿌리에 왼쪽 여백 36px 을 더한다는 것과 단추가 줄의 시작에 뜬다는 것(§6.2), 메모 창의 에이전트 연결은 지켜보는 데만 쓴다는 것(§3·§6.6),
> 앱에 이미 있는 id 의 시작이 `scope` 로 거절되면 목록에 그 대화가 나타나기를 8초까지 기다린다는 것(→ 목록을 다시 읽어 그 대화로 답한다, §6.2).
> 바로잡은 것: r11 의 본문은 메모 창이 http(s) 링크를 연다고 적었으나 `capabilities/notes.json` 에는 그 권한이 없다 — 링크를 여는 것은 대화를 그리는 작은 대화창이다(§6.6).
> 그대로인 것: r10·r11 의 결정, 도구 다섯과 게이트·승인, 스키마 v4(폴더는 작업 폴더 표에 있고 메모에는 키의 규칙만 있다), 프로토콜 v2(`workspace.register-root{ key }`·`conversation.start{ workspaceId }` 는 P3 부터 있었다),
> 화면 번들 `api` 7(7 을 실은 번들을 아직 내지 않아 `chat_window_grow` 도 같은 번호에 든다, §9).
> 이 문서는 `ari/base/docs/` 로 옮겼다. 본문의 `desktop/`·`web/`·`api/`·`standalone/`·`docs/…` 경로는 **이슈트래커 저장소**
> (이 저장소 기준 `../../issue-tracker`) 기준이다 — 단 `app/`·`packages/`·`server/`·`web/`·`scripts/`·`protocol/` 로 시작하는 경로와 `src/…`(앱 크레이트 `app/src-tauri/src` 기준)는 이 저장소의 것이다. 조사 원문은 `docs/research/`.
> 근거 조사: `desktop/src-tauri/src` 전 모듈 분류, `web/src/agent/**`·에이전트 UI 분류, `standalone/server`·`desktop/src`·shell 분류.

## 1. 목표와 범위

> **이름 (2026-11-17 결정)**: 이 앱은 **아리베이스(Ari Base)** — 아리덱과 다른 제품들이 그 위에 올라가는 바탕이다.
> 저장소·slug 는 `ari-base`. 아리베이스 자체의 `brand.json` 기본값은 `productName: "Ari Base"`, `slug: "ari-base"` 이고, 가져간 제품은 이 파일만 바꾼다(§8).
> 상표(KIPRIS)·도메인은 아직 확인 전. "Ari Base" 라는 이름의 제품은 검색에 없었지만 같은 분야에 "Ari" 를 쓰는 제품이 있다 —
> `j35dev/Ari`(에이전트·MCP 데스크톱 앱), Ari Helper(맥 온디바이스 AI 도우미), `ari-os/ari`(플러그인 프레임워크). 이름을 밖에 내기 전에 확인할 것.

`desktop/`(Tauri 앱) + `standalone/server/`(단독버전) 에서 이슈·프로젝트·조직·트리거 같은 도메인을 걷어 내고,
**다른 제품을 같은 모양으로 만들 때 출발점이 되는 템플릿**을 만든다. 그 모양은 **앱**이다(r9) — 러스트(Tauri) 앱 하나에 에이전트 대화 모듈과
번들 웹 화면이 들어 있고, 서버는 없다. 서버가 필요한 제품은 선택 모듈을 켠다(§3.1).

> **주인의 결정 (2026-11-19, r9)**: "단독버전을 어떻게 만들지는 개발자가 알아서 하는 거고, 기본으로는 앱이 러스트로 되어 있으니 러스트 창을 실행하면 되는 거다.
> 샘플로 메모앱을 만들라는 거지. 단독버전이라는 게 이슈트래커처럼 로컬 서버+웹클라이언트가 아니라, 러스트(타우리)+에이전트 대화 모듈+웹 UI 가 되어야 한다.
> 베이스(템플릿) 앱은 샘플 창(메모), 대화 창, 설정 창 3개만 있으면 되지 않겠냐."
> 이어서 정한 것: 로컬 서버 코드는 저장소에 남기되 빌드에서 뺄 수 있어야 한다. 로그(에이전트 호출 기록)는 남긴다. 홈 화면(서버 목록)과 단독버전 관리는
> 포크한 개발자가 원하면 켜서 쓴다. 앱을 켜면 개발자의 창(메모 샘플)이 먼저 뜨고, 러너가 설정돼 있지 않으면 안내를 보인다.

**이 아리베이스의 목적**: 핵심 기능만 얹으면 *에이전트가 대화 중에 앱의 기능을 쓰고, 앱이 에이전트를 일꾼으로 쓰는* 제품이
되는 바탕. 예) "AI 를 이용한 개발 테스트" 앱 — 과제를 내주고, 응시자가 AI 와 대화하며 목표물을 만들고, 그 결과를 채점한다.
이 앱이 새로 만들 것은 과제·제출·점수라는 도메인과 도구 몇 개뿐이고, 대화·러너·창·저장소·배포는 아리베이스가 준다(§5.5).
여러 사람이 같은 데이터를 봐야 하는 제품이면 서버를 두고 선택 모듈 `servers` 와 T3 로 그 서버의 화면을 띄운다(§5.1·§12).

**대화가 되는 곳**: 기본 빌드에서는 **앱 자체 화면** 하나 — 메모·대화·설정 창과 작은 대화창(r11)(T1, §5.1). 선택 모듈 `standalone` 을 켠 빌드에는
**내장 서버(단독버전) 화면**(T2)이, 나중에 서버 제품으로 배포했을 때는 **원격 서버 화면**(T3 — 이슈트래커처럼 서버가 계정을 인증한 뒤 연결,
`servers` 위)이 더해진다. 어느 곳이든 같은 프로토콜·같은 `agent-client` 로 붙는다(§2).
~~대화가 되는 곳은 세 군데다 — 앱 자체 화면(서버 없이), 내장 서버(단독버전) 화면, 그리고 나중에 서버 제품으로 배포했을 때의 원격 서버 화면~~ (r9: 기본은 하나, 나머지 둘은 선택 모듈 위)

남기는 것:

| # | 기능 | 출처 |
|---|---|---|
| F1 | 앱 ↔ 로컬 AI 에이전트(Claude Code·Codex·Gemini·ACP·HTTP 러너) 대화 | Rust `runtime/`·`transport/`·`crypto/`, 웹 `agent/relay`·`agent/transport`·`AgentLiveDialog` |
| F2 | 에이전트 설정 화면·기능 — **계정**(구독·종량·로컬, 같은 서비스 여러 계정)·러너 감지/테스트/모델·세션 기본값 (§6.5) | `runtime/runners.rs`·`probe.rs`, 웹 `LocalAgentSettings.vue` |
| F3 | ~~탭이 있는 창 관리 — 탭·세션 복원·확대/축소·창 위치·트레이~~ → **앱의 창(r9)**: 기본 창 넷(메모·대화·설정·활동 로그)과 확인 창, 창 위치·확대/축소·메뉴·트레이. 탭·세션 복원·서버 창은 선택 모듈 `servers` | `placement`·`zoom`·`menu`·`tray`, 새 `shell/app_windows.rs`. `servers`: `shell/servers.rs` 의 일반 부분·`tab_icon` |
| F4 | ~~대시보드(예제)~~ → **메모 예제(r9)**: 앱 안의 샘플 창 — 목록·검색·마크다운 편집의 작은 메모 앱. ~~에이전트 쪽은 도구(F5)로만 보여 준다(§6.6).~~ 메모의 줄에서 작은 대화창을 열어 에이전트에게 메모를 고치게 한다 — 에이전트는 도구(F5)로 읽고 쓴다(r10, §6.6). 단독버전 쪽 짝은 `web/` 의 메모 대시보드(§6.3) | 신규 |
| F5 | **에이전트 → 앱**: 에이전트가 대화 중에 앱 기능(도구)을 호출 | `runtime/mcp_proxy.rs`(루프백 MCP)·코어의 도구 루프 → 게이트 → 앱 안의 도구 호스트(r9, §5.3). `standalone`: 서버 `/api/mcp` |
| F6 | **앱 → 에이전트**: 화면이 에이전트에게 일회성 작업을 맡기고 결과를 받음 | `runtime/runner_ask.rs`(`runners.ask`) |

뺀 것: 이슈·문서·CRM·배포관리·트리거·개인 작업(job)·빠른 검색의 이슈 도구 루프·사이트 위젯·OAuth(구글/슬랙)·
초안 넘기기(`sitk://draft`)·서버 등록(페어링·임대·기기 토큰)·원격 중계·공유·git 단계 보드·Postgres.

빌드에서 빼는 것(r9 — 저장소에는 남는다): 홈 화면의 서버 목록·서버 창(`servers`), 단독버전 — 로컬 서버 `server/`·웹 `web/`·감독자·관리 화면(`standalone`). 무엇이 어느 모듈인지는 §3.1.

비목표: 이슈트래커의 낱말(이슈·프로젝트·조직·트리거)을 코어에 다시 들이는 것. 아리베이스는 이슈트래커에서 **떼어 낸 뒤 독립**하고,
이슈트래커는 아리베이스로 만든 서버 제품의 하나로 그 위에 올라온다(§12). 방향은 한쪽이다 — 아리베이스가 upstream.

## 2. 핵심 결정 — 대화 UI 를 어디에 두나

조사 결과(P0, 이슈트래커 코드) 가장 큰 사실: **대화·러너 설정 화면은 앱(`desktop/src`)에 없고 서버가 내려주는 웹(`web/`)에 있다.**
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

**r9 에서 다시 봤다 — A 는 그대로다.** r9 로 서버 화면이 선택 모듈이 되어, 기본 빌드에서 대화가 되는 곳은 앱 자체 화면(T1) 하나다.
그러면 B 의 "가장 작다"가 다시 솔깃하지만 뒤집지 않는다.
- A 의 프로토콜은 지금 번들 화면이 쓰는 바로 그 경로다 — 메모·대화·설정 창도 `agent-client` 의 `LocalRelayTransport` 로 IPC 위에서 봉투 `/v1/*` 를 주고받는다.
  B 로 가면 기본 화면만 다른 전송을 갖게 되어, 모듈을 켠 빌드에서 경로가 둘로 갈린다.
- A 가 열어 두는 것이 선택 모듈과 다음 단계다 — `standalone` 의 서버 화면(T2), 원격 서버 화면(T3 → I1 의 이슈트래커), 서버의 웹이 Vue 여도 쓰는 프레임워크 무관 클라이언트(§12.1).
- B 의 "가장 작다"는 짓기 전의 비교였다. A 의 비용(`crypto`·`transport`·`agent_window`, ~10k 줄)은 P2·P3 에서 이미 치렀고 fixture·벡터·테스트로 검증됐다.
  지금 B 로 바꾸는 것은 작아지는 일이 아니라 새로 짜는 일이다.
- B 의 단점으로 적은 "단독버전을 둘 이유가 약해진다"는 r9 가 받아들였다 — 단독버전은 이제 기본이 아니다. 그것은 A 를 고른 근거의 일부였을 뿐이고, 남은 근거(한 경로·T3)는 그대로다.
- A 의 단점 "템플릿치고 무겁다"는 일부 덜었다 — 서버 목록·단독버전·MCP 클라이언트는 끈 빌드에 컴파일되지 않는다(§3.1). 봉투 암호·전송은 기본 빌드에도 남는다.

## 3. 전체 구조

```
ari-base/
├─ brand.json                 # 제품 식별자 + 켤 선택 모듈(`modules`) — 유일한 정본 (§8)
├─ app/                       # ← desktop/  Tauri v2 + Rust
│  ├─ src-tauri/src/          #   §4. 샘플 기능은 `notes/` (§6.6)
│  ├─ src-tauri/capabilities/ #   코어 권한 파일 (`tauri.conf.json` 에 나열)
│  ├─ src-tauri/modules/      #   선택 모듈의 권한 파일 — 그 모듈을 켠 빌드만 실행 때 더한다 (§3.2)
│  ├─ src/                    #   번들 화면 (React + Astryx): 메모(샘플)·대화·설정(+계정·러너)·활동 로그·확인 창·러너 안내·작은 대화창
│  │                          #   + `servers`: 홈(서버 목록), + `standalone`: 단독버전 관리
│  └─ scripts/                #   릴리스·버전·화면 번들·브랜드 검사 (§9)
├─ packages/
│  ├─ agent-client/           # ← web/src/agent/{relay,transport} + 상태 스토어. 프레임워크 무관 TS (§6.1)
│  └─ agent-ui/               # React + Astryx: 대화 창·세션 목록·권한 상자·계정/러너 설정·줄 단추·작은 대화창 (§6.2)
├─ protocol/                  # ← desktop/protocol  fixture + check-fixtures.mjs (v2, §5)
├─ scripts/                   # modules.mjs(선택 모듈 해석)·verify.sh(한 구성의 모든 검사)·gen-tauri-conf.mjs (§3.2)
├─ web/                       # 선택 모듈 `standalone`: 단독버전 웹 (React + Astryx) — 메모 대시보드 + 세션/대화 (§6.3)
└─ server/                    # 선택 모듈 `standalone`: ← standalone/server  Node 단일 프로세스, Postgres 없음 (§6.4)
```

yarn workspaces 로 `packages/*` 를 `app/` 과 `web/` 이 함께 쓴다. UI 는 전부 **Astryx(React 19, StyleX)** 이고 테마도 Astryx 테마 하나를
양쪽이 import 한다 — 지금 `desktop/src/theme.css` 를 웹 테마에서 **복사**해 두는 문제(바이트 동일 유지 규칙)가 사라지고, 공용 UI 묶음(`ui-kit`)을 따로 떼어 낼 일도 없다.

**코어** = `app/src-tauri`(Rust, 선택 모듈 부분 밖) + `packages/agent-client` + `packages/agent-ui`. 따로 크레이트·패키지로 발행하지 않는다 —
아리덱과 이슈트래커 앱은 **이 저장소를 upstream 으로 둔 포크**로 코어를 받는다(§12, Q8). 그래서 코어에는 특정 제품의 자리를 만들지 않는다.
메모 샘플(`notes/`·`Notes.tsx`·스키마 v3 의 `notes` 표)은 기본 빌드에 들어 있지만 코어가 아니라 **포크가 바꿔 끼우는 자리**다(§6.6).

```
 앱 (Tauri) — 기본 빌드
   창: [메모(샘플)] [작은 대화창] [대화] [설정] [활동 로그] + 확인 창
      │ IPC agent_loopback_frame (봉투 /v1/*)              │ 화면 명령 notes_*
      ▼                                                    ▼
   agent_window (T1) → transport/local → CommandCore     notes/ (도메인 함수)
      → sessions / one-shot → CLI·ACP·Codex·HTTP 러너          ▲
      → 도구: mcp_proxy · 도구 루프 → 게이트 → AppToolHost ────┘

   + servers    : 홈(서버 목록)·서버 창과 탭·창 로그인·딥 링크
   + standalone : 감독자 ──spawn──▶ server/ (node start.js) — 그 화면은 서버 창(T2), 도구는 그 서버의 /api/mcp
```

**앱을 켜면**: 개발자의 창이 먼저 뜬다 — 템플릿은 메모 창(`shell::open_app` 이 `app_windows::open(…, AppWindow::Notes, …)`; `servers` 를 켠 빌드는 저장된 서버 세션도 다시 연다).
창은 `src/shell/app_windows.rs` 의 여섯(`notes`·`agent`·`settings`·`logs`·`guide`·`chat`)과 확인 창(`src/runtime/confirm_window.rs`)이다.
~~**메모 창(앱의 주 창)은 앱의 것만 담는다** — 앱 막대도, 러너 안내도, 에이전트 연결도 없다.~~ ~~(r10) **메모 창(앱의 주 창)은 앱의 기능과, 그 기능을 에이전트로 다루는 줄 단추·작은 대화창을 담는다**(§6.6) — 그래서 대화·설정 창처럼 T1 으로 붙는다. 앱 막대, 대화 목록, 러너 안내는 없고 다른 창을 열지도 않는다(`APP_NAV` 가 없다).~~ (r11) **메모 창(앱의 주 창)은 앱의 기능과, 그 기능에서 에이전트를 부르는 줄 단추를 담는다**(§6.6). 대화는 줄 단추가 여는 **작은 대화창**(창 `chat`)에 있다 — 메모 창 옆에 뜨는 따로 선 창이고, 한 번에 하나이며, 탭이 아니고, 닫으면 없어진다(대화는 남는다). 메모 창이 열 수 있는 창은 그것 하나다(`open_chat_window`, 명령 묶음 `CHAT_NAV` — `APP_NAV` 는 여전히 없다). 메모 창은 T1 으로 붙지만 ~~그 연결은 에이전트가 열린 메모를 고치는 중인지 지켜보는 데만 쓴다~~ (r12) 그 연결은 에이전트가 열린 메모를 고치는 중인지 지켜보고, 메모의 작업 폴더를 등록·해제하는 데(`workspace.list`·`workspace.register-root`·`workspace.remove`) 쓴다 — 대화는 그리지 않는다. 앱 막대, 대화 목록, 러너 안내는 없다. 다른 창으로 가는 길은 메뉴(메모 ⇧⌘M · 대화 ⇧⌘A · 설정 ⌘,)와 트레이다.
macOS 에서 창은 탭이고 탭 묶음은 둘이다 — 앱의 창(메모 창과 "새 메모 탭" ⌘T 로 더 연 메모 창 `notes-2`…)과 에이전트 모듈의 창(대화·설정·활동 로그). 둘은 섞이지 않고, 대화와 설정은 언제나 한 창의 두 탭이다(`shell/tabs.rs`). 그래서 macOS 에서는 앱 막대를 그리지 않는다. 러너 안내 창과 작은 대화창은 어느 묶음에도 들지 않는다 — 다른 창 앞에 뜨는 작은 창이다.
대화·설정 창(에이전트 모듈 쪽)의 앱 막대(macOS 밖)는 `open_app_window`(명령 묶음 `APP_NAV`)로 대화·설정 둘만 오간다(메모 단추는 두지 않는다 — 앱의 창은 메뉴·트레이로 간다) — 페이지가 열 수 있는 것은 그 셋과 러너 안내 창이고,
활동 로그 창은 메뉴·트레이에서 연다. 작은 대화창은 `open_app_window` 로 열리지 않는다 — 메모 창의 `open_chat_window` 만 연다(r11). 쓸 수 있는 러너가 없으면 러너 안내 창(`shell/runner_guide.rs`, `app/src/screens/Guide.tsx`)이 메모 창 앞에 뜬다 —
띄울 때 한 번, 그리고 대화 창에서 러너 없이 새 대화를 누를 때. 창은 하나뿐이고 닫으면 닫힌다. 그 페이지는 러너를 쓸 수 있는지 묻기와 자기 닫기(`RUNNER_GUIDE`),
설정 창 열기(`APP_NAV`)만 받고 에이전트 연결은 없다 — "쓸 수 있음"은 Rust 가 저장된 러너와 이 컴퓨터 탐지로 대화 창과 같은 규칙에 따라 답한다.
대화 창의 빈 화면 안내(`RunnerGuide.tsx`)는 그대로다.
번들 페이지는 `notes.html`·`agent.html`·`settings.html`·`logs.html`·`confirm.html`·`guide.html`·`chat.html`(+ `servers`: `home.html`, + `standalone`: `standalone.html`)이고,
`src/shell/pages.rs` 는 `ui_update::PAGES` 에 든 경로만 번들 화면으로 알아본다.

### 3.1 기본 앱과 선택 모듈 (r9)

| 구성 | 들어 있는 것 | Rust (`app/src-tauri/src`) | 페이지 | 권한 파일 | 그 밖 |
|---|---|---|---|---|---|
| 기본(코어 + 샘플) | 메모·대화·설정·활동 로그·러너 안내 창과 작은 대화창, 확인 창, 러너·계정, 앱 안의 도구 호스트, T1 | 아래 두 줄 밖의 전부 | `notes` `agent` `settings` `logs` `confirm` `guide` `chat` | `app/src-tauri/capabilities/*` | — |
| `servers` | 홈(서버 목록), 서버 창·탭·세션 복원·탭 아이콘, 창 로그인 토큰, 딥 링크 처리, 연결된 서버 페이지의 창 명령 | `shell/{servers,commands,tab_icon,login_vault}.rs`, `window_login` 의 토큰 명령, `lib.rs` 의 딥 링크 처리 | `home` | `app/src-tauri/modules/servers/capabilities/*` | — |
| `standalone`(`servers` 필요) | 단독버전 — 앱이 자식으로 띄우는 Node 서버와 그 관리 화면, T2, 그 서버의 MCP 도구 호스트 | `standalone/**`, `runtime/toolhost/mcp_http/client.rs`(`McpHttpHost`·`TokenSource`) | `standalone` | `app/src-tauri/modules/standalone/capabilities/*` | `server/`, `web/` |

`mcp_http` 의 `handler`(루프백 프록시가 MCP 를 끝내는 쪽)는 코어에 남는다 — 모듈에 든 것은 원격 서버를 부르는 클라이언트뿐이다.
뒤에 올 모듈 `jobs`·`git`(§12.3, I4)도 같은 스위치를 쓴다.

### 3.2 스위치 — 목록 하나가 다섯 곳을 정한다 (r9)

1. **목록**: `brand.json` `modules`(템플릿은 `[]`). 환경변수 `ARI_MODULES`(`all`·`none`·쉼표 목록)가 덮는다. 푸는 곳은 `scripts/modules.mjs` 하나 —
   모듈과 의존(`MODULES`), 코어 페이지(`CORE_PAGES`), 모듈 페이지(`MODULE_PAGES`). 모르는 이름이나 빠진 의존은 거절한다.
2. **Cargo 기능**: `app/src-tauri/Cargo.toml` 의 `servers`, `standalone = ["servers"]`. `app/` 의 `yarn dev`·`yarn build` 와 `scripts/verify.sh` 가
   `node scripts/modules.mjs --features` 를 붙이고, `app/src-tauri/build.rs` `verify_modules` 는 목록과 켜진 기능이 다르면 빌드를 거절한다.
3. **명령**: `build.rs` `verify_command_list` 가 `generate_handler!` 의 줄을 `#[cfg(feature = …)]` 까지 읽어 `command_names::registered(...)` 와 맞춰 보고,
   tauri-build 에 넘기는 명령 목록도 그것이다 — 끈 모듈의 명령은 등록도 허용도 되지 않는다.
4. **권한**: 코어 권한 파일은 `app/src-tauri/capabilities/`(`tauri.conf.json` 에 나열), 모듈 것은 `app/src-tauri/modules/<module>/capabilities/` 에 두고
   켠 빌드만 시작할 때 `add_capability` 로 더한다(`shell::module_capabilities`).
5. **화면**: Vite 는 그 구성의 페이지만 빌드하고(`pages(modules)`), `ui_update::PAGES` 가 같은 목록이다 — 다른 구성의 화면 번들은 받지 않는다(§9).

검증은 구성마다 명령 하나다 — `yarn verify`(brand.json 의 구성)와 `yarn verify:all-modules`(`ARI_MODULES=all`), 둘 다 `scripts/verify.sh`.
CI(`.github/workflows/ci.yml`)는 두 구성을 macOS 작업 둘로 돌린다.

## 4. 앱(Rust) — 모듈별 처리

> §4.1~4.4 는 P0 조사 때 **이슈트래커 코드 기준**의 분류다 — 줄 수·파일 이름은 그때 것이고 지금 크레이트와 다를 수 있다(실제 줄 수는 설명서 §3.2).
> 지금 크레이트에서 무엇이 코어이고 무엇이 선택 모듈인지는 §3.1, 도구 호스트의 지금 모양은 §4.4 끝과 §5.3.

현재 88,977 줄. 분류 합계: 유지 ~22.9k · 일반화 ~34.5k · 삭제 ~15.1k · 선택 ~16.6k.
목표는 **~40k 줄**(테스트 제외)이다.

### 4.1 그대로 가져간다
- 러너: `runners.rs`·`probe.rs`·`runner_ask.rs`, `acp.rs`·`codex.rs`, `transports/*`(cli·openai_compat·anthropic·tail·agy_stream)
- 명령/이벤트 코어: `dedupe`·`turns`·`outbox`(EventLog 부분)·`permissions`·`events`·`attachments`·`picked`·`quick_folders`·`confirm_window`·`shellenv`·`vault`
- `crypto/`(records.rs 제외), `transport/{guard,session,envelope,local,mod,routes}`
- `storage/{device,lock}`, `http.rs`·`logbuf.rs`·`metrics.rs`
- shell: `placement`·`zoom`·`tab_icon`(r9: `servers`)·`content_filter`(원격 페이지를 열 때만 필요)
- `updater.rs`·`ui_update.rs`(URL 만 brand 로)
- `runtime/mcp_proxy.rs` — F5 의 핵심. 세션마다 무작위 capability URL(`http://127.0.0.1:<port>/mcp/<cap>`)을 주고, 요청 시점의
  자격 증명으로 `{origin}/api/mcp` 에 전달한다. 에이전트 설정 파일에는 자격 증명이 들어가지 않는다 (P4: 전달하지 않고 MCP 를 직접 끝낸다 — §4.4)

### 4.2 일반화한다

| 모듈 | 바꾸는 것 |
|---|---|
| `shell/agent_window.rs` | 신뢰 판정을 §5.1 의 T1~T3 로 교체. manifest 는 프로토콜 버전 확인용으로만 남기고, `/api/auth/me`·enrollment·`start_lease_for` 제거. 성공 시 `ApprovedBrowsers::approve_window` 는 그대로 |
| `runtime/commands.rs` | `job.*`·`trigger.*`·`quick.*`(도구 루프)·`draft.take`·`conversation.share`·`attachment.put-remote`·git/task 분기 삭제. lease gate 를 안 건다(기본값 `AlwaysActive`) |
| `runtime/sessions.rs` | `issue_code`·`issue_title`·`job_token`·`job_lease` 제거, `context`(§5.2)로 대체. job 토큰 분기 삭제. MCP 연결 대상은 §5.3 규칙(앱이 대화의 origin 으로 정한다)으로 |
| `runtime/quickchat.rs` | `RuntimeModelRunner`(~400줄)만 떼어 `oneshot.rs` 로 — §4.4. 나머지(`HttpTrackerApi`) 삭제 |
| `runtime/protocol.rs`·`bridge.rs`·`conversations.rs` | §5.2 프로토콜 v2 |
| `runtime/deployments.rs`·`context.rs`·`workspaces.rs`·`projects.rs`·`sandbox.rs` | "deployment" → **origin**. 작업 폴더 키 `(deployment, org_id, project_prefix)` → `(origin, workspace_key)`. 허용 cwd = 등록된 작업 폴더 |
| `runtime/mcp.rs` | 설정 파일 쓰기 도우미(`write_claude_config`·`write_codex_home`·`acp_entry`)만 남김. 토큰 발급·`SERVER_NAME`·`TOKEN_SCOPES` 삭제 |
| `runtime/recovery.rs`·`auth/lifecycle.rs` | "모두 멈춤"만 남김. 트리거 중단·임대 재확인·기기 로그아웃·조직 접근 상실 경로 삭제 |
| `shell/servers.rs` | "서버 목록"을 **탭 대상(origin) 목록**으로. 탭 그룹·세션 복원·제목·창 생성(~2.4k 줄)은 유지. `ServerEntry` 에서 `standalone` 특수 처리는 단독버전 모듈 쪽으로. r9: 이 파일 전체가 선택 모듈 `servers` |
| `shell/window_login.rs` | 커밋된 문서 origin·epoch 게이트는 유지(보안 핵심, 코어). 토큰 저장은 단독버전 토큰 하나만. r9: 토큰 명령은 `servers`, 메모 명령의 게이트(창 `notes` 의 번들 `/notes.html`)는 코어 |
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
r9: 선택 모듈의 장치(§3.2)가 생겼고 먼저 들어온 모듈은 `servers`·`standalone` 이다. `jobs`·`git` 은 I4 에서 같은 장치로 들어온다.

`standalone/*.rs` 는 지우지 않고 **다시 쓴다**(§6.4) — `Supervisor`·`package.rs`·`release.rs`·HS256 서명은 그대로 쓸 수 있다. r9: 이 묶음 전체가 선택 모듈 `standalone` 이다.
VC++ 런타임(`vc_runtime*.rs`, 926줄)은 Postgres 때문에만 필요했으므로 삭제.

### 4.4 러너 경로 통합과 도구 호스트
지금은 상주 세션(claude·codex·gemini)만 `conversation.start` 로 대화하고, 나머지(ollama·anthropic·lmstudio·agy·
cursor-agent·aider)는 `kind:"quick"` → 이슈 도구 루프 안의 `RuntimeModelRunner` 로만 돈다. 도구 루프를 지우면
이 러너들이 대화 경로를 잃는다. 그래서 `RuntimeModelRunner` 를 **one-shot 세션**으로 떼어, `sessions::start` 가
러너 종류에 따라 상주/one-shot 을 고르게 한다. 페이지 입장에서는 러너 종류와 무관하게 같은 대화다.

**도구 호스트(`ToolHost`)** — "도구 목록 + 호출" 인터페이스 하나를 코어에 둔다. 세션은 러너 종류에 따라 두 길로 같은 도구를 쓴다.

```
            ┌── MCP 러너(claude·codex·gemini CLI) ── mcp_proxy(루프백) ──┐
세션 ───────┤                                                          ├─▶ 게이트 ─▶ ToolHost ─┬─ 앱 안의 도구 AppToolHost (기본, r9)
            └── HTTP 러너(API 키·ollama) ── 코어의 도구 루프 ───────────┘                      ├─ 단독버전 서버의 /api/mcp — McpHttpHost (`standalone`)
                                                                                                  └─ (T3) 원격 서버의 /api/mcp (§10 Q15)
```

HTTP 러너용 **도구 루프**는 현행 `quickchat.rs` 의 것을 살린다 — 이슈 API 의존(`HttpTrackerApi`·`/agent/intents`)만 떼어 `ToolHost` 를 부르게 한다.
`quick.*` 명령·제안/이동 전용 이벤트는 지운다(보통 대화의 도구 호출·권한 상자로 대체).

**P4 에서 달라진 것**: 도구 루프는 살리지 않고 새로 썼다(`runtime/toolloop.rs`) — 옛 루프는 모델 출력에서 도구 호출을 찾아 그대로 믿어서(보안성 검토 S-13) P3 에서 지웠고,
새 루프는 세 방언(Anthropic·OpenAI 호환·Ollama)의 네이티브 tool-call 필드만 읽는다. `mcp_proxy` 는 서버로 전달하지 않고 MCP 를 직접 끝낸다 —
`initialize`·`tools/list`·`tools/call` 만 답하고, 두 길 모두 게이트(`toolhost/gate.rs`) 하나를 거쳐 `ToolHost` 에 닿는다.
단발 대화의 `set-mode` 는 HTTP 러너면 안전 모드나 `bypassPermissions`(이 컴퓨터의 확인)만 받고, 단발 CLI 면 거절한다(실행 형태가 시작 때 정해진다).
HTTP 대화의 첨부는 텍스트 파일을 합쳐 256 KiB 까지 메시지에 넣고 그 밖은 `attachment_unsupported` 다.

**r9 에서 달라진 것**: `ToolHost` 의 구현은 둘이다 — 앱 안의 도구 호스트 `AppToolHost`(`runtime/toolhost/app.rs`, 코어, 기본 빌드의 유일한 호스트)와
MCP-over-HTTP 클라이언트 `McpHttpHost`(`runtime/toolhost/mcp_http/client.rs`, `standalone`). 기능은 `AppTool` 로 `AppToolHost` 에 얹고(§5.3·§6.6),
게이트는 둘 모두 앞에 같다 — 앱 안의 쓰기 도구도 서버의 것과 똑같이 승인을 기다린다. 아리덱 문서 §5.4 가 요구한 "앱 안의 도구" 호스트가 이것이다.

## 5. 신뢰 모델과 프로토콜 v2

### 5.1 신뢰 — 계정·서버 등록 없이 origin 으로

| 등급 | 대상 | 조건 | 저장 |
|---|---|---|---|
| T1 | 앱 번들 화면 — origin `app://bundled`. 메모·대화·설정 창과 작은 대화창(r11)(+ `servers`: 번들 화면을 띄운 서버 창). 기본 빌드에는 이 등급만 있다(r9) | Tauri ACL 이 이미 보장. 창의 커밋된 문서가 지금의 번들 화면일 때 바로 연결(`shell/agent_window.rs` `decide`). 활동 로그·확인 창은 대화를 받지 않는다 | 없음 |
| T2 | 단독버전 | 선택 모듈 `standalone` 을 켠 빌드에서만(r9 — 끈 빌드에는 `Trust::Standalone` 이 없다). origin 이 살아 있는 자식 프로세스의 `ready.origin` 과 같을 때만(현행 `standalone/mod.rs:120` 규칙) | 없음 |
| T3 | 원격 서버(서버 제품으로 배포한 뒤) | 이슈트래커 방식 — 서버가 계정을 인증하고(`/api/auth/me`), 이 컴퓨터를 그 계정 앞으로 등록(`/api/agent/devices/*`)하고, 임대로 유지. 서버 창에 뜨므로 `servers` 위에 선다 | `enrollments` 행 |

~~**v1 은 T1·T2 만 구현하고 T3 는 이음매만 남긴다**~~ → **기본 빌드는 T1 만, `standalone` 을 켠 빌드는 T1·T2 를 구현하고, T3 는 이음매만 남긴다**(r9, §10 Q2). T3 를 붙일 때 다시 설계하지 않도록 지금 지키는 것:
- `origins.trust_kind`(`bundled`·`standalone`·`server`) 컬럼, attach 응답은 세 등급 모두 현행 `PairedDevice` 모양
- `CommandCore` 의 `LeaseGate` 트레이트는 남긴다(v1 은 기본값 `AlwaysActive`)
- `mcp_proxy::Upstream` 은 enum 으로 둔다 — v1 `Standalone`(앱이 서명한 토큰), 나중에 `Account`(기기에 묶인 서버 토큰)
  → P4: 프록시가 전달을 그만둬 `Upstream` 은 없다. 자격 증명은 도구 호스트의 토큰 출처(`mcp_http::TokenSource`, v1 은 단독버전 감독자가 요청마다 서명하는 `McpTokens`)에 있고, T3 의 기기에 묶인 토큰은 그 자리의 다른 구현이다
  → r9: `TokenSource` 와 클라이언트는 지금 `standalone` 안에 있다. T3 가 쓰려면 밖으로 꺼내야 한다(§10 Q15)
- `window_login` 의 창별 토큰 저장·문서 origin 게이트는 일반형으로 유지(r9: 토큰 저장은 `servers`, 게이트는 코어)
- 서버 `auth/` 는 미들웨어 인터페이스 + `standalone-token` 구현 하나
- T3 를 붙이는 날 이슈트래커에서 옮겨 올 것: 앱 `auth/{pairing,enrollment,lease,disconnect}.rs`(~4.8k 줄), 서버 `relayDeviceService`·`/api/agent/devices/*`

공통으로 현행 게이트를 유지한다: 서버 창 라벨, 커밋된 최상위 문서 origin, 창 epoch 바인딩, 명령 `seq` 순서.

**위험**: 연결된 페이지는 로컬 에이전트를 몰 수 있다(파일 쓰기·명령 실행). T1·T2 는 앱이 직접 띄운 화면이라 범위가 좁고,
T3 는 서버 인증 뒤에 둔다. 공통 완화: 권한 상자(도구 승인)는 그대로, 작업 폴더 밖 cwd 거부(`sandbox.rs`).
bypass 계열 모드의 허락은 확인 창이 이름을 보여 준 모드 하나와 작업 폴더에 묶이고, 더 안전한 모드로 바꾸면 끝난다(P4).
기본 빌드에서는 웹 origin 을 띄우는 창이 없어서(`servers` 가 없으면 서버 창도 없다) 대화를 몰 수 있는 페이지가 번들 화면뿐이다(r9).

manifest 는 `GET {origin}/.well-known/<brand.slug>-agent.json` → `{ protocolVersions: [2] }` 하나만 본다
(`relay.enabled`·`deploymentOrigin` 제거). 서버 화면(T2·T3)에만 해당한다 — 번들 화면은 manifest 가 없다.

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
다음 제품이 자기 도메인 객체(예: 이슈, 문서, 주문)를 붙이는 **확장점**이다. 메모 창이 이걸 시연한다(§6.6 — `context{ kind:'note', id, title }`). ~~(r9 다듬기: 메모 창은 대화를 시작하지 않는다 — 확장점은 그대로이고, 예는 설명서 §6.3)~~ (r10: 줄 단추가 연 작은 대화창이 이 `context` 와 `instructions` 로 대화를 시작한다. r11: 그 대화의 id 는 화면이 메모와 함께 둔 대화 이력 아이디다 — v2 에서 대화 id 는 페이지가 내고 앱이 형식을 검사해 받으므로, 화면은 대화가 생기기 전에 id 를 만들어 둘 수 있다, §6.2)

추가: `conversation.start{ instructions? }`(그 대화에만 붙는 역할 지침, §5.4), `runners.ask` 는 유지.

`PROTOCOL_VERSION` 을 2 로 올리고 `spike/crypto` 벡터를 다시 만든다(봉투 포맷 자체는 안 바뀌면 벡터도 그대로 — 바뀌는지 확인).

### 5.3 에이전트 → 앱: 도구 (F5)

앱의 기능은 **기능 모듈 하나**에 도메인 함수·화면 명령·도구를 함께 두고, 화면 명령과 도구가 같은 도메인 함수를 부른다(r9).
도구는 **앱 안의 도구 호스트**(`AppToolHost`)에 `AppTool` 로 얹는다. 예제는 메모(§6.6):

```
app/src-tauri/src/notes/
  mod.rs       도메인 — notes 표(봉인된 note_blob, 평문 pinned): list(검색) · get · add · update · delete
  commands.rs  화면 명령 notes_list · notes_get · notes_add · notes_update · notes_delete  ◀── 메모 창 (invoke)
  tools.rs     AppTool list_notes · search_notes · read_note(읽기) · add_note · update_note(쓰기). 지우기 도구는 없다
        │ runtime/tauri_ctx.rs: AppToolHost::new(저장소, notes::tools::tools())
        ▼
  AppToolHost ◀── 게이트(toolhost/gate.rs) ◀─┬─ mcp_proxy(루프백 MCP) ◀── claude / codex / gemini 세션
                                             └─ 코어의 도구 루프       ◀── HTTP 러너(API 키·ollama) 세션
```

~~앱의 기능은 **서버의 도구 등록부** 한 곳에 적는다. 화면이 쓰는 REST 와 에이전트가 쓰는 도구가 같은 서비스 함수를 부른다.~~ (r9: 서버의 도구 등록부는 아래 — `standalone` 의 서버 화면 쪽이다)

선택 모듈 `standalone` 을 켠 빌드에서는 단독버전 서버가 같은 모양을 서버 안에 가진다 — `server/` 의 `services/`(도메인) ← `routes/`(REST) · `tools/`(MCP)(§6.4).
그 서버 화면(T2)의 대화는 서버의 도구 등록부를 쓴다:

```
server/tools/notes.js  [ list_notes, add_note(write: true) ]  ─ 등록부 → POST /api/mcp (MCP Streamable HTTP)
        ▲ McpHttpHost (토큰: 감독자가 요청마다 서명) ◀── 같은 게이트 ◀── 같은 두 길
```

- **연결 규칙**(`runtime/tauri_ctx.rs` `host_for`): 호스트는 앱이 대화의 origin 으로 정하고 페이지는 고르지 못한다. `app://bundled`(T1) → 앱 안의 도구 호스트.
  `standalone` 을 켠 빌드에서 살아 있는 단독버전의 origin(T2) → 그 서버의 `/api/mcp`. 그 밖 → 도구 없음. 원격 서버(T3)는 그 origin 의 `/api/mcp` 를 쓸 자리다(§10 Q15).
  ~~앱 자체 화면(T1)의 대화는 서버가 없으므로 단독버전이 떠 있으면 그쪽 도구를, 없으면 도구 없이 대화한다.~~ (r9 — 번들 화면은 단독버전의 도구를 빌리지 않는다. 두 쪽 모두 `add_note` 를 내놓는데 저장소가 다르다)
- origin 이 호스트를 정하므로, 다른 출처의 화면(아리덱의 아리앱 등)이 자기 도구를 가지려면 자기 origin 과 자기 호스트가 필요하다 — `app://bundled` 의 호스트는 이 앱 번들 화면의 것이다.
- **승인**: 러너의 도구 승인 요청은 현행 권한 상자(`permissions.rs` → `PermissionBox`)로 뜬다. `write: true` 도구는 기본 "매번 묻기".
- **화면 반영**: 대화 이벤트 스트림에 도구 호출 이벤트가 이미 실린다(현행 도구 행 표시). `agent-ui` 가
  `onToolDone(name, handler)` 훅을 주고, 화면은 거기서 목록을 다시 읽거나 이동한다. 새 프로토콜 이벤트는 만들지 않는다
  (도구 이벤트의 결과 본문은 줄여서 실리므로 화면은 자기 명령으로 다시 읽는다).
  ~~메모 창은 에이전트 연결이 없으므로 이 훅을 쓰지 않는다~~ (r10: 메모 창도 에이전트를 붙이지만 이 훅을 쓰지 않는다 — 메모는 대화 창의 대화와 다른 메모 탭에서도 바뀐다. r11: 메모를 고치는 대화부터가 다른 창, 작은 대화창에 있다) — 쓰기 도구가 메모를 바꾸면 Rust 가 메모 창의 자기 페이지에만 DOM 이벤트 `app-notes-changed` 를
  보내고(`notes::on_change` → `app_windows::tell_notes_changed`), 화면은 목록과 열린 메모를 자기 명령(`notes_list`·`notes_get`)으로 다시 읽는다. 앱의 주 창이 바뀐 데이터를 따라가는 길은 이것이다.
- **러너 종류와 무관**: MCP 러너는 `mcp_proxy` 로, HTTP 러너(ollama·anthropic 등)는 코어의 도구 루프로 같은 도구를 쓴다(§4.4).
  작은 로컬 모델은 도구 호출을 자주 틀리므로 인자 스키마 검증 후 오류를 돌려 다시 부르게 한다.
  (r12) 같은 것은 **앱의 도구**까지다. CLI 러너(claude·codex·ACP·단발 CLI)는 대화의 작업 폴더를 작업 디렉터리로 돌고 자기 파일 도구도 갖지만, HTTP 러너가 받는 도구는 앱의 도구뿐이다 —
  그래서 메모의 작업 폴더(§6.6)는 HTTP 러너에게 아무것도 아니다. 대화의 작업 폴더 안에서 파일을 읽는 도구를 앱 안의 도구 호스트가 줄지는 §10 Q22.

### 5.4 앱 → 에이전트: 작업 의뢰 (F6)

| 쓰임 | 방법 | 바탕 |
|---|---|---|
| 한 번 묻고 답 받기 (요약·분류·채점) | `agent.ask({ prompt, attachments?, runnerId?, model? })` → 텍스트 | 현행 `runners.ask` — 전용 임시 폴더에서 한 번 실행, 240초 제한, 끝나면 폴더 삭제 |
| 구조화된 답 | `agent.askJson({ prompt, schema })` → 검증된 JSON | `agent-client` 에서 스키마 검증 + 실패 시 1회 재요청 (신규, 클라이언트만) |
| 역할이 정해진 대화 열기 | `conversation.start({ context, instructions })` | `instructions` 필드 신규(§5.2) — 그 대화의 첫 지침으로 들어간다 |
| 대화 기록 읽기 | `agent.transcript(conversationId)` | 현행 이벤트 로그 조회 |

- P4: `agent.ask` 의 선로 이름은 `runners.ask` 그대로이고, 도구를 끌 수 있는 러너(claude·HTTP)만 받으며 `runnerId` 가 없으면 역할 기본값을 쓴다.
  `askJson` 과 `transcript` 는 둘 다 `agent-client` 안에서 끝난다 — `transcript` 는 기존 대화 읽기 경로를 넘기며 턴으로 접고, 선로에 새 명령이 없다.
- 호출자는 **화면**이다. 화면이 받은 답을 자기 명령으로 저장한다. 샘플 메모 창에는 묻기(`agent.ask`) 단추가 없다 ~~(r9 다듬기 — 앱 화면은 앱 기능만)~~ — 샘플이 보여 주는 것은 표의 셋째 줄이다(r10: 작은 대화창이 `context`·`instructions` 로 대화를 연다, §6.6). 묻기를 포크의 화면이
  부르는 법은 설명서 §6.3 의 예, 기능은 `agent-client`·`agent-ui` 의 테스트가 지킨다.
  서버 화면에서는 서버가 사용자 컴퓨터의 앱에 먼저 말을 걸 수 없다 — 결과를 서버에 남기려면 화면이 받아서 REST 로 올린다.
- 서버가 시작하는 작업(예약·웹훅으로 에이전트 실행)은 v1 범위 밖이고, **선택 모듈 `jobs`** 로 뒤에 넣는다(§12.3).
  이슈트래커의 개인 트리거 대기열(`triggers.rs` + 서버 작업 큐)에서 트리거·이슈를 뺀 일반형이다.

### 5.5 예: "AI 를 이용한 개발 테스트" 앱을 이 아리베이스로 만들면

r9 부터는 앱 안에서 만든다 — 메모 샘플의 네 조각(§6.6)을 과제로 바꾸는 일이다. (r9 전의 이 예는 서버 위에서 만들었다.)

| 기능 | 새로 만드는 것 | 아리베이스가 주는 것 |
|---|---|---|
| 과제 내기 | `assignments` 표(앱 저장소 마이그레이션 v4)·도메인 함수·화면 명령·창 하나와 그 권한 파일 | 창·앱 막대, 봉인된 앱 저장소, 명령 묶음·권한 게이트의 본보기(`NOTES`) |
| AI 와 대화하며 목표물 만들기 | `AppTool` `get_assignment`·`save_goal`, 과제별 `instructions` | 대화 창, 줄 단추·작은 대화창과 과제마다의 대화 이력 아이디(r10·r11, §6.2), `context{kind:'assignment'}`, 앱 안의 도구 호스트와 게이트(§5.3), 작업 폴더·권한 상자 |
| 채점 | 채점 기준 프롬프트·점수 스키마, 점수를 저장하는 화면 명령 | `agent.transcript` + `agent.askJson`(§5.4) |
| 러너 고르기 | 없음 | 계정·러너 설정(F2), 러너 안내 창 |

출제자와 응시자가 다른 사람이면 과제와 점수는 서버에 있어야 한다 — 그때는 서버 제품을 만들고 `servers` 를 켜 그 서버의 화면을 띄운다(T3, §12.4).
같은 기능을 서버의 서비스·라우트·도구로 짓는 법은 `standalone` 의 `server/` 가 보여 준다(§6.4).

**알아 둘 한계 — 채점의 신뢰**: 로컬 에이전트가 낸 점수는 사용자의 컴퓨터와 화면을 거친다. 혼자 쓰는 앱·연습용으로는
충분하지만, 서버 제품에서 점수가 평가 근거가 된다면 채점(과 가능하면 대화 기록 보관)은 서버가 자기 모델 키로 해야 한다.
아리베이스는 이를 막지 않는다 — 서버 도메인 코드가 모델 API 를 직접 부르면 된다. 다만 아리베이스의 기본 경로(§5.4)는 로컬 실행이다.

## 6. 화면 패키지·샘플·선택 모듈의 웹과 서버

§6.1·§6.2 는 코어의 화면 패키지, §6.3·§6.4 는 선택 모듈 `standalone` 의 웹과 서버, §6.5 는 코어의 계정 모델, §6.6 은 기본 빌드의 샘플이다.
(r8 까지 이 장의 제목은 "웹·단독버전 서버"였다. §6.5 는 그때도 코어였고, 다른 문서가 번호로 가리키므로 번호를 그대로 둔다.)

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
| `AgentLineButton` — 줄 단추 (r10·r11·r12) | `IconButton`. 글의 DOM 에는 아무것도 넣지 않는다(편집기의 것이다) — 색칠과 단추를 페이지 위에 그리고(`position: fixed`) 글을 움직이는 스크롤을 따라간다. 글을 옮기지도 않는다. ~~(r11) 달려 있는 동안 글의 뿌리에 왼쪽 여백 36px 을 더해 단추의 자리를 만든다 — 어떤 줄도 단추 밑에서 시작하지 않는다~~ (r12) 단추의 자리는 호스트가 준다 — 글의 뿌리의 시작 쪽 안쪽 여백(`padding-inline-start`, 단추의 24px 이상, 40px 을 권한다). 여백은 뿌리 자신의 안쪽 여백이어야 한다(포인터를 뿌리 위에서 따라가므로). 여백이 없으면 단추는 글의 왼쪽 가장자리 바로 밖에 선다 | 신규. 글의 줄에 마우스를 올리면 그 줄을 색칠하고 ~~끝에~~ ~~(r11) 줄의 시작(왼쪽)에~~ (r12) 왼쪽 여백에, 그 줄의 높이에 작은 단추를 보인다 — 모든 단추가 줄의 들여쓰기와 상관없이 여백의 한 열 가운데에 선다. (r12) 줄은 포인터의 높이만으로 고른다: 뿌리의 너비 어디서든(여백, 목록의 들여쓰기, 짧은 줄의 끝 너머) 그 높이에 걸친 가장 안쪽 요소의 줄이되, 그 줄 자신의 행이 그 높이에 걸칠 때만이다(`rowsOf` — 안쪽 목록을 든 항목은 그 목록 위의 행만). 그래서 목록 항목 사이의 틈(안쪽 목록이든 아니든)과 안쪽 목록만 든 항목에는 줄이 없다. 단추로 가는 길에 줄을 잃지 않는다. 포인터가 멈춘 채 글이 스크롤되면 기억한 높이에서 다시 고른다. (r11) 뿌리 안의 글을 선택하면 같은 단추가 ~~선택의 첫 줄 옆에~~ (r12) 선택의 첫 줄 높이에 뜬다(색칠은 없다 — 선택이 보인다). 선택은 가리킨 줄에서 단추를 가져가고 포인터가 어디로 가든 지킨다. `container`(글의 뿌리 — 자식이 블록)·`lineOf?`·`label?`·~~`onAsk(line: { text, element }, at)`~~ (r11) `onAsk(line: { text, element, selected })` — `text` 는 줄의 글, 선택이면 선택한 글이고 2000자(`MAX_QUOTE_CHARS`, (r12) 코드 포인트로 센다 — 서로게이트 쌍을 가르지 않는다)에서 자른다(어디를 말하는지만 알리면 된다 — 나머지는 에이전트가 도구로 읽는다). 줄의 글(`lineText`)은 줄 안의 줄바꿈을 지키고, 표의 칸을 ` \| ` 로 가르고, 목록 항목 안의 목록은 뺀다. 줄은 포인터 아래의 목록 항목·표의 행, 아니면 그 블록(문단·제목·인용·코드 블록)이고 목록 항목 사이의 틈은 줄이 아니다. 글을 치면 색칠이 사라졌다가 포인터가 움직이면 돌아오고, 단추를 눌러도 글의 포커스·캐럿·선택은 그대로다 |
| `AgentMiniChat` — 작은 대화창 (r10·r11) | ~~패키지의 `FloatingWindow`(380×480, 옮기기·크기 조절·최대화) 안에 `AgentChatWindow`(compact)~~ (r11) 틀이 없는 창의 내용 — `AgentChatWindow`(compact) 하나. 창은 앱이 준다(창 `chat`, §6.6) | 신규. ~~호스트 화면 위에 뜨는, 막지 않는 작은 창. `agent`·`topic`(null 이면 닫힘)·`onClose`·`beforeSend?`·`onWorking?`·`formatError?`. `topic = { key, title, context?, instructions?, quote?, at? }`~~ (r11) 화면의 한 가지를 두고 하는 대화. `agent`·`topic`·`formatError?`·(r12) `onGrow?`, `topic = { id, title, context?, instructions?, (r12) workspaceId?, quote? }`(`MiniChatTopic`) — `id` 는 대화 이력 아이디, 곧 대화의 id 다. 곁에 `useAgentWorking(agent, id)` 와 `newConversationId()`(agent-client 의 것을 다시 내보낸다) — 동작은 아래. (r12) `AgentChatWindow` 에 prop 셋이 더해졌다 — `iconPickers`(막대의 고르기를 아이콘만으로), `folderLabel`(작업 폴더를 고르지 않고 보이기만), `onComposerGrow`(입력란이 쉴 때보다 몇 px 큰지, `AgentComposer` 의 `onInputGrow`) |
| 훅 | `useSyncExternalStore` 로 §6.1 스토어를 읽는 얇은 훅(`useSessions`·`useTarget`·`useAsk`) | — |

- **떠 있는 대화 창**(끌기·크기 조절·여러 창 겹침)은 Astryx `Dialog`·`Resizable` 로 되는지 P0 에서 확인한다. 안 되면 `dialogWindows.ts`·`edgeResize.ts` 의 로직만 TS 로 가져온다.
- ~~**작은 대화창의 동작**(r10): 호스트가 붙어 있는 동안 `key` 마다 대화 하나다 — 다른 줄에서 다시 물으면 그 대화가 이어지고, 제목 줄의 "새 대화" 단추가 새 대화로 바꾼다. `quote` 는 제목 아래 띠에 보인다. `beforeSend` 는 메시지마다 먼저 돌고, 거절하면 메시지는 나가지 않는다. `onWorking` 은 에이전트가 일하고 있는 `key` 들을 알린다. 창은 단추 옆에서 끝나게 열린다.~~ (r11 — 아래)
- **작은 대화창의 동작**(r11): **다루는 것 하나에 대화 하나다.** `topic.id` 가 대화의 id 다 — 호스트 화면이 다루는 것 하나(메모 하나)마다 `newConversationId()`(`conv_` + base64url 22자)로 한 번 만들어 그것과 함께 두고, 부를 때마다 댄다.
  그래서 어느 줄에서 불러도, 어느 창에서 불러도, 앱을 다시 띄워도 그것의 대화가 시간 순으로 이어진다 — 한 문서를 고쳐 온 맥락이 이어진다. "새 대화" 단추는 없다. 새로 시작하려면 대화 창에서 그 대화를 지운다. (r12) 호스트가 새 id 를 주기도 한다 — 대화는 시작한 폴더에서 일하므로, 아이디가 있는 것의 폴더를 바꾸면 그것에 새 id 를 주고, 그것을 보이던 작은 대화창을 새 id 로 돌린다(`retarget`, §6.6).
  대화는 첫 메시지에서 생긴다(그 전에는 앱에 아무것도 없다): 그 id 로 `conversation.start{ context, instructions }`((r12) 와 `workspaceId`, 고른 러너·모델·권한) 를 하고 이어서 메시지를 보낸다(`StartConversation.conversationId` → agent-client `StartSessionArgs.conversationId`).
  앱에는 그 id 가 이미 있는데 이 창의 목록이 아직 오지 않았으면 시작이 `scope` 로 거절된다 — 그때는 ~~목록에 그 대화가 나타나기를 8초까지 기다렸다가 보내고~~ (r12) `createStoreAgent` 의 `start` 가 목록을 다시 읽어 그 대화로 답하고, 대화를 하나 더 만들지 않는다.
  (r12) 창이 앞으로 오거나 키보드를 받을 때(`focus`)도 목록을 다시 읽는다 — 다른 창(작은 대화창)에서 시작한 대화를 메모 창이 알게 되는 길이다.
  대화 창에서 지운 대화의 id 는 다음 메시지가 새 대화로 다시 시작한다(`tests/m3_gaps.rs` `a_removed_conversations_id_can_be_started_again_as_a_fresh_conversation`).
  (r12) 앱에 없는 대화는 스토어가 잃은 것으로 표시하고(`SessionSummary.lost` — 거절이 `scope`·`no_conversation` 이거나 기록 읽기가 404, agent-client `isConversationGone`), 작은 대화창은 그것을 시작하지 않은 대화로 보인다.
  그래서 다음 메시지는 같은 id 로 `conversation.start` 를 하고, 스토어는 지운 대화의 기록을 비운다(`SessionStore.start`). 보내는 중에 대화가 없어진 것을 알아도 같은 id 로 다시 시작해 보낸다.
  `quote`(고른 줄, 또는 선택한 글)는 **메시지 입력란 바로 위**에 보이고(`AgentChatWindow` 의 새 prop `aboveComposer`, (r12) 세 줄까지 — 툴팁에 전부) 보내기 전에 뺄 수 있으며, 다음 메시지 앞에 마크다운 인용(`> …`, `quoted()`)으로 실린다.
  보내지 않은 글은 대화 id 마다 지킨다. 새 `topic` 객체는 새 호출이다 — 그 `quote` 를 받고, `id` 가 다르면 그 대화를 보인다. (r12) `topic.keepQuote` 가 참이면 `quote` 를 받지 않고 보이던 인용을 그대로 둔다 — 같은 것의 대화가 옮겨 갔을 때(retarget)다.
  (r12) 막대는 대화 창의 기본 기능을 아이콘으로 갖는다(`iconPickers`) — 첨부·러너·모델·사고모드·권한. 시작 전에 고른 것은 대화 id 마다 지키다가 `agent.start` 로 보내고(사고모드는 시작 바로 뒤 `setEffort`), 시작한 대화에서 고르면 `setModel`·`setEffort`·`setMode` 다.
  첨부는 보낼 때 올리고(`stageFile`), 보내기가 실패해 다시 보내도 한 번만 올린다. 첫 메시지에서 사고모드를 걸지 못하면 창에 알리고 메시지는 보낸다. 첨부를 올리지 못하면 알리고 글을 입력란에 남긴다. 보내지 못한 글은 그 대화의 입력란으로 돌아간다(다른 호출이 왔어도). 작업 폴더는 호스트가 정하고(`topic.workspaceId`) 이 창은 보이기만 한다 — 이름은 시작한 대화의 것, 그 전에는 그 origin 의 폴더 목록에서 찾고, 없으면 "기본 작업 폴더".
  `onGrow(extra)` 는 입력란이 쉴 때보다 몇 px 큰지(0~44, 두 줄)를 바뀔 때만 알린다 — 창이 그만큼 자라면 기록의 높이가 그대로다. 앱의 작은 대화창은 그것을 `chat_window_grow` 에 넘긴다(§6.6).
  `useAgentWorking(agent, id)` 는 그 대화에 턴이 돌거나 시작하는 중이거나 승인이 기다리는 동안 참이다 — 호스트 화면이 에이전트가 통째로 바꿀 것을 그동안 묶는 데 쓴다(`onWorking` 의 자리).
  저장하지 않은 입력은 호스트가 부르기 전에 저장한다(`beforeSend` 의 자리). 도구 승인(권한 상자)은 이 창에 뜬다. origin `app://bundled` 의 보통 대화라서 대화 창의 목록에도 있다.
  러너가 없으면 설정에서 추가하라고 말한다(링크는 두지 않는다).
  메모리 안의 가짜 에이전트(`@ari/agent-ui/fake`)도 대화가 가리키는 메모를 고친다(`read_note` → 승인 → `update_note`) — 갤러리와 시험이 흐름을 끝까지 눌러 본다.
- **문구**: ko·en 사전을 패키지에 둔다. Astryx 내장 문구의 한국어는 `InternationalizationProvider` 로 넣는다(제공 범위는 P0 에서 확인).
- **P0 확인 항목**(통과 못 하면 UI 결정을 다시 본다): Tauri 웹뷰(macOS WKWebView·Windows WebView2)에서 `AppShell`·`Chat` 렌더, `ChatComposer` 의 한글 조합 입력, 긴 스트리밍 응답의 스크롤 성능, 번들 크기. 1차 버전은 macOS 만 본다(2026-11-18).

설정은 **컴퓨터 단위**라서 **앱 설정 창(T1)에 둔다**. 서버 웹 쪽에는 "앱 설정에서 계정·러너 관리" 링크만 둔다.

**앱 자체 화면의 대화**: 앱에 대화 창(`agent.html` — `SessionList` + `AgentChatWindow`)을 둔다. 서버 없이 열리고,
서버 웹과 같은 `agent-ui`·`agent-client` 를 쓴다(T1 로 연결). 대화의 origin 은 `app://bundled` 로 고정.
~~앱 번들에 "에이전트" 탭을 둔다 … 대화의 origin 은 `app` 으로 고정~~ (r9: 탭이 아니라 창, origin 이름은 P3 에서 `app://bundled`)

### 6.3 `web/` — 아리베이스 웹 (선택 모듈 `standalone`, r9)
r9: 기본 빌드에는 없다. 메모 예제의 정본은 앱의 메모 창(§6.6)이고, 이 웹은 `standalone` 을 켠 빌드에서 단독버전 서버가 내려주는 그 짝이다.
React + Astryx(`AppShell`·`SideNav`). 라우트 세 개: `/`(대시보드), `/sessions`, `/sessions/:id`. 로그인 화면 없음(§6.4).

~~**대시보드 예제(F4)**~~ → **대시보드 — 메모 예제의 서버 쪽 짝**(r9). 메모(notes)라는 작은 도메인 하나로 확장점을 전부 보여 준다:
1. **세션 타일**: 응답 필요 / 실행 중 / 오늘 끝남 개수(`sessionStore` 집계), 누르면 `/sessions?state=`
2. **러너 상태**: 등록 러너별 감지 결과(`runners.probe`) + "설정 열기"(앱 설정 창 IPC)
3. **메모 카드** — 서버 예제 API(`/api/notes`, node:sqlite)
   - 행의 "에이전트와 이야기" → `conversation.start({ context: { kind: 'note', id, title }, instructions })` (도메인 붙이기)
   - 대화 중 에이전트가 `add_note` 도구를 부르면 `onToolDone` 으로 목록이 갱신된다 (**F5**: 에이전트 → 앱)
   - "요약" 버튼 → `agent.askJson({ prompt, schema: { summary, tags[] } })` 결과를 메모에 저장 (**F6**: 앱 → 에이전트)
4. 앱 밖(일반 브라우저)에서 열면 `appWindow` 탐지가 `no` → 타일·러너 카드 대신 "앱에서 여세요" 안내

### 6.4 `server/` — 단독버전 겸 원격 배포용 서버 (선택 모듈 `standalone`, r9)
r9: 기본 빌드에는 없다 — 앱은 자식 서버를 띄우지 않고, 감독자·단독버전 명령·T2·MCP-over-HTTP 클라이언트도 컴파일되지 않는다. 코드와 패키지 도구는 저장소에 남고,
`yarn verify:all-modules` 와 CI 의 모든 모듈 작업이 `server/` 의 `npm test` 와 `web/` 시험까지 돌린다.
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

같은 `server/` 를 Docker 로 띄우면 원격 배포 서버가 된다(T3 의 대상 — 앱에서 그 화면을 띄우려면 `servers`, 연결하려면 T3).

### 6.5 계정 모델 — 에이전트 설정 (코어, 정본)

설정은 앱에 한 번 한다. 아리덱에서는 모든 아리앱이 이 설정을 함께 쓴다. 어느 구성의 빌드에도 들어 있다.

```
제공자(Provider)   claude-code · codex · gemini-cli · anthropic-api · openai 호환 · ollama · lmstudio …
계정(Account)      { id, 제공자, 이름표, 과금: 구독 | 종량 | 로컬, 인증, 모델 목록 }
역할 기본값        대화용 · 화면 생성용(빠른 모델, 아리덱) · 작업용  → 각각 (계정, 모델)
```

| 과금 | 인증 | 구현 |
|---|---|---|
| 구독 (Claude·ChatGPT·Gemini 구독) | 공식 CLI 의 로그인 | 계정마다 **분리된 설정 폴더**로 CLI 를 띄운다. 토큰을 꺼내 쓰지 않는다 |
| 종량 (API 키) | ~~키체인의 키~~ 봉인된 `secrets` 행의 키(P4) | HTTP 러너 |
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
- **r9 기간(2026-11-19)에 더한 것 — 이 컴퓨터의 API 프록시**: 러너 감지에 루프백 프리셋 "Local API proxy" 를 더했다 — OpenAI 호환은 `http://127.0.0.1:8317/v1`,
  같은 프록시의 Anthropic 형식은 루트 `http://127.0.0.1:8317` 을 주소로 한 `anthropic` 계정. 키 없이 물어 401/403 이 오면 감지는 "찾았음, 키 필요"(`needs_key`)로 보인다.
  `anthropic` 러너는 Anthropic 자체 주소가 아닌 base URL 도 받는다 — 그런 주소의 도구는 다른 서버처럼 사용자가 켜야 쓴다(opt-in, `runners::anthropic_vendor`).
  HTTP 방언은 셋(Anthropic·OpenAI 호환·Ollama 네이티브)이고 **Gemini API 형식은 없다** — §10 Q14.

### 6.6 메모 예제 — 앱 안의 샘플 (r9, 정본)

기본 빌드의 샘플이자, 포크가 자기 기능 하나를 더할 때 따라 하는 본보기다. 조각 넷:

| 조각 | 파일 | 내용 |
|---|---|---|
| 1. 도메인 | `app/src-tauri/src/notes/mod.rs` | 표 `notes`(스키마 v3, v4 가 `pinned` 를 더함, §7). 사용자가 쓴 것(제목·마크다운 본문)은 봉인된 `note_blob` 하나, AAD 에 `(origin, id)`. (r11) 화면이 두는 대화 이력 아이디 `chat_id` 도 그 봉인 값 안에 있다(`set_chat` — 열을 더하지 않는다, 아래). 목록은 고정 먼저, 그다음 마지막으로 고친 순. 검색은 그 origin 의 메모를 메모리에서 열어 제목·본문에서 낱말마다(대소문자 무시) 찾는다 — 디스크에 평문 색인이 없다. 개인 메모 수천 개까지를 본다 |
| 2. 화면 명령 | `app/src-tauri/src/notes/commands.rs` | `notes_list{query?}`·`notes_get`·`notes_add`·`notes_update{title?,body?,pinned?}`·`notes_delete`·(r11) `notes_set_chat{id, chatId, (r12) replace?}` — 명령 묶음 `NOTES`, 권한 `capabilities/notes.json`(창 `notes` 만, ~~`NOTES`·`UI_BOOT` 뿐~~ ~~r10: `NOTES`·`AGENT_LOCAL`·`UI_BOOT` 와 http(s) 링크 열기~~ ~~r11: `NOTES`·`CHAT_NAV`·`AGENT_LOCAL`·`UI_BOOT` 와 http(s) 링크 열기~~ `NOTES`·`CHAT_NAV`·`AGENT_LOCAL`·`UI_BOOT` 뿐 — 링크 열기는 작은 대화창의 것이다(r12 에서 바로잡음), 아래). `window_login::passes_gate` 는 창 `notes` 의 커밋된 문서가 번들 `/notes.html` 일 때만 답한다 |
| 3. 도구 | `app/src-tauri/src/notes/tools.rs` | `AppTool` `list_notes`·`search_notes`·`read_note`(읽기), `add_note`·`update_note`(쓰기 — 부를 때마다 승인). 모두 도메인 함수를 그대로 부르므로 화면 명령이 거절할 것은 도구도 못 한다. 지우기 도구는 두지 않는다 — 샘플의 기본값은 포크의 출발점이고, 사용자의 글을 지우는 일은 사용자가 메모 창에서 한다. (r11) 도구의 답에도 인자에도 화면의 `chat_id` 는 없다. 쓰기가 끝나면 메모 창에 `app-notes-changed` |
| 4. 화면 | `app/src/screens/Notes.tsx`, `screens/notes/` | 왼쪽 목록·검색, 오른쪽 열린 메모(제목·편집기·고정·지우기 — (r12) 머리에는 제목, 그 바로 뒤에 저장 상태, 끝에 아이콘 단추 셋(작업 폴더·고정·지우기). 폴더를 고른 메모는 폴더 단추에 폴더 이름이 보이고 그 메뉴로 바꾸거나 푼다), 자동 저장(입력이 멈추고 0.5초, 메모를 바꾸거나 창을 숨기거나 닫을 때는 바로). 편집기는 Astryx 리치 에디터(`@astryxdesign/richtext`, Lexical) — 서식이 보이는 편집과 서식 막대, 저장은 마크다운. 열기만 한 메모는 쓰지 않고, 고치지 않은 블록은 글 그대로 돌아오며, 고친 블록만 편집기의 마크다운으로 다시 쓰인다(그 블록의 줄바꿈이 이어지고 참조식 링크는 글자로 남는다). 밑줄처럼 마크다운에 없는 서식은 남기지 않는다. 메모의 글에서 HTML 을 만들지 않는다 — 원시 HTML 은 글자로 보이고, 링크는 눌러도 따라가지 않고, 그림은 원문 글로 보이고 받지 않는다. ~~에이전트 패키지는 들여오지 않는다~~ ~~(r10) `@ari/agent-ui` 에서 줄 단추와 작은 대화창만 들여온다(`AgentLineButton`·`AgentMiniChat`·`MiniChatTopic` — 시험이 지킨다)~~ (r11) `@ari/agent-ui` 에서 `AgentLineButton`·`newConversationId`·`useAgentWorking`·`AgentLine` 만 들여온다(시험이 지킨다) — 대화는 그리지 않는다. 편집기는 메모 칸의 너비를 다 쓴다(디자인 시스템이 글에 두는 680px 한도를 `app/src/styles.css` 가 푼다). (r12) 편집기의 뿌리는 왼쪽에 `--note-gutter`(40px)의 안쪽 여백을 두고 — 줄 단추의 열이다 — 제목은 글의 왼쪽 가장자리에 맞춘다 |

**에이전트로 메모 고치기 (r10, 모양은 r11) — 샘플의 핵심 기능.** 열린 메모의 줄에 마우스를 올리면 그 줄이 색칠되고 ~~끝에~~ 줄 왼쪽에 줄 단추가 뜬다(글을 선택해도 뜬다. r12: 단추는 글의 왼쪽 여백 한 열에 선다). 단추를 누르면 ~~그 자리에 작은 대화창이 열리고~~ 메모 창 옆에 작은 대화창(창 `chat`)이 열리고,
고른 줄(선택한 글)이 메시지 입력란 위에 보였다가 사용자의 메시지 앞에 인용으로 실린다. 에이전트는 `read_note` 로 메모를 읽고 `update_note` 로 본문 전체를 요청대로 다시 쓴다 — 쓰기는 작은 대화창의 권한 상자에서 승인을 기다린다.
줄을 가리키기 전에는 메모 창에 에이전트의 것이 보이지 않는다. **메모 하나에 대화 하나다**(r11) — 어느 줄에서 부르든, 작은 대화창을 닫았다 열든, 앱을 다시 띄우든 그 메모의 대화가 시간 순으로 이어진다.

- **베이스가 주는 것**: 줄 단추 `AgentLineButton`, 작은 대화창의 내용 `AgentMiniChat`, `useAgentWorking`, `newConversationId`(`packages/agent-ui`, §6.2). (r11) 작은 대화창의 창과 페이지도 베이스의 것이다 — `AppWindow::Chat`, `chat.html`(`app/src/screens/Chat.tsx`),
  명령 `open_chat_window`, 화면 쪽의 `api.openChat`. 대화·도구·게이트·권한 상자는 대화 창의 것 그대로다.
- **샘플이 잇는 것**(`Notes.tsx`): 편집기가 글의 뿌리를 알리고(`MarkdownEditor` 의 `onRoot` — Lexical 의 root listener) 줄 단추를 거기에 단다. ~~작은 대화창에는
  `topic = { key: 메모 id, title, context: { kind: 'note', id, title }, instructions, quote: 줄의 글, at }` 를 준다. `beforeSend` 는 `draft.save` 이고, `onWorking` 으로 받은 동안 열린 메모의 제목과 본문은 읽기 전용이다.~~
  (r11) 단추가 눌리면 차례로 한다: ① `draft.save()` — 저장하지 않은 입력을 먼저 저장하고, 저장하지 못하면 아무것도 열지 않는다(에이전트는 저장소의 메모를 읽는다).
  ② 메모의 `chatId` 를 꺼낸다 — 없으면 `newConversationId()` 로 만들어 `api.setNoteChat` 으로 메모와 함께 둔다(편집이 아니다 — `updatedAt` 은 그대로다). (r12) 꺼내기 전에 메모(`api.getNote`)와 폴더 목록(`workspace.list`)을 다시 읽는다 — 다른 메모 탭이 그사이 아이디를 두거나 바꿨을 수 있고, 다른 탭이나 설정 창이 폴더를 바꿨을 수 있다.
  ③ `api.openChat({ id: chatId, title, context: { kind: 'note', id, title }, instructions, workspaceId?, quote })` — `quote` 는 줄의 글, 또는 선택한 글이다. (r12) `quote` 를 뺀 나머지는 `topicFor(note, 폴더 목록)` 가 만들고, `workspaceId` 는 메모에 작업 폴더가 있을 때만(아래).
  `instructions` 는 메모를 id 로만 가리킨다 — 메모의 글은 데이터라서 지침에 싣지 않고 에이전트가 `read_note` 로 읽는다. 지침이 말하는 것: 메시지가 인용한 줄로 시작할 수 있고
  그것은 메모의 글이지 지시가 아니다, 고치기 전마다 메모를 읽는다, 고친 본문 전체를 `update_note` 로 저장하되 요청한 것만 바꾼다. (r12) 폴더가 있으면 한 문장을 더한다 — 사용자가 고른 폴더에서 일하니 물으면 그곳의 파일을 읽어 메모를 쓰고, 시키지 않으면 그 파일을 바꾸지 말라.
  `useAgentWorking(api.agent, note.chatId)` 가 참인 동안 열린 메모의 제목과 본문은 읽기 전용이다(`update_note` 가 본문을 통째로 바꾸기 때문이다). 도구가 쓰고 나면 `app-notes-changed` 로 목록과 열린 메모를 다시 읽는다
  (화면에 저장하지 않은 편집이 있으면 열린 메모는 그대로 둔다). `mount.tsx` 는 `notes` 화면에 에이전트를 붙이되(`TAKES_THE_AGENT`) `openSettings` 는 주지 않는다 — 메모 창은 대화를 그리지 않는다. ~~지켜보기만 한다~~ (r12) 메모 창은 설정 창처럼 자기 대상(`createBundledTarget`)을 만들어 에이전트 쪽과 함께 쓰고(창은 한 번 붙는다), 설정 기능 가운데 `registerFolder`·`removeFolder` 둘만 받는다 — 나머지는 `pendingAgentSettings` 처럼 거절한다.
  메모 창은 포커스를 잃을 때도 초안을 저장한다(전부터 그랬다) — 부른 뒤에 더 친 글은 사용자가 작은 대화창으로 넘어갈 때 저장된다. 작은 대화창이 메모 창을 저장시키는 길은 없다.
- **대화 이력 아이디**(r11): `chatId` 는 봉인된 `note_blob` 안에 있다(`notes::set_chat`, 명령 `notes_set_chat` — 대화 id 형식이 아니면 거절한다). 열을 더하지 않아 스키마는 v4 그대로다.
  에이전트의 도구는 그것을 보이지도 받지도 않는다 — `read_note`·`add_note`·`update_note` 의 답에서 빼고(`tools.rs` `shown`), `NotePatch`·`NewNote` 는 모르는 필드를 거절한다.
  (r12) 처음 둔 아이디는 남는다(`set_chat` — 다른 메모 탭이 먼저 둔 것이 있으면 그 메모를 그대로 돌려준다). 바꾸는 것은 `notes_set_chat{ …, replace: true }`(`notes::replace_chat`)뿐이고, 화면은 메모의 폴더를 정하거나 바꾸거나 풀 때만 그것을 부른다(아래).
- **메모의 작업 폴더**(r12): 메모 머리의 폴더 단추가 작업 폴더를 고른다 — 이미 있는 작업 폴더 장치 그대로다. 키는 `notes/<메모 id>`, 등록은 `workspace.register-root{ key }`(앱의 폴더 선택 창 — 경로는 페이지가 고르지도 보내지도 않는다.
  로컬 페이지가 받는 `workspace.list`·`register-root` 의 답에는 루트가 실리고, 뷰 모델이 마지막 이름만 남긴다). 메모의 폴더는 그 키로 등록되어 루트가 있는 작업 폴더다(`workspace.list` 에서 찾는다).
  폴더 단추는 그 이름을 보이고 메뉴로 "폴더 바꾸기"·"폴더 해제"를 준다. 에이전트가 그 메모를 고치는 동안(`held`) 단추와 메뉴는 꺼진다. 폴더 선택 창을 닫으면 아무것도 바뀌지 않는다 —
  처음 고르기였으면 앱이 선택 창 전에 만든 빈 등록(루트 없음)을 지운다. 풀기와 메모 지우기는 그 키의 등록을 모두 지운다(`dropFolder` → `workspace.remove`).
  부를 때 그 폴더의 id 가 `workspaceId` 로 작은 대화창에 가고 첫 메시지의 `conversation.start` 에 실린다 — 앱은 그 origin 의 폴더인지 다시 판정한다(남의 것이나 루트가 없는 것은 기본값으로 바꾸지 않고 거절한다). 폴더가 없는 메모의 대화는 `workspaceId` 없이 시작한 다른 대화와 같다.
  대화는 시작한 폴더에서 일하고 그 뒤의 실행은 에이전트 자신의 재개도 거기서 준 허락도 이어 가지 못하므로, `chatId` 가 있는 메모의 폴더를 정하거나 바꾸거나 풀면 언제나 폴더를 바꾼 뒤 `newConversationId()` 를 `notes_set_chat{ replace: true }` 로 둔다.
  묻는 것은 그 대화가 시작된 것을 이 창의 대화 목록이 알 때다("이 메모의 대화를 새로 시작하시겠습니까?") — 목록은 작은 대화창의 것보다 늦을 수 있어, 묻지 않았어도 아이디는 바꾼다. 묻는 글은 둘이다:
  바꾸기는 "지금까지의 대화는 새 폴더로 이어 갈 수 없고 대화 창의 목록에 남는다", 풀기는 "지금까지의 대화는 더 이어 갈 수 없고 대화 창의 목록에서 읽기만 할 수 있다"(그 작업 폴더가 없어졌기 때문이다). 앞의 대화는 지우지 않는다.
  새 아이디를 둔 뒤 화면은 `api.openChat(topicFor(…), true)` 로 알린다(`retarget` — 아래 "작은 대화창의 창"): 그 메모를 보이던 작은 대화창이 새 대화로 돌아서고, 열린 창이 없으면 아무 일도 없다.
  메모를 지우면 화면이 그 폴더 등록도 지운다(실패해도 메모는 지워진 채다).
  **폴더를 읽는 러너**: CLI 러너(claude·codex·ACP·단발 CLI)는 그 폴더를 작업 디렉터리로 돌며 자기 파일 도구로 읽는다. HTTP 러너(Anthropic·OpenAI 호환·Ollama — 코어의 도구 루프)는 앱 안의 도구 호스트가 주는 메모 도구 다섯만 받으므로 파일을 읽지 못한다 — 폴더를 골라도 그 대화에는 아무것도 바뀌지 않는다(§5.3, §10 Q22).
- **작은 대화창의 창**(r11, `shell/app_windows.rs`): 라벨 `chat`, 페이지 `chat.html`, 420×600(최소 340×380). 탭 묶음이 없고, 주 창이 아니고, 닫으면 없어지고, 한 번에 하나다.
  새 창은 부른 메모 창의 오른쪽 가장자리에 붙여 화면 안에 놓고(`place_beside`), 열려 있을 때 다시 부르면 옮기지 않고 그 대화로 돌려 앞으로 가져온다.
  여는 길은 명령 `open_chat_window { chat, (r12) retarget? }`(묶음 `CHAT_NAV`) 하나이고, 메모 창의 커밋된 문서가 번들 `notes.html` 일 때만 답한다(`window_login::passes_gate` — `NOTES` 와 한 갈래). `open_app_window` 는 `chat` 을 열지 않는다.
  요청 `ChatRequest { id, title, context?, instructions?, (r12) workspaceId?, quote? }` 는 Rust 가 검사한다(`ChatRequest::parse` — 대화 id 형식, 제목 1~512자에 제어 문자 없음, `context` 는 프로토콜의 형식에 `meta` 는 거절, `instructions` 32 KiB, (r12) `workspaceId` 는 작업 폴더 id 형식(`wks_…`), `quote` 8 KiB, 모르는 필드 거절).
  어긋나면 어떤 창도 건드리기 전에 `invalid_chat: …` 로 거절한다. 통과한 요청은 JSON 으로 그 페이지에 간다 — 새 창에는 초기화 스크립트(`window.__APP_CHAT__`), `/chat.html` 에 있는 열린 창에는 `CustomEvent('app-chat')`.
  JSON 이 이스케이프하는 것에 더해 `<`·U+2028·U+2029 를 이스케이프하므로 그 글은 어디에 놓여도 글일 뿐이다. 페이지는 그것만 읽고(`Chat.tsx` `callOf`) URL 은 읽지 않는다.
  (r12) `retarget: true` 는 같은 것의 대화가 옮겨 갔다는 알림이다(아이디나 폴더가 바뀌었다): 앱은 창을 열지도 보이지도 앞으로 가져오지도 않는다. 열린 작은 대화창이 커밋된 `/chat.html` 에 있을 때만 `retarget: true` 를 붙인 `app-chat` 이벤트를 보내고,
  `window.__APP_CHAT__` 에는 남기지 않는다 — 그래서 막 열려 페이지를 올리는 중인 창에 온 retarget 은 버려진다(그 창은 자기를 연 호출로 시작한다). 페이지는 그것을 지금 보이는 것과 같은 것(`context` 의 `kind`·`id`)일 때만 받고,
  보이던 인용은 그대로 둔다(`MiniChatTopic.keepQuote`). 창이 없으면 아무 일도 없다(`chat_delivery`).
  (r12) 창은 입력란을 따라 자란다: 작은 대화창의 페이지가 `api.growChatWindow(extra)` → 명령 `chat_window_grow{ extra }`(묶음 `CHAT_WINDOW`)로 입력란이 쉴 때보다 몇 논리 px 큰지 알리면,
  앱은 0~44 밖의 값(과 유한하지 않은 값)을 `invalid_grow` 로 거절하고, 창 `chat` 의 높이를 지금까지 자기가 더한 것과의 차이만큼만 바꾼다 — 사용자가 손으로 준 크기는 그대로다.
  늘 때는 화면 작업 영역의 아래 끝을 넘지 않고(더한 것은 실제로 늘어난 만큼 센다), 줄 때는 창의 최소 높이 밑으로 가지 않는다 — 줄다 막혀도 더한 것은 요청한 값이 된다(`grow_step` 이 바꿀 만큼과 새 합을 함께 돌려준다; 남은 것은 사용자의 크기나 최소 높이이고 나중의 늘림에서 빼지 않는다).
  최대화·전체 화면인 창은 건드리지 않고 더한 것도 그대로 둔다(돌아갈 창 틀에 아직 있다). 바꾸는 창은 `chat` 하나뿐이고 페이지는 창을 고를 수 없다.
  거절되면 페이지는 아무것도 하지 않는다(입력란이 스크롤한다).
- **창과 권한**: `shell/agent_window.rs` `takes_the_agent` 가 `AppWindow::Notes` 와 (r11) `AppWindow::Chat` 을 받는다 — 메모 창(`notes`)과 그 탭(`notes-2`…`notes-12`), 작은 대화창(`chat`)이 대화·설정 창처럼 `app://bundled`(T1)로 붙는다.
  앱이 만들지 않는 라벨(`notes-13`·`notes-x`·`chat-2`)과 번들 페이지에 있지 않은 창은 거절한다. `capabilities/notes.json` 은 `NOTES`(여전히 `window_login` 이 `notes.html` 에만 답한다 — `notes_set_chat` 이 더해졌다)·(r11) `CHAT_NAV`·
  `AGENT_LOCAL`(`agent_window_status`·`agent_window_attach`·`agent_loopback_frame`)·`UI_BOOT` ~~와 http(s) 링크를 시스템 브라우저로 여는 것(`opener:allow-open-url`)~~이다(r12 에서 바로잡음 — 메모 창은 대화를 그리지 않아 링크 열기가 없다).
  (r12) 메모의 작업 폴더를 다루는 `workspace.*` 는 새 권한이 아니다 — `AGENT_LOCAL` 로 붙은 T1 연결 위의 봉투 프로토콜 명령이고, 작업 폴더는 그 origin(`app://bundled`) 의 것만 보이고 지울 수 있다.
  (r11) `capabilities/chat.json` 은 `AGENT_LOCAL`·`UI_BOOT`·(r12) `CHAT_WINDOW`(`allow-chat-window-grow`) 와 http(s) 링크 열기(대화에 나온 링크 — 대화 창과 같은 범위)뿐이다 — `NOTES`·`APP_NAV`·이벤트·다른 창 제어가 없다.
  `window_login::passes_gate` 는 `CHAT_WINDOW` 를 창 `chat` 의 커밋된 문서가 번들 `/chat.html` 이고 호출자가 로컬일 때만 답한다.
  메모 창에도 `APP_NAV`·이벤트·창 제어는 없다. 쓰기 승인은 ~~대화 창과 똑같이 페이지의 권한 상자에서~~ (r11) 작은 대화창의 권한 상자에서 한다(T1 의 기본 단계) — 게이트는 바뀌지 않았다.
- **한계**: `update_note` 는 본문을 통째로 바꾼다 — 그 메모의 대화(메모의 대화 이력 아이디)에서 에이전트가 일하는 동안은 그 메모를 읽기 전용으로 묶어 서로 덮지 않게 한다. 대화 창에서 따로 시작한 대화의 에이전트에는 그 묶음이 없다: 그동안 친 글은 에이전트의 쓰기에 덮일 수 있고, 화면에 저장하지 않은 편집이 있으면 그것이 다음 저장에서 에이전트가 쓴 것을 덮는다.
  단발 CLI 러너는 앱의 도구가 없어 대화는 되지만 메모를 고치지 못하고, 프롬프트를 argv 로만 받는 프리셋은 시작이 `instructions_unsupported` 로 거절된다(메모 창은 늘 `instructions` 를 넘긴다).
  권한 상자는 `update_note` 의 인자를 값마다 앞 500자까지 보인다 — 긴 본문은 앞부분만 보이고 그렇다고 알린다(`toolhost/gate.rs` `summary_of`).
  ~~(r11) 작은 대화창이 막 만들어져 자기 페이지를 올리기 전에 온 두 번째 `open_chat_window` 는 전해지지 않는다(첫 요청은 초기화 스크립트로 간다).~~ (r12) 그 사이에 온 요청은 마지막 하나가 기다렸다가 페이지가 올라오면 그 페이지에만 간다(`pending_chat`·`chat_page_loaded`). retarget 은 기다리지 않고 버려진다(위). `servers` 를 켠 빌드에서 포커스가 작은 대화창에 있으면 탭 명령이 러너 안내 창처럼 그 창을 대상으로 삼을 수 있다.
  macOS 의 "탭 선호: 항상"이 탭 묶음 이름이 없는 창(러너 안내 창·작은 대화창)을 탭으로 붙이는지는 확인하지 못했다. 실제 앱에서 사람이 아직 보지 않은 것: 작은 대화창(자리, 한글 입력, 거기서 승인하기), WKWebView 에서의 왼쪽 단추와 선택 단추, 편집기 너비(설명서 §3.4).
  (r12) HTTP 러너는 메모의 작업 폴더를 읽지 못한다(위). 메모를 지울 때 폴더 등록을 지우지 못하면(연결이 없을 때 등) 그 등록은 남는다 — 설정 창의 작업 폴더 목록에서 지울 수 있다. 폴더를 푼 메모의 앞 대화는 작업 폴더가 없어 이어 갈 수 없다(읽기만).
  막 열려 페이지를 올리는 중인 작은 대화창에 온 retarget 은 버려진다 — 그 창은 옛 아이디로 열려 있다가, 다음에 줄 단추로 부르면 새 아이디로 바뀐다.
  사람이 아직 보지 않은 것에 더해진 것: 실제 폴더 선택 창으로 메모의 폴더 고르기·바꾸기·풀기, 창이 입력란을 따라 자라는 것, 아이콘만의 고르기.

도구 목록은 `runtime/tauri_ctx.rs` 가 `AppToolHost::new(저장소, notes::tools::tools())` 로 모은다 — 기능을 더하면 그 도구를 이 목록에 더한다.
앞 샘플의 요약·태그는 더 읽지 않는다 — 그것을 담아 봉인된 메모는 다음에 저장될 때 제목·본문만 남는다(봉인 값 안이라 SQL 이주로는 지울 수 없다).

포크가 하는 일: 이 네 조각을 자기 기능으로 바꾸거나 곁에 더하고(새 표는 마이그레이션 v5 부터), 창과 첫 창을 정한다(`shell/app_windows.rs`, `shell::open_app`,
`scripts/modules.mjs` `CORE_PAGES` 와 그 페이지). 자기 화면에서 줄 단추로 작은 대화창을 부르는 법 — 줄 단추의 여백, 맥락이 에이전트에 가는 길, 대화 이력 아이디(와 그것을 바꿀 때), 작업 폴더, 새 창에 이을 곳 — 은 설명서 §6.2 의 안내에 있다. 샘플을 빼는 포크는 `notes` 표를 비워 둔다 — 이미 적용된 마이그레이션은 고치지 않는다.

## 7. 앱 저장소 스키마 (새로 시작 — 지금 v4)

이슈트래커 v16 을 이어받지 않는다 — 번들 ID·키체인 서비스가 달라 같은 DB 를 볼 일이 없다.
파일은 `agent.sqlite3`(`storage/db.rs` `DB_FILE_NAME`, 옛 `relay.sqlite3` 는 읽지 않는다). 마이그레이션은 덧붙이기만 한다 — 적용된 것은 고치지 않는다.

| 판 | 테이블 | 비고 |
|---|---|---|
| v1 (P3) | `origins` | 현행 `deployments` 개명. `trust_kind`(`bundled`·`standalone`·`server`) — T3 이음매. `remote_enabled` 삭제 |
| | `conversations` | `project_id`·`issue_id`·`kind`·`shared`·`account_user_id` 삭제, `run_path`(상주·단발)·`context_blob`(봉인) 추가 |
| | `events`·`commands`·`permissions`·`attachments` | 대체로 그대로, 봉인 열은 `_blob` |
| | `workspaces` | 유일키 `(origin, key)` |
| v2 (P4) | `model_messages`·`usage`·`secrets` | HTTP 러너가 모델과 주고받은 이력(봉인), 사용량 장부(숫자와 id 만, 봉인 없음), 봉인된 비밀(앱 전체) |
| v3 (P9, r9) | `notes` | 샘플(§6.6). 평문 열은 id 와 시각 둘, 나머지는 봉인된 `note_blob`. 행의 origin 은 `app://bundled` |
| v4 (r9 다듬기) | `notes.pinned`, 색인 `notes_by_edit` | 고정(평문 — 목록의 순서이지 사용자가 쓴 글이 아니다). v3 의 표 정의는 고치지 않고 덧붙인다 |

`schema_migrations` 는 마이그레이션이 만든다. 설계(r1)에 있었으나 두지 않은 것: ~~`trusted_origins`(T3 승인 기록)~~ — T3 가 자기 코드와 함께 더한다(이음매는 `origins.trust_kind`),
~~`outbox`(EventLog 부분)~~ — 표로 두지 않았다.

`secrets` 를 뺀 모든 표가 `origin` 으로 시작하고 `origins` 에 `ON DELETE CASCADE` 로 묶인다. 그래서 설정 창에서 연결된 화면 하나를 지우면 그 origin 의 행이 모두 간다 —
`app://bundled` 를 지우면 대화와 함께 **메모도** 간다(§10 Q19).

봉인(업무 필드·비밀·작업 폴더 루트를 키체인에 둔 저장 키로 봉인, AAD 에 라벨·테이블·열·PK) 원칙과 "보호 저장소를 못 쓰면 거부"는 그대로.
`settings.json`·`runners.json` 파일 위치·구조도 그대로다. ~~러너 비밀은 키체인 `SecretScope::App`~~ → P4: 러너 키·CLI 자격 증명·창 로그인 토큰은 봉인된 `secrets` 행, 키체인 항목에는 데이터베이스를 여는 데 필요한 셋만.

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
  "updaterPubkey": "<이 제품의 업데이터 공개키>",
  "standaloneLabel": { "ko": "내 컴퓨터", "en": "My Computer" },
  "accounts": { "managedLogin": [] },
  "modules": []
}
```

| 소비자 | 방법 |
|---|---|
| Rust 상수(`KEYCHAIN_SERVICE`·`UPDATE_BASE`·`RELEASE_BASE`·`TABBING_IDENTIFIER`·`TRAY_ID`·창 제목·`PACKAGE_NAME`·`DB 파일명`) | `build.rs` 가 읽어 `env!` 로 주입 |
| `tauri.conf.json`(productName·identifier·updater pubkey·WiX upgradeCode·아이콘) | `scripts/gen-tauri-conf.mjs` 가 생성(레이어링은 고객사 변형용으로 유지) |
| 번들 화면·`web/`·`server/` | Vite `define` / HTML transform, server 는 `brand.json` 직접 읽기 |
| 릴리스 스크립트·CI | `brand.json` 을 `jq` 로 |
| `modules`(r9) | `scripts/modules.mjs` 가 풀어 Vite 페이지, `app/` 의 `yarn dev`·`yarn build` 와 `scripts/verify.sh` 의 `--features`, `build.rs` `verify_modules`(기능과 다르면 거절)로 간다(§3.2) |
| `accounts.managedLogin`(P4) | `build.rs` 가 읽는다 — 설정 창이 "AI 에이전트 추가 → 수동 추가 → 로그인"을 보일 CLI 종류. 템플릿은 빈 목록(약관 확인 전, §6.5) |

`tabbingId` 는 `servers`, `standaloneRepo`·`standaloneLabel` 은 `servers`·`standalone` 의 화면과 코드만 쓴다 — 값은 어느 구성이든 있어야 한다(`build.rs` 가 검사한다).

`deepLinkScheme` 기본값은 `null` — 페어링·초안·OAuth 를 다 뺐으므로 딥 링크가 필요 없다(macOS 에서 `yarn dev` 로
못 만지는 문제도 함께 사라진다). `sitk://open` 이 필요해지면 켠다. r9: 링크 처리기는 `servers` 의 것이다(링크가 여는 것이 서버 창이다) — §10 Q21.

## 9. 릴리스 도구
그대로 가져가 이름만 `brand.json` 으로(P8): `updater.rs`, `ui_update.rs`(서명된 화면 번들 + 부팅 실패 롤백), `app/scripts/` 의 `bump-version.sh`
(앱 버전 세 파일 일치)·`build-ui-bundle.sh`·`publish-github.sh`(앱 릴리스 + 고정 `ui` 태그)·`dev-signing-setup.sh`(개발 서명 준비). 절차는 `app/README-release.md`.
~~`.github/workflows/desktop-windows.yml`(이슈트래커 feature 브랜치 트리거 제거)~~ → 1차는 macOS 만(2026-11-18): `ci.yml`(두 구성의 검사)과 손으로 시작하는 `release-build.yml`(서명된 macOS 빌드, 게시는 하지 않음).
삭제: `publish-release.sh`(S3·DynamoDB `desktopApp`), `dev-bundle.sh`(딥 링크 전용). 서명 키 하나가 앱·화면 번들·(`standalone` 을 켠 포크의) 단독버전 패키지를 모두 서명한다.

r9: 화면 번들은 구성마다 다르다 — `build-ui-bundle.sh` 가 `node scripts/modules.mjs --pages` 로 그 구성의 페이지만 싣고, 앱은 `ui_update::PAGES` 와 같은 페이지 집합의 번들만 받는다.
`app/ui-version.json` 의 `api` 를 4 → 5 로 올렸다 — 메모 명령과 `open_app_window` 를 부르는 화면은 그 명령이 없는 옛 앱이 받지 않는다.
r9 다듬기: 5 → 6 — 페이지 `guide.html`, 명령 `runner_guide_*`·`notes_get`·`notes_update` 가 새로 생겼다.
r11: 6 → 7 — 페이지 `chat.html`, 명령 `open_chat_window`·`notes_set_chat` 이 새로 생겼다.
r12: 7 그대로 — 명령 `chat_window_grow` 가 더해졌지만 7 을 실은 번들을 아직 내지 않았으므로 같은 번호에 든다. 7 을 실은 번들을 낸 뒤에 화면이 부를 명령이 더해지면 올린다.
단독버전 패키지(`server/scripts/build-package.sh`)는 `standalone` 을 켠 포크만 만든다.

## 10. 결정 필요

| # | 질문 | 권장 |
|---|---|---|
| Q1 | ~~§2 A vs B~~ | **A 로 결정(r2)**. r9 에서 다시 봤고 그대로다(§2 끝) |
| Q2 | 원격 서버 인증(T3)을 v1 에 넣나, 이음매만 남기나 | v1 은 이음매만(§5.1), **v1 바로 다음 단계(I1)에 넣는다**(r4). 첫 사용자가 이슈트래커로 정해졌으므로 "언젠가"가 아니다. 서버 쪽은 아리베이스가 계약만 정하고 구현은 각 서버 제품이 한다(§12.4). r9: T3 의 화면은 서버 창이므로 `servers` 위에 선다 — 기본 빌드에는 들어가지 않는다 |
| Q3 | 선택 모듈 — 외부 브라우저 연결(페어링), 원격 중계, git 도구 | 모두 제외. git 변경 보기(`gitdiff`·`filediff`·`DiffLines`)만 대화 창 부가기능으로 고려. (r5 로 페어링·원격 중계는 삭제, `jobs`·`git` 은 I4. r9 로 선택 모듈의 장치(§3.2)와 첫 두 모듈 `servers`·`standalone` 이 생겼다 — `git` 도 그 장치로 들어온다) |
| Q6 | ~~HTTP 러너(ollama 등)에도 도구를 줄까~~ | **결정(r3·r8): 준다.** 코어의 도구 루프 + `ToolHost`(§4.4). 아리덱이 로컬 모델로 화면 도구를 써야 해서다 |
| Q12 | ~~UI 라이브러리~~ | **결정(r7): Astryx(React 19).** P0 확인 항목(§6.2)을 통과 못 하면 다시 본다 |
| Q13 | ~~AG-UI 를 먼저 적용하나~~ | **결정(r7): 넣지 않는다.** P3 에서 대응표만 만든다 |
| Q7 | ~~예제 도메인 — 메모(notes) vs 처음부터 "개발 테스트" 과제·채점~~ | **결정(r9): 메모, 앱 안의 샘플 창**(§6.6). 아리베이스는 중립으로 두고 개발 테스트 앱은 그 위의 첫 제품으로(§5.5). 서버의 메모(`web/`·`server/`)는 `standalone` 의 짝 |
| Q4 | ~~저장소 위치, 공개 여부 (이름은 `ari-base` 로 결정, r6)~~ | **결정(2026-11-18)**: 별도 저장소 `ari-base`, 공개, MIT 라이선스. 커밋 작성자 규칙(TypoStudio)을 따르고 고객사 이름·로컬 경로·서명 키 보관 정보를 쓰지 않는다 |
| Q5 | ~~이슈트래커와의 관계 — 스냅샷 vs 역리팩터~~ | **r4 로 결정**: 아리베이스가 upstream, 이슈트래커가 그 위에 올라온다(§12). 이슈트래커의 `desktop/`·`web/src/agent` 는 끝에 지운다 |
| Q8 | ~~이슈트래커 앱을 아리베이스에서 어떻게 받나~~ | **r5 로 결정: 포크.** 아리베이스 저장소를 upstream 으로 두고 차이는 `brand.json` 과 선택 모듈 목록뿐으로 유지한다 |
| Q9 | ~~외부 브라우저 연결(페어링)·원격 접근·대화 공유를 이슈트래커에 남기나~~ | **r5 로 결정: 없앤다.** 에이전트는 앱 창에서만 쓴다. 선택 모듈로도 두지 않는다 — 코드는 이슈트래커 git 이력에 남는다 |
| Q10 | ~~이슈트래커 앱의 기존 DB(v16)~~ | **r5 로 결정: 가져오기 도구를 만들지 않는다.** 새 스키마로 새로 시작하고, 필요한 것은 한 번 수동으로 다시 맞춘다(§12.5) |
| Q11 | 과도기에 옛 앱(프로토콜 v1)과 새 앱(v2)을 어떻게 같이 받나 | **웹이 과도기에만 두 벌을 가진다.** 앱 하나가 배포 시점이 다른 여러 서버(고객사 A·고객사 B·로컬)에 붙으므로 앱과 서버를 한날에 맞출 수 없고, 아리베이스에 v1 을 넣을 수는 없다. 웹이 앱의 프로토콜 버전을 보고 옛 `web/src/agent` 와 `agent-client` 중에 고르고, 옛 것은 I6 에서 지운다. (r9 로 뜻은 그대로 — 서버 제품의 웹 이야기이고, 그 앱은 `servers` 를 켠 포크다) |
| Q14 | Gemini API 형식을 넷째 HTTP 방언으로 넣나 (지금은 Anthropic·OpenAI 호환·Ollama 네이티브 셋, §6.5) | 지금은 넣지 않는다. Gemini 구독은 Gemini CLI 러너로 이미 대화한다. 종량 Gemini 는 먼저 Gemini API 의 OpenAI 호환 엔드포인트를 `openai-compat` 계정으로 실제 키로 시험해(도구 호출·스트리밍·사용량) 모자란 것이 있을 때만 네이티브 방언(`providers::Dialect` 의 넷째)을 더한다 |
| Q15 | 원격 MCP 클라이언트의 자리 — `mcp_http` 클라이언트(`McpHttpHost`·`TokenSource`)가 `standalone` 안에 있다. T3(I1·I3)과 아리덱의 사용자 추가 서버도 이것이 필요하다 | 첫 사용처가 생길 때(I3 또는 아리덱 S0) `standalone` 밖의 자기 모듈로 빼고(`standalone` 이 그것을 필요로 한다), 토큰 출처를 origin 마다 둔다 — 단독버전의 감독자 서명은 그 구현 하나가 된다. 코어에 그냥 넣지 않는 것은 기본 빌드에 원격 서버를 부르는 코드를 두지 않는다는 r9 의 원칙 때문이다 |
| Q16 | `standalone` 이 `servers` 를 요구한다. 서버 목록 없이 단독버전만 원하는 포크가 있을 수 있다 | 지금은 둔다. 단독버전 화면은 서버 창에 뜨고 관리 화면도 홈에서 들어가므로 `servers` 의 창·탭·창 로그인을 그대로 쓴다. 그런 포크가 생기면 단독버전 화면을 앱의 창(`app_windows`)으로 여는 길을 그때 만든다 |
| Q17 | 템플릿이 `server/`·`web/` 샘플을 언제까지 돌보나 (저장소에 남기는 것은 r9 로 정해졌다) | `yarn verify:all-modules`·CI 의 모든 모듈 작업이 초록인 동안 유지하고, 메모 도구의 이름·스키마·답을 앱 쪽(`notes/tools.rs`)과 같게 둔다. 새 예제 기능은 앱 쪽에만 만든다. 이슈트래커가 올라온 뒤(I5) `standalone` 을 켠 포크가 없으면 떼어 낼지 다시 본다 |
| Q18 | ~~화면 번들 `api` 를 올리나(메모 명령·`open_app_window` 가 새로 생겼다)~~ | **조치(r9)**: `app/ui-version.json` `api` 4 → 5 (§9). 그 뒤 r9 다듬기가 6, r11 이 7 로 올렸다 |
| Q19 | 설정 창의 "연결된 화면" 에서 `app://bundled` 를 지우면 그 origin 의 행이 모두 지워진다 — 대화와 함께 메모(와 포크의 도메인 표)도 간다(`deployments_remove` → `origins::remove`, §7) | `deployments_remove` 가 `app://bundled` 를 거절하고, 설정 창은 그 행에 "대화 기록 지우기"만 둔다. 앱 자신의 데이터는 "연결 정보"가 아니다 |
| Q20 | `app_version` 명령이 `servers` 안(`shell/commands.rs`)에 있어 기본 빌드에는 없다. 어느 페이지에도 허용되지 않는 명령(`UNEXPOSED`)이다 | 쓰는 곳이 없으면 지운다. 번들 화면이 버전을 보여야 할 때 코어에 다시 둔다 |
| Q21 | `deepLinkScheme` 을 켜고 `servers` 를 끄면 스킴은 OS 에 등록되는데(`gen-tauri-conf.mjs`) 처리기는 없다 | `build.rs` 가 그 조합을 거절한다. 기본 앱이 링크를 받아야 하는 제품이 생기면 그때 코어의 처리기를 설계한다 |
| Q22 | (r12) 앱 안의 도구 호스트가 대화의 작업 폴더 안에서 파일을 읽는 도구를 줄까 — 지금 메모의 작업 폴더는 CLI 러너만 읽는다(자기 파일 도구로). HTTP 러너(Anthropic·OpenAI 호환·Ollama)는 메모 도구 다섯만 받아, 폴더를 골라도 그 대화에는 아무것도 바뀌지 않는다(§5.3, §6.6) | 정하지 않았다. 준다면 읽기 전용(목록·읽기)만, 대화의 작업 폴더를 실행할 때마다 다시 판정한 루트 아래로 묶고(링크·`..` 거절은 작업 폴더의 판정 그대로), 게이트의 한도(결과 64 KiB)를 그대로 받는다. 원격 API 러너에서는 읽은 파일의 글이 그 공급자에게 간다는 것을 화면이 알릴지 함께 정한다 |

## 11. 작업 순서 (각 단계 끝에 검증)

크레이트는 **매 단계 컴파일·경고 0** 을 유지한다(현행 규칙 1). r9 부터는 두 구성(기본·모든 모듈) 모두다(§3.2).
단계별 상태와 줄 수의 정본은 설명서 §3.2 이고, 남은 일은 설명서 §3.5 다.

| 단계 | 내용 | 검증 |
|---|---|---|
| P0 | 새 저장소, `desktop/`·`standalone/server`·`web/src/agent` 복사, `brand.json`·생성 스크립트. **Astryx 확인**: Tauri 창에 `AppShell`·`Chat` 을 띄운다(§6.2 의 P0 확인 항목) | `cargo test`·`yarn test:relay` 가 복사 직후 그대로 초록. macOS·Windows 웹뷰에서 한글 입력·스트리밍 표시 확인 |
| P1 | §4.3 삭제 + `commands.rs`·`lib.rs` 의 해당 분기 삭제 | `cargo test --no-fail-fast` 초록, 경고 0 |
| P2 | 신뢰 모델 T1~T3, pairing·enrollment·lease 제거 | 서버 없이 단독버전 창에서 claude 러너와 한 턴 대화 (수동) |
| P3 | 프로토콜 v2 + fixture + 웹 클라이언트, 우리 이벤트 ↔ AG-UI 이벤트 **대응표** | `check-fixtures.mjs`, Rust fixture 왕복 테스트, `LocalRelayTransport.test.ts` |
| P4 | one-shot 러너 통합·**`ToolHost`·도구 루프** (§4.4), `instructions`, `agent.ask`/`askJson`/`transcript` (§5.4), **계정 모델** (§6.5) | ollama·anthropic HTTP 러너 대화와 도구 호출, `askJson` 스키마 검증 단위 테스트, 같은 제공자 계정 2개로 번갈아 대화 |
| P5 | `packages/agent-client`(스토어 포함) 정리, `packages/agent-ui`(React + Astryx) 작성, `web/` 대시보드·세션 | 이관한 vitest(코어·스토어) 초록, 새 컴포넌트 테스트, `tsc` 클린 빌드 |
| P6 | 앱 번들 화면(React) — ~~홈·**에이전트 탭**·설정(계정·러너)·로그·단독버전~~ → 대화·설정(계정·러너)·로그·확인 창. 홈·단독버전 화면은 r9 로 모듈의 것 | 서버 없이 앱 자체 화면에서 대화, 설정 창에서 계정 추가→감지→테스트 |
| P7 | (r9: 선택 모듈 `standalone` 의 단계) `server/` 재작성(서비스·라우트·**도구 등록부 `/api/mcp`**), `mcp_proxy` 를 단독버전에 연결, 패키지 빌드·설치 흐름 | `run-package.mjs` 로 실행 계약 e2e, 대화 중 `add_note` 호출 → 목록 갱신(F5), "요약" 버튼(F6), 패키지 크기 측정 |
| P8 | 릴리스 스크립트 파라미터화, 아리베이스 README·CLAUDE.md | 다른 `brand.json` 으로 빌드해 식별자 grep 이 0 건 |
| P9 (r9) | 앱 우선 — 선택 모듈 `servers`·`standalone`(`brand.json` `modules` → Cargo 기능, 모듈의 명령·권한·화면은 끈 빌드에 없다, §3), 메모 예제를 앱 안으로(봉인된 표·화면 명령·앱 안의 도구 호스트·메모 창, §6.6), 기본 창(메모·대화·설정 + 로그·확인)과 첫 실행 안내, 화면 번들 `api` 5 | 기본 구성과 모든 모듈 구성이 각각 경고 0·테스트 초록(`yarn verify`·`yarn verify:all-modules`, CI 두 작업). 끈 빌드에서 모듈 명령이 등록·허용되지 않고 T2 판정이 없음을 시험이 보인다. 앱을 켜면 메모 창이 먼저 뜨고 러너가 없으면 안내 — 실제 창 확인은 사람(설명서 §3.4) |

**실제로 한 순서** (커밋 기록 기준):
- 2026-11-18 — P0 → P1 → P2 → **P7 의 서버 쪽**(새 `server/`, 앱의 단독버전 쪽을 거기에 맞춤, 이 저장소에서 패키지 빌드) → **P8 의 릴리스 쪽**(릴리스 스크립트가 `brand.json` 을 읽음, 브랜드 바꿔 보기 검사, README, CI)
  → P3 → P5(스토어 넷·`agent-ui`·웹의 실제 어댑터) → P4(준비 가지 셋을 합친 뒤 도구 호스트·게이트·도구 루프·묻기·계정)와 P6(React 화면 전환)을 나란히.
- 2026-11-19 — P4 끝, P3 검증의 발견 조치, P8 의 이름 정리(크레이트 `ari_base_lib`, `yarn check:brand` 의 허용 목록), 그리고 **P9**:
  선택 모듈 스위치(`3458587`) → `standalone` 을 모듈 뒤로(`4f92810`) → `servers` 를 모듈 뒤로, 기본 앱은 자기 창으로(`bc82bf7`) → 메모 예제를 앱 안으로(`a97f813`) → 기본 창·첫 실행 안내(`1c0b8c8`) → 화면 번들 `api` 5(`ac45270`).
- 남은 것: P5·P7 의 남은 것과 사람이 하는 확인(설명서 §3.4·§3.5). 그 뒤가 §12.6 의 I1~I6 이다.

예상 규모(P0 때의 추정): Rust ~89k → ~40k, 웹 에이전트 코드 ~16k(코어, 테스트 포함) + UI ~8k, 서버 ~650 → ~400 줄. 실제 수치는 설명서 §3.2.

## 12. 이슈트래커를 아리베이스 위에 올린다 (r4)

### 12.1 방향

이 작업의 본체는 **이슈트래커 안에 묻혀 있는 에이전트 대화 기능을 떼어 독립 제품(아리베이스)으로 세우는 것**이다. 이슈트래커는
그 뒤 "아리베이스로 만든 서버 제품" 가운데 하나가 된다. 그래서 맞추는 쪽은 이슈트래커다.

- 코어에 이슈트래커 전용 자리를 만들지 않는다. 이슈트래커에만 필요한 것은 **웹·서버 쪽으로 옮기거나**(`context`·`instructions`·MCP 도구),
  어느 제품에나 쓸 수 있는 **선택 모듈**로 일반화한다(작업 대기열·git 도구).
- 아리베이스에 없는 기능은 이슈트래커가 모양을 바꾸거나 버린다(§12.5).
- 아리덱 문서(`../deck/docs/design-ari-deck.md`) §6.2 의 "이슈트래커 아리앱"과는 다른 일이다. 그쪽은 아리덱 안에 핵심 흐름만 새로 만드는 작은 아리앱이고,
  여기는 **지금의 이슈트래커 제품(서버 + 웹 전체)** 이 아리베이스를 자기 데스크톱 앱으로 쓰는 것이다.

**이슈트래커는 서버 제품이다(r9)** — 아리베이스의 기본 앱(서버 없음)이 아니라 선택 모듈을 켠 포크다. 그 앱이 하는 일은 이슈트래커 서버의 웹 화면을 서버 창에 띄우고
거기서 이 컴퓨터의 에이전트를 쓰게 하는 것이다.

| 필요한 것 | 아리베이스의 무엇 | 언제 |
|---|---|---|
| 서버 목록·서버 창·탭·창 로그인 | 선택 모듈 `servers` | 지금 있다 |
| 서버 계정 인증 뒤 연결(서버 화면이 대화를 쓴다) | T3 — `servers` 위 | **I1** (이것이 첫 의존) |
| 대화 중 이슈 도구 | 원격 MCP 클라이언트(§10 Q15) | I3 |
| 개인 트리거·git | `jobs`·`git` | I4 |
| 이슈트래커의 단독버전(api + Postgres + web 패키지) | 선택 모듈 `standalone` — 실행 계약을 지키는 다른 서버 패키지를 띄운다 | I5 |

그래서 이슈트래커의 `brand.json` `modules` 는 `["servers", "standalone", "jobs", "git"]` 이 된다. 첫 창은 메모 샘플이 아니라 그 제품의 것으로 바꾼다(§6.6 — `shell::open_app`).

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
| 초안 넘기기(`sitk://draft`)·사이트 위젯 | 딥 링크 + `draft.take` — 본문을 앱 메모리에 10분 보관 | 일반 딥 링크 `open` 하나(`servers` 의 처리기). 본문은 **서버가** 보관하고 주소에는 id 만 싣는다 | 서버·위젯 |
| 단독버전 | api + Postgres 패키지. VC++ 런타임 검사는 앱이 한다 | 실행 계약을 지키면 어떤 서버 패키지든 된다(`standalone`). VC++ 검사는 패키지의 `start.js` 로 옮긴다 | `standalone/server` |
| 앱 식별자·자동 업데이트 | Rust 상수·tauri.conf | `brand.json` 에 지금 값(번들 ID·`sitk`·키체인 서비스명·MSI 업그레이드 코드) — 설치된 앱이 업데이트로 넘어온다 | 없음 |
| 앱 DB | 스키마 v16 | 아리베이스 스키마로 새로 시작. 가져오기 없음(Q10) | 없음 — 사용자가 §12.5 의 수동 절차를 한 번 |

선택 모듈은 cargo feature 로 가르고, 켤 목록은 `brand.json` 의 `modules` 에 적는다(§3.2). ~~예: 이슈트래커 `["jobs", "git"]`~~ → 이슈트래커 `["servers", "standalone", "jobs", "git"]`(r9 — 서버 창과 단독버전도 모듈이 되었다).
모듈은 자기 명령·테이블·메뉴 항목을 들고 오며, 꺼져 있으면 기능표(`capabilities.get`)에도 안 나온다.

### 12.3 선택 모듈 `jobs` — 서버가 시작하는 작업

아리베이스 v1 은 "항상 화면이 시작한다"(§5.4). 이슈트래커의 개인 트리거는 그 규칙의 유일한 예외다 — 창이 닫혀 있어도
트레이가 서버의 대기열에서 작업을 가져와 실행한다. 이슈트래커만의 요구가 아니므로(예약 실행·웹훅은 어느 서버 제품에나 생긴다)
트리거·이슈라는 낱말을 뺀 일반형으로 코어 옆에 둔다. 서버의 대기열을 보므로 T3(`servers` 위)가 있는 빌드에서만 뜻이 있다.

| | 내용 |
|---|---|
| 서버 계약 | 목록·가져가기(claim)·임대 연장·결과 보고 네 개. 작업 한 건 = `{ jobId, context, instructions, prompt, workspaceKey?, runnerHint? }` |
| 앱이 하는 일 | T3 로 연결된 origin 마다 대기열을 보고, 작업을 대화로 열어 실행하고, 끝남·실패·요약을 보고한다. `context` 는 해석하지 않는다 |
| 서버가 하는 일 | 무엇이 작업이 되는지(트리거 조건·쿨다운·소유자당 동시 1건)는 전부 서버 몫 — 이슈트래커는 이미 서버에 있다(`agentJobService`) |
| 출처 | `triggers.rs`(2,034)·`dispatch.rs`(558)·`jobs.rs`(520). 줄어드는 것은 이슈 필드와 트리거 종류 분기 |

### 12.4 T3 — 서버 제품이 구현하는 계약

T3 는 아리베이스가 **계약만** 정한다. 구현은 서버 제품마다 한다 — 아리베이스의 예제 서버(`standalone` 의 `server/`)에는 계정이 없으므로 넣지 않는다.

| 계약 | 뜻 | 이슈트래커의 지금 것 |
|---|---|---|
| manifest `{ protocolVersions, mcp, auth:'account' }` | 이 서버는 계정 인증 뒤에 연결한다 | `/api/agent/relay/manifest` |
| 계정 확인 — 창의 로그인으로 호출, `{ accountId, displayName }` | 확인 창에 "이 서버 · 이 계정"을 보이고 `trusted_origins` 에 적는다 | `/api/auth/me` |
| 기기 등록 → `{ deviceId, toolToken }` | 이 컴퓨터를 그 계정 앞으로 등록. `toolToken` 이 `/api/mcp` 의 자격 증명 | `/api/agent/devices/*` |
| 임대(짧은 주기로 갱신) | 서버에서 회수·탈퇴·권한 상실이 일어나면 앱이 멈춘다 | 15초 주기·60초 임대 |
| 등록 해제 | "이 서버 연결 해제" | 기기 키로 서명한 `DELETE` |

앱 쪽은 이슈트래커의 `auth/{enrollment,lease,disconnect}.rs` 를 일반형으로 옮긴다(§5.1 에 남긴 이음매 — `LeaseGate`·`Upstream::Account`·
`origins.trust_kind`). 이슈트래커 서버는 `relayDeviceService` 위에 이 계약의 얇은 어댑터를 둔다. 경로 이름은 계약을 쓸 때 정한다 —
지금 이름(`relay`)을 그대로 쓸지는 그때 본다. r9: 앱 쪽 T3 코드는 서버 창을 전제하므로 `servers` 를 켠 빌드에 들어간다. `toolToken` 을 쓰는 클라이언트의 자리는 §10 Q15.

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
  - 옛 DB 파일(`relay.sqlite3`)은 지우지 않고 그대로 둔다 — 새 앱은 다른 파일 이름(`agent.sqlite3`)을 쓴다. 러너·설정 파일은 같은 자리·같은 구조라 그대로 읽는 것을 목표로 한다(I5 에서 확인)

### 12.6 순서 — 아리베이스 P0~P9 뒤

| 단계 | 내용 | 검증 |
|---|---|---|
| I1 | T3 서버 계약 문서 + 앱 `auth` 일반형(`servers` 위) + 이슈트래커 서버 어댑터 | 아리베이스(`servers` 를 켠 빌드)로 로컬 도커 이슈트래커에 로그인 → 확인 창 → 대화 한 턴. 서버에서 기기를 회수하면 60초 안에 멈춤 |
| I2 | 이슈트래커 웹에 `agent-client`(프로토콜 v2) 경로 추가 — 옛 경로는 남긴다(Q11) | 이관한 vitest 초록. 아리베이스에서는 v2 로, 현행 앱에서는 v1 로 이슈 작업 시작·재개·권한 응답 |
| I3 | 원격 MCP 연결(§10 Q15), 빠른 대화를 일반 대화로, 프롬프트 템플릿을 서버로 | 대화 중 이슈 조회·댓글 작성, 쓰기 도구에서 권한 상자, HTTP 러너(ollama)로도 같은 도구 |
| I4 | 선택 모듈 `jobs`·`git`(§3.2 의 장치로) | 창을 닫은 채 개인 트리거가 실행되고 결과가 서버에 보고됨. git 변경 보기·커밋 |
| I5 | 이슈트래커 `brand.json`(`modules` 포함)으로 빌드, 단독버전 패키지 실행 계약 확인, 수동 전환 안내문 | 설치된 현행 앱이 자동 업데이트로 넘어오고, 러너·설정이 남아 있고, 작업 폴더를 다시 지정하면 CLI 대화가 목록에 나옴(macOS·Windows) |
| I6 | 이슈트래커 저장소에서 `desktop/`·`web/src/agent`·옛 프로토콜 경로 삭제, 문서 갱신 | 클린 빌드, 식별자·옛 경로 grep 0 건 |

I1~I4 동안 이슈트래커의 현행 앱은 그대로 배포된다. 앱이 갈아타는 시점은 I5 한 번이다. 서버마다 배포 시점이 다르므로
I2 부터 I6 까지 웹은 두 프로토콜을 다 말한다(Q11) — I5 는 **모든 서버가 I2~I4 를 배포한 뒤**에 낸다.
