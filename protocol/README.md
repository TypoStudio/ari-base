# 에이전트 프로토콜 계약 v2

`protocolVersion: 2` · 설계서(내부 문서, 저장소에 없다): `docs/internal/design-ari-base.md` §5.2·§7·§11(P3)
AG-UI 대응표: [`docs/public/protocol-ag-ui-mapping.md`](../docs/public/protocol-ag-ui-mapping.md)

이 문서는 페이지(앱 자체 화면·단독버전 화면·나중의 인증된 원격 서버 화면)와 아리베이스 앱이 루프백 `/v1` 으로
주고받는 메시지 계약이다. 봉투·명령·이벤트·검증 순서는 하나이고, 화면이 어디서 왔는지는 봉투의
`deploymentId`(그 페이지의 origin)가 말한다.

구현 산출물은 이 문서에서 파생된다.

| 산출물 | 역할 |
|---|---|
| `protocol/fixtures/*.json` | 양쪽 구현이 공유하는 스키마 예시. 명령 33개·이벤트 13개, 유형당 한 파일 |
| `protocol/fixtures/variants/*.json` | 같은 유형의 두 번째 예시(선택 필드를 비우거나 채운 모양) |
| `protocol/fixtures/capabilities/capabilities.json` | 기능표. Rust 가 쓰고 TS 가 읽는다 |
| `protocol/check-fixtures.mjs` | fixture 가 이 문서를 벗어나지 않았는지 검사(`yarn check-fixtures`) |
| `protocol/schema-cases.json` | 도구 인자 스키마 부분집합의 공용 사례. `server/base/schema.js`·Rust `toolhost::schema`·`agent-client` 의 `ask/schema.ts` 가 함께 돌린다 |
| `app/spike/crypto/vectors.json` · `vectors-v2.json` | 봉투 바이트 벡터. v1 파일은 그대로 두고 v2 봉투 사례를 옆에 둔다(§7) |
| `app/src-tauri/src/base/runtime/protocol.rs` | serde 구조체 |
| `packages/agent-client/src/relay/protocol.ts` | TS 타입 |

바이트 배치(전사본·AAD·nonce·서명 페이로드)는 §2.1 과 `app/spike/crypto/` 의 벡터가 정본이다. 여기서는 그 배치에
들어가는 필드의 의미·발급자·검증 순서를 정한다.

**v1 에서 바뀐 것.** 명령 60개 → 33개, 이벤트 19개 → 13개. `conversation.start` 는 `kind·orgId·projectId·issueCode`
를 잃고 `context?`·`instructions?` 를 얻었으며 `workspaceId` 가 선택이 되었다. `workspace.register-root` 는
`{ key }` 하나만 받는다. 세션 헤더는 `X-Agent-Session`, 이벤트 소켓(`/v1/ws`)과 서버 중계 경로는 없다. 기록 키·공유·
트리거·빠른대화·템플릿·git·작업(job)·초안 명령은 지웠다 — 돌아오는 모듈은 자기 명령과 기능표 행을 더한다.

**P4 에서 더한 것(버전은 2 그대로, §7).** 선택 필드와 기능표 행만 더했다 — `runners.ask` 의 `runnerId` 가 선택이
되고 응답에 `truncated?`·`usage?`, `conversation.tool-call.source?`, 스냅샷 턴의 `outcome?` 과 그 호출의 `source?`,
`turn.ended.usage` 의 키 목록, 러너 투영의 계정 필드, `runner` 의 `tools?`·`maxOutputTokens?`, `settings.session.roles?`,
기능표의 `tools`·`accounts` 행과 `instructions` 의 `direct`, 거부 코드 11개. 페이지는 기능표 행과 `commands` 목록으로
이전 앱을 알아본다.

---

## 1. 식별자

### 공통 형식

- 앱·페이지가 발급하는 개체 ID 는 **`<prefix>_` + 22자 base64url** 이다. 22자는 128비트 난수를 패딩 없이 인코딩한
  길이다(`base64url(randomBytes(16))`). 예: `cmd_zGXqvyeSkOnjFVYyQRmpxw`. `check-fixtures.mjs` 는 fixture 의 ID 에
  이 발급 규칙을 그대로 요구한다.
- **수신 규칙은 조금 넓다**: 접두사 + `[A-Za-z0-9_-]` 1~64자. 접두사가 다르거나, 비었거나, 65자 이상이거나,
  그 밖의 문자(`/`·`.`·`%`·제어 문자·비 ASCII)가 있으면 **디코드 단계에서 거부**한다. 앱은 ID 를 검증하는 타입으로
  읽으므로 잘못된 ID 는 경로 파서·프레임·안쪽 메시지 어느 곳에서든 저장소에 닿기 전에 떨어진다(§5).
  타입을 문자열로 뭉개면 `conversationId` 자리에 `attachmentId` 가 들어가도 스키마 검사를 통과해 버린다.
- `runnerId`·`turnId` 는 접두사를 요구하지 않는다 — `[A-Za-z0-9_-]` 1~128자. 둘 다 앱이 조회에만 쓰고, 러너
  ID 는 계정 모델(P4)이 자기 접두사를 쓸 수 있어야 한다. 사용자 턴은 그 턴을 만든 명령의 `cmd_` ID 로 불린다.
- `deploymentId` 만 예외로 origin 문자열이고, `generation`·`seq`·`revision`·`keyGeneration`·`expiresAtMs` 는 ID 가
  아니라 정수다.
- **페이지가 고른 ID 는 경로 구성요소가 되지 않는다.** 첨부 파일은 ID 의 다이제스트로, 세션 디렉터리는 앱이 만든
  UUID 로 이름 짓는다.
- JSON 직렬화 규약은 `app/spike/crypto/vectors.json` 과 같다 — 키는 camelCase, `direction` 은 kebab-case 문자열,
  u32·u64 는 JSON number(모두 `Number.MAX_SAFE_INTEGER` 이하로 유지).

### 유일성의 범위 — 전부 origin 아래에서만 유일하다

앱 하나가 여러 화면(앱 자체 화면, 단독버전 창, 나중의 원격 서버)과 동시에 이야기하고, **화면마다 독립적으로 ID 를
발급**한다. 따라서 아래 표의 "유일성" 열이 origin 아래라고 적힌 ID 는 두 origin 에서 같은 값이 나올 수 있다.
저장소 키·중복 제거 키·메모리 맵의 키는 **항상 `(origin, <id>)` 튜플**이다. 단독 문자열을 키로 쓰면 화면 사이에
데이터가 섞인다. 다른 origin 의 ID 는 "없다"와 같은 답을 받는다(구분해 주면 탐색이 된다).

### 표

| 식별자 | 발급자 | 유일성 | 형식 | 수명 |
|---|---|---|---|---|
| `deploymentId` | 앱이 그 창의 페이지 origin 에서 정한다 | 전역. 이 값 자체가 다른 모든 ID 의 네임스페이스다 | 정규 origin(scheme+host+port, 경로·질의·조각 없음) — `http://127.0.0.1:23456`. 앱에 번들된 화면은 예약값 **`app://bundled`** | origin 이 바뀌면 새 네임스페이스. 이전 origin 의 워크스페이스·대화는 보이지 않는다 |
| `conversationId` | 페이지가 `conversation.start` 로 제안하고 **앱이 확정** | origin 아래 | `conv_` + 본문. 대화에 묶이지 않는 제어 봉투는 예약값 `"-"` (§2.3) | 대화 기록이 남아 있는 동안. 실행 세대가 바뀌어도 유지 |
| `commandId` | 페이지 | origin 아래. **중복 제거 키가 `(origin, commandId)`** | `cmd_` + 본문 | 명령 기록 보존 기간. 재전송은 같은 값을 다시 써야 한다 |
| `clientRequestId` | 페이지(탭)가 요청마다 | origin 아래 | `req_` + 본문 | 요청 1건. 재전송해도 **바뀌지 않는다** |
| `permissionId` | **앱 런타임**. CLI 원본 요청 ID 와 무관한 불투명 값 | origin 아래 | `perm_` + 본문 | 권한 요청 만료까지. 첫 응답만 적용 |
| `attachmentId` | 페이지(`attachment.put`) 또는 앱(`attachment.pick`) | origin 아래 | `att_` + 본문 | 소유 대화가 지워질 때까지 |
| `workspaceId` | **앱**이 `workspace.register-root` 에서 | origin 아래 | `wks_` + 본문 | `workspace.remove` 까지 |
| `runnerId` | 앱(러너 등록) | 앱 전체(러너는 이 컴퓨터의 설정) | `[A-Za-z0-9_-]` 1~128자 | 러너가 지워질 때까지 |
| `turnId` | 앱 런타임 | 대화 아래 | `[A-Za-z0-9_-]` 1~128자 | 대화와 같다 |
| `generation` | **앱 런타임**. 대화의 CLI 프로세스를 새로 띄울 때마다 +1 | `(origin, conversationId)` 아래 단조 증가 | u32, 0부터 | 대화 수명 전체 |
| `seq` | 문맥에 따라 둘이다 — §3.1 | 바깥: `(세션 키, direction)` · 안쪽 이벤트: `(origin, conversationId, generation)` | u64, 0부터 | 바깥은 세션마다, 안쪽은 세대마다 0부터 |
| `expectedRevision` | 페이지가 자기가 본 마지막 `revision` 을 싣는다 | 대화의 `revision` 은 `(origin, conversationId)` 아래 단조 증가 | u32 또는 `null` | 명령 1건 |
| `expiresAtMs` | 발신자 | — | u64, Unix epoch 밀리초 | 명령은 짧게(제안 30초), 이벤트는 전달 여유(제안 60초) |
| `keyGeneration` | 페이지가 핸드셰이크에서 제안하고 **앱이 단조성을 강제** | `(origin, senderId)` 아래 단조 증가 | u32, 0부터 | 세션 재협상 때 교체 |

