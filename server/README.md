# 단독버전(Standalone) 서버 패키지

Simple Issue Tracker의 추가기능. **데이터(이슈·문서·첨부)는 이 컴퓨터에만 저장되고 외부 서버로 올라가지 않는다** — 이것이 단독버전의 가장 큰 장점이다. 서버 없이 혼자 쓰는 사람을 위해 **api + 내장 Postgres(PG16) + web** 을 한 Node
프로세스로 `127.0.0.1` 에 띄운다. 앱이 이 패키지를 자식 프로세스로 실행하고, 창은 그 주소를 연다.
설계는 `docs/design-issue-tracker-desktop.md` §4(문서관리 IST-1).

```
start.js        서버 본체 — 아래 실행 계약의 구현
local-s3.js     같은 오리진의 S3 호환 엔드포인트(/_s3, SigV4 검증, 로컬 디스크). api 는 수정 없이 여기로 업로드한다
smoke.mjs       떠 있는 서버에 대한 스모크(웹·준비·토큰·이슈·첨부·편집기 이미지·S3 거부·Host 거부)
scripts/build-package.sh   macOS·Windows 패키지(tar.xz + manifest) 빌드(macOS 에서 실행)
scripts/run-package.mjs    앱 역할을 대신해 실행 계약을 처음부터 끝까지 확인한다. 앱 쪽 구현의 참고본
```

## 패키지 구성

```
manifest.json              name·version·platform·arch·runContract·appVersionRange·node·postgres·source
node/bin/node, node/LICENSE   nodejs.org 공식 바이너리(버전·sha256 고정)
server/start.js, local-s3.js, package.json, node_modules/   embedded-postgres + 그 아키텍처의 PG 바이너리 하나
api/src, api/package.json, api/node_modules/     운영 의존성만
web/                       web/dist (VITE_API_URL=/api 로 빌드) + fonts/ (글꼴·라이선스, 외부 CDN 링크를 대체)
```

## 실행 계약 (runContract 1)

앱이 지키고 서버가 지키는 약속. 바꾸면 `package.json` 의 `standalone.runContract` 를 올리고, 앱은 모르는 계약
번호의 패키지를 실행하지 않는다.

### 실행

```
<pkg>/node/bin/node <pkg>/server/start.js        # 인자 없음, cwd 무관 (Windows 는 node/bin/node.exe)
stdin = pipe(제어 채널) · stdout = pipe(이벤트) · stderr = 버리거나 상속(읽지 않을 pipe 로 두지 말 것)
```

`start.js --check-runtime` 은 서버를 띄우지 않고 env·데이터 폴더 없이 `{"event":"runtime","missing":bool,"url":…}` 한 줄을 내고 끝난다.
Windows 에서 패키지의 `pg_ctl`·`initdb` 를 실제로 실행해 VC++ 런타임이 있는지 본다(다른 OS 는 항상 `false`).

비밀값은 **env 로만** 넘긴다(argv 는 `ps` 로 보인다).

| env | 필수 | 내용 |
|---|---|---|
| `STANDALONE_DATA_DIR` | 예 | 데이터 폴더 절대경로. 앱 데이터 폴더 아래 `standalone/` 을 권장. 없으면 0700 으로 만든다 |
| `STANDALONE_JWT_SECRET` | 예 | 세션 토큰 서명키, 32바이트 이상(예: 32바이트 난수의 hex). **앱이 만들어 키체인에 둔다.** 서버는 디스크에 쓰지 않는다 |
| `STANDALONE_CONTROL` | 권장 | `stdin` 이면 stdin 을 제어 채널로 쓰고, **stdin 이 닫히면(EOF) 정상 종료**한다 — 앱이 강제 종료돼도 서버가 따라 내려간다 |
| `STANDALONE_PORT` | 아니오 | 비우거나 0 이면 서버가 정한다(아래 "포트"). 숫자를 주면 그 포트만 쓰고, 쓰고 있으면 `PORT_IN_USE` 로 끝난다 |
| `STANDALONE_ADMIN_NAME` | 아니오 | 첫 실행 때 만드는 로컬 관리자의 표시 이름. 기본 OS 사용자 이름 |
| `STANDALONE_ORG_NAME` | 아니오 | 첫 실행 때 만드는 조직 이름. 기본 `내 컴퓨터` (slug 는 `local` 고정) |
| `STANDALONE_ADMIN_EMAIL` | 아니오 | 첫 실행 때 만드는 로컬 관리자의 이메일이자 계정 ID. 기본 `me@standalone.local`. 형식이 틀리면 `CONFIG` 로 끝난다 |
| `STANDALONE_ORG_LANG` | 아니오 | 첫 실행 때 조직 언어(`ko`·`en`, `org.emailLang`). 기본은 설정하지 않음 |
| `RELAY_AGENT_ENABLED` | 아니오 | api 의 같은 이름 플래그를 그대로 넘긴다. 기본 `false`, 정확히 `true` 일 때만 켜진다. 앱은 앱 창 에이전트 연결 때문에 항상 `true` 로 넘긴다 |

