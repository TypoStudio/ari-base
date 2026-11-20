# 아리베이스 서버

앱이 자식 프로세스로 띄우는 단독버전 서버이고, 같은 파일을 그대로 띄우면 원격 배포 서버가 된다.
Node 프로세스 하나, 저장은 내장 `node:sqlite`, 실행 의존성은 없다. 설계는 `docs/internal/design-ari-base.md` §6.4, 지킬 규칙은 `docs/internal/security-review-ari-base.md` §4.5.

- Node 22.13 이상(`node:sqlite` 를 플래그 없이 쓰는 첫 버전). 패키지는 `package.json` 의 `standalone.nodeVersion` 을 쓴다.
- 테스트: `npm install && npm test` (`node:test`, 2초 안팎). 개발 의존성은 상호운용 테스트용 MCP 클라이언트 하나다. `.npmrc` 가 설치 스크립트를 끈다.

## 구조 — 아리베이스는 `base/`, 메모 예제는 `notes/`

`base/` 는 예제를 모른다 — 예제(`notes/`)가 `base/` 를 부르고, 둘을 잇는 것은 `start.js` 하나다.
포크는 `notes/` 를 지우고 자기 기능 폴더를 넣은 뒤 `start.js` 의 세 줄(라우트·도구·마이그레이션 폴더)을 고친다. `base/` 는 그대로 둔다.

| 파일 | 하는 일 |
|---|---|
| `start.js` | 실행 계약(아래)과 조립 — 기능의 라우트·도구를 `createApp({ …, routes, tools })` 에, 마이그레이션 폴더를 `openDatabase(file, migrations)` 에 넘긴다 |
| `base/http.js` | 모든 요청의 검사, API, 정적 파일. 받은 라우트·도구를 등록한다 |
| `base/mcp.js` | MCP 서버(Streamable HTTP, 상태 없음, 도구만) |
| `base/auth.js` · `base/config.js` · `base/schema.js` · `base/db.js` | 인증 방식, 환경변수와 시작 거부, 스키마 검사, DB 와 마이그레이션 |
| `notes/service.js` | 예제의 도메인 함수. `ctx`(`{ db, user }`)를 받는다. 화면과 에이전트가 같은 함수를 부른다 |
| `notes/routes.js` | 화면용 REST. `{ method, path, body?, status?, handler }` 배열을 내보낸다 |
| `notes/tools.js` | 에이전트 도구(`/api/mcp`). `{ name, description, inputSchema, write?, handler }` 배열을 내보낸다 |
| `notes/migrations/NNN_*.sql` | 001 부터 빈 번호 없이. 몇 개까지 돌았는지는 `PRAGMA user_version` 이 기록한다 |
| `test/base/` | 아리베이스의 테스트. 기능은 테스트 안에서 지어낸 것(`things`)을 쓰고, `helpers.js` 의 `serve({ routes, tools, db })` 가 이 프로세스 안에서 `createApp` 을 띄운다 |
| `test/notes/` | 예제의 테스트. 같은 `serve` 에 예제의 라우트·도구·마이그레이션을 넘긴다 |
| `test/*.test.js` | `start.js` 가 조립한 서버 전체 — 실행 계약(`contract.test.js`, 프로세스를 띄우는 `helpers.js`) |

새 기능은 파일 셋(도메인 함수·라우트·도구)과 마이그레이션이다. `start.js` 가 라우트와 도구 배열을 `createApp` 에, 마이그레이션 폴더를 `openDatabase` 에 넘긴다.
스키마는 `base/schema.js` 의 부분집합(type(이름 하나나 목록, `"null"` 포함)·properties·required·enum·길이·범위·items)만 쓰고,
객체는 `additionalProperties: false` 를 적어야 한다. 그 밖의 키워드를 쓰면 시작하지 않는다 — 검사가 소리 없이 빠지지 않게 하려는 것이다.
도구 인자는 서버가 검사하고, 틀리면 도구 오류(`isError`)로 돌려줘 모델이 다시 부르게 한다.

## 환경변수