`senderId`·`targetId` 는 각각 페이지 쪽 `brw_…`, 앱 쪽 `dev_…` 이고(방향이 바뀌면 자리를 바꾼다), 핸드셰이크 전사본의
`pairingId` 와 함께 원격 서버 연결(T3)을 위한 이음매로 남겨 둔 모양이다. 셋 다 인증 수단이 아니다 — 명령의 신원은
서명과 세션 키다.

---

## 2. 봉투

### 2.1. 바깥 JSON

```jsonc
{
  "protocolVersion": 2,
  "deploymentId": "http://127.0.0.1:23456",
  "keyGeneration": 0,
  "senderId": "brw_19CAqY3_VUp3r-nz-R9mxA",
  "targetId": "dev_5BsJZSPshSbKBs11uZRzuQ",
  "conversationId": "conv_eBDSuDrJ2V6vMAmsykyHJg",
  "seq": 1,
  "expiresAtMs": 1789000030000,
  "direction": "browser-to-device",
  "ciphertext": "j5_3EIpE…",      // base64url, AES-256-GCM 의 ct‖16B tag
  "signature": "1xFehXpK…"        // base64url, 86자. 명령에만 있고 이벤트에는 없다
}
```

- **`deploymentId` 는 페이지의 origin 이다.** 앱에 번들된 화면은 `app://bundled`. 필드 이름은 v1 그대로다 — 벡터의
  헤더가 이 이름을 쓰고, 값의 뜻만 "배포 서버"에서 "화면의 origin"으로 바뀌었다.
- 앞의 **9개 필드가 곧 AAD 필드**다.
  `AAD = "SITKRELAY-AAD-v1" ‖ u8(protocolVersion) ‖ lp(deploymentId) ‖ u32(keyGeneration) ‖ lp(senderId) ‖
  lp(targetId) ‖ lp(conversationId) ‖ u64(seq) ‖ u64(expiresAtMs) ‖ u32(direction)` — `lp` 는 u16 빅엔디언 길이 +
  UTF-8 바이트, 정수는 모두 빅엔디언. JSON 의 키 순서는 의미가 없다 — AAD 는 JSON 이 아니라 이 바이트 배치에서
  다시 만든다.
- `nonce = u32(direction) ‖ u64(seq)`. `direction` 은 `"device-to-browser"`(1) · `"browser-to-device"`(2).
- 라벨 `SITKRELAY-*` 는 바꾸지 않는다. v2 가 바꾸는 바이트는 `u8(protocolVersion)` 하나다.
- `ciphertext` 와 `signature` 는 AAD 에 들어가지 않는다. `ciphertext` 는 AEAD 자체가 보호하고, `signature` 는
  `SHA-256(ciphertext)` 을 덮는다.
- 바깥 필드는 아무도 바꿀 수 없다. 9개 전부가 AAD 이므로 한 글자라도 고치면 AEAD 가 열리지 않는다.
- 안쪽 평문은 JSON "inner message" 이고 UTF-8 로 직렬화한 뒤 그대로 AEAD 에 넣는다. 키는 핸드셰이크가 유도한
  방향별 세션 키다.

### 2.2. 명령 프레임 — 서명 바인딩은 봉투 밖에 있다

명령 서명은 복호화 **전에** 검증해야 하므로(§5), 서명이 덮는 값 중 봉투에 없는 것들은 전송 프레임에 함께 실린다.

```jsonc
// POST /v1/conversations/:conversationId/commands
{
  "binding": {
    "commandId": "cmd_zGXqvyeSkOnjFVYyQRmpxw",
    "clientRequestId": "req_8Tdjvus_SJ8G80rLWleiEA",
    "targetDeviceId": "dev_5BsJZSPshSbKBs11uZRzuQ",
    "generation": 1
  },
  "envelope": { /* §2.1 */ }
}
```

- 서명 페이로드의 나머지 필드(`deploymentId`·`conversationId`·`seq`·`expiresAtMs`)는 **봉투에서 읽는다**.
  `CommandBinding` = 프레임의 4개 + 봉투의 4개.
- 프레임의 4개 값은 **안쪽 평문에도 똑같이 들어 있다**. 복호화 후 대조해서 다르면 거부한다.
- `binding.commandId`·`binding.clientRequestId`·`envelope.conversationId` 는 중복 제거가 안쪽 메시지를 열기 **전에**
  저장소 키로 쓰므로(§5 5단계), 앱은 프레임 본문을 파싱할 때 §1 의 수신 규칙으로 이미 거른다.
- fixture 는 프레임을 생략하고 `{ outer, inner }` 만 담는다.
- 이벤트에는 프레임도 서명도 없다. 이벤트의 발신자 인증은 방향별 세션 키가 한다.

### 2.3. 대화에 묶이지 않는 봉투

`conversationId` 는 AAD 필드라 생략할 수 없다. 기능·러너·설정·워크스페이스·첨부 목록처럼 대화 밖의 명령은 예약값
**`"-"`** 를 쓴다. 접두사 규칙의 유일한 예외이며, 길이 접두 문자열로 AAD 에 그대로 결합되므로 제어 봉투와 대화
봉투는 서로 섞이지 않는다.

---

## 3. 안쪽 명령 메시지

### 3.0. 공통 필드

모든 명령의 `inner` 는 아래를 반드시 갖는다.

| 필드 | 의미 |
|---|---|
| `type` | §3.2 목록의 문자열 |
| `commandId` | `(origin, commandId)` 중복 제거 키 |
| `clientRequestId` | 요청 상관 키. 재전송해도 유지 |
| `conversationId` | 바깥 값과 같아야 한다 |
| `generation` | 대상 실행 세대. 제어 명령은 `0` |
| `issuedAtMs` | 발신 시각 |
| `expectedRevision` | u32 또는 `null` (§3.3) |

### 3.1. `seq` 두 개를 섞지 말 것

같은 이름이지만 다른 카운터다. 하나로 합치면 **nonce 재사용**이 난다.

| | 바깥 `outer.seq` | 안쪽 이벤트 `inner.seq` |
|---|---|---|
| 범위 | `(세션 키, direction)` | `(origin, conversationId, generation)` |
| 역할 | AEAD nonce 의 뒤 8바이트 + 재전송 방지 순번 | 런타임 이벤트 순서·커서 |
| 공백 | 허용(전송 단위) | **불허**. 공백은 유실이므로 스냅샷을 다시 읽는다 |
| 초기화 | `keyGeneration` 이 바뀔 때 0 | `generation` 이 바뀔 때 0 |
| 명령에도 있나 | 있다 | 없다 |

대화가 여럿이어도 한 세션의 바깥 `seq` 는 **하나의 카운터**를 공유한다.

### 3.2. 명령 목록 (33)

`확인` 열 — `직접`: 전송 계층이 그대로 제공 · `실행 중 네이티브`: 명령은 직접 오지만 앱이 이 컴퓨터의 확인 창이나
선택 창을 거쳐야 실행한다(§3.4). 창을 띄울 수 없거나 취소되면 `command.rejected { code: "native_confirm_required" }`,
사용자가 거절하면 `native_denied`.