부모 env 의 `DATABASE_URL`·`PG*`·`AWS_*`·`DYNAMODB_*`·`S3_*`·`SMTP_*`·`JWT_*` 는 지우고 서버가 다시 채운다 —
사용자 셸 환경이 api 를 엉뚱한 DB 로 돌리지 못하게.

`STANDALONE_ADMIN_*`·`STANDALONE_ORG_*` 는 **첫 실행에서만** 쓴다. `server.json` 의 `bootstrapped` 가 있는 데이터 폴더에서는
무시한다. 앱은 이 값을 단독버전 페이지에서 물어 첫 시작 때만 넘긴다(이름·조직 이름 필수, 이메일 선택).

PG 비밀번호와 로컬 S3 키는 앱이 넘기지 않는다. 서버가 첫 실행 때 만들어 `server.json`(0600)에 둔다. 이 파일을
읽을 수 있는 사람은 바로 옆의 `pg/`·`files/` 도 읽을 수 있으므로 키체인에 둬도 지키는 것이 없다.

### stdout 이벤트

stdout 에는 **한 줄에 JSON 하나**인 이벤트만 나온다(api 로그는 전부 로그 파일로 간다).

| event | 언제 | 필드 |
|---|---|---|
| `progress` | 기동 중 각 단계를 시작할 때 | `stage` (아래 표) |
| `ready` | HTTP 가 열리고 첫 실행 시드까지 끝났을 때 한 번 | `contract` `version` `origin` `port` `portChanged` (`previousPort`) `pid` `dataDir` `logFile` `firstRun` `freshDatabase` `migrationsApplied` `admin{sub,name,email,tokenVersion}` `org{id,slug}` `node` `timingsMs` |
| `error` | 기동 실패, 직후 종료 | `code` `message` |
| `stopped` | 정상 종료 직전 | `reason` `stopMs` |
| `admin-token` | stdin `admin-token` 의 응답 | `id` `token` `admin{…}` |
| `command-error` | 알 수 없는/깨진 명령 | `id` `message` |

`progress` 는 `runContract` 를 올리지 않는 추가 이벤트다. 앱은 모르는 이벤트를 무시하므로 이 줄이 없는 패키지(0.1.0)와
이 줄을 모르는 이전 빌드의 앱은 서로 그대로 동작한다. 준비 판정에는 쓰지 말 것 — 표시 전용이고 실제로 도는 단계만 나온다.

| `stage` | 언제 | 나오는 실행 |
|---|---|---|
| `runtime-check` | Windows 에서 패키지의 PG 프로그램을 실행해 VC++ 런타임을 확인 | Windows 첫 실행 |
| `db-init` | `initdb` 로 Postgres 클러스터를 만든다 | 첫 실행 |
| `db-start` | Postgres 를 시작하고 데이터베이스를 만든다(필요하면 고아 postmaster 정리) | 항상 |
| `data-init` | 빈 데이터베이스에 마이그레이션 | 첫 실행 |
| `data-check` | 기존 데이터베이스에 마이그레이션(최신이면 수십 ms) | 이후 실행 |
| `api-load` | api 코드를 불러온다 | 항상 |
| `seed` | 첫 실행 조직·관리자를 만든다 | 첫 실행, 또는 중간에 끊긴 시드를 이어 갈 때 |
| `listen` | 서버 포트를 연다 | 항상 |

순서는 위 표 그대로이고 없는 단계는 건너뛴다. 첫 실행(macOS)은 `db-init` `db-start` `data-init` `api-load` `seed` `listen`,
이후 실행은 `db-start` `data-check` `api-load` `listen` 이다.