| 이름 | 뜻 |
|---|---|
| `STANDALONE_DATA_DIR` | 데이터 폴더. 절대 경로, 필수 |
| `STANDALONE_JWT_SECRET` | 토큰 비밀, 32바이트 이상. `token` 방식에서 필수. 읽은 직후 환경에서 지운다 |
| `STANDALONE_CONTROL=stdin` | stdin 제어 채널을 연다(앱이 띄울 때) |
| `STANDALONE_PORT` | 포트를 강제한다. 없으면 처음에 20000–40000 에서 고르고 `server.json` 에 남긴다 |
| `AUTH_MODE` | `token`(기본) 또는 `none`. `none` 은 루프백에서, `STANDALONE_PUBLIC_ORIGIN` 없이만 시작한다 |
| `STANDALONE_BIND` | 바인딩 IP. 기본 `127.0.0.1`. 루프백이 아니면 `STANDALONE_PUBLIC_ORIGIN`(https)이 있어야 시작한다 |
| `STANDALONE_PUBLIC_ORIGIN` | Host·Origin 검사가 비교할 origin. 없으면 `http://127.0.0.1:<port>` |
| `STANDALONE_WEB_DIR` | 웹 빌드 폴더. 기본 `../web/dist`. 없으면 안내 페이지 하나만 내준다 |

제품 slug 는 저장소 루트의 `brand.json` 에서 읽는다.

## 실행 계약 (계약 1)

앱 쪽 구현은 `app/src-tauri/src/base/standalone/server.rs` 다. 바꿀 때는 둘을 함께 바꾼다.

- **stdout** — 한 줄에 JSON 이벤트 하나. 그 밖의 출력은 모두 `logs/server.log` 로 간다.
  - `progress {stage}` — `data-init`(새 DB) 또는 `data-check`, 그다음 `listen`
  - `ready {contract, version, origin, port, portChanged, previousPort?, pid, dataDir, logFile, freshDatabase, migrationsApplied, node, timingsMs}` — 계정은 없다. 토큰의 `sub` 는 언제나 `local`
  - `error {code, message}` — 시작 실패. 곧 종료한다
  - `stopped {reason, stopMs}`
  - `command-error {id?, message}` — 모르는 stdin 명령의 답
- **stdin** — 한 줄에 JSON 명령 하나. `{"cmd":"stop"}` 하나뿐이다. EOF 는 앱이 사라졌다는 뜻이고 서버도 멈춘다.
- **종료 코드** — 0 정상, 1 시작 실패(`BOOT_FAILED`·`DATA_TOO_NEW`), 2 설정(`CONFIG`), 3 `LOCKED`, 4 `PORT_IN_USE`.
- **데이터 폴더** — `app.db`, `server.json`(`port`), `server.lock`(지금 폴더를 쥔 서버의 `{ pid, startedAt }`, 통째로 바꿔 넣는다), `server.lock.db`(폴더를 쥐는 SQLite 배타 잠금 — 프로세스가 끝나면 커널이 놓으므로 남은 잠금을 판정하지 않는다. 지우지 않는다), `logs/server.log`(5MB 를 넘으면 시작할 때 `.1` 로 돌린다). 파일은 0600, 폴더는 0700.
- SIGTERM·SIGINT·SIGHUP 도 정상 종료다. 25초 안에 못 멈추면 스스로 끝낸다.

## API

모든 요청은 먼저 Host 가 서버 자신의 것과 정확히 같아야 하고(아니면 421), `Origin` 이 있으면 자기 origin 이어야 한다(아니면 403). CORS 헤더는 내지 않는다.

| 경로 | 인증 | 내용 |
|---|---|---|
| `GET /.well-known/<slug>-agent.json` | 없음 | `{ protocolVersions: [2], mcp: true }` — 앱이 말하는 봉투 프로토콜 버전 |
| `GET /api/health` | 있음 | `{ ok, version }` |
| `/api/notes`, `/api/notes/:id` | 있음 | 예제 메모 CRUD(GET·POST·PATCH·DELETE). 메모는 `{id, title, body, summary, tags, createdAt, updatedAt}` — `summary` 는 문자열이나 `null`(기본), `tags` 는 문자열 배열(기본 `[]`). PATCH 는 준 필드만 바꾸고 `summary: null` 은 요약을 지운다 |
| `POST /api/mcp` | 있음 | MCP. 아래 |
| 그 밖의 경로 | 없음 | 웹 빌드. 파일이 없고 확장자도 없는 경로는 `index.html`(SPA) |