| `type` | 필드(공통 필드 밖) | `expectedRevision` | 확인 |
|---|---|---|---|
| `conversation.start` | `runnerId`, `model`, `mode` · 선택 `workspaceId`·`title`·`context`·`instructions` | `null` 고정 | 직접 |
| `conversation.prompt` | `text` · 선택 `attachmentIds[]` | 필수 | 직접 |
| `conversation.interrupt` | `turnId`, `reason` | 필수 | 직접 |
| `conversation.stop` | `reason` | 필수 | 직접 |
| `conversation.resume` | `runnerId`, `resumeFromEventSeq` | 필수 | 직접 |
| `conversation.set-model` | `model` | 필수 | 직접 |
| `conversation.set-mode` | `mode` | 필수 | 직접(권한을 넓히는 모드는 실행 중 네이티브) |
| `conversation.set-effort` | `effort`(빈 문자열 = 러너 기본값) | 필수 | 직접 |
| `conversation.remove` | 없음 — 봉투의 `conversationId` 가 대상 | `null` | 직접 |
| `permission.respond` | `permissionId`, `turnId`, `requestHash`, `decision`(`allow`\|`deny`), `optionId` · 선택 `answers` | `null` 고정(§3.3) | 직접(쓰기·실행 승인은 실행 중 네이티브) |
| `workspace.list` | 없음 | `null` (읽기) | 직접 |
| `workspace.set-defaults` | `workspaceId` · 선택 `defaultRunnerId`·`defaultModel`·`extraPrompt`·`defaultEffort` | `null` | 직접 |
| `workspace.register-root` | `key` | `null` | 실행 중 네이티브(폴더 선택 창) |
| `workspace.remove` | `workspaceId` | `null` | 직접 |
| `workspace.cli-sessions` | `workspaceId` · 선택 `limit` | `null` (읽기) | 직접 |
| `attachment.put` | `attachmentId`, `filename`, `mimeType`, `byteLength`, `sha256`, `chunkIndex`, `chunkCount`, `data` | `null` | 직접 |
| `attachment.list` | 없음 | `null` (읽기) | 직접 |
| `attachment.preview` | `attachmentId` · 선택 `maxBytes` | `null` (읽기) | 직접 |
| `attachment.remove` | `attachmentId` | `null` | 직접 |
| `attachment.pick` | 없음 | `null` | 실행 중 네이티브(파일 선택 창) |
| `capabilities.get` | 없음 — 응답은 `GET /v1/capabilities` 의 본문에서 `deploymentId`·`deviceId` 를 빼고 `commands`(이 표의 33개 이름)를 더한 것 | `null` (읽기) | 직접 |
| `metrics.get` | 없음 | `null` (읽기) | 직접 |
| `runners.list` | 선택 `includeUnavailable` | `null` (읽기) | 직접 |
| `runners.probe` | 없음 | `null` (읽기) | 직접 |
| `runners.add` | `runner` | `null` | 프리셋 밖이면 실행 중 네이티브 |
| `runners.update` | `runnerId`, `runner` | `null` | 프리셋 밖이면 실행 중 네이티브 |
| `runners.remove` | `runnerId` | `null` | 직접 |
| `runners.test` | `runnerId` | `null` (읽기) | 직접 |
| `runners.models` | `runnerId` | `null` (읽기) | 직접 |
| `runners.ask` | `prompt` · 선택 `runnerId`·`model`·`attachmentIds[]`·`effort` | `null` | 직접 |
| `settings.get` | 없음 | `null` (읽기) | 직접 |
| `settings.put` | `session` | `null` | 직접 |
| `settings.pick-default-cwd` | 선택 `clear` | `null` | 실행 중 네이티브(폴더 선택 창) |

목록에 없는 `type` 은 안쪽 메시지 디코드에서 거부된다. v1 에서 지운 27개 명령(`conversation.share`, `job.*`,
`workspace.git-*`, `workspace.run-task`·`create-branch`·`propose-file-change`·`pick-folder`, `attachment.put-remote`,
`trigger.*`, `templates.*`, `draft.take`, `quick.*`, `browser.register-agreement`)도 같다.

#### `conversation.start`

```jsonc
{ "type": "conversation.start", …§3.0…,
  "runnerId": "rnr_8_YKxGubwT9Py97i4qTakQ", "model": "claude-opus-5", "mode": "plan",
  "workspaceId": "wks_Dv9-WBNZPiULBKiZyhDXkQ",           // 선택
  "title": "로그인 만료 처리",                            // 선택
  "context": { "kind": "issue", "id": "DEV-1284",          // 선택
               "title": "로그인 만료 처리", "meta": { "priority": "high" } },
  "instructions": "답은 한국어로 한다."                    // 선택
}
```

수신자는 아래를 **디코드 단계에서** 검사하고, 어긋나면 아무것도 저장하지 않고 거부한다.

- `workspaceId?` — 없으면 앱의 기본 작업 폴더다. 기본 폴더는 앱 자체 화면(`app://bundled`)과 단독버전 origin 만
  쓸 수 있고, 그 밖의 origin 은 등록한 워크스페이스를 지목해야 한다. **빈 문자열은 받지 않는다.** 모르는 ID·다른
  origin 의 ID 는 `workspace_not_found`, 루트가 아직 등록되지 않은 워크스페이스는 `native_confirm_required` 로
  거부하고 **기본 폴더로 조용히 내려가지 않는다**.
- `context?` — `{ kind, id, title?, meta? }`, 다른 키는 없다. `kind` 는 `[A-Za-z0-9_.:-]` 1~64자, `id` 는 1~256자,
  `title` 은 512자 이하, `id`·`title` 에는 제어 문자가 없다. `meta` 는 직렬화해서 8 KiB 이하인 JSON 객체다.
  앱은 이 객체를 **해석하지 않는다** — 봉인해 저장하고 스냅샷과 목록에 그대로 돌려줄 뿐, 경로·저장소 키·로그 줄·
  실행 인자 어디에도 넣지 않는다. 앱 위의 제품(포크)이 "이 대화가 무엇에 관한 것인가"를 적는 자리다(예: 이슈).
- `instructions?` — 32 KiB 이하의 문자열. 그 대화에만 붙는 역할 지침이다. 앱은 봉인해 저장하고 러너마다 정해진
  방법으로 적용한다(시스템 문장·파일·첫 프롬프트 앞의 고정 틀). 실행 인자로만 넘길 수 있는 러너에는 적용하지 않고
  `instructions_unsupported` 로 거부한다 — 지침 없이 조용히 시작하지 않는다. 기능표의 `instructions` 행은 `direct`
  이고, P3 앱은 `unsupported` 로 답한다.
- `title?` — 목록과 스냅샷의 제목. 없으면 `context.title` 을 쓴다. `context.title` 과 같이 512자(코드 포인트) 이하,
  제어 문자 없음. 이 컴퓨터의 확인 창에 옮길 때는 보이지 않는 서식 문자(양방향 제어·폭 없는 문자 등)도 지운다.
- `runnerId` 가 상주 세션 프로토콜(`stream-json`·`acp`·`app-server`)을 말하는 러너면 상주 세션으로, 아니면 프롬프트마다
  모델을 한 번 부르는 단발 경로로 돈다. 앱이 `conversation.start` 때 러너로 한 번 정한다 — 페이지가 고르지 않는다.

#### `workspace.*` — 작업 폴더는 `(origin, key)` 로 등록한다

- `workspace.register-root { key }` 가 작업 폴더를 허락하는 **유일한 길**이다. 경로 인자는 없다. 이 컴퓨터의 폴더
  선택 창이 유일한 입력이고, 창의 제목은 **앱이 정한다** — `"<origin 이름> — 작업 폴더 선택 (<key>)"`. origin 이름은
  앱이 그 창을 열 때 붙인 것이고 페이지가 정할 수 없다. 폴더·파일 선택 창은 한 번에 하나만 열리며, 이미 열려 있으면
  `native_confirm_required` 다.
- `key` 는 `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$` 이고 바이트 단위로 비교한다. 저장소 키이고 창 제목에 보일 뿐
  경로 구성요소가 되지 않는다. 포크는 자기 식별자를 넣는다(예: `<조직>/<프로젝트>`). 같은 origin 의 같은 `key` 는
  같은 워크스페이스다 — 다시 부르면 창을 거친 뒤 그 워크스페이스의 루트를 바꾸고, 새 `key` 는 새 행을 만든다. 응답은
  `workspace.list` 의 항목 하나다.