창은 `ready.origin` 을 연다. 준비 판정은 이 줄 하나다 — `/health` 폴링은 필요 없다(`/api/ready` 도 Postgres 를
확인하도록 고쳤으므로 써도 된다).

### stdin 명령 (`STANDALONE_CONTROL=stdin`)

한 줄에 JSON 하나.

- `{"cmd":"admin-token","id":"…"}` → `admin-token` 이벤트로 지금 유효한 관리자 토큰
- `{"cmd":"stop"}` → 정상 종료(Windows 에는 SIGTERM 이 없으므로 이쪽이 이식 가능한 경로)
- EOF → 정상 종료

### 종료

`SIGTERM`·`SIGINT`·`SIGHUP`·stdin `stop`·stdin EOF 모두 같은 순서다.

1. 새 연결을 받지 않고 HTTP 를 닫는다(유휴 연결은 바로, 진행 중인 요청은 3초 뒤 강제)
2. api 의 DB 풀을 닫는다
3. Postgres 를 fast shutdown(`SIGINT` = `pg_ctl stop -m fast`, Windows 는 실제로 `pg_ctl stop -m fast`). 15초 안에 안 끝나면 immediate(`SIGQUIT`, Windows 는 `-m immediate`)
4. 잠금 해제 → `stopped` 이벤트 → exit 0

25초 안에 못 끝내면 exit 1 로 그냥 나간다. 앱은 `stopped` 나 프로세스 종료를 기다리고, 30초가 지나면 죽여도 된다
(남은 Postgres 는 다음 실행이 정리한다).

| exit | 뜻 |
|---|---|
| 0 | 정상 종료 |
| 1 | 기동 실패(`error.code`: `BOOT_FAILED`, `DATA_TOO_NEW` — 더 새 패키지가 쓴 데이터, `PG_DLL_MISSING` — Windows 에 VC++ 재배포 가능 패키지가 없음. `message` 만으로 알아볼 수 있게 설치 주소를 담는다) 또는 종료 지연 |
| 2 | 설정 오류(`CONFIG`) — env 누락·형식 |
| 3 | 다른 서버가 같은 데이터 폴더를 쓰는 중(`LOCKED`) |
| 4 | 지정한 포트를 쓰는 중(`PORT_IN_USE`) |

### 포트

오리진(`http://127.0.0.1:<port>`)은 **데이터의 일부다** — 편집기 이미지가 이슈 본문에 절대 URL 로 저장되고,
웹뷰는 오리진별로 저장소를 나눈다. 그래서 첫 실행 때 20000–39999 에서 빈 포트를 골라 `server.json` 에 두고 계속
쓴다. 그 포트를 다른 프로그램이 잡고 있을 때만 새로 고르고 `ready.portChanged: true`·`previousPort` 를 알린다
(그 전에 올린 편집기 이미지 링크는 깨진다 — 앱은 이 경우를 알려 주는 것이 좋다). Postgres 는 매번 빈 포트를
따로 받으며 `127.0.0.1` 에서만 듣고 유닉스 소켓을 만들지 않는다.

서버는 `Host: 127.0.0.1:<port>` 가 아닌 요청을 421 로 거부한다. 로컬 S3 서명이 이 호스트에 묶여 있고, DNS
리바인딩으로 들어오는 웹 페이지를 막는다. **창은 반드시 `ready.origin` 그대로**(`localhost` 아님) 연다.

### 단일 실행·충돌 복구

- 데이터 폴더당 서버 하나. `server.lock`(pid)을 `O_EXCL` 로 만든다. 남아 있는 잠금의 pid 가 살아 있고 실제로
  `start.js` 를 돌리고 있으면 `LOCKED`, 아니면(충돌 뒤, pid 재사용) 지우고 가져간다.
- 서버가 강제 종료되면 Postgres 가 고아로 남는다. 다음 실행이 `postmaster.pid` 의 프로세스가 이 데이터 폴더의
  postgres 인지 확인하고 `pg_ctl stop -m fast` 로 내린다. pid 가 다른 프로그램에 재사용됐으면 그 파일만 지운다
  (pg_ctl 이 엉뚱한 프로세스에 신호를 보내지 않게). 그 뒤 Postgres 가 WAL 로 스스로 복구한다.