- `/api/*` 는 `Authorization: Bearer` 의 HS256 토큰만 받는다. 쿠키는 읽지 않는다. `alg` 는 HS256 고정, `exp` 필수.
  `aud` 도 필수다 — REST 는 `web`, `/api/mcp` 는 `mcp`. 단독버전에서는 앱이 시작할 때마다 새 비밀(`STANDALONE_JWT_SECRET`)을 만들어 넘기고,
  수명이 15분인 토큰을 서명한다. 화면은 401 을 받으면 앱에 새 토큰을 받아(`standalone_renew_login`) 한 번 다시 보낸다.
- 읽기(GET·HEAD)가 아닌 `/api/*` 요청은 `Content-Type: application/json` 이어야 한다(415). 본문은 1MB 까지(413).
- 모든 응답에 CSP(`default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'`)와 `X-Content-Type-Options: nosniff` 를 붙인다.
- 정적 경로는 디코드한 뒤 조각마다 판단한다 — `.` 으로 시작하는 조각, 역슬래시, NUL, `:` 은 404. 심볼릭 링크를 따라간 실제 경로도 웹 폴더 안이어야 한다.

### `/api/mcp`

현행 MCP 사양 2026-07-28(핸드셰이크 없음, `server/discover`, 요청마다 `_meta` 의 버전과 `MCP-Protocol-Version`·`Mcp-Method`·`Mcp-Name` 헤더)과
에이전트 CLI 들이 지금 쓰는 2025 판(`initialize`, 2025-11-25·2025-06-18·2025-03-26)을 함께 받는다. 세션·SSE 는 없다 — 응답은 언제나 JSON 하나다.
GET·DELETE 는 405, 알림은 202, `Accept` 에 `application/json` 이 없으면 406.
도구 호출은 호출자마다 분당 120번, 결과는 256KB 까지이고 호출마다 로그에 이름·호출자·결과·시간을 남긴다(인자는 남기지 않는다).
`write: true` 도구는 `annotations.readOnlyHint: false` 로 보인다 — 승인은 서버가 아니라 앱의 권한 상자가 한다.

## 패키지

`scripts/build-package.sh [--arch arm64|x64|all] [--platform darwin|windows] [--out DIR] [--no-web]` (macOS 에서) 가 고정 Node 바이너리
(체크섬 고정) + 이 폴더의 서버 파일 + `brand.json` + 있으면 `web/dist` 를 `tar.xz` 하나로 묶고, 앱의 `package.rs` 가 읽는 manifest 를
두 이름(`<slug>-standalone-<버전>-<플랫폼>-<arch>.json`, 고정 이름 `standalone-<플랫폼>-<arch>.json`)으로 쓴다.
웹은 여기서 빌드하지 않는다 — `web/dist` 가 없으면 서버의 안내 페이지가 뜨고, 있으면 밖의 자원을 부르지 않는지 `scripts/check-package-web.mjs` 가 본다.
서명은 `TAURI_SIGNING_PRIVATE_KEY` 가 있을 때만, 저장소의 Tauri CLI 를 경로로 불러 한다. 없으면 `signature: null` 이고 디버그 빌드의 파일 설치로만 깔린다.

`node scripts/run-package.mjs --pkg <out>/stage/<플랫폼>-<arch>` 가 앱 쪽 실행 계약을 패키지에 그대로 돌려 본다(`--pkg` 없이 돌리면 이 폴더를).
앱 쪽 설치·서명 확인은 `STANDALONE_TEST_PKG=<out> cargo test --test standalone_lifecycle` 이 버리는 키로 본다.

## 앱 쪽에서 남은 것

`mcp_proxy`: `Upstream::Standalone`(앱이 서명한 `aud: "mcp"` 토큰 — `Supervisor::sign_token(Audience::Mcp)`, 업스트림 `{ready.origin}/api/mcp`)을 더하고,
전달 헤더에 `mcp-method`·`mcp-name` 을 더한다(2026-07-28 요청에 필요). 도구 호스트 단계(P4)의 일이다.