- 고를 수 없는 폴더가 있다: 홈 디렉터리와 그 조상(다른 철자의 같은 디렉터리 포함 — 파일 신원으로 비교한다), 홈의
  표준 사용자 폴더, 볼륨 루트, 홈 바로 아래의 점 디렉터리(`.ssh`·`.aws`·`.config` 등)와 그 아래, `~/Library`, 앱의 데이터
  디렉터리, 시스템 디렉터리. 고르면 `command.rejected { code: "runtime_error" }` 와 앱이 쓴 이유 문장이고 아무것도 저장하지 않는다.
- **워크스페이스는 등록한 origin 의 것이다.** 다른 origin 은 `workspace.list` 에서 그것을 보지 못하고, 그 ID 를
  대면 `workspace_not_found` 다. 같은 폴더를 다른 origin 에서 쓰려면 그 origin 에서 다시 골라야 한다.
- 실행 디렉터리는 **실행할 때마다** 다시 정한다. 앱은 대화를 띄우거나 이어 띄울 때마다 그 origin 의 워크스페이스
  루트를 정규화하고 그 origin 의 허용 루트 안인지 확인한 뒤 그 경로를 넘긴다. 등록 뒤 루트가 심볼릭 링크로 바뀌어
  허용 밖을 가리키면 실행하지 않는다.
- `workspace.list` 응답은 `{ workspaces: [ { workspaceId, key, defaultRunnerId, defaultModel, defaultEffort, hasRoot,
  registeredAt } ] }` 이다(§8). 이 컴퓨터의 화면에는 고른 폴더 `root` 를 더한다 — 그 폴더를 고른 사용자에게 보여
  주는 것은 유출이 아니다. 저장된 `extraPrompt` 도 이 컴퓨터의 화면에만 더한다(설정 창이 보이고 지울 수 있게).
  중계된 응답과 `GET /v1/workspaces` 에는 둘 다 없다.
- `workspace.cli-sessions` 는 CLI 가 디스크에 이미 가진 대화를 **워크스페이스 단위로** 답한다 —
  `{ sessions: [ { sessionId, title, modifiedAt } ] }`. 디렉터리는 위의 실행 디렉터리 규칙으로 정하고, 경로는 요청에도
  응답에도 없다. `limit` 은 앱이 100건에서 자른다.

#### 대화 삭제

`conversation.remove` 는 **필드가 없다.** 지울 대화는 봉투의 `conversationId` 이므로 다른 `conversation.*` 명령과
똑같은 소유권 검사를 지난다. 응답은 `{ removed: true }` 이고, 앱은 대화 레코드(행·이벤트·대기 중 권한)·세션(자식
프로세스·대화기록 디렉터리)·그 대화의 첨부 파일을 함께 지운다. 없는 대화는 `command.rejected { code:
"no_conversation" }`. 그 대화의 끝난 명령 기록(§3.5)도 함께 지우지만, `conversation.remove` 자신의 중복 제거
레코드는 **남긴다** — 재전송이 기록된 성공으로 답해야 한다.

#### 러너

**모든 `runners.*` 응답은 같은 마스킹 투영을 지난다** — `{ runnerId, kind, type, name, models, protocol, hasApiKey,
envCount, env?, billing, managed, tools, ask, prices, defaultEffort?, defaultMode?, defaultModel?, signedIn?, limited?,
quota?, oneshot?, promptInArgv? }`. 실행 파일 경로·인자·base URL 은 어느
응답에도 없다. `apiKey` 는 들어오기만 하고 나가지 않는다 — OS 자격 증명 저장소로 가고 응답은 `hasApiKey: bool`
뿐이다. CLI 러너의 환경변수(`env`)는 이름이 돌아오고, **자격 증명 모양인 키의 값은 빈 문자열**이다(빈 값은 `update`
에서 "저장된 값 유지"다).

- 계정 필드(러너 하나가 계정 하나다). `billing` 은 `subscription`·`metered`·`local` 중 하나로 **앱이 도출**한다 —
  키 없는 HTTP 러너는 주소가 루프백이든 아니든 `local`, 키가 있는 HTTP 러너나 자격 증명 모양의 환경변수를 가진 CLI 러너는 `metered`,
  그 밖의 CLI 러너는 `subscription`(CLI 자신의 로그인). `managed` 는 앱이 만든 설정 폴더를 쓰는 계정인지,
  `signedIn?` 은 그 로그인이 확인됐는지, `limited?` 는 CLI 가 한도에 닿았다고 알린 뒤 아직 성공한 턴이 없는지다.
  `tools` 는 이 러너의 대화가 앱의 도구를 쓰는지 — `always`·`per-model`(모델마다 앱이 확인)·`opt-in`(계정의
  `tools: "on"` 일 때만)·`none`. `oneshot?` 은 상주 세션이 없는 CLI 러너가 도는 형태로, `restricted` 는 쓰기·실행
  도구가 없는 고정 인자, `unrestricted` 는 묻지 않고 실행하는 형태라 대화마다 이 컴퓨터의 확인 창을 거친다.
  `promptInArgv?` 는 그 CLI 가 질문을 실행 인자로만 받는지다(S-36) — 그렇다면 `true` 이고, 이 컴퓨터의 다른 사용자가
  `ps` 로 질문을 읽을 수 있다. 그런 러너는 `instructions` 를 받지 않는다(`instructions_unsupported`). 아니면 빠진다.
  `ask` 는 `runners.ask` 에 쓸 수 있는 러너인지다. `prices` 는 사용자가 넣은 모델별 가격
  `{ [model]: { inPerMTok, outPerMTok } }`(백만 토큰당 USD)이고 **늘 있다** — 없으면 `{}`. 가격을 저장하는 명령은
  맵 전체를 바꾸므로 화면은 이것을 보고 맵 전체를 보낸다. 비밀이 아니다.

- 기본값 필드. `defaultEffort`(기본 사고모드)는 CLI 러너에만 있고, `defaultMode`(기본 권한 모드)는 모든 러너에 있다 —
  둘 다 정하지 않았으면 `null`. `defaultModel?` 은 계정에 기본 모델을 정했을 때만 있다. `conversation.start` 가
  `model`·`mode` 를 비워 보내면 앱이 이 값으로 시작한다(`defaultModel` 이 없는 HTTP 러너는 `models` 의 첫 모델로, `sessions::initial_model`) — 기본 모드는 `stream-json`·`app-server` CLI 러너와 HTTP
  러너에서만 쓰이고(그 밖의 CLI 는 빈 모드로 시작한다), 화면이 댄 모드와 같은 확인을 지난다. 사고모드는
  `conversation.start` 에 없다 — 워크스페이스의 `defaultEffort` 가 먼저이고 없으면 러너의 것이며, 그 러너의
  프로토콜이 받지 않는 값은 버린다.
- `quota?` 는 구독으로 도는 CLI 러너가 알려 준 남은 한도 — `{ windows: [{ label, usedPercent?, remainingPercent?,
  resetsAt? }], updatedAt }`(두 시각은 epoch 밀리초). 아는 것이 없으면 빠진다.
- `protocol` 은 그 러너가 상주 세션에서 말하는 프로토콜(`stream-json`·`acp`·`app-server`)이고, 단발 실행만 되는
  러너는 `null` 이다. `runners.list` 는 그 부분집합을 `sessionRunners: [{ runnerId, protocol }]` 로도 답한다. 값은
  앱이 러너 종류에서 도출하므로 실제로 열릴 세션과 어긋날 수 없다.
- `runners.probe` 는 이 컴퓨터에 설치된 에이전트 CLI·로컬 모델 서버를 찾는다. 응답은 `{ candidates: [{ kind, type,
  name, available, version?, baseUrl?, models?, needsKey? }] }` 로 실행 파일 경로가 없다. `version` 이 경로처럼 보이면 버린다.
  HTTP 후보는 루프백 주소만 자격 증명 없이 묻고, 401·403 으로 답한 서버는 `needsKey: true`(모델 없음)로 알린다.
- `runners.add`·`runners.update` 의 `runner` 는 **페이지가 말할 수 있는 것**이다 — `{ type, name, model?, baseUrl?,
  binary?, execCommand?, env?, apiKey?, defaultEffort?, defaultMode?, tools?, maxOutputTokens? }`. `tools` 는 `on`·`off`
  (생략은 유지), `maxOutputTokens` 는 모델 요청 하나의 출력 상한(앱 기본 8192)이다. `managed`·가격은 페이지가 정하지
  않는다 — 설정 창(이 컴퓨터)만 쓴다. `managed` 계정의 `runners.update`·`runners.remove` 는 `account_native_only`. 프리셋 밖(`execCommand`·낯선 `baseUrl`)이면
  **이 컴퓨터의 확인 창**을 지나야 저장된다 — 그 창은 환경변수의 이름도 보여 준다. 환경변수 이름은 사용자의
  선택이라 이름만으로는 묻지도 거절하지도 않는다(비었거나 `=`·NUL 을 가진 이름, NUL 을 가진 값만 `runtime_error`). 창을 띄울 수 없으면
  `native_confirm_required`, 거부하면 `native_denied`, 자격 증명 저장소가 비밀 값을 받지 않으면
  `secret_store_unavailable` 이고 **셋 다 아무것도 쓰지 않는다**. `update` 에서 `apiKey` 를 생략하거나 `env` 값을
  빈 문자열로 보내면 저장된 값을 유지한다. 없는 `runnerId` 는 `runner_not_found`.