- 첫 실행이 중간에 끊겨도 다음 실행이 이어 간다: 클러스터가 반쯤이면 다시 만들고, 관리자는 있는데 조직이 없으면
  시드를 다시 돌린다. 끝난 시드는 `server.json` 의 `bootstrapped` 로 표시한다.
- 스키마는 매 실행 `knex.migrate.latest` 로 올린다(최신이면 수십 ms).

### 데이터 폴더

```
<STANDALONE_DATA_DIR>/        0700
  server.json      0600  port · pgPassword · s3AccessKeyId · s3SecretAccessKey · adminUserId · bootstrapped
  server.lock      0600  실행 중인 서버의 pid
  pg/                    Postgres 클러스터(PG16)
  files/objects/<bucket>/<key>, files/meta/…   첨부·편집기 이미지(로컬 S3)
  logs/server.log  0600  서버·api·Postgres 로그. 시작할 때 5MB 를 넘으면 server.log.1 로 돌린다
                         (Windows 의 Postgres 로그는 logs/postgres.log — pg_ctl 이 CMD.EXE 로 쓰므로 server.log 를 함께 못 연다)
```

## 로그인 없음 (설계 §4.3)

첫 실행 때 서버가 일반 가입 경로(`authService.signup` → `seedFirstUserService`)로 로컬 관리자와 조직을 만든다 —
셀프호스팅의 첫 가입자와 똑같이 platform admin·master·승인됨이고, 비밀번호는 **무작위로 만들어 버린다**(아무도
모르므로 로그인 화면으로는 들어갈 수 없다). 관리자 계정 ID 는 `STANDALONE_ADMIN_EMAIL`(없으면 `me@standalone.local`)이고
`server.json` 의 `adminUserId` 에 남는다 — 앱은 상수로 알 수 없으므로 `ready.admin.sub` 를 쓴다. 조직 slug 는 `local`.
`ready` 는 시드가 끝난 뒤에 나온다.

앱이 창에 넣는 토큰은 api 의 세션 토큰과 같은 모양이다(`authService.signAccessToken`).

```
HS256 JWT, 키 = STANDALONE_JWT_SECRET
{ "sub": ready.admin.sub, "name": …, "email": …, "tokenVersion": ready.admin.tokenVersion, "iat": now, "exp": now + 30일 }
```

앱이 얻는 길은 둘이다.

1. **앱이 직접 서명**(권장) — `ready.admin` 의 네 필드로 위 JWT 를 만든다. 추가 HTTP 엔드포인트가 없다.
   `scripts/run-package.mjs` 의 `signAdminToken` 이 JWT 라이브러리 없이 HMAC 몇 줄로 만든다.
2. **stdin `admin-token`** — 서버가 같은 함수로 서명해 stdout 으로 돌려준다. 사용자가 "모든 기기에서 로그아웃"을
   눌러 `tokenVersion` 이 올라가면 앱이 가진 값은 낡는다. 그때 api 는 401 `TOKEN_REVOKED` 를 주고, 앱은 이 명령으로
   새 토큰(과 새 `admin` 값)을 받는다.

웹이 토큰을 읽는 곳:

- **앱 창(Tauri)**: `web/src/utils/windowSession.ts` — 창마다 `sessionStorage['jwt-token']`, 그리고 부팅 때
  `syncTokenWithShell()` 이 셸의 `resolve_window_login` 답으로 그 값을 **덮어쓴다**. 그러므로 앱은 단독버전 창의
  `resolve_window_login` 에 이 토큰을 돌려주면 된다(localStorage 에 쓰면 웹이 지운다). 웹이 슬라이딩 갱신으로 받은
  새 토큰(`X-New-Token`)은 `save_auth_token` 으로 셸에 돌아온다.
- **일반 브라우저**(개발·확인용): `localStorage['jwt-token']`.

`STANDALONE_JWT_SECRET` 를 바꾸면 그전 토큰은 모두 무효가 된다. 앱이 매 실행 새로 만들어도 되고(창에 넣을 토큰도
매번 새로 서명하면 된다) 키체인에 두고 계속 써도 된다. `itk_` API 토큰은 DB 에 해시로 있으므로 영향이 없다.