- `runners.test` 의 응답은 `{ ok, message }` 이고 `message` 는 **앱이 쓴 문장**이다.
- `runners.models` 의 응답은 `{ models }`.
- `runners.ask` 는 대화 없이 한 번 묻고 답을 받는다 — 도구 없이, 전용 임시 폴더에서 한 번 실행하고, 240초 제한,
  끝나면 폴더를 지운다. 응답은 `{ text, truncated?, usage? }` — 답은 1 MiB 에서 자르고 `truncated: true` 를 단다.
  `runnerId` 를 생략하면 역할 기본값(`roles.work`, 없으면 `roles.chat`, 없으면 `defaultRunnerId`)을 쓰고, 셋 다
  없으면 `runner_required`. "도구 없음"을 보장할 수 없는 러너는 `ask_runner_unsupported`, 러너가 나열하지 않은
  모델이나 모델 이름이 아닌 값은 `model_not_allowed`, 48 KiB 를 넘는 `prompt` 는 `ask_too_large`, origin 마다 동시
  2개·분당 30개를 넘으면 `ask_busy`(재시도 가능). `attachmentIds[]` 는 그 origin 의 첨부여야 한다.

#### 설정

`settings.get`·`settings.put` 은 **앱 공용**이다 — 이 설정은 화면이 아니라 이 컴퓨터의 에이전트에 대한 것이다.
모양은 `{ session: { idleTimeoutMin, connectMcp, defaultRunnerId?, roles? }, hasDefaultCwd, mcp: { configured } }` 이고
`put` 은 읽고-고치고-쓰면서 모르는 값을 보존한다. `roles` 는 `{ chat?, work?, screen? }` 이고 각 값은 `{ runnerId,
model? }` 이다 — `chat` 은 대화 선택기가 먼저 고르는 러너, `work` 는 러너를 지목하지 않은 `runners.ask` 의 러너,
`screen` 은 포크의 화면이 쓰는 러너다. `put` 에서 `roles` 를 생략하면 저장된 값을 유지한다. `get` 의 응답은 `session.roles` 를
정해졌을 때만 싣는다 — 고른 역할이 없으면 키가 없다. `mcp.configured` 는
"지금 이 origin 에 도구 호스트가 있다"이다(`connectMcp` 는 사용자의 선택이고, 이것은 앱이 실제로 줄 수 있는지다). `settings.pick-default-cwd` 가 기본 작업 폴더를 정하는 창이다. 인자는 `clear?` 하나뿐이고,
`clear: true` 는 창 없이 앱의 기본 폴더로 되돌린다. 응답은 `settings.get` 과 같은 모양이고, 이 컴퓨터의 화면에는
`defaultCwd` 경로를 함께 준다.

#### 첨부

`attachment.*` 는 **첨부 ID 로만** 말한다 — 요청에도 응답에도 절대 경로가 없다. 소유 대화는 봉투의
`conversationId` 이며, 대화가 아직 없는 작성창의 첨부는 제어 대화(`-`)가 그 자리를 맡는다. 첨부 명령은 턴이 아니므로
대화 레인에 줄 서지 않는다.

- `attachment.put` 은 청크 업로드다. `data` 는 그 청크의 바이트(base64url), `sha256` 은 **파일 전체**의 것이라 매
  청크에 같은 값이 실린다 — 32바이트 SHA-256 의 패딩 없는 base64url, 정확히 43자(`^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$`)이고
  디코드에서 검사한다. 청크는 순서대로 와야 하며(`chunkIndex` = 지금까지 받은 개수), 마지막 청크에서 해시가 맞으면
  `{ attachmentId, complete: true }`, 아니면 `command.rejected { code: "attachment_checksum_mismatch" }` 와 함께
  부분 파일을 지운다. 중간 청크의 응답은 `{ attachmentId, complete: false, receivedChunks }` 다.
- 한도는 대화당 **파일 10개 · 파일당 25 MiB · 합계 100 MiB**, origin 당 **파일 200개 · 합계 500 MiB**, 청크당
  256 KiB 다. 넘으면 `command.rejected { code: "attachment_limit" }` 이고 **한 바이트도 쓰지 않는다**. 청크 크기는
  복호 **후에** 검사한다.
- `attachment.list` 응답은 `{ attachments: [ { attachmentId, name, mime, size, complete } ] }` — 경로도 해시도 없다.
- `attachment.preview` 응답은 텍스트면 `{ mime, text, truncated }`, 인라인 가능한 이미지면 `{ mime, thumbnailPng,
  truncated }`, 그 밖에는 `{ mime, previewable: false, truncated }` 다. 최대 64 KiB.
- `attachment.pick` 은 이 컴퓨터에 이미 있는 파일을 고른다. 입력은 파일 선택 창뿐이고, 고른 파일은 **그 origin 의**
  허용 루트 안에 있을 때만 복사된다. 응답은 `attachment.list` 와 같은 모양이다.
- 없는 ID·다른 origin 의 ID·다른 대화의 ID·업로드가 끝나지 않은 ID 는 모두 `attachment_not_found` 다.
- `conversation.prompt` 의 `attachmentIds[]` 는 이 ID 들이다. 앱이 ID 를 자기 저장소의 경로로 바꿔 러너에게 넘기며,
  그 경로는 이 컴퓨터를 벗어나지 않는다.

#### `metrics.get`

응답은 **정수 필드만** 있다. 대화·명령·화면 식별자는 하나도 들어가지 않으며, 명령을 보낸 그 origin 의 수치만
돌려준다. 필드 목록은 `app/src-tauri/src/base/metrics.rs` 가 정본이고 fixture 로 고정하지 않는다 — 수신자는 모든 필드를
선택으로 읽는다.

### 3.3. `expectedRevision` 의 의미

대화는 `revision` 을 갖는다. 상태를 바꾸는 명령이 **수락될 때마다** +1 하고 `command.accepted` · `turn.*` 이벤트가
새 값을 알린다.

- 페이지는 자기가 마지막으로 본 `revision` 을 `expectedRevision` 에 싣는다.
- 앱은 수락 직전에 현재 `revision` 과 비교한다. 다르면 **실행하지 않고** `command.rejected { code:
  "revision_conflict", currentRevision }` 을 보낸다. 페이지는 스냅샷을 다시 읽고 **새 `commandId`** 로 보낸다.
- `null` 은 무조건 실행이다. 상태를 바꾸는 대화 명령에서 `null` 을 쓰지 않는다.
- `permission.respond` 만 예외로 `null` 이다. 권한 응답은 **첫 응답만 적용** 규칙으로 경쟁을 해소한다. 두 번째 응답은
  `permission_already_decided` 이고, 결정 상태는 `permission.decided` 로 모든 탭에 전달된다.

### 3.4. 실행 중 네이티브 확인

명령 자체는 직접 오지만 실행하려면 이 컴퓨터의 사용자가 답해야 하는 것들이 있다 — 폴더·파일 선택 창, 프리셋 밖 러너
저장, 쓰기·실행 도구의 승인, 권한을 넓히는 모드. 앱은 창을 띄워 묻고, 띄울 수 없으면 `native_confirm_required`,
거절되면 `native_denied` 로 답한다. 명령에 귀속되므로 `command.rejected` 로 나가고 중복 제거·재전송 규칙이 그대로
적용된다. 실행 도중(예: 대화가 고른 러너가 로그인되어 있지 않다)이면 `runtime.error { code:
"native_confirm_required" }` 다. 페이지는 "이 컴퓨터의 앱에서 확인이 필요합니다"만 표시하고 우회 경로를 제공하지
않는다. `native_confirm_required` 는 **물어볼 사람이 없었다**, `native_denied` 는 **물었고 거절당했다**는 서로 다른
사실이다.

### 3.5. 멱등성 — `(origin, commandId)`