## 패키지 빌드

```
standalone/server/scripts/build-package.sh                 # darwin-arm64 + darwin-x64
standalone/server/scripts/build-package.sh --arch arm64 --skip-web
standalone/server/scripts/build-package.sh --platform windows   # windows-x64
```

산출물은 `/tmp/ist86-5-out/` — `issue-tracker-standalone-<ver>-<platform>-<arch>.tar.xz`, 같은 이름의 `.json`
(내부 manifest + `archive.file`·`sha256`·`size`·`unpackedSize`, `signature`), 같은 내용의 `standalone-<platform>-<arch>.json`,
풀어 둔 `stage/<platform>-<arch>/`.

- **Node**: `NODE_VERSION` 과 아키텍처별 sha256 이 스크립트에 고정돼 있고, 내려받을 때마다 nodejs.org 의
  `SHASUMS256.txt` 와도 맞춰 본다. 올릴 때는 세 값과 `package.json` 의 `standalone.nodeVersion` 을 같이 고친다.
- **web**: 같은 오리진이므로 `VITE_API_URL=/api` 로 빌드한다. `web/.env*` 가 있으면 고객사 값이 공개 패키지에
  박히므로 멈춘다(깨끗한 워크트리에서 빌드). 빌드 결과의 `.well-known` 이 `/api` 인지 확인한다.
- **글꼴**: `fonts/package.json`·lock 으로 버전을 고정한 Pretendard·Outfit·JetBrains Mono 를 `scripts/bundle-fonts.mjs` 가
  패키지의 `web/fonts/` 에 넣고 패키지의 `index.html`·CSS 를 거기로 돌린다. `web/` 원본은 그대로다(다른 배포처는 계속 CDN).
  이어서 `scripts/check-package-web.mjs` 가 외부 자원이 남았는지 보고, 남았거나 JS 에 검토되지 않은 호스트가 있으면 빌드를 멈춘다.
- **api**: `npm ci --omit=dev`. 네이티브 애드온이 생기면 아키텍처 공용 `api/` 를 못 쓰므로 멈춘다.
- **Postgres**: `@embedded-postgres/darwin-<arch>` 의 바이너리는 x86_64+arm64 유니버설이라 `lipo -thin` 으로 한
  아키텍처만 남기고(297MB → 70MB), npm 이 따로 풀어 놓은 같은 dylib 별칭(`libicudata.dylib` = `libicudata.68.dylib`
  = `libicudata.68.2.dylib` 등 17개)을 긴 이름 하나로의 상대 심볼릭 링크로 바꾼다.
- **서명**: EDB 바이너리는 EnterpriseDB Developer ID 서명 + hardened runtime 이다. 유니버설 바이너리의 서명은
  아키텍처 조각마다 따로 박혀 있어 `lipo -thin` 뒤에도 남은 조각의 서명이 그대로 유효하다 — 스크립트가 모든
  Mach-O 를 `codesign --verify --strict` 로 확인하고, 하나라도 깨지면 멈춘다. dylib 는 모두 같은 팀(EDB)
  서명이라 hardened runtime 의 라이브러리 검증도 통과하고, dyld 는 심볼릭 링크를 따라가 실제 파일의 서명을
  본다. Node 는 Node.js Foundation Developer ID + hardened runtime 그대로다. 다시 서명하지 않는다.
- **Gatekeeper**: 낱개 실행 파일이라 `spctl -a -t exec` 는 "not an app" 으로 거절하지만 이는 번들이 아닐 때의
  정상 결과다. Gatekeeper 는 격리(quarantine) 속성이 붙은 파일만 검사하므로 **앱은 내려받아 푼 파일에
  `com.apple.quarantine` 을 붙이지 않아야 한다**(무결성은 sha256 과 아래 서명으로 지킨다). 아카이브에는
  xattr·macOS 메타데이터를 넣지 않는다.
- **서명**: `TAURI_SIGNING_PRIVATE_KEY`(필요하면 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`)가 env 에 있으면
  `tauri signer sign` 으로 아카이브를 서명해 manifest 의 `signature` 에 넣는다. 없으면 `signature: null` 이고,
  앱은 그 패키지를 릴리스에서 설치하지 않는다(디버그 빌드의 로컬 경로 설치만 가능). 스크립트는 키 파일을 직접 읽지 않는다.

## 릴리스

앱은 `https://github.com/TypoStudio/issue-tracker-standalone/releases/latest/download` 에서 받는다
(`desktop/src-tauri/src/standalone/release.rs` 의 `RELEASE_BASE`). 릴리스의 자산은 아키텍처마다 둘이다.

```
standalone-darwin-<arch>.json                               고정 이름. 앱이 이 이름으로 찾는다
issue-tracker-standalone-<ver>-darwin-<arch>.tar.xz         위 manifest 의 archive.file
standalone-windows-x64.json                                 Windows 는 x64 하나 — arm64 Windows 앱도 이것을 받는다(에뮬레이션)
issue-tracker-standalone-<ver>-windows-x64.tar.xz
```

manifest 자체는 서명하지 않는다. 아카이브의 minisign 서명을 앱의 업데이터 공개키로 검증하고, 서명된 아카이브 안의
`manifest.json` 이 내려받은 manifest 와 같은지 다시 본다. 디버그 빌드는 `STANDALONE_RELEASE_BASE` 로 다른 서버를
가리킬 수 있다.

## 확인

```
node scripts/run-package.mjs --pkg /tmp/ist86-5-out/stage/darwin-arm64 --data /tmp/ist86-5-data
node scripts/run-package.mjs --data /tmp/ist86-5-data-src      # 소스 트리(../../api, ../../web/dist, 이 node)
```

빈 폴더 첫 실행(`progress` 순서 확인) → 토큰 두 가지 → `smoke.mjs` → 동시 생성 40건 → 두 번째 서버 `LOCKED` → SIGTERM → 같은 포트로
재시작(`progress` 순서 확인) → 서버만 SIGKILL 후 재시작(고아 Postgres 정리·데이터 유지) → stdin EOF 종료.
소스 트리에서 돌릴 때는 `standalone/server` 에서 `npm ci` 와 `VITE_API_URL=/api` 로 빌드한 `web/dist` 가 필요하다.

## 단독버전에서 숨기는 기능

웹은 `/api/auth/setup-status` 의 `standalone: true`(서버가 env 로만 켠다)를 보고 `web/src/utils/standalone.ts` 의 `isStandalone` 으로 아래를 가린다.


- **메일이 있어야 하는 것**: 비밀번호 찾기·재설정, 초대 메일, 가입 접수·승인 요청 메일, 개인 메일 알림 설정,
  조직 메일 설정·메일 템플릿, 트리거의 이메일 전송. (메일 전송은 기본 dev 폴백이라 실패 없이 버려진다.
  관리자가 SMTP 를 직접 설정하면 동작은 한다)
- **DynamoDB 전용**(Postgres 저장소 없음): 사이트 위젯(`widgetService` — 위젯 설정·위젯 인증 화면),
  Git 연동(`gitIntegrationService` — Git 연동 설정, 상태 전이 때 자동 브랜치). 서버는 이 둘의 DynamoDB 주소를
  `127.0.0.1:9` 로 돌려 외부로 나가지 않고 바로 실패하게 해 둔다.
- **로그인 화면 전제인 것**: 로그인·가입 화면, 로그아웃, 비밀번호 변경, 계정 삭제, 소셜 로그인 연결(Google·Slack),
  다른 계정으로 열기. "모든 기기에서 로그아웃"은 `tokenVersion` 을 올린다 — 숨기거나 앱이 `admin-token` 으로 회복.
- **여러 사람 전제인 것**: 사용자 초대·가입 승인·사용자 관리의 가입 경로. `setup-status` 가 `openSignup: true`
  (조직 하나)를 알리므로 이 컴퓨터의 다른 프로그램이 승인 대기 가입을 넣을 수는 있다(승인 전에는 로그인 불가).
- **배포·운영 전제인 것**: 앱 다운로드 화면과 `desktopApp`·`relayApp` 설정, 조직 환경변수(플랫폼 관리자),
  조직 보관·삭제, 공개 읽기 프로젝트·공유 링크(주소가 `127.0.0.1` 이라 남에게 의미가 없다).
- `.well-known/issue-tracker-agent.json` 의 `host` 가 빈 값(상대 경로)이다 — 에이전트 탐색이 이 파일에 기대면
  서버가 오리진을 채워 서빙해야 한다.