- 앱은 명령을 **영속 저장한 뒤 수락**하고, 그 다음에 실행한다. 중복 제거 저장소는 재시작 후에도 남는다.
- 같은 `(origin, commandId)` 가 다시 오면 **다시 실행하지 않고 기록된 결과를 반환**한다 — `command.accepted
  { duplicate: true }` 또는 이미 끝났다면 기록된 `command.completed` / `command.rejected`.
- 재전송은 **반드시 같은 `commandId`** 를 쓴다. 세션이 재협상돼 `keyGeneration`·`outer.seq` 가 달라져도 `commandId`
  가 같으면 한 번만 실행된다.
- 탭 구분은 `clientRequestId` 가 한다 — 결과를 요청한 탭으로 되돌리는 용도이고, **중복 제거에 쓰지 않는다.**
- 명령 기록 보존 기간: 대화의 명령 기록은 그 대화가 있는 동안, 제어 봉투(`"-"`)의 명령 기록과 이벤트, 지워진
  대화에 남은 기록은 **24시간**이다(앱이 시작할 때 지운다). 그 뒤 같은 `commandId` 는 새 명령으로 받는다.

---

## 4. 안쪽 이벤트 메시지

### 4.1. 공통 필드

`type` · `conversationId`(바깥과 동일) · `generation` · `seq` · `emittedAtMs`.

### 4.2. 목록 (13)

| `type` | 주요 필드 | 비고 |
|---|---|---|
| `conversation.snapshot` | `revision`, `state`, `runnerId`, `model`, `mode`, `title`, `turns[]`, `pendingPermissionIds[]`, `pendingPermissions[]`, `truncatedBeforeSeq` · 선택 `workspaceId`·`context`·`historyBefore`·`effort` | 커서 시작점. `seq` 는 이 스냅샷이 반영한 마지막 이벤트 번호. `workspaceId` 는 시작할 때 고른 것(없으면 기본 폴더), `context` 는 `conversation.start` 에 실려 온 객체 그대로다. `title` 은 `start.title`, 없으면 `context.title`. `turns[]` 는 `turnId`, `role`, `startedAtMs`, `endedAtMs`, `text` · 선택 `parts[]`·`outcome` — `parts[]` 는 턴을 만들어진 순서대로 `{ kind: "text", text }` 와 `{ kind: "toolCall", toolUseId, name, input, inputTruncated?, ok?, source? }` 로 나눈 것. `ok` 는 결과가 기록된 호출에만 있고 결과 본문은 싣지 않는다. `source` 는 기록된 `conversation.tool-call.source` 그대로다(앱의 도구 호스트가 답한 호출만 `host`). `outcome` 은 그 턴의 `turn.ended.outcome` 이고 턴이 도는 동안에는 없다 |
| `conversation.delta` | `turnId`, `channel`, `textDelta` | 출력 증분. 묶어서 보낼 수 있다 |
| `conversation.tool-call` | `turnId`, `toolUseId`, `name`, `input` · 선택 `inputTruncated`·`source` | 도구 호출과 그 인자. `source: "host"` 는 앱의 도구 호스트가 답한 호출이고 `name` 은 어느 러너에서나 호스트의 도구 이름이다. 러너 자신의 도구에는 `source` 가 없다 |
| `conversation.tool-result` | `turnId`, `toolUseId`, `ok`, `text` · 선택 `truncated` | 그 호출의 결과. `toolUseId` 로 짝을 짓는다 |
| `turn.started` | `turnId`, `commandId`, `role`, `revision` | 어느 명령이 이 턴을 만들었는지 |
| `turn.ended` | `turnId`, `commandId`, `outcome`, `revision` · 선택 `usage` | `outcome`: `completed`\|`interrupted`\|`failed`\|`unknown`. `usage` 의 키는 모두 선택이다 — `contextTokens`·`contextWindow`(상주 세션의 맥락 크기), `inputTokens`·`outputTokens`·`cacheReadTokens`·`cacheWriteTokens`(이 턴의 토큰, 도구 루프는 단계의 합), `costUsd`(러너가 알려 준 비용). 다른 키는 없다 |
| `turn.unverified` | `turnId`, `reason` · 선택 `nativeSessionFound` | 앱이 CLI 시작과 완료 기록 사이에 죽어 **중단·확인 불가**인 턴. `reason` 은 현재 `app_restart` 뿐. 프롬프트 자동 재실행은 하지 않는다. `nativeSessionFound: true` 면 페이지는 **수동** 이어하기를 제안할 수 있다 |
| `permission.requested` | `permissionId`, `turnId`, `requestHash`, `toolName`, `summary`, `options[]`, `expiresAtMs` · 선택 `native`, `questions`, `change` | CLI 원본 요청 ID 는 앱 내부에만 둔다. `change` 는 쓰기·편집 도구가 바꿀 내용이다(아래). `questions` 는 질문·보기 배열이고 페이지는 `permission.respond.answers`(질문 → 고른 보기)로 답한다. `native: true` 는 **이 컴퓨터에서만 답할 수 있는 요청**이다 — 페이지는 승인 버튼을 그리지 않고, 앱은 `permission.respond` 를 `native_confirm_required` 로 거부한다. 거짓일 때는 필드를 싣지 않는다 |
| `permission.decided` | `permissionId`, `turnId`, `decision`, `optionId`, `decidedBy`, `commandId` | 다른 탭에 결정 상태 전파 |
| `command.accepted` | `commandId`, `clientRequestId`, `revision`, `duplicate` | **수락이지 실행 완료가 아니다** |
| `command.rejected` | `commandId`, `clientRequestId`, `code`, `message`, `currentRevision`, `retryable` | |
| `command.completed` | `commandId`, `clientRequestId`, `outcome`, `revision`, `result` | 읽기 명령의 응답 본문도 여기 실린다 |
| `runtime.error` | `code`, `message`, `fatal` · 선택 `commandId` | 특정 명령에 귀속되지 않는 실패 포함 |

v1 에서 지운 이벤트(`job.progress`, `attachment.shared`, `quick.proposal`, `quick.navigate`, `quick.tool-result`,
`quick.decided`)는 더 이상 나오지 않는다.

페이지의 "전달됨" 표시는 `command.accepted` 가 아니라 HTTP 200 이고, `command.accepted` 는 "앱이 받아서 저장했다",
`command.completed` 는 "실행이 끝났다"이다. 셋을 같은 UI 상태로 합치지 않는다.

### 4.3. 순번과 스냅샷·커서

- 이벤트 `seq` 는 `(origin, conversationId, generation)` 마다 **공백 없이** 증가한다. 런타임이 발급하고 저장한 뒤
  전송한다.
- `permission.requested.change` — 사람이 승인하기 전에 무엇이 쓰이는지 보도록 쓰기·편집 요청에 싣는다:
  `{ tool: "edit" | "write" | "patch", path, oldText?, newText?, truncated?: true, omitted?: "binary" | "too_large" }`.
  `edit` 는 파일 안의 `oldText` 를 `newText` 로 바꾸고, `write` 는 `newText` 가 파일 전체가 된다(`oldText` 없음).
  `patch` 는 old/new 한 쌍으로 말할 수 없는 변경이다 — `newText` 가 unified diff(`@@ -a,b +c,d @@` 덩이, 머리 뒤의
  말은 그 덩이가 무엇인지)이고 `oldText` 는 없다. 여러 파일이면 `path` 는 쉼표로 이은 경로들이고 파일마다 그 경로 한 줄로
  시작한다. 글마다 UTF-8 **64 KiB** 까지 문자 경계에서 자르고 `truncated: true` 를 단다 — 말없이 자르지 않는다. 글 하나라도
  **1 MiB** 를 넘으면 `omitted: "too_large"`, NUL 이 들어 있으면 `omitted: "binary"` 이고 두 경우 글은 싣지 않는다.
  만드는 곳: claude 의 `Write`(`write`)·`Edit`(`edit`, `replace_all` 이면 "모든 곳" 덩이 하나의 `patch`)·`MultiEdit`(편집마다
  "편집 k/N" 덩이의 `patch`)·`NotebookEdit`(셀의 새 내용만 — 지금 내용은 요청에 없어 "보이지 않습니다"라고 쓴 `patch`, 셀
  지우기는 없음), ACP(gemini) 요청의 `diff` 블록 하나(`oldText` 가 있으면 `edit`, null·빈 글이면 새 파일 `write`, 블록이
  여럿이면 없음), codex 의 파일 변경 승인(승인이 가리키는 `fileChange` 항목의 `changes` 를 파일마다 덩이로 이은 `patch`),
  앱 도구의 미리보기(도구 호스트가 승인 전에 지금 값과 바뀔 값을 주면 `edit`, 새로 만들면 `write`). 덩이의 줄 번호는
  편집 안에서 1 부터다(파일의 줄 번호는 요청에 없다) — codex 의 diff 만 파일의 번호다. 그 밖의 도구·러너에는 없고, 없으면
  이전처럼 `toolName` 과 `summary` 로 그린다.
  앱은 이것을 권한 행과 함께 봉인해 두고 스냅샷의 `pendingPermissions[]` 에도 같은 값을 싣는다. 이 컴퓨터의
  확인 창은 이것을 보이지 않는다.
- `pendingPermissions[]` 는 `pendingPermissionIds[]` 와 **같은 목록을 레코드로** 담는다 — `permission.requested` 와
  같은 필드(선택 `native`·`questions`·`change` 포함). 권한이 올라간 뒤에 연 탭도 대기 중 권한을 그릴 수 있어야 한다.
- 초기 로딩은 **스냅샷과 커서를 함께** 읽는다. `conversation.snapshot` 의 `seq` 가 곧 커서이고, 구독은
  `GET /…/events?after=<seq>` 로 그 다음부터 받는다.
- 받은 `seq` 에 공백이 생기면 유실이다. 재구독이 아니라 **스냅샷부터 다시 읽는다.**
- `generation` 이 바뀌면 `seq` 는 다시 시작한다. 커서는 `(generation, seq)` 쌍으로 비교한다.
- 보관 기간이 지나 앞부분이 잘린 대화는 스냅샷의 `truncatedBeforeSeq` 로 누락 구간을 표시한다.
- `turns[]` 는 **모든 세대를 통틀어** 마지막 200개 이벤트로 만든다. 그보다 앞에 기록이 남아 있으면
  `historyBefore: { generation, seq }` 가 `turns[]` 를 만든 첫 이벤트를 가리키고, 페이지는 그 앞 구간을
  `GET /…/history?generation=&seq=` 로 한 페이지씩 읽는다. 처음까지 다 실렸으면 필드가 없다.
- 한 턴이 페이지 경계에 걸리면 두 페이지에 같은 `turnId` 의 반쪽으로 나뉘어 오고, 페이지가 둘을 잇는다. 다만 호출의
  결과와 턴의 끝은 경계에서 갈라지지 않는다 — 이전 페이지의 호출·턴이 더 뒤에 기록된 결과·끝을 가지면, 앱은 그
  페이지를 만들 때 그것도 함께 접어 그 반쪽에 `ok`·`endedAtMs`·`outcome` 을 싣는다. 사이에 있는 글은 옮기지 않는다.

---

## 5. 검증 순서 (수신자)

수신자(앱·페이지 양쪽)는 **아래 순서 그대로** 검사한다. 순서가 곧 보안 속성이다.

| # | 검사 | 실패 시 |
|---|---|---|
| 0 | (앱) 경로의 `:conversationId`·`:commandId`·`:permissionId` 와 프레임의 `binding.commandId`·`binding.clientRequestId`·`envelope.conversationId` 가 §1 의 수신 규칙에 맞는가 | 경로는 404, 프레임은 400. 어떤 행도 만들지 않고 바깥 `seq` 도 쓰지 않는다 |
| 1 | `protocolVersion` 이 내가 지원하는 값인가 | 거부. 협상 없이 평문으로 내려가지 않는다(§7) |
| 2 | `deploymentId` 가 **이 연결 세션에 묶인 origin** 과 같은가 | 거부. 요청 `Origin` 도 그 origin 과 정확히 같아야 한다 |
| 3 | (명령만) `signature` 가 `CommandBinding` + `SHA-256(ciphertext)` 에 대해 검증되는가 | 거부 |
| 4 | `expiresAtMs` 가 아직 지나지 않았는가 (단조 시계 + 여유 시간) | 거부 |
| 5 | (명령만) `(origin, commandId)` 가 이미 처리됐는가 | **거부가 아니라** 기록된 결과 반환 |
| 6a | `direction` 이 **수신자 자신의 역할**과 같은가 (앱은 `browser-to-device` 만, 페이지는 `device-to-browser` 만) | 거부 |
| 6 | AEAD 로 `ciphertext` 를 연다 (키 = `keyGeneration`·`direction`, nonce = `direction‖seq`, AAD = 바깥 9필드) | 거부 |
| 7 | 안쪽 JSON 이 `type` 별 스키마에 맞는가(ID 의 수신 규칙, `context`·`instructions` 의 한도 포함). 프레임/바깥의 `commandId`·`clientRequestId`·`conversationId`·`generation` 과 안쪽 값이 일치하는가 | 거부 |
| 8 | `expectedRevision` 이 현재 `revision` 과 맞는가 | `command.rejected { code: "revision_conflict" }` |
| 9 | 범위: 대화·워크스페이스·첨부·권한이 **이 origin 의 것**인가, 작업 폴더가 이 origin 의 허용 루트 안인가, `generation` 일치 | 거부 |

### 6a — 방향은 발신자가 정하지 않는다

키는 방향별로 2개이고 양쪽이 **둘 다** 갖고 있다. 6번에서 키를 `envelope.direction` 으로 고르면 **발신자가 어느 키로
열릴지 고르는** 셈이 되고, 상대는 자기가 송신에 쓰는 키로 봉인된 프레임을 열게 된다. nonce 는 `u32(direction) ‖
u64(seq)` 이고 양쪽 송신 카운터는 서로 독립이므로 그때 `(k, tag‖seq)` 하나가 서로 다른 두 평문에 쓰인다 — GCM 에서는
평문 XOR 노출과 태그 위조다. 그래서 수신자는 **자기 역할을 고정**한다. 앱은 `crypto::frame::verify_and_open` 에
`Direction::BrowserToDevice` 를 넘기고, 페이지는 `client.ts` 의 `openInner` 에서 `device-to-browser` 가 아닌 봉투를
거부한다.

### 상태 변경은 검증 뒤에

바깥 `seq` 카운터는 세션 상태다. 3번(서명)을 통과하지 못한 프레임이 그 값을 옮기면, 위조된 `seq = u64::MAX` 한 건으로
이후 모든 프레임이 `<= previous` 가 되어 세션이 영구히 막힌다. 그래서 라우트는 `peek_inbound_seq` 로 **묻고**,
`verify_and_open` 이 `Ok` 를 돌려준 뒤에만 `commit_inbound_seq` 로 **확정**한다. 0번에서 떨어진 프레임도 이 카운터에
닿지 않는다.

### 서명이 복호화보다 앞인 이유

서명 페이로드가 **평문이 아니라 `SHA-256(ciphertext)`** 을 덮기 때문에, 서명 검증에 복호화가 필요 없다.

1. **위조 봉투가 AEAD 에 닿지 않는다.** 다른 대화의 암호문을 옮겨 붙인 봉투는 서명 단계에서 끝난다.
2. **비용이 싼 검사가 먼저다.**
3. **거부 사유가 정확해진다.** 서명 뒤에 복호화가 실패하면 위조가 아니라 키 세대 불일치이므로 재협상으로 대응할 수 있다.

만료(4)와 중복 제거(5)가 복호화(6)보다 앞인 것도 같은 이유다 — 둘 다 서명이 덮는 값만 보면 된다.

---

## 6. (지움)

v1 의 §6 "서버 중계 경계"는 지웠다. v2 에는 서버를 거치는 경로가 없다 — 원격 서버 화면(T3)은 같은 봉투를 루프백
대신 인증된 연결로 나르며, 그 계약은 그 단계가 이 문서에 더한다. 절 번호는 다른 문서의 참조를 위해 남긴다.

---

## 7. 버전 규칙

- **바이트 배치가 바뀌면 `protocolVersion` 을 올린다.** 전사본·AAD·nonce·서명 페이로드의 필드 추가·삭제·순서 변경·
  타입 변경이 여기 해당한다.
- `type` 추가·삭제, 필수 필드 추가, 기존 필드의 의미 변경도 올린다. v1 → v2 가 이 경우다: 명령·이벤트를 지우고
  `conversation.start`·`workspace.register-root` 의 필드를 바꿨다. 바이트 배치는 그대로이고 AAD 의 버전 바이트만 달라진다.
- 안쪽 메시지에 **선택 필드를 더하는 것**은 버전을 올리지 않는다. 수신자는 모르는 필드를 무시한다.
- **벡터.** `app/spike/crypto/vectors.json` 은 v1 그대로 두고(바이트 단위로 바뀌지 않는다), 그 봉투 사례 8개를 v2
  헤더로 다시 만든 것이 `vectors-v2.json` 이다. `node app/spike/crypto/gen-v2-envelope-cases.mjs` 가 먼저 v1 사례를
  재현하고(어긋나면 실패) 그다음 v2 파일을 쓴다. `--check` 는 쓰지 않고 비교만 한다. 양쪽 구현은 두 파일 모두를 재현한다.
- 양쪽은 지원 버전을 **목록으로 광고**한다 — 앱은 `capabilities.get`·`GET /v1/capabilities` 의
  `protocolVersions: [2]`, 단독버전 서버는 `/.well-known/<slug>-agent.json` 의 `protocolVersions: [2]`.
- 페이지와 앱은 **교집합의 최대값**을 고른다. 교집합이 비면 **연결하지 않는다.** 이유와 각자의 버전을 화면에 표시한다.
- **평문으로 내려가지 않는다.** 버전 불일치·구버전 상대·네트워크 오류 어느 경우에도 업무 데이터를 암호화 없이 보내지
  않는다. 버전 낮추기 협상도 없다 — 협상 메시지는 암호화 밖에 있으므로 "상대가 v1 밖에 못 한다더라"는 주장만으로
  보호 수준을 낮추면 다운그레이드 공격이 된다. 앱은 v1 봉투를 거부한다.
- 이 프로토콜과 AG-UI 의 대응은 [`docs/public/protocol-ag-ui-mapping.md`](../docs/public/protocol-ag-ui-mapping.md) 에 있다. 대응표일
  뿐 채택이 아니다.

## 8. 루프백 읽기 경로의 응답 본문

읽기 경로(`GET`)의 응답은 **봉투 하나**이고, 그 평문은 이벤트가 아니라 결과 객체다. 쓰기 경로(`POST`)의 응답 평문은
§4 의 `command.*` 이벤트 그대로다. 세션에 묶인 모든 요청은 **`X-Agent-Session`** 헤더를 가진다.

| 경로 | 평문 |
|---|---|
| `GET /v1/capabilities` | `{ protocolVersions: [2], appVersion, features: { <feature>: "direct" \| "native" \| "unsupported" }, deploymentId, deviceId }` — `features` 는 `fixtures/capabilities/capabilities.json` 의 14행 — P4 가 `tools`(`direct`)·`accounts`(`native`)를 더했다 |
| `GET /v1/workspaces` | `{ workspaces: [ { workspaceId, key, defaultRunnerId, defaultModel, defaultEffort, hasRoot, registeredAt, root? } ] }` — `workspace.list` 과 같은 본문. 그 origin 의 워크스페이스만. `root` 는 이 컴퓨터의 화면에만 |
| `GET /v1/conversations` | `{ conversations: [ { conversationId, revision, generation, updatedAt, lastSeq, runnerId, model, mode, title, state, workspaceId?, effort?, context? } ] }` — 그 origin 의 대화만. `lastSeq` 는 `state` 가 반영한 현재 세대의 마지막 이벤트 번호(없으면 `-1`)로, 기록을 다시 읽는 페이지가 이미 반영된 이벤트를 가른다. `effort` 는 `conversation.set-effort` 로 고른 값이 있을 때만, `title` 은 스냅샷과 같다(없으면 `null`) |
| `GET /v1/conversations/:id` | `{ snapshot: <conversation.snapshot 이벤트>, cursor }` — `cursor: -1` 은 기록 없음 |
| `GET /v1/conversations/:id/events?after=<seq>[&wait=<초>]` | `{ events: [ <이벤트>… ], cursor, generation }` — 최대 25초 롱폴, 없으면 `events: []`. `after` 생략 또는 `-1` 은 처음부터. `wait` 는 기다림을 줄인다 — `0` 은 즉시 답, 생략·해석 불가는 25초, 25초보다 길게는 안 된다 |
| `GET /v1/conversations/:id/history?generation=<g>&seq=<s>` | `{ turns: [ <turns[] 와 같은 모양>… ], before }` — `(g, s)` 앞의 200개 이벤트로 만든 턴. `before` 는 그다음 페이지의 커서, 처음에 닿으면 `null` |
| `POST /v1/conversations/:id/commands` | 기록된 `command.accepted \| rejected \| completed` |
| `POST /v1/conversations/:id/attachments` | 위와 같음. **`attachment.put` 전용 경로** — 본문 상한만 1 MiB 이고 다른 명령이 오면 거부한다 |
| `POST /v1/conversations/:id/permissions/:permissionId/respond` | 위와 같음 |
| `GET /v1/commands/:commandId` | `{ commandId, state: "unknown" \| "accepted" \| "done" \| "unverified", conversationId?, event }` — 그 명령이 어떻게 됐는지. `event` 는 기록된 `command.completed \| rejected` 이고, 결과가 아직 없으면 `null` |

이벤트 소켓(`GET /v1/ws`)은 없다. 대화가 여럿이면 롱폴을 붙잡을 대화(지켜보는 창·실행 중·방금 명령을 보낸 대화)를
3개 이하로 두고 나머지는 `wait=0` 으로 묻는다 — 브라우저는 루프백에 HTTP/1.1 연결을 6개만 연다.

`GET /v1/commands/:commandId` 는 **수신 확인이 유실됐을 때만** 쓴다 — 명령 상태를 먼저 조회하고, 재전송하더라도 같은
명령 ID 를 쓴다. 이 경로는 **아무것도 예약하지 않는다.** §5 5단계의 `(origin, commandId)` 예약은 진짜 전달만 하고,
조회가 행을 만들면 뒤이어 도착한 진짜 전달이 그 행 때문에 `unverified_after_restart` 로 거부된다. `accepted`(이 앱이
지금 실행 중)에는 결과가 없으므로 `event` 는 `null` 이다.

업로드 경로가 따로 있는 이유는 **본문 상한**뿐이다. 명령의 `type` 은 암호문 안에 있어서 본문을 읽기 전에는 알 수
없으므로, `/commands` 의 상한(64 KiB)을 올리면 모든 명령의 상한을 올리는 것이 된다. 프레임·서명·중복 제거·소유권
검사는 `/commands` 와 완전히 같다.

다른 origin 의 대화 ID 는 `GET` 세 경로에서 404, `POST …/commands` 에서는 기록 가능한 `command.rejected { code:
"scope" }` 다(`conversation.start` 가 아직 없는 대화 ID 를 정당하게 쓰기 때문에 사전 404 를 둘 수 없다). 경로의 ID 가
§1 의 수신 규칙에 맞지 않으면 404 다.

거부 코드(v2 에서 앱이 쓰는 것): `revision_conflict` · `stale_generation` · `scope` · `unverified_after_restart` ·
`storage_unavailable` · `no_conversation` · `preempted` · `lease_inactive` · `paused` ·
`permission_already_decided` · `permission_not_found` · `permission_request_mismatch` · `permission_option_unknown` ·
`workspace_not_found` · `native_confirm_required` · `native_denied` · `secret_store_unavailable` · `runner_not_found` ·
`attachment_limit` · `attachment_checksum_mismatch` · `attachment_not_found` · `model_error` · `runtime_error` ·
(P4) `ask_runner_unsupported` · `ask_busy` · `ask_too_large` · `runner_required` · `model_not_allowed` ·
`runner_changed` · `tools_unsupported` · `attachment_unsupported` · `account_dir_unavailable` ·
`instructions_unsupported` · `account_native_only`.

- `secret_store_unavailable` 은 보호 저장소가 비밀 값을 받지 않아 **아무것도 쓰지 않았다**는 뜻이다(평문 대체 없음).
- `lease_inactive` 는 지금 내는 곳이 없다 — 임대 검사 이음매를 지키는 테스트가 쓰고, 원격 서버 연결(T3)이 다시 쓴다.
- `model_error` 는 단발 경로의 모델 호출이 실패했다는 뜻이다(v1 의 `quick_model_error`).
- `runner_changed` 는 대화를 시작한 뒤 러너가 고쳐져 저장된 실행 경로(상주·단발)와 맞지 않게 된 것이다 — 앱은 경로를
  조용히 바꾸지 않는다. `tools_unsupported` 는 `tools: "on"` 인 계정의 서버가 도구 선언을 거절했다는 뜻이다.
- `storage_full` 은 지웠다 — 내던 곳이 중계 서버로 보낼 봉투의 대기열(outbox)이었고 v2 에는 그 대기열이 없다.
- v1 의 `not_routed_yet`·`permission_expired`·`draft_not_found`·`task_not_allowed`·`branch_name_invalid`·
  `path_outside_workspace`·`job_not_found`·`target_mismatch` 와 `quick_*` 코드는 더 이상 나오지 않는다.
