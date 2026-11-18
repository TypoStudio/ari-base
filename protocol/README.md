# 릴레이 프로토콜 계약 v1 (RLY-0-4)

작성일: 2026-09-11 · 비공개 내부 문서 · `protocolVersion: 1`
설계서: [`docs/design-browser-desktop-agent.md`](../../docs/design-browser-desktop-agent.md) §2.1·§5·§7·§7.3·§8
계획: [`docs/browser-desktop-agent-dev-plan.md`](../../docs/browser-desktop-agent-dev-plan.md) D1~D8 · RLY-0-4
암호 결정문: [`docs/relay-crypto-decision.md`](../../docs/relay-crypto-decision.md) (바이트 배치의 정본)

이 문서는 로컬 루프백 `/v1` 과 서버 중계 `/api/agent/relay` 가 **같이 쓰는** 메시지 계약이다.
두 경로는 전송 수단만 다르고 봉투·명령·이벤트·검증 순서는 하나다(설계서 §7 "API는 로컬 `/v1`과
서버 `/api/agent` 아래에서 같은 의미의 명령·이벤트 계약을 사용한다").

구현 산출물은 이 문서에서 파생된다.

| 산출물 | 티켓 | 역할 |
|---|---|---|
| `protocol/fixtures/*.json` | RLY-0-4 | 양쪽 구현이 공유하는 스키마 예시 |
| `protocol/check-fixtures.mjs` | RLY-0-4 | fixture 가 이 문서를 벗어나지 않았는지 검사 |
| `app/src-tauri/src/runtime/protocol.rs` | RLY-1 | serde 구조체 |
| `packages/agent-client/src/relay/protocol.ts` | RLY-2 | TS 타입 |

바이트 배치(전사본·AAD·nonce·서명 페이로드)는 이 문서가 아니라 **암호 결정문이 정본**이다.
여기서는 그 배치에 들어가는 필드의 의미·발급자·검증 순서를 정한다. 필드 이름은
`desktop/spike/crypto/` 의 `EnvelopeHeader`·`CommandBinding` 과 **글자 단위로 같다**.

---

## 1. 식별자

### 공통 형식

- 서버·앱이 발급하는 모든 개체 ID 는 **`<prefix>_` + 22자 base64url** 이다. 22자는 128비트 난수를
  패딩 없이 인코딩한 길이다(`base64url(randomBytes(16))`). 예: `cmd_zGXqvyeSkOnjFVYyQRmpxw`.
- 접두사는 필드마다 고정이다. 다른 접두사가 오면 **파싱 단계에서 거부**한다. 타입을 문자열로
  뭉개면 `conversationId` 자리에 `jobId` 가 들어가도 스키마 검사를 통과해 버린다.
- `deploymentId` 만 예외로 origin 문자열이고, `generation`·`seq`·`revision`·`keyGeneration`·
  `expiresAtMs` 는 ID 가 아니라 정수다.
- JSON 직렬화 규약은 `desktop/spike/crypto/vectors.json` 과 같다 — 키는 camelCase, `direction` 은
  kebab-case 문자열, u32·u64 는 JSON number(모두 `Number.MAX_SAFE_INTEGER` 이하로 유지).

### 유일성의 범위 — 전부 `deploymentId` 아래에서만 유일하다

D8 이 이 프로토콜에 남기는 가장 중요한 제약이다. 앱 하나가 고객사 A·고객사 B·로컬 도커에 동시에
연결되고, **서버마다 독립적으로 ID 를 발급**한다. 따라서 아래 표의 "유일성" 열이 `deploymentId`
아래라고 적힌 ID 는 두 서버에서 같은 값이 나올 수 있다. 저장소 키·중복 제거 키·메모리 맵의 키는
**항상 `(deploymentId, <id>)` 튜플**이어야 하며, 단독 문자열을 키로 쓰면 서버 간 데이터가 섞인다.

### 표

| 식별자 | 발급자 | 유일성 | 형식 | 수명 |
|---|---|---|---|---|
| `deploymentId` | 배포 서버 (`/api/agent/manifest` 의 `relay.deploymentOrigin`, `FRONT_URL` 의 origin) | 전역. 이 값 자체가 다른 모든 ID 의 네임스페이스다 | 정규 origin 문자열. scheme+host+port 만, 경로·질의·조각 없음. `https://issue.example-a.test`·`http://localhost:5173` | 배포가 존재하는 동안. 바뀌면 기존 등록·세션·대화가 전부 무효(새 네임스페이스) |
| `deviceId` | **서버**가 기기 등록(`POST /devices/enroll`) 시 발급 | `deploymentId` 아래에서만 유일. 기기 신원 키는 하나지만 서버마다 다른 `deviceId` 를 받는다 | `dev_` + 22자 | 등록 회수(`DELETE /devices/:id`)까지. 회수 후 재사용 금지 |
| `browserKeyId` | **서버**가 연결 승인 시 브라우저 공개 키에 부여 | `deploymentId` 아래에서만 유일 | `brw_` + 22자 | 브라우저 키가 살아 있는 동안. 연결 해제·키 회수 시 폐기하고 이후 명령을 거부 |
| `pairingId` | **서버**가 일회용 등록 요청 생성 시 발급 | `deploymentId` 아래에서만 유일 | `pair_` + 22자 | 짧은 수명(분 단위). 1회 소비 후 만료. 핸드셰이크 전사본에 결합되므로 세션 키의 문맥으로도 남는다 |
| `conversationId` | 대화를 처음 만든 쪽(브라우저의 `conversation.start`)이 제안하고 **앱이 확정** | `deploymentId` 아래에서만 유일 | `conv_` + 22자. 대화에 묶이지 않는 제어 봉투는 예약값 `"-"` (§2.3) | 대화 기록이 남아 있는 동안. 실행 세대가 바뀌어도 유지 |
| `commandId` | **브라우저**(또는 트리거 작업을 만드는 앱 내부 워커) | `deploymentId` 아래에서만 유일. **중복 제거 키가 `(deploymentId, commandId)`** | `cmd_` + 22자 | 명령 기록 보존 기간(중계 기본 30일). 재전송은 같은 값을 다시 써야 한다 |
| `clientRequestId` | **브라우저 탭**이 요청마다 | `deploymentId` 아래에서만 유일 | `req_` + 22자 | 요청 1건. 재전송해도 **바뀌지 않는다**(같은 요청의 상관 키) |
| `generation` | **앱 런타임**. 대화의 CLI 프로세스를 새로 띄울 때마다 +1 | `(deploymentId, conversationId)` 아래 단조 증가 | u32, 0부터 | 대화 수명 전체. 과거 세대의 명령·이벤트는 §4.8 에서 거부 |
| `seq` | 문맥에 따라 둘이다 — §3.1 을 반드시 읽을 것 | **바깥 `seq`**: `(세션 키, direction)` 아래 단조 증가 · **안쪽 이벤트 `seq`**: `(deploymentId, conversationId, generation)` 아래 단조 증가·공백 없음 | u64, 0부터 | 바깥은 세션(키 세대)마다 0 부터. 안쪽은 세대마다 0 부터 |
| `expectedRevision` | **브라우저**가 자기가 본 마지막 `revision` 을 싣는다 | 대화의 `revision` 은 `(deploymentId, conversationId)` 아래 단조 증가 | u32 또는 `null` | 명령 1건 |
| `expiresAtMs` | 발신자 | — | u64, Unix epoch 밀리초 | 명령은 발급 후 짧게(제안 30초), 이벤트는 전달 여유(제안 60초) |
| `keyGeneration` | **브라우저**가 `ChallengeRequest` 로 제안하고 **앱이 단조성을 강제**한다 | `(deploymentId, browserKeyId)` 아래 단조 증가 — 앱이 마지막으로 세션을 연 값보다 크지 않으면 409 로 거부 | u32, 0부터 | 세션 재협상·키 회수 시 교체. 바뀌면 바깥 `seq` 카운터가 0 으로 돌아가도 된다(키가 다르므로 nonce 재사용이 아니다) |
| `permissionId` | **앱 런타임**. CLI 원본 요청 ID 와 무관한 **불투명 값** | `(deploymentId, conversationId)` 아래 유일 | `perm_` + 22자 | 권한 요청 만료까지. 첫 응답만 적용되고 그 뒤로는 소비된 상태 |

보조 식별자도 같은 규칙을 따른다 — `turn_`(턴) · `job_`(작업) · `wks_`(워크스페이스) ·
`att_`(첨부) · `rnr_`(러너) · `tpl_`(템플릿). 프로젝트·이슈·조직 ID 는 이 프로토콜이 발급하지
않고 기존 트래커의 값(`proj_dev`·`DEV-1284`·`org_9f3c21`)을 그대로 싣는다.

> `deviceId` 는 인증 수단이 아니다(설계서 §7). 명령의 신원은 서명과 세션 키이고, `deviceId` 는
> 라우팅·권한 조회용 라벨이다.

---

## 2. 봉투

### 2.1. 바깥 JSON

```jsonc
{
  "protocolVersion": 1,
  "deploymentId": "https://issue.example-a.test",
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

- 앞의 **9개 필드가 곧 AAD 필드**다. 암호 결정문의
  `AAD = "SITKRELAY-AAD-v1" ‖ u8(protocolVersion) ‖ lp(deploymentId) ‖ u32(keyGeneration) ‖
  lp(senderId) ‖ lp(targetId) ‖ lp(conversationId) ‖ u64(seq) ‖ u64(expiresAtMs) ‖ u32(direction)`
  와 이름·순서가 1:1 이다. JSON 의 키 순서는 의미가 없다 — AAD 는 JSON 이 아니라 위 바이트 배치에서
  다시 만든다(언어 간 키 순서·공백 보장이 없기 때문).
- `ciphertext` 와 `signature` 는 AAD 에 들어가지 않는다. `ciphertext` 는 AEAD 자체가 보호하고,
  `signature` 는 `SHA-256(ciphertext)` 을 덮는다.
- `direction` 은 kebab-case 문자열 `"device-to-browser"` · `"browser-to-device"` 이며 바이트로는
  각각 `u32(1)` · `u32(2)` 다(`desktop/spike/crypto/web/src/session.ts` 의 `directionTag`).
- **바깥 필드는 아무도 바꿀 수 없다.** 9개 전부가 AAD 이므로 서버가 한 글자라도 고치면 AEAD 가
  열리지 않는다. 서버는 읽고 라우팅·권한 검사에만 쓴다(§5).
- 안쪽 평문은 JSON "inner message" 이고 UTF-8 로 직렬화한 뒤 그대로 AEAD 에 넣는다.
- **어떤 키로 봉인하느냐는 경로에 달려 있고, 배치는 달라지지 않는다**(RLY-4-4). 루프백에서는
  핸드셰이크가 유도한 세션 키를 쓴다. 중계 경로에는 핸드셰이크가 없으므로, SAS 승인 뒤 양쪽이 공유하는
  유일한 비밀인 **대화·세대별 기록 키에서 유도한 명령 키**를 쓴다 —
  `HKDF-SHA256(salt = SHA-256("SITKRELAY-RECCMD-v1" ‖ lp(deploymentId) ‖ lp(conversationId) ‖
  u32(keyGeneration)), ikm = recordKey, info = 위 방향별 KEY-v1 라벨, 32B)`.
  기록 키 **자체로** 명령을 봉인하지 않는 이유는 nonce 다: 명령 nonce 는 `u32(1|2) ‖ u64(seq)` 이고
  기록 nonce 는 `u32(3|4) ‖ u64(seq)`(이벤트·스냅샷)인데, 한 키 아래에서 서로 독립인 두 카운터가 도는 것이
  결함 1 의 모양 그대로다. 유도하면 다른 키가 되므로 위 9개 필드도, `direction` 값도,
  `protocolVersion` 도 그대로다. 자세한 것은 `docs/relay-crypto-decision.md` § 기록 키 (RLY-4-4).

### 2.2. 명령 프레임 — 서명 바인딩은 봉투 밖에 있다

명령 서명은 복호화 **전에** 검증해야 하므로(§4), 서명이 덮는 값 중 봉투에 없는 것들은 전송
프레임에 함께 실린다. 봉투는 그대로 두고 한 겹 감싼다.

```jsonc
// POST /v1/conversations/:conversationId/commands   (로컬)
// POST /api/agent/relay/devices/:deviceId/commands  (중계)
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

- 서명 페이로드의 나머지 필드(`deploymentId`·`conversationId`·`seq`·`expiresAtMs`)는 **봉투에서
  읽는다**. 즉 `CommandBinding` = 프레임의 4개 + 봉투의 4개이고, 이름은
  `desktop/spike/crypto/web/src/identity.ts` 의 `CommandBinding` 과 같다.
- 프레임의 4개 값은 **안쪽 평문에도 똑같이 들어 있다**. 복호화 후 대조해서 다르면 거부한다
  (설계서 §7.1 "권한에 영향을 주는 바깥 메타데이터도 암호문과 인증으로 결합하고 내부 요청과
  대조하여 서버가 대상 기기·조직·프로젝트를 바꾸어 전달해도 거부한다").
- fixture 는 프레임을 생략하고 `{ outer, inner }` 만 담는다. 프레임의 4개 값은 `inner` 의 같은 이름
  필드와 항상 같아야 하므로 중복 기록할 이유가 없다.
- 이벤트에는 프레임도 서명도 없다. 이벤트의 발신자 인증은 방향별 세션 키가 한다 — 기기→브라우저
  키는 그 기기만 갖고 있다.

### 2.3. 대화에 묶이지 않는 봉투

`conversationId` 는 AAD 필드라 생략할 수 없다. 기능·러너·템플릿·워크스페이스·작업처럼 대화 밖의
명령은 예약값 **`"-"`** 를 쓴다. 접두사 규칙의 유일한 예외이며, 길이 접두 문자열로 AAD 에 그대로
결합되므로 제어 봉투와 대화 봉투는 서로 섞이지 않는다.

---

## 3. 안쪽 명령 메시지

### 3.0. 공통 필드

모든 명령의 `inner` 는 아래를 반드시 갖는다.

| 필드 | 의미 |
|---|---|
| `type` | §3.2 목록의 문자열 |
| `commandId` | `(deploymentId, commandId)` 중복 제거 키 |
| `clientRequestId` | 요청 상관 키. 재전송해도 유지 |
| `conversationId` | 바깥 값과 같아야 한다 |
| `generation` | 대상 실행 세대. 제어 명령은 `0` |
| `issuedAtMs` | 발신 시각 |
| `expectedRevision` | u32 또는 `null` (§3.3) |

### 3.1. `seq` 두 개를 섞지 말 것

같은 이름이지만 다른 카운터다. 하나로 합치면 **nonce 재사용**이 난다.

| | 바깥 `outer.seq` | 안쪽 이벤트 `inner.seq` |
|---|---|---|
| 범위 | `(세션 키, direction)` | `(deploymentId, conversationId, generation)` |
| 역할 | AEAD nonce 의 뒤 8바이트 + 재전송 방지 순번 | 런타임 이벤트 순서·커서 |
| 공백 | 허용(전송 단위) | **불허**. 공백은 유실이므로 스냅샷을 다시 읽는다 |
| 초기화 | `keyGeneration` 이 바뀔 때 0 | `generation` 이 바뀔 때 0 |
| 명령에도 있나 | 있다 | 없다(명령은 이벤트 순번을 만들지 않는다) |

대화가 여럿이어도 한 세션의 바깥 `seq` 는 **하나의 카운터**를 공유한다. 대화별로 나누면 같은 키에서
같은 nonce 가 두 번 나온다.

### 3.2. 명령 목록

`확인` 열 — `직접`: 전송 계층이 그대로 제공 · `네이티브`: 대상 컴퓨터 앱의 확인 창 필요
(개발 계획 §3). **v1 의 명령 중 네이티브 확인 전용은 하나도 없다.** 네이티브 확인이 필요한 동작
(`add_runner`·`update_runner`·`remove_runner`·`authenticate_session`·`pick_folder`·`pick_files`)은
계약에서 **의도적으로 빠졌다** — 원격 승인으로 우회할 수 없어야 하므로(설계서 §8) 프로토콜 명령으로
만들지 않고 앱 화면에서만 수행한다. 다만 §3.4 의 런타임 상승 경로가 있다.

| `type` | 필수 필드 | `expectedRevision` | 확인 |
|---|---|---|---|
| `conversation.start` | `kind`(`issue`\|`quick`), `orgId`, `workspaceId`, `runnerId`, `model`, `mode` · 선택 `projectId`·`issueCode`·`title` | `null` 고정(새 대화에는 비교할 리비전이 없다) | 직접 |
| `conversation.prompt` | `text` · 선택 `attachmentIds[]`·`browserTabId` | 필수 | 직접 |
| `conversation.interrupt` | `turnId`, `reason` | 필수 | 직접 |
| `conversation.stop` | `reason` | 필수 | 직접 |
| `conversation.resume` | `runnerId`, `resumeFromEventSeq` | 필수 | 직접 |
| `conversation.set-model` | `model` | 필수 | 직접 |
| `conversation.set-mode` | `mode` | 필수 | 직접 |
| `conversation.set-effort` | `effort`(빈 문자열 = 러너 기본값) — IST-111 | 필수 | 직접 |
| `conversation.remove` | 없음 — 봉투의 `conversationId` 가 대상이다 | `null` (지울 대화에는 지킬 다음 상태가 없다) | 직접 |
| `conversation.share` | `enabled` | `null` (공유 여부는 대화의 다음 상태가 아니다) | 직접 |
| `permission.respond` | `permissionId`, `turnId`, `requestHash`, `decision`(`allow`\|`deny`), `optionId` · 선택 `answers` | `null` 고정(§3.3) | 직접 |
| `job.dispatch` | `jobId`, `jobKind`, `workspaceId`, `runnerId` · 선택 `taskName`·`args`·`prompt`·`model`·`issueCode`·`previousSessionId` | `null` | 직접 |
| `job.cancel` | `jobId`, `reason` | `null` | 직접 |
| `job.list` | 없음 | `null` (읽기) | 직접 |
| `job.get` | `jobId` | `null` (읽기) | 직접 |
| `job.log` | `jobId`, `stream`(`stdout`\|`stderr`) · 선택 `tailBytes` | `null` (읽기) | 직접 |
| `workspace.list` | 없음 | `null` (읽기) | 직접 |
| `workspace.set-defaults` | `workspaceId` · 선택 `defaultRunnerId`·`defaultModel`·`extraPrompt`·`defaultEffort`(IST-111) | `null` | 직접 |
| `workspace.register-root` | `workspaceId` | `null` | 직접(실행 중 네이티브 — §3.4) |
| `workspace.pick-folder` | 없음 | `null` | 직접(실행 중 네이티브 — §3.4) |
| `workspace.remove` | `workspaceId` | `null` | 직접 |
| `workspace.cli-sessions` | `workspaceId` · 선택 `limit` | `null` (읽기) | 직접 |
| `workspace.git-status` | `workspaceId`, `issueCode` · 선택 `fetch` | `null` (읽기) | 직접 |
| `workspace.git-diff` | `workspaceId` · 선택 `path`·`staged`·`ref`·`maxBytes` | `null` (읽기) | 직접 |
| `workspace.git-stages` | `workspaceId`, `issueCodes[]` · 선택 `releaseBranches[]`(배포로 볼 브랜치 — 이름 또는 `/*` 로 끝나는 접두사, 없으면 앱 규칙) | `null` (읽기) | 직접 |
| `workspace.git-changes` | `workspaceId`, `issueCode` | `null` (읽기) | 직접 |
| `workspace.git-file-diff` | `workspaceId`, `issueCode`, `path`, `side` · 선택 `repo`·`branch`·`commit` | `null` (읽기) | 직접 |
| `workspace.git-commit-files` | `workspaceId`, `sha` · 선택 `repo` | `null` (읽기) | 직접 |
| `workspace.git-log` | `workspaceId` · 선택 `repo`·`limit`·`skip` | `null` (읽기) | 직접 |
| `workspace.run-task` | `workspaceId`, `command` | `null` | 직접 |
| `workspace.create-branch` | `workspaceId`, `name` · 선택 `base` | `null` | 직접 |
| `workspace.propose-file-change` | `workspaceId`, `path`, `content` | `null` | 직접 |
| `attachment.put` | `attachmentId`, `filename`, `mimeType`, `byteLength`, `sha256`, `chunkIndex`, `chunkCount`, `data` | `null` | 직접 |
| `attachment.put-remote` | `attachmentId`, `chunkCount`, `sizeBytes`, `sha256OfCiphertext` | `null` | 중계(RLY-4-6) |
| `attachment.list` | 없음 | `null` (읽기) | 직접 |
| `attachment.preview` | `attachmentId` · 선택 `maxBytes` | `null` (읽기) | 직접 |
| `attachment.remove` | `attachmentId` | `null` | 직접 |
| `attachment.pick` | 없음 | `null` | 직접(실행 중 네이티브 — §3.4) |
| `capabilities.get` | 없음 | `null` (읽기) | 직접 |
| `metrics.get` | 없음 | `null` (읽기) | 직접 — 이 서버의 진단 수치만(RLY-5-6) |
| `runners.list` | 없음 · 선택 `includeUnavailable` | `null` (읽기) | 직접 |
| `trigger.list` | 없음 | `null` (읽기) | 직접(RLY-3-7) |
| `trigger.poll-now` | 없음 | `null` | 직접(IST-28) — 이 서버의 작업 대기열을 지금 조회. 응답 `{ accepted }` |
| `templates.get` | `templateId` · 선택 `fallbackToDefault` | `null` (읽기) | 직접 |
| `templates.put` | `templateId`, `scope`, `body` | 필수 | 직접 |
| `draft.take` | `draftId` | `null` (읽기) | 직접 |
| `runners.probe` | 없음 | `null` (읽기) | 직접(마스킹 — 아래) |
| `runners.add` | `runner` | `null` | 직접(실행 중 네이티브 — §3.4) |
| `runners.update` | `runnerId`, `runner` | `null` | 직접(실행 중 네이티브 — §3.4) |
| `runners.remove` | `runnerId` | `null` | 직접 |
| `runners.test` | `runnerId` | `null` (읽기) | 직접 |
| `settings.get` | 없음 | `null` (읽기) | 직접 |
| `settings.put` | `session` | `null` | 직접 |
| `settings.pick-default-cwd` | `clear?` | `null` | 직접(실행 중 네이티브 — §3.4) |
| `templates.list` | 없음 | `null` (읽기) | 직접 |
| `quick.approve` | `proposalId`, `decision`(`allow`\|`deny`) · 선택 `browserTabId` | `null` 고정(첫 결정만 적용 — §3.3) | 직접 |
| `quick.start-issue-work` | `proposalId` · 선택 `browserTabId` | `null` | 직접 |
| `browser.register-agreement` | `agreePublicJwk`, `claim` | `null` | 직접 |

`runners.list` 응답에는 **HTTP 러너의 API 키를 담지 않는다**(설계서 §5). CLI 러너의 환경변수는 저장된
그대로 담는다 — 아래 "러너" 절 참조. `workspace.*` 와
`templates.*` 는 절대 경로 대신 `workspaceId`·상대 경로만 쓴다.

`metrics.get` 응답은 **정수 필드만** 있다 — `commandToFirstEventP50Ms`·`…P95Ms`·`…Samples`,
`pollRequestsTotal`·`pollRequestsPerMinute`·`pollWaitTotalMs`, `outboxPendingBytes`·
`outboxPendingItems`·`acksPending`, `reconnectAttempts`·`reconnectSuccesses`,
`leaseRenewOk`·`leaseRenewFail`, `commandsRelayedTotal`·`eventsUploadedTotal`. 대화·명령·기기·
브라우저 식별자는 하나도 들어가지 않으며, 명령을 받은 **그 배포 서버의 수치만** 돌려준다
(`desktop/src-tauri/src/metrics.rs`). 원격 대상은 이 명령 대신 서버의
`GET /api/agent/relay/usage` 를 읽는다 — 앱 쪽 수치가 아니라 서버 쪽 적체이기 때문이다.

#### 기록 키 수신자 등록 (RLY-4-4)

`browser.register-agreement` 는 브라우저가 **기록 키를 감쌀 장기 ECDH 공개 키**를 앱에 건넨다. 제어 대화
(`-`) 명령이다 — 브라우저에 관한 것이지 어느 한 대화에 관한 것이 아니다.

```jsonc
{ "type": "browser.register-agreement", …§3.0…,
  "agreePublicJwk": { "kty": "EC", "crv": "P-256", "x": "…", "y": "…" },
  "claim": "base64url"          // 64바이트 r‖s
}
```

- `claim` 은 브라우저의 **신원 키**가
  `"SITKRELAY-RECAGREE-v1" ‖ lp(deploymentId) ‖ lp(browserKeyId) ‖ lp(agreePub SEC1)` 에 대해 만든 ECDSA
  P-256/SHA-256 서명이다. 앱은 페어링 때 승인한(= 사용자가 SAS 로 대조한) 신원 키로 검증하며, 검증되지 않으면
  **저장하지 않는다**. 서명이 맞지 않으면 `command.rejected { code: "scope" }`.
- **`browserKeyId` 는 필드가 아니다.** 주체는 전송 계층이 확인한 서명자(`§5 step 9`)이며, 페이로드가 자기
  주체를 지목할 수 있으면 승인된 브라우저 하나가 **다른** 브라우저의 기록 키 수신자로 자신을 등록할 수 있다.
- 응답은 `{ "registered": true }` 뿐이다. 봉투가 실제로 오는지는 사용자가 승인한 범위에 달려 있으므로,
  여기서 그것을 약속하면 앱이 정하지도 않는 범위를 단언하는 것이 된다.
- **이 명령이 중계가 아니라 루프백으로 다니는 이유**: 앱은 검증하지 않은 공개 키에 기록 키를 감싸지 않으므로
  이 주장은 어떻게든 앱에 닿아야 하는데, 설계서 §7.2 는 "서버가 보내 준 공개 키만으로 새 상대를 자동 신뢰하거나
  키 변경을 자동 수락하지 않는다"고 적는다. 기록 열람 권한을 정하는 키를 암호화가 경계하는 당사자를 통해
  보내는 것은 서명만으로 정당화되는 선택이고, 루프백은 §7.2 가 이미 신뢰 경로라고 부르는 쪽이다
  ("최초 연결 승인은 대상 앱 또는 이미 신뢰한 별도 경로를 통해 수행한다").

#### 대화 삭제 · CLI 기록 (RLY-3-11)

`conversation.remove` 는 **필드가 없다.** 지울 대화는 봉투의 `conversationId`(§3.0)이므로 다른 모든
`conversation.*` 명령과 똑같은 소유권 검사를 지난다 — 대상을 인자로 받으면 그 검사를 한 번 더 써야 하고,
두 번 쓴 검사는 어긋날 수 있다. 응답은 `{ removed: true }` 이고, 앱은 대화 레코드(행·이벤트·대기 중 권한)와
세션(자식 프로세스·감시·대화기록 디렉터리)을 함께 지운다. 없는 대화는
`command.rejected { code: "no_conversation" }`. 중복 제거 레코드(§3.4)는 **남긴다** — 재전송이 기록된
성공으로 답해야 하고, 지웠다면 두 번째 시도가 "없다"로 답할 것이기 때문이다.

#### 대화 공유 (RLY-4-5)

`conversation.share { enabled }` 는 **서버에 이 대화의 사본을 둘지**를 정한다. 원격 접근을 켜는 것만으로는
아무것도 올라가지 않는다 — 설계서 §7 의 "원격으로 열 대화를 명시적으로 공유하고" 가 이 명령이다. 공유하지
않은 대화는 서버에 행·이벤트·키 봉투가 **하나도 없다**. 목록에서 걸러지는 것이 아니라 존재하지 않는다.

브라우저가 아니라 앱이 하는 이유는 평문이 앱에만 있기 때문이다. 켤 때 앱은 스냅샷·밀린 이벤트·그 대화에
필요한 첨부를 기록 키로 봉인해 `POST /api/agent/relay/devices/:id/events` 로 올리고, 그 뒤로 계속
동기화한다 — **직접 연결 중에도** 그렇다(§7). 끌 때는 **업로드를 먼저 멈추고** 서버 사본을 지운다. 순서가
반대면 outbox 의 다음 drain 이 방금 지운 것을 다시 올린다.

응답은 `command.completed { result: { enabled, backupRetentionDays } }` 다. 삭제는 앱이
`DELETE /api/agent/relay/conversations/:id` 로 수행하고 그 응답의 보존 기간을 결과에 담는다. 브라우저가
직접 `DELETE` 를 불러 그 숫자를 읽으면 **전달 확인을 실행 결과로 표시하는 것**이 되고(설계서 §8 "브라우저의
전달 완료 표시는 실행 완료와 구분한다"), 업로드 중단과의 순서도 보장할 수 없다.

`expectedRevision` 은 `null` 이다. 공유 여부는 대화의 내용이 아니므로 지킬 다음 상태가 없고, 다른 탭이
메시지를 입력했다는 이유로 공유 해제를 거부하는 것은 틀린 답이다.

**원격 경로의 명령은 기록 키에서 파생한 키로 봉인한다.** 루프백 핸드셰이크가 없어 방향별 세션 키가 없기
때문이다(§7.2). `direction` 은 그대로 `browser-to-device`(태그 2)이고 바깥 9개 필드도 그대로다 — 키만
`deriveRecordCommandKey`(HKDF, `info = "SITKRELAY-KEY-v1:browser-to-device"`, salt 에 배포·대화·키 세대
결합)로 갈라 기록의 nonce 공간(`u32(3|4)`)과 겹치지 않게 한다. 키 세대가 바뀌면 명령 키도 함께 바뀌므로
회수된 브라우저는 읽기뿐 아니라 보내기도 잃는다.

`workspace.cli-sessions` 는 CLI 가 디스크에 이미 가진 대화를 **워크스페이스 단위로** 답한다 —
`{ sessions: [ { sessionId, title, modifiedAt } ] }`. 데스크톱 원본(`list_cli_sessions`)은 `cwd` 문자열을
**무검사로** 받아 `~/.claude/projects/<인코딩>` 을 열었으므로 임의 디렉터리의 CLI 기록 제목·첫 메시지가
원격 페이지로 나갈 수 있었다(RLY-0-1 지적). 여기서는 인자가 `wks_` ID 이고 디렉터리는 `sandbox::root_for`
에서 나온다 — 루트 미등록은 `native_confirm_required`, 다른 서버의 ID 는 `workspace_not_found` 다.
**경로는 요청에도 응답에도 없다.** `limit` 은 요청이고 앱이 100건에서 자른다(항목마다 파일 한 개를 열어
첫 사용자 메시지를 읽으므로 한도는 취향이 아니다).

#### 개인 트리거 (RLY-3-7, IST-23)

`trigger.list` 응답은 `{ running: [ { jobId, triggerId, sessionId, deadlineMs } ], skipped: [ { jobId,
triggerId, reason, prefix } ], workerActive }` 이다. **프롬프트·이슈 제목·경로는 어느 필드에도 없다.**

`skipped` 는 가져갈 수 있는 작업(`queued`, stale·expired 아님) 가운데 이 컴퓨터가 마지막 폴링에서 건너뛴
것과 그 이유다 — `no_subject`(서버가 `subjectCode` 를 주지 않아 프로젝트 prefix 를 알 수 없음),
`no_mapping`(그 `prefix` 의 폴더 매핑이 이 컴퓨터에 없음). 거부가 아니다 — 소유자의 다른 컴퓨터에는
매핑이 있을 수 있으므로 작업은 대기로 남고, 화면은 이유만 보인다.

`workerActive`(RLY-3-11)는 **트리거 워커가 설치돼 있는지**다. 앱은 그 서버의 임대가 있을 때만 워커를
만들므로 그 서버에 이 컴퓨터가 연결되기 전에는 물어볼 상대가 없다(RLY-4-10 이후 앱에는 별도 로그인이 없다 —
연결 승인이 곧 자격 증명이다). 예전에는 그 상태를 `command.rejected { not_routed_yet }` 로 답해 웹이
빈 목록으로 삼켰다(RLY-3-10 결함 D-9). 이제 **읽기는 언제나 성공하고** 목록이 비어 있을 때
`workerActive: false` 가 "막힌 작업이 없다" 와 "물어볼 수 없었다" 를 가른다. 화면은 그때
"트리거 워커 비활성(이 컴퓨터 연결 필요)" 를 보인다.

**사전 승인은 없다(IST-23).** RLY-3-7 은 `트리거 ID·정의 버전` 을 대상 컴퓨터의 네이티브 확인 창에서 미리
승인해야 실행하게 했지만, 이를 알려 주는 곳이 없어 작업이 대기로만 쌓였다. 트리거는 소유자가 자기 계정으로
만든 규칙이고 기기도 소유자가 직접 연결했으므로 같은 사람에게 두 번 묻는 셈이라 없앴다. 앱은 가져갈 수 있는
작업을 다음 폴링(60초 이내)에 바로 claim 한다. 남은 안전장치는 트리거의 `permissionMode` 상한(CLI 에
`--permission-mode` 로 전달), stale 작업 자동 시작 금지, 폴더 매핑이 있는 프로젝트만, 이 컴퓨터의 최대 동시 실행 수(모든 서버 합계, 기본 10 — IST-29)와
같은 작업 폴더는 한 번에 하나,
임대가 Active 가 아니거나 일시정지된 서버는 폴링하지 않음이다. claim 의 `approvedDefinitionVersion` 에는
목록에서 받은 현재 버전을 그대로 보내며, `TRIGGER_APPROVAL_STALE`(목록과 claim 사이에 정의가 바뀜)은
다음 폴링에서 다시 시도한다.

#### 빠른대화 (RLY-3-6)

`kind: "quick"` 대화의 **모델↔도구 반복은 앱에서 돈다**(설계서 §5). 브라우저는 `conversation.prompt`
하나를 보내고, 그 다음은 전부 이벤트다 — `turn.started` → `conversation.delta`(모델이 쓴 글) →
`quick.tool-result`(도구 호출마다 한 건) → `quick.proposal`(붙잡아 둔 쓰기) → `turn.ended`. 탭을 닫아도
루프는 멈추지 않으며, 멈추는 것은 `conversation.interrupt` 뿐이다.

- **도구 호출은 앱이 배포 서버에** 한다(`/agent/intents`). 자격 증명은 연결 승인 때 서버가 발급한
  `agentToken`(RLY-4-10, 범위 `issues:read issues:write comments:write`)이고,
  브라우저가 보낸 토큰이 아니다. 명령에도 이벤트에도 토큰은 없다.
- **`browserTabId` 는 자격 증명이 아니라 수신처다.** 한 브라우저의 두 탭은 같은 키·세션·대화를 쓰므로
  앱이 스스로 구분할 수 없다. 탭이 스스로 이름을 대면 앱이 `quick.navigate.targetTabId` 로 돌려주고,
  이름이 다른 탭은 무시한다. 없으면 아무 화면도 움직이지 않는다(움직이는 것보다 안전한 쪽).
- **승인은 `quick.approve` 이고 적용은 앱이 한다.** 첫 결정만 적용되며 두 번째는
  `permission_already_decided` — 권한 요청과 같은 규칙(§3.3)이다. 한 실행(run)의 제안은 함께 결정된다.
  **결정을 확정하는 것은 적용 성공뿐이다**(RLY-5-2): 트래커가 거부하거나 자격 증명이 없으면 변경이 일어나지
  않았으므로 앱이 그 결정을 되돌리고(제안은 다시 미결정) 실패를 `quick.tool-result { ok: false }` 로
  남긴다 — 다음 승인은 다시 첫 결정이다. 그러지 않으면 일어나지 않은 변경 때문에 모든 탭이
  `permission_already_decided` 만 답하는 상자를 붙잡고 있게 된다.
- **결정 상태는 `quick.decided` 로 모든 탭에 간다**(RLY-5-2, 설계서 §8). `quick.approve` 의 응답은 보낸
  탭만 받으므로, 다른 탭은 이미 적용된 변경의 승인 상자를 계속 띄운 채 버튼을 눌러 보고서야
  `permission_already_decided` 로 알게 됐다. 이제 결정이 적용되는 순간 한 건 기록되고(거부된 두 번째
  응답은 기록하지 않는다 — 결정은 한 번이다), 승인된 `start_issue_work` 가 실제로 시작되면 `jobId` 를
  실은 한 건이 더 간다(다른 탭이 "작업 시작" 버튼을 내리는 근거). `decidedByTabId` 는 `browserTabId` 와
  같은 성격의 **수신처 이름**이고 아무 권한도 주지 않는다 — 받는 탭이 자기 결정과 남의 결정을 가르는 데만
  쓴다.
- **`start_issue_work` 만 별도 명령**이다. 승인된 변경 중 유일하게 대상 컴퓨터에서 실행되기 때문이고,
  `commandId` 가 같으면 두 탭이 보내도 작업은 **하나만** 시작된다(설계서 §5).
- 한 턴의 도구 호출 수에는 앱 상한이 있고(`quick_step_cap`), 실제 천장은 서버의 실행별 한도
  (`RUN_TOOL_LIMIT`)다. 서버 모델 빠른대화(`POST /api/agent/ask`)는 이 경로와 무관한 별도 대상이다.

#### 러너 (RLY-3-1)

**모든 `runners.*` 응답은 같은 마스킹 투영을 지난다** — `{ runnerId, kind, type, name, models,
protocol, hasApiKey, envCount, env? }`. 실행 파일 경로·인자·base URL 은 어느 응답에도 없다.
`apiKey` 는 들어오기만 하고 나가지 않는다 — OS 자격 증명 저장소로 가고 응답은 `hasApiKey: bool` 뿐이다.
CLI 러너의 **환경변수(`env`)는 저장된 그대로 돌아온다** — 브라우저 화면이 편집하는 설정이고, 보이지 않는
값은 저장할 때마다 빈 값으로 덮어써졌다(두 번째 변수를 더하거나 모델 목록을 저장하면 첫 변수가 지워졌다).
봉투는 종단 간 봉인이라 서버는 여전히 읽지 못한다.

- `protocol`(RLY-3-11)은 그 러너가 **상주 세션**에서 말하는 프로토콜(`stream-json`·`acp`·`app-server`)
  이고, 단발 실행만 되는 러너는 `null` 이다. 더해 `runners.list` 는 그 부분집합을
  `sessionRunners: [{ runnerId, protocol }]` 로도 답한다 — 데스크톱 `session_runners` 명령의 응답 그대로다.
  값은 앱이 러너 종류에서 도출하므로(`sessions::session_protocol`, 실행기가 쓰는 같은 허용목록) 실제로
  열릴 세션과 어긋날 수 없다. 없을 때 브라우저가 할 수 있는 유일한 추측은 "아무도 못 한다" 이고, 그 추측이
  **모든 이슈 작업을 말없이 단발 job 으로 격하**시켰다(RLY-3-10 결함 D-5) — 그래서 값으로 답한다.

- `runners.probe` 는 이 컴퓨터에 설치된 에이전트 CLI·로컬 모델 서버를 찾는다. 대상 컴퓨터를 **읽을
  뿐**이라 네이티브가 아니라 `직접` 이지만, 응답은 `{ candidates: [{ kind, type, name, available,
  version?, baseUrl?, models? }] }` 로 **binaryPath 가 없다**. `version` 은 프로그램이 스스로 찍은
  한 줄이고 경로처럼 보이면(`/`·`\` 포함) 버린다. HTTP 후보의 `baseUrl` 은 이 빌드에 박힌 프리셋
  주소라 이 컴퓨터에 대해 아무것도 말하지 않으므로 그대로 나간다.
- `runners.add` · `runners.update` 의 `runner` 는 앱이 저장하는 구조체가 아니라 **페이지가 말할 수
  있는 것**이다 — `{ type, name, model?, baseUrl?, binary?, execCommand?, env?, apiKey?, defaultEffort?, defaultMode? }` (`defaultEffort`·`defaultMode` — 새 대화의 사고모드·권한, IST-111).
  프리셋 타입이면 실행 명령은 앱의 표에서 나오고, 프리셋 밖(`execCommand`·낯선 `baseUrl`·자격 증명
  모양이 아닌 환경변수)이면 **대상 컴퓨터의 확인 창**을 지나야 저장된다(§3.4 런타임 상승).
  창을 띄울 수 없으면 `native_confirm_required`, 사용자가 거부하면 `native_denied`, 자격 증명
  저장소가 비밀 값을 받지 않으면 `secret_store_unavailable` 이고 **셋 다 아무것도 쓰지 않는다**.
  `update` 에서 `apiKey` 를 생략하거나 `env` 값을 빈 문자열로 보내면 **저장된 값을 유지**한다 —
  페이지는 어느 쪽도 본 적이 없으므로 다시 보낼 수단이 없다. 없는 `runnerId` 는 `runner_not_found`.
- `runners.test` 의 응답은 `{ ok, message }` 이고 `message` 는 **앱이 쓴 문장**이다. 러너가 내놓은
  원문(버전 배너·spawn 오류·연결 실패 URL)은 경로와 주소를 담으므로 앱 로그에만 남는다.

#### 설정·템플릿 (RLY-3-1)

`settings.get`·`settings.put` 은 **앱 공용**이다(D8). 서버 A 의 페이지가 바꾸면 서버 B 의 세션도
같은 값을 쓴다 — 이 설정은 서버가 아니라 이 컴퓨터의 에이전트에 대한 것이기 때문이다. 모양은
`{ session: { idleTimeoutMin, connectMcp, defaultRunnerId? }, hasDefaultCwd }` 이고,
**`defaultCwd` 는 없다**: 절대 경로라서 설계서 §5 가 양방향 모두 막는다. 저장된 값은 `put` 이
읽고-고치고-쓰면서 그대로 보존하며, 디렉터리를 정하는 유일한 경로는 대상 컴퓨터의 폴더 선택
창(`workspace.register-root`)이다.

`settings.pick-default-cwd`(RLY-5-122)가 기본 작업 폴더를 정하는 그 창이다. 인자는 `clear?` 하나뿐이고
경로 인자는 없다 — 대상 컴퓨터의 폴더 선택 창이 유일한 입력이며, 취소하거나 창을 띄울 수 없으면
`native_confirm_required`. `clear: true` 는 창 없이 앱의 기본 폴더로 되돌린다. 응답은 `settings.get` 과
같은 모양이고, **이 컴퓨터의 브라우저에게만**(루프백) `defaultCwd` 경로를 함께 준다 — `workspace.list`
의 `root` 와 같은 예외다. `settings.get`·`settings.put` 응답도 같은 규칙을 따른다.

`templates.list` 는 `{ templates: [{ templateId: "tpl_<kind>", kind, hasCustom }] }` 로 목록만
답한다. 본문은 `templates.get`, 저장은 `templates.put` 이고 둘 다 RLY-2-7 의 경로 그대로다.

`workspace.list` 응답(RLY-3-2)은 `{ workspaces: [ { workspaceId, orgId, projectPrefix, defaultRunnerId,
defaultModel, hasRoot, registeredAt } ] }` 이다. **`root` 는 없다** — 등록 여부만 `hasRoot` 로 알린다.
`workspace.register-root` 는 **경로 인자를 받지 않는다**. 대상 컴퓨터의 폴더 선택 창이 유일한 입력이며,
창을 띄울 수 없거나 취소되면 `command.rejected { code: "native_confirm_required" }` 로 답한다(§3.4의
런타임 상승 경로. 이 경로는 명령에 귀속되므로 `runtime.error` 가 아니라 `command.rejected` 로 나가고,
중복 제거·재전송 규칙이 그대로 적용된다). 다른 배포 서버의 `workspaceId` 는
`command.rejected { code: "workspace_not_found" }` — "다른 서버의 것"이라고 알려 주지 않는다(D8).

`workspace.pick-folder`(IST-6)는 빠른대화의 **폴더 선택**이다. 역시 인자가 없고, 대상 컴퓨터의 폴더 선택 창이
유일한 입력이다. 응답은 `{ folderId: "fld_…" }` 이며, 이 컴퓨터의 브라우저에만 폴더 이름(`name`, 경로가 아닌
마지막 구성요소)을 더한다. 브라우저는 이 id 를 빠른대화 `conversation.start` 의 `workspaceId` 에 넣는다 —
`workspaceId` 는 `wks_`(등록된 워크스페이스), `fld_`(고른 폴더), 빈 값(앱 기본 폴더) 중 하나다. `fld_` 는 앱
메모리에만 있어서 앱이 다시 시작되면 `workspace_not_found` 로 턴이 실패하고 폴더를 다시 골라야 한다.
취소·창 없음은 `register-root` 와 같이 `native_confirm_required` 다.

RLY-3-4 의 작업 명령 세 개는 **인자가 제한된다**(`docs/desktop-trust-model.md`, 개발 계획 §3 "기존 허용 목록,
경로 검사, 제안과 적용의 구분을 유지한다. 브라우저 요청을 범용 셸 실행으로 변환하지 않는다").

- `workspace.run-task` 의 `command` 는 셸 줄이 아니라 **이름**이다. 고정 목록(`npm test`·`yarn build`·
  `cargo test` 등, 되돌릴 수 없는 것은 하나도 없다)과 그 워크스페이스의 `package.json` 스크립트만 허용하고,
  셸 메타문자(`;` `|` `&` `>` `<` `` ` `` `$` 줄바꿈)가 있으면 그 자체로 거부한다. 검사는 **자식 프로세스를
  만들기 전에** 끝나고, 목록 밖이면 `command.rejected { code: "task_not_allowed" }` 다. 명령은 셸을 거치지
  않고 프로그램과 인자로 나뉘어 실행된다. 응답은 `{ exitCode, stdout, stderr, truncated, durationMs, timedOut }`
  — 출력은 스트림당 200 KB 로 자르고 **`cwd` 는 실리지 않는다**.
- `workspace.create-branch` 는 **ref 를 만들 뿐** 체크아웃·커밋·푸시를 하지 않는다. git 이 옵션으로 읽을
  이름(`--upload-pack=…`)이나 ref 표현식(`a..b`·`a@{0}`)은 `branch_name_invalid` 다. `base` 도 같은 규칙으로
  검사한다. 응답은 `{ branch, base, alreadyExisted }` — 이미 있는 브랜치는 실패가 아니라 `alreadyExisted: true`
  다(응답이 끊긴 뒤의 재시도가 성공을 실패로 바꾸지 않는다).
- `workspace.propose-file-change` 는 **쓰지 않는다.** 디스크의 내용과 제안 내용을 비교한 통합 diff 만 답하고,
  응답의 `applied` 는 항상 `false` 다. **v1 에는 적용 명령이 없다** — 적용은 제안보다 큰 결정이라 당분간
  대상 컴퓨터의 앱 화면(네이티브 경로)에 남는다. `path` 는 워크스페이스 상대 경로이고 절대 경로·`..`·루트를
  벗어나는 심볼릭 링크는 파일을 열기 전에 `path_outside_workspace` 로 거부한다. 응답은
  `{ path, diff, applied, addedLines, removedLines, isNew }` — 절대 경로(`resolvedPath`)는 빠진다.

`job.dispatch` 는 **`cwd` 필드가 없다.** 실행 디렉터리는 `workspaceId` 를 `sandbox::root_for` 로 푼 결과이며,
브라우저가 경로를 지정할 방법은 없다. 이어지는 턴은 대화 기록이 아니라 `previousSessionId` 를 싣는다 —
러너가 자기 세션을 이어받으므로 기록이 되돌아올 필요가 없다.

`job.list` 응답은 `{ jobs: [ … ] }` 이고 **마스킹된다**: 로그 파일 경로(`stdoutLog`·`stderrLog`)와 `pid` 는 빠지고,
디렉터리 자리에는 `workspaceId` 가 들어간다. `job.get` 은 같은 모양의 한 건, `job.log` 는
`{ text, truncated }` 다. 로그 파일의 경로는 job 레코드에서 나오며 **명령 인자로 받지 않는다**. `tailBytes` 를
얼마로 적든 256 KiB 로 자르고, 잘렸으면 `truncated: true` 다. 다른 배포 서버의 `jobId` 는
`command.rejected { code: "job_not_found" }` — 없는 것과 구분해 주지 않는다(D8).

`workspace.git-*`(RLY-3-3)는 **경로를 주고받지 않는다.** 요청은 `wks_` 워크스페이스 ID 로 대상을 가리키고,
앱은 `sandbox::root_for` 로만 체크아웃 디렉터리를 얻는다(등록된 프로젝트 경로 대조는 그대로). 응답에서
절대 경로는 **핸들**로 바뀐다 — 저장소는 워크스페이스 루트 기준 이름(루트 자신은 디렉터리 이름, 서브모듈은
상대 경로), 워크트리는 같은 핸들, 변경 파일은 git 이 원래 찍는 저장소 상대 경로다. `root` 필드는 비우는 것이
아니라 **없다**. `workspace.git-file-diff` 의 `repo`·`branch` 는 `workspace.git-changes` 가 준 핸들을 그대로
돌려보내는 값이고, `side` 는 `committed`(브랜치 ↔ 기준) · `worktree`(미커밋) · `commit`(커밋 한 개) 셋 중
하나다. 모르는 값은 기본값으로 떨어지지 않고 거부된다. `path`·`repo` 는 `filediff::resolve_within` 으로
절대 경로와 `..` 을 **git 실행 전에** 막는다. diff 응답은 `{ diff, truncated }` 이며 512 KiB 에서 잘린다
(`maxBytes` 로 더 줄일 수는 있어도 늘릴 수는 없다). 루트가 아직 등록되지 않은 워크스페이스는
`command.rejected { code: "native_confirm_required" }`, 다른 서버의 ID 는 `workspace_not_found` 다.

`attachment.*`(RLY-3-5)는 **첨부 ID 로만** 말한다 — 요청에도 응답에도 절대 경로가 없다. 소유 대화는 봉투의
`conversationId` 이며, 대화가 아직 없는 작성창의 첨부는 제어 대화(`-`)가 그 자리를 맡는다. 첨부 명령은 대화를
지목하지만 **턴이 아니므로** 대화 레인에 줄 서지 않는다(답변 중에도 업로드가 된다).

- `attachment.put` 은 청크 업로드다. `data` 는 그 청크의 바이트(base64url)이고 `sha256` 은 **파일 전체**의 것이라
  매 청크에 같은 값이 실린다. 청크는 **순서대로** 와야 하며(`chunkIndex` = 지금까지 받은 개수), 마지막 청크에서
  디스크에 쌓인 바이트의 해시를 비교해 맞으면 `{ attachmentId, complete: true }`, 아니면
  `command.rejected { code: "attachment_checksum_mismatch" }` 와 함께 **부분 파일을 지운다**. 중간 청크의 응답은
  `{ attachmentId, complete: false, receivedChunks }` 다.
- 한도는 대화당 **파일 10개 · 파일당 25 MiB · 합계 100 MiB**, 청크당 256 KiB 다. 넘으면
  `command.rejected { code: "attachment_limit" }` 이고 **한 바이트도 쓰지 않는다**. 이 한 경로
  (`POST /v1/conversations/:id/commands`)에 한해 루프백 본문 상한이 1 MiB 이고 다른 경로는 그대로 64 KiB 다.
  봉투는 여전히 서명·봉인되며 청크 크기는 복호 **후에** 검사한다 — 암호문 상한은 평문 상한이 아니다.
- `attachment.list` 응답은 `{ attachments: [ { attachmentId, name, mime, size, complete } ] }` — 경로도 해시도 없다.
- `attachment.preview` 응답은 텍스트면 `{ mime, text, truncated }`, 인라인 가능한 이미지면
  `{ mime, thumbnailPng, truncated }`, 그 밖에는 `{ mime, previewable: false, truncated }` 다. 최대 64 KiB.
- `attachment.pick` 은 **에이전트 컴퓨터에 이미 있는 파일**을 고른다. 입력은 대상 컴퓨터의 파일 선택 창뿐이고
  (경로 인자가 없다), 고른 파일도 등록된 프로젝트 루트 안에 있을 때만 복사된다(설계서 §3). 창을 띄울 수 없거나
  취소되면 `command.rejected { code: "native_confirm_required" }`. 응답은 `attachment.list` 와 같은 모양이다.
- 없는 첨부 ID·다른 서버의 ID·다른 대화의 ID·업로드가 끝나지 않은 ID 는 모두
  `command.rejected { code: "attachment_not_found" }` 다(구분해 주면 탐색이 된다, D8).
- `conversation.prompt` 의 `attachmentIds[]` 는 이 ID 들이다. 앱이 ID 를 자기 저장소의 경로로 바꿔 러너에게 넘기며,
  **그 경로는 이 컴퓨터를 벗어나지 않는다**.
- **`attachment.put-remote` 는 중계 경로의 업로드다**(RLY-4-6). 루프백에서는 바이트가 봉투 안에 실리지만
  중계 대기열의 봉투 상한은 256 KiB 라, 25 MiB 파일이면 명령 백 개가 남의 할당량을 먹는다. 그래서 바이트는
  객체 저장소로 간다 — 브라우저가 **대화의 기록 키로** 봉인해(1 MiB 청크, nonce 태그 5, 청크 0 은 이름·형식·
  크기·해시가 든 봉인 매니페스트) presigned URL 로 올리고, 이 명령은 **무엇이 기다리는지의 모양만** 싣는다.
  파일명·형식은 청크 0 안에 있어 서버 본문·URL·로그 어디에도 없다(설계서 §7.1). 바이트 배치는
  [`relay-crypto-decision.md` § 첨부 청크](../../docs/relay-crypto-decision.md).
- **이 명령의 내용은 하나도 믿지 않는다.** 앱이 같은 ID 로 GET 을 presign 해 직접 내려받고, 선언된 크기와
  `sha256OfCiphertext` 를 대조하고, 청크를 기록 키로 열고(회수된 브라우저의 세대는 열리지 않는다),
  매니페스트를 그 파일과 대조한 뒤 **RLY-3-5 의 검사를 전부 다시 돌린다** — 10개/25 MiB/100 MiB 한도는
  `attachments::put` 을 그대로 통과시켜서, 형식은 라벨이 아니라 앞 바이트로. 거절은 `attachment_limit` ·
  `attachment_checksum_mismatch` 이고 **객체를 지운다**(거절한 업로드가 소유자의 할당량을 계속 먹지 않게).

`draft.take`(RLY-3-9)는 `sitk-relay://draft` 딥 링크가 앱 메모리에 남긴 초안을 가져온다. 응답은
`{ issueCode, text, sourceOrigin, createdAtMs }` 이고 **한 번만** 답한다 — 건네는 즉시 지우므로 두 번째
요청은 `command.rejected { code: "draft_not_found" }` 다. 만료(10분)·다른 배포 서버의 초안도 같은 코드로
답한다(구분해 주면 페이지가 고른 값으로 탐색할 수 있다). 초안 본문이 URL 이 아니라 이 명령으로 오는 것이
설계의 핵심이다 — 세션을 가진, 그 서버에 승인된 브라우저만 읽을 수 있다. `sourceOrigin` 은 페이지가
주장한 출처이며 앱은 검증하지 않는다.

### 3.3. `expectedRevision` 의 의미

대화는 `revision` 을 갖는다. 상태를 바꾸는 명령이 **수락될 때마다** +1 하고 `command.accepted` ·
`turn.*` 이벤트가 새 값을 알린다.

- 브라우저는 자기가 마지막으로 본 `revision` 을 `expectedRevision` 에 싣는다.
- 앱은 수락 직전에 현재 `revision` 과 비교한다. 다르면 **실행하지 않고**
  `command.rejected { code: "revision_conflict", currentRevision }` 을 보낸다. 브라우저는 스냅샷을
  다시 읽고 사용자에게 다시 물은 뒤 **새 `commandId`** 로 보낸다(같은 `commandId` 로 재전송하면
  기록된 거부 결과가 그대로 돌아온다).
- `null` 은 무조건 실행이다. 두 탭이 같은 대화를 열고 한쪽이 모델을 바꾼 뒤 다른 쪽이 옛 화면 기준으로
  프롬프트를 보내는 사고를 막는 장치이므로, **상태를 바꾸는 명령에서 `null` 을 쓰지 않는다.**
- `permission.respond` 만 예외로 `null` 이다. 권한 응답은 리비전이 아니라 **첫 응답만 적용**
  규칙으로 경쟁을 해소한다(설계서 §8). 두 번째 응답은 `command.rejected { code:
  "permission_already_decided" }` 이고, 그 권한 요청의 결정 상태는 `permission.decided` 로 모든 탭에
  전달된다.

### 3.4. 멱등성 — `(deploymentId, commandId)`

- 앱은 명령을 **영속 저장한 뒤 수락**하고, 그 다음에 실행한다(설계서 §8). 중복 제거 저장소는
  재시작 후에도 남는다.
- 같은 `(deploymentId, commandId)` 가 다시 오면 **다시 실행하지 않고 기록된 결과를 반환**한다.
  `command.accepted { duplicate: true }` 또는 이미 끝났다면 기록된 `command.completed` /
  `command.rejected` 를 그대로 돌려준다.
- 재전송은 **반드시 같은 `commandId`** 를 쓴다. 직접 연결 ↔ 중계 전환으로 키가 바뀌어 암호문이
  달라져도, 세션이 재협상돼 `keyGeneration`·`outer.seq` 가 달라져도 `commandId` 가 같으면 한 번만
  실행된다(설계서 §7.3).
- 두 탭이 같은 승인 결과로 같은 작업을 시작해도 `commandId` 가 같으면 한 번만 실행된다(설계서 §5).
  탭 구분은 `clientRequestId` 가 한다 — 결과 이벤트를 요청한 탭으로 되돌리는 용도이고,
  **중복 제거에 쓰지 않는다.**
- `commandId` 는 서버가 만들지 않는다. 서버가 만든 개인 트리거 작업은 이 경로가 아니라 앱이
  기기 서명으로 직접 claim 하는 작업 큐를 쓴다(설계서 §7.3).
- 런타임 상승 경로: 명령 자체는 직접이지만 실행 중 네이티브 확인이 필요해지면(예: `conversation.start`
  가 고른 러너가 로그인되어 있지 않다) 앱은 실행하지 않고
  `runtime.error { code: "native_confirm_required" }` 를 보낸다. 브라우저는 "대상 컴퓨터의 앱에서
  확인이 필요합니다"만 표시하고 우회 경로를 제공하지 않는다.

---

## 4. 안쪽 이벤트 메시지

### 4.1. 공통 필드

`type` · `conversationId`(바깥과 동일) · `generation` · `seq` · `emittedAtMs`.

### 4.2. 목록

| `type` | 주요 필드 | 비고 |
|---|---|---|
| `conversation.snapshot` | `revision`, `state`, `kind`, `orgId`, `projectId`, `issueCode`, `workspaceId`, `runnerId`, `model`, `mode`, `title`, `turns[]`, `pendingPermissionIds[]`, `pendingPermissions[]`, `truncatedBeforeSeq` · 선택 `historyBefore`·`effort`(IST-111, 고른 사고모드) | 커서 시작점. `seq` 는 이 스냅샷이 반영한 마지막 이벤트 번호. `turns[]` 는 `turnId`, `role`, `startedAtMs`, `endedAtMs`, `text` · 선택 `parts[]`(IST-37) — 턴을 만들어진 순서대로 `{ kind: "text", text }` 와 `{ kind: "toolCall", toolUseId, name, input, inputTruncated?, ok? }` 로 나눈 것. `ok` 는 결과가 기록된 호출에만 있고 결과 본문은 싣지 않는다(`conversation.tool-result` 를 중계하지 않는 것과 같은 이유). `parts` 가 없으면(구버전 앱) `text` 를 쓴다 |
| `conversation.delta` | `turnId`, `channel`, `textDelta` | 출력 증분. 묶어서 보낼 수 있다 |
| `turn.started` | `turnId`, `commandId`, `role`, `revision` | 어느 명령이 이 턴을 만들었는지 |
| `turn.ended` | `turnId`, `commandId`, `outcome`, `revision` · 선택 `usage` | `outcome`: `completed`\|`interrupted`\|`failed`\|`unknown` |
| `turn.unverified` | `turnId`, `reason` · 선택 `nativeSessionFound` | 앱이 CLI 시작과 완료 기록 사이에 죽어 **중단·확인 불가**인 턴(설계서 §8). `reason` 은 현재 `app_restart` 뿐. `turn.ended` 가 아니다 — 결과를 말할 수 없다는 것이 내용이다. 프롬프트 자동 재실행·다른 기기 재할당은 **하지 않는다**. `nativeSessionFound: true` 면 브라우저는 **수동** 이어하기를 제안할 수 있다 |
| `permission.requested` | `permissionId`, `turnId`, `requestHash`, `toolName`, `summary`, `options[]`, `expiresAtMs` · 선택 `native`, `questions` | CLI 원본 요청 ID 는 앱 내부에만 둔다. `questions` 는 `AskUserQuestion` 의 질문·보기 배열 그대로이고, 브라우저는 허용/거부 대신 보기를 그린 뒤 `permission.respond.answers`(질문 → 고른 보기)로 답한다. 앱은 질문이 있는 요청에만 `answers` 를 도구 입력에 넣는다. 질문이 아닌 요청에는 두 필드 모두 싣지 않는다. `native: true` 는 **대상 컴퓨터에서만 답할 수 있는 요청**이다(설계서 §8 마지막 문장) — 브라우저는 승인 버튼을 그리지 않고, 앱은 `permission.respond` 를 `native_confirm_required` 로 거부한다(직접 연결도 같다). 거짓일 때는 필드를 싣지 않는다 |
| `permission.decided` | `permissionId`, `turnId`, `decision`, `optionId`, `decidedBy`, `commandId` | 다른 탭에 결정 상태 전파 |
| `job.progress` | `jobId`, `jobKind`, `state`, `percent`, `logDelta` | 제어 대화(`"-"`)에 실린다 |
| `command.accepted` | `commandId`, `clientRequestId`, `revision`, `duplicate` | **수락이지 실행 완료가 아니다** |
| `command.rejected` | `commandId`, `clientRequestId`, `code`, `message`, `currentRevision`, `retryable` | |
| `command.completed` | `commandId`, `clientRequestId`, `outcome`, `revision`, `result` | 읽기 명령의 응답 본문도 여기 실린다 |
| `runtime.error` | `code`, `message`, `fatal` · 선택 `commandId` | 특정 명령에 귀속되지 않는 실패 포함 |
| `quick.proposal` | `proposalId`, `kind`, `summary`, `payload` | 빠른대화가 붙잡아 둔 쓰기. `payload` 는 서버가 만든 미리보기 |
| `quick.navigate` | `targetTabId`, `route` · 선택 `label`·`params`·`filters` | 요청한 탭에만 적용한다. 다른 탭은 무시. `route` 는 라우트 **이름** |
| `quick.tool-result` | `toolCallId`, `ok`, `summary` | 요약만 — 결과 본문은 대화에 실린다 |
| `quick.decided` | `proposalId`, `decision` · 선택 `decidedByTabId`·`jobId` | 결정 상태를 **모든 탭에** 전파. 거부된 두 번째 응답은 기록하지 않는다(RLY-5-2) |
| `attachment.shared` | `attachmentId`, `chunkCount`, `sizeBytes` | 공유 중인 대화의 첨부가 봉인되어 서버에 올라갔다(RLY-4-6). **이름이 없다** — 청크 0 안에 있고 그 청크는 암호문이다 |

브라우저의 "전달됨" 표시는 `command.accepted` 가 아니라 HTTP 200 이고, `command.accepted` 는
"앱이 받아서 저장했다", `command.completed` 는 "실행이 끝났다"이다. 셋을 같은 UI 상태로 합치지
않는다(설계서 §8 "브라우저의 전달 완료 표시는 실행 완료와 구분한다").

### 4.3. 순번과 스냅샷·커서

- 이벤트 `seq` 는 `(deploymentId, conversationId, generation)` 마다 0 부터 **공백 없이** 증가한다.
  런타임이 발급하고 저장한 뒤 전송하며, 서버 수신 확인까지 전송 대기 기록을 유지한다(설계서 §8).
- `pendingPermissions[]`(RLY-3-11)는 `pendingPermissionIds[]` 와 **같은 목록을 레코드로** 담는다 —
  `{ permissionId, turnId, requestHash, toolName, summary, options[], expiresAtMs }`, 즉
  `permission.requested` 와 같은 필드다(CLI 원본 요청 ID 는 여전히 없다. 선택 `native`·`questions` 도 같이 간다 —
  나중에 연 탭이 승인 버튼을 되살리면 안 된다). ID 만으로는 그릴 것도 되돌려
  보낼 것도 없고, 상세는 이벤트로만 왔으므로 **권한이 올라간 뒤에 연 탭은 대기 중 권한을 볼 수 없었다** —
  에이전트가 이유 없이 멈춘 것처럼 보인다(RLY-3-10 결함 D-8). ID 목록은 그대로 두었으므로 옛 필드만 읽는
  수신자는 §7 대로 새 필드를 무시하면 된다.
- 초기 로딩은 **스냅샷과 커서를 함께** 읽는다. `conversation.snapshot` 의 `seq` 가 곧 커서이고,
  구독은 `GET /…/events?after=<seq>` 로 그 다음부터 받는다. 스냅샷을 먼저 읽고 따로 구독하면 그
  사이의 이벤트가 유실된다.
- 받은 `seq` 에 공백이 생기면 유실이다. 재구독이 아니라 **스냅샷부터 다시 읽는다.**
- `generation` 이 바뀌면 `seq` 는 0 부터 다시 시작한다. 커서는 `(generation, seq)` 쌍으로 비교해야
  하며 `seq` 만 비교하면 세대 교체 때 과거 이벤트를 미래로 착각한다.
- 보관 기간이 지나 앞부분이 잘린 대화는 스냅샷의 `truncatedBeforeSeq` 로 누락 구간을 표시한다.
- `turns[]` 는 **모든 세대를 통틀어** 마지막 200개 이벤트로 만든다. 그보다 앞에 기록이 남아 있으면
  `historyBefore: { generation, seq }` 가 `turns[]` 를 만든 첫 이벤트를 가리키고, 브라우저는 그 앞 구간을
  `GET /…/history?generation=&seq=` 로 한 페이지씩 읽는다(IST-26). 처음까지 다 실렸으면 필드가 없다.
  `truncatedBeforeSeq` 는 현재 세대만의 표시라 이 용도로 쓸 수 없다. 페이지 경계에 걸친 턴은 양쪽에 같은
  `turnId` 로 나뉘어 실리고, 브라우저가 이어 붙인다.

---

## 5. 검증 순서 (수신자)

수신자(앱·브라우저 양쪽)는 **아래 순서 그대로** 검사한다. 순서가 곧 보안 속성이다.

| # | 검사 | 실패 시 |
|---|---|---|
| 1 | `protocolVersion` 이 내가 지원하는 값인가 | 거부. 협상 없이 평문으로 내려가지 않는다(§7) |
| 2 | `deploymentId` 가 **이 연결 세션에 묶인 값**과 같은가 | 거부. 요청 `Origin` 도 그 origin 과 정확히 같아야 한다(D8) |
| 3 | (명령만) `signature` 가 `CommandBinding` + `SHA-256(ciphertext)` 에 대해 검증되는가 | 거부 |
| 4 | `expiresAtMs` 가 아직 지나지 않았는가 (단조 시계 + 여유 시간) | 거부 |
| 5 | (명령만) `(deploymentId, commandId)` 가 이미 처리됐는가 | **거부가 아니라** 기록된 결과 반환 |
| 6a | `direction` 이 **수신자 자신의 역할**과 같은가 (앱은 `browser-to-device` 만, 브라우저는 `device-to-browser` 만) | 거부 |
| 6 | AEAD 로 `ciphertext` 를 연다 (키 = `keyGeneration`·`direction`, nonce = `direction‖seq`, AAD = 바깥 9필드) | 거부 |
| 7 | 안쪽 JSON 이 `type` 별 스키마에 맞는가. 프레임/바깥의 `commandId`·`clientRequestId`·`conversationId`·`generation` 과 안쪽 값이 일치하는가 | 거부 |
| 8 | `expectedRevision` 이 현재 `revision` 과 맞는가 | `command.rejected { code: "revision_conflict" }` |
| 9 | 소유권·범위: 대화 소유자, 조직 멤버십, 프로젝트·이슈 접근, 기기 할당, 워크스페이스 허용 목록, 권한 임대 만료, `generation` 일치 | 거부 |

### 6a — 방향은 발신자가 정하지 않는다

키는 방향별로 2개이고 양쪽이 **둘 다** 갖고 있다. 6번에서 키를 `envelope.direction` 으로 고르면
**발신자가 어느 키로 열릴지 고르는** 셈이 되고, 상대는 자기가 송신에 쓰는 키로 봉인된 프레임을
열게 된다. nonce 는 `u32(direction) ‖ u64(seq)` 이고 양쪽 송신 카운터는 서로 독립이므로 그때
`(k, tag‖seq)` 하나가 서로 다른 두 평문에 쓰인다 — GCM 에서는 평문 XOR 노출과 태그 위조다.
그래서 수신자는 **자기 역할을 고정**한다. 앱은 `crypto::frame::verify_and_open` 에
`Direction::BrowserToDevice` 를 넘기고(`transport/envelope.rs`), 브라우저는
`client.ts` 의 `openInner` 에서 `device-to-browser` 가 아닌 봉투를 거부한다.

### 상태 변경은 검증 뒤에

바깥 `seq` 카운터는 세션 상태다. 3번(서명)을 통과하지 못한 프레임이 그 값을 옮기면, 위조된
`seq = u64::MAX` 한 건으로 이후 모든 프레임이 `<= previous` 가 되어 세션이 영구히 막힌다.
그래서 라우트는 `peek_inbound_seq` 로 **묻고**, `verify_and_open` 이 `Ok` 를 돌려준 뒤에만
`commit_inbound_seq` 로 **확정**한다.

### 서명이 복호화보다 앞인 이유

서명 페이로드가 **평문이 아니라 `SHA-256(ciphertext)`** 을 덮기 때문에, 서명 검증에 복호화가
필요 없다(암호 결정문: "수신자가 복호화 전에 위조·바꿔치기 봉투를 거른다"). 이 순서에서 얻는 것:

1. **위조 봉투가 AEAD 에 닿지 않는다.** 중계 서버가 만들어 낸 봉투, 다른 대화의 암호문을 이 대화로
   옮겨 붙인 봉투는 서명 단계에서 끝난다. 세션 키를 쓰는 코드 경로에 도달하는 입력이 줄어든다.
2. **비용이 싼 검사가 먼저다.** 대량 위조 트래픽이 와도 AEAD 복호화 비용을 들이지 않는다.
3. **거부 사유가 정확해진다.** 서명 뒤에 복호화가 실패하면 그건 위조가 아니라 키 세대 불일치라는
   뜻이므로 재협상으로 대응할 수 있다. 순서를 뒤집으면 두 원인이 같은 "열리지 않음"으로 뭉개진다.

만료(4)와 중복 제거(5)가 복호화(6)보다 앞인 것도 같은 이유다 — 둘 다 서명이 덮는 값
(`expiresAtMs`·`commandId`)만 보면 되므로, 서명이 통과한 시점에 이미 신뢰할 수 있다.

---

## 6. 서버 중계 경계

서버는 **암호문 운반자**다. 봉투를 만들지도, 고치지도 않는다.

서버가 **검사하는** 것 (전부 바깥 필드와 HTTP 인증 문맥):

| 검사 | 근거 |
|---|---|
| `deploymentId` 가 자기 자신의 `relay.deploymentOrigin` 과 같은가 | 다른 배포의 암호문을 재전달하지 못한다(D8) |
| `protocolVersion` 이 `RELAY_PROTOCOL_VERSIONS` 에 있는가 | `api/src/config/relay.js` |
| 인증된 사용자가 이 대화·기기의 소유자인가 | 설계서 §7 "소유권을 HTTP 입력의 `orgId`·origin 주장만으로 결정하지 않는다" |
| 조직 멤버십과 프로젝트·이슈 접근 권한 | |
| `targetId`(기기 할당)가 그 사용자에게 등록된 살아 있는 기기인가, 회수되지 않았는가 | |
| `senderId`(브라우저 키)가 그 사용자의 승인된 키인가 | |
| 암호문 크기, 대기열 길이, 사용자별 연결 수·전송량·빈도 | 설계서 §7.4 |
| `expiresAtMs` 가 지난 봉투의 보관 만료 처리, 보관 기간(기본 30일) | |

서버가 **하지 않는** 것:

- 봉투를 생성하지 않는다. 서버가 만든 개인 트리거 작업은 브라우저 서명 명령으로 가장하지 않고
  앱이 기기 서명으로 직접 claim 하는 작업 큐를 쓴다(설계서 §7.3).
- 바깥 필드를 고치지 않는다. 9개 전부가 AAD 라 고치면 AEAD 가 열리지 않고, `deploymentId`·
  `conversationId`·`seq`·`expiresAtMs` 는 서명까지 걸려 있다. `targetId` 를 바꿔 다른 기기로 보내면
  그 기기의 세션 키로는 열리지 않는다.
- `ciphertext` 를 열지 못한다. 내용 검색·미리보기·명령 내용 검사는 단말에서 한다(설계서 §7.1).
- 전달 확인만으로 실행 성공·도구 승인을 표시하지 않는다.
- 로그·URL·분석·알림에 평문 업무 데이터나 키를 넣지 않는다.

### 6.1. 구현 확정 (RLY-4-2)

위 표는 계약이고, 아래는 서버가 **실제로 그렇게 구현되어 있다**는 기록이다. 진입점은
`api/src/services/relayService.js`(정책) · `api/src/repositories/{dynamo,postgres}/relayRepo.js`(저장) ·
`api/src/routes/agentRoutes.js`(경로)이며, 전부 `RELAY_AGENT_ENABLED` 뒤에 있다(D6).

**서버가 읽는 바깥 필드는 6개뿐이다.** 코드의 `OUTER_FIELDS` 상수가 그 목록이고, 읽는 곳은
명령 전송 경로 하나다.

| 필드 | 무엇에 쓰는가 | 어긋나면 |
|---|---|---|
| `deploymentId` | 이 배포의 `relayDeploymentOrigin()` 과 대조 (D8) | 400 `RELAY_DEPLOYMENT_MISMATCH` |
| `targetId` | 요청 본문의 `deviceId` 와 대조 → 대기열 선택 | 400 `RELAY_TARGET_MISMATCH` |
| `conversationId` | 경로의 대화 ID 와 대조 → 소유권 검사 | 400 `RELAY_CONVERSATION_MISMATCH` |
| `seq` | 메타데이터로 보관 (정수 검사만) | 400 `RELAY_INVALID_SEQ` |
| `expiresAtMs` | 보관 만료 판정. 본문에 함께 오면 값이 같아야 한다 | 400 `RELAY_EXPIRY_MISMATCH` |
| `protocolVersion` | `RELAY_PROTOCOL_VERSIONS` 포함 여부 | 400 `RELAY_PROTOCOL_UNSUPPORTED` |

`keyGeneration`·`senderId`·`direction`·`ciphertext`·`signature` 는 **읽지 않는다**. 보관하고 그대로
돌려준다.

**응답은 이벤트로만 오지 않는다.** `GET /api/agent/relay/conversations/:conversationId/commands/:commandId?deviceId=`
가 기기의 `ack` 에 실린 `resultEnvelope` 를 그대로 돌려준다. 이벤트 스트림이 **설계상 없는** 두 경우에
유일한 응답 경로다 — ① 대화에 묶이지 않은 제어 명령(`conversationId: "-"`, §2.3. 중계 세션이 가장 먼저
보내는 `capabilities.get` 이 여기다) ② 공유하지 않은 대화의 명령(서버에 이벤트·키 봉투가 하나도 없다).
`wait` 은 아직 응답이 없을 때만 대기한다. `state` 만 있고 `resultEnvelope` 가 `null` 이면 전달 보고일 뿐
실행 결과가 아니다.

**예약 대화 `-` 는 소유자를 두지 않는다.** 다른 대화 ID 는 처음 쓴 사람의 것이 되지만, `-` 는 조직 전체가
함께 쓰는 리터럴이라 같은 규칙을 적용하면 먼저 제어 명령을 보낸 한 사람이 `-` 를 소유하고 나머지 전원이
404 를 받는다. 그래서 `-` 는 바인딩하지 않고, 제어 명령의 권한은 **기기**로 판정한다(기기는 소유자 전용
이므로 잃는 것이 없다). 같은 이유로 `GET …/commands/:commandId` 도 대화가 아니라 `deviceId` 로 권한을
본다.

**봉투는 불투명한 문자열로 저장한다.** 서버는 봉투를 파싱하지 않는다 — `relayService.js` 와 두
`relayRepo.js` 에 JSON 파싱 호출이 없고, `api/test/relayQueue.test.js` 가 세 파일을 정적으로 검사해
그 부재를 단언한다. 브라우저는 위 6개 필드를 읽어야 하므로 봉투를 **JSON 객체로** 보내고(HTTP 본문
파서가 파싱한다), 기기는 이미 직렬화된 프레임을 갖고 있으므로 **문자열로** 보낸다. 어느 쪽이든
저장·반환은 문자열이고, 내부 이벤트의 실행 세대(`generation`, §4.1)는 암호문 안이라 서버가 읽을 수
없으므로 **기기가 선언하는 선택 메타데이터**(기본 0)다. 선언하지 않으면 유일성은 `(대화, seq, kind)` 가
된다. **`kind` 도 키의 일부다** — 스냅샷의 `seq` 는 그것이 덮는 마지막 이벤트 seq 이므로 스냅샷과 이벤트가
같은 `(generation, seq)` 를 정당하게 공유한다. 키에 없으면 한쪽이 다른 쪽을 조용히 덮어써 이벤트가 하나
사라진다. 서버는 값을 해석하지 않고(소문자 식별자면 무엇이든 받는다) 둘을 갈라 보관하고 그대로 돌려주며,
조회에서 `?kind=` 로 거를 수 있다(기록을 처음 불러오는 브라우저는 스냅샷만, 뒤따라가는 브라우저는 전부). 봉투 JSON 을 다시 직렬화해 보관하는 것은 무해하다 — AAD 는 JSON 텍스트가 아니라 §2.1 의 바이트
배치에서 다시 만들기 때문이다.

**브라우저 키 검사의 한계를 분명히 한다.** 명령 전송과 키 봉투 업로드는 요청에 담긴
`browserKeyId` 를 기기 레코드의 `browsers[]`(앱이 승인한 목록)와 대조하고, 없으면 403
`BROWSER_NOT_APPROVED` 다. **서버는 이것을 "그 키를 실제로 보유했다"는 증명으로 쓰지 않으며 그럴 수도
없다** — 서명 검증에 필요한 키를 서버는 갖지 않고, 갖지 않는 것이 설계(§7.2)다. 이 검사가 사는 것은
"인증된 소유자가 자기 앱이 승인하지 않은 키 이름으로 작업을 밀어 넣지 못한다"는 것뿐이다. 발신자
진위는 복호화하는 앱이 §5 의 순서로 판정한다.

**소유자 전용이고, 남의 것은 404 다.** 기기는 `ownerUserId` 로, 대화는 **처음 쓴 사람**으로
소유가 정해진다(서버에는 대화 테이블이 없으므로 첫 기록이 곧 소유 기록이다). 같은 조직의 다른
멤버에게도 404 이며(멤버십은 접근 권한이 아니다 — 설계서 §7.4), 다른 조직에서 같은 ID 를 대도 404 다.
기기 자격 증명은 URL 이 가리키는 기기와 서명한 기기가 같을 때만 통한다(기기 ID 는 인증 수단이 아니다).

**한도와 보관.** 사용자별 기기 4대 · 기기별 대기 명령 200건 · 봉투 256 KiB · 사용자별 보관 100 MiB ·
분당 600요청(모두 배포별 env). 초과는 429(`RELAY_DEVICE_LIMIT`·`RELAY_QUEUE_FULL`·`RELAY_RATE_LIMITED`,
`Retry-After` 포함) 또는 413(`RELAY_ENVELOPE_TOO_LARGE`·`RELAY_STORAGE_FULL`)이다. 보관은 기본 30일 —
DynamoDB 는 레코드의 TTL 속성, PostgreSQL 은 `relayService.purgeExpired()`(cron 또는 플랫폼 관리자용
`POST /api/agent/relay/purge`)가 집행한다. 공유 해제(`DELETE /api/agent/relay/conversations/:id`)는
이벤트·키 봉투·소유 기록을 즉시 지우고 백업 보존 기간을 응답에 담는다.

**로그에 봉투가 들어가지 않는다.** 서비스의 모든 로그는 허용 필드 화이트리스트를 통과하는 한 곳을
지나며, 테스트가 (i) 화이트리스트에 봉투성 키가 없음 (ii) 서비스에 그 경로 밖의 로거 호출이 없음
(iii) 암호문에 심은 표식이 실제 요청 중 어떤 로그 줄에도 나타나지 않음을 단언한다.

---

## 7. 버전 규칙

- **바이트 배치가 바뀌면 `protocolVersion` 을 올린다.** 전사본·AAD·nonce·서명 페이로드의 필드
  추가·삭제·순서 변경·타입 변경이 여기 해당한다. 암호 결정문의 "벡터 갱신 규칙"대로
  `cargo run --bin gen-vectors > ../vectors.json` 으로 벡터를 다시 만들고 양쪽 테스트를 돌린다.
  벡터 diff 가 없으면 배치가 바뀌지 않은 것이다.
- 안쪽 메시지에 **선택 필드를 더하는 것**은 버전을 올리지 않는다. 수신자는 모르는 필드를 무시한다.
  다만 `type` 추가, 필수 필드 추가, 기존 필드의 의미 변경은 올린다.
- 양쪽은 지원 버전을 **목록으로 광고**한다 — 앱은 `capabilities.get` 응답의
  `protocolVersions: [1]`, 서버는 `/api/agent/manifest` 의 `relay.protocolVersions`
  (`api/src/config/relay.js` 의 `RELAY_PROTOCOL_VERSIONS`).
- 브라우저와 앱은 **교집합의 최대값**을 고른다. 교집합이 비면 **연결하지 않는다.** 이유와 각자의
  버전을 화면에 표시하고 업데이트를 안내한다.
- **평문으로 내려가지 않는다.** 버전 불일치·구버전 상대·네트워크 오류 어느 경우에도 업무 데이터를
  암호화 없이 보내지 않는다(설계서 §7.3 "구버전 앱·브라우저나 네트워크 오류 때문에 평문 모드로
  내려가지 않는다"). 인증된 암호화가 성립하지 않으면 기능을 중단하고 사유를 표시한다.
- 버전 낮추기 협상도 없다. 상대가 낮은 버전만 광고하면 그 버전으로 **연결 자체를 거절**하거나,
  그 버전을 아직 지원하는 경우에만 그 버전으로 붙는다. 협상 메시지 자체는 암호화 밖에 있으므로
  "상대가 v1 밖에 못 한다더라"는 주장만으로 보호 수준을 낮추면 다운그레이드 공격이 된다.

## 8. 루프백 읽기 경로의 응답 본문 (RLY-2-7 확정)

읽기 경로(`GET`)의 응답은 **봉투 하나**이고, 그 평문은 이벤트가 아니라 결과 객체다. 쓰기 경로(`POST`)의 응답 평문은 §4 의
`command.*` 이벤트 그대로다. 세션에 묶인 모든 요청은 `X-Relay-Session` 헤더를 가진다.

| 경로 | 평문 |
|---|---|
| `GET /v1/capabilities` | `{ protocolVersions, appVersion, features: { <feature>: "direct" \| "native" \| "unsupported" }, deploymentId, deviceId }` |
| `GET /v1/workspaces` | `{ workspaces: [ { workspaceId, orgId, projectPrefix, defaultRunnerId, defaultModel, hasRoot, registeredAt } ] }` — `workspace.list` 과 같은 본문(RLY-3-2). 경로는 실리지 않는다 |
| `GET /v1/conversations` | `{ conversations: [ { conversationId, kind, projectId, issueCode, revision, generation, updatedAt, orgId, workspaceId, runnerId, model, mode, title, state } ] }` |
| `GET /v1/conversations/:id` | `{ snapshot: <conversation.snapshot 이벤트>, cursor }` — `cursor: -1` 은 기록 없음 |
| `GET /v1/conversations/:id/events?after=<seq>[&wait=<초>]` | `{ events: [ <이벤트>… ], cursor, generation }` — 최대 25초 롱폴, 없으면 `events: []`. `after` 생략 또는 `-1` 은 처음부터. `wait`(RLY-5-125)는 기다림을 줄인다 — `0` 은 즉시 답, 생략·해석 불가는 25초, 25초보다 길게는 안 된다. 브라우저는 이 루프백에 HTTP/1.1 연결을 6개만 열므로, 이벤트가 올 만한 대화(이름으로 지켜보는 창·실행 중·방금 명령을 보낸 대화)만 최대 3개까지 붙잡고 나머지는 `wait=0` 으로 묻는다 |
| `GET /v1/ws` (WebSocket) | 위 이벤트 페이지를 연결 하나로 — §8.1 |
| `GET /v1/conversations/:id/history?generation=<g>&seq=<s>` | `{ turns: [ <turns[] 와 같은 모양>… ], before }` — `(g, s)` 앞의 200개 이벤트로 만든 턴(IST-26). `before` 는 그다음 페이지의 커서, 처음에 닿으면 `null`. 커서를 빼면 마지막 페이지 |
| `POST /v1/conversations/:id/commands` | 기록된 `command.accepted \| rejected \| completed` |
| `POST /v1/conversations/:id/attachments` | 위와 같음. **`attachment.put` 전용 경로**(RLY-3-5) — 본문 상한만 1 MiB 이고 다른 명령이 오면 거부한다 |
| `POST /v1/conversations/:id/permissions/:permissionId/respond` | 위와 같음 |
| `GET /v1/commands/:commandId` | `{ commandId, state: "unknown" \| "accepted" \| "done" \| "unverified", conversationId?, event }` — 그 명령이 어떻게 됐는지. `event` 는 기록된 `command.completed \| rejected` 이고, 결과가 아직 없으면(`unknown`·`accepted`) `null` (RLY-5-1) |

`GET /v1/commands/:commandId` 는 **수신 확인이 유실됐을 때만** 쓴다(설계서 §2 — "수신 확인이 사라졌으면 명령
상태를 먼저 조회하고, 재전송하더라도 같은 명령 ID를 사용한다"). 중계 경로에는 같은 질문을 하는
`GET …/commands/:commandId?deviceId=` 가 RLY-4-2 부터 있었고, 이 경로는 그 루프백 쌍둥이다 — 두 경로가 같은
질문에 답할 수 있어야 브라우저가 규칙을 한 벌만 갖는다.

배포 서버 안에서 **어느 브라우저가 보낸 명령인지는 따지지 않는다.** 이것은 빠뜨린 것이 아니라 정한 것이다 —
명령 ID 는 base64url 22자의 난수이고, 옆에 있는 대화 읽기 경로들이 이미 그 배포 서버가 승인한 아무 세션에나
답한다. 여기서만 브라우저 단위로 좁히면 옆 경로가 사양하는 기밀성을 이 경로만 흉내 내는 셈이 된다. 나중에 다른
이유로 `commands` 에 `browser_key_id` 열이 생기더라도, 이 경로가 그것을 안 보는 것은 결함이 아니다.

이 경로는 **아무것도 예약하지 않는다.** §5 5단계의 `(deploymentId, commandId)` 예약은 진짜 전달만 하고, 조회가
행을 만들면 뒤이어 도착한 진짜 전달이 그 행 때문에 `unverified_after_restart` 로 거부된다. `state` 네 가지는
§3.4 의 세 가지 답에 "행이 없다" 를 더한 것이고, `accepted`(이 앱이 지금 실행 중)에는 결과가 없으므로 `event`
는 `null` 이다 — 승인(`command.accepted`)을 결과로 돌려주면 도는 턴이 끝난 것으로 그려진다.

업로드 경로가 따로 있는 이유는 **본문 상한**뿐이다. 명령의 `type` 은 암호문 안에 있어서 본문을 읽기 전에는 알 수
없으므로, `/commands` 의 상한을 올리면 모든 명령의 상한을 올리는 것이 된다(설계서 §6 의 크기 검사). 그래서 파일
조각만 받는 경로를 따로 두고 그 경로에서만 1 MiB 를 허용하며, 그 경로에 `attachment.put` 이 아닌 명령이 오면
서명·봉인이 모두 맞아도 거부한다. 프레임·서명·중복 제거·소유권 검사는 `/commands` 와 완전히 같다.

다른 배포 서버의 대화 ID 는 `GET` 세 경로에서 404, `POST …/commands` 에서는 기록 가능한 `command.rejected { code: "scope" }` 다
(`conversation.start` 가 아직 없는 대화 ID 를 정당하게 쓰기 때문에 사전 404 를 둘 수 없다).

거부 코드(현재 앱이 쓰는 것): `revision_conflict` · `stale_generation` · `lease_inactive` · `paused` · `unverified_after_restart` · `scope` ·
`not_routed_yet` · `storage_full` · `permission_already_decided` · `permission_not_found` · `permission_request_mismatch` ·
`permission_option_unknown` · `permission_expired` · `workspace_not_found` · `native_confirm_required` ·
`task_not_allowed` · `branch_name_invalid` · `path_outside_workspace` · `job_not_found` ·
`native_denied` · `secret_store_unavailable` · `runner_not_found` ·
`attachment_limit` · `attachment_checksum_mismatch` · `attachment_not_found` · `target_mismatch`.

마지막 셋은 RLY-3-1 이 더한 것이고, 앞의 둘은 서로 다른 사실이다 — `native_confirm_required` 는
**물어볼 사람이 없었다**(대상 컴퓨터로 가면 답이 나온다), `native_denied` 는 **물었고 거절당했다**
(같은 요청을 다시 보내도 같은 답이다). `secret_store_unavailable` 은 보호 저장소가 비밀 값을 받지
않아 **아무것도 쓰지 않았다**는 뜻이다(설계서 §7.2 — 평문 대체 없음).
`target_mismatch`(RLY-5-7)는 **중계 경로에서만** 쓰이고 봉투로 나가지 않는다 — 프레임의 바깥 `targetId` 또는
서명이 덮는 `targetDeviceId` 가 이 앱의 `deviceId` 가 아니라는 뜻이고, 이 경우 앱은 답을 봉인하지 않고
`state:"rejected"` 만 ack 한다(`relay_routing_mismatch`·`no_session_key` 와 같은 자리). 다른 기기를 겨냥한
프레임은 기록 키가 달라 어차피 AEAD 에서 떨어지지만, 거부의 근거를 키 배치가 아니라 검사로 적어 두는 줄이다.

### 8.1. 이벤트 소켓 — `GET /v1/ws` (루프백 전용)

`…/events?after=` 롱폴을 **연결 하나로 옮긴 것**이다. 대화마다 롱폴 루프를 돌리면 브라우저가 루프백에 여는 HTTP/1.1
연결 6개를 다 쓰거나(그래서 RLY-5-125 가 붙잡는 폴을 3개로 제한했다) 나머지 대화를 `wait=0` 으로 계속 묻게 된다.
소켓 하나가 탭의 모든 대화 이벤트를 나르고 HTTP 연결은 하나도 붙잡지 않는다. **전달되는 내용은 바뀌지 않는다.**

- **인증**: 브라우저는 WebSocket 에 헤더를 못 붙이므로 세션 ID 를 `Sec-WebSocket-Protocol` 에
  `relay.v1, relay-session.<sessionId>` 로 싣는다. 앱은 그 값을 `X-Relay-Session` 으로 옮겨 **다른 경로와 같은 가드**
  (Host·Origin·D8 세션 바인딩·폐기·속도·일시정지)를 업그레이드 전에 돌리고, 통과하면 `relay.v1` 을 골라 101 로 답한다.
  URL 에 세션을 싣지 않는 것은 로그·방문 기록에 남지 않게 하려는 것이다.
- **브라우저 → 앱**: `{ "type": "pull", "conversationId", "after": <seq> }` · `{ "type": "cancel", "conversationId" }`.
  같은 대화의 두 번째 `pull` 은 첫 번째를 대체한다. 그 밖의 메시지는 `error 400 bad-message`, 메시지 상한 8 KiB.
- **앱 → 브라우저**: `pull` 하나에 정확히 하나 —
  `{ "type": "events", "conversationId", "envelope": <봉투> }`. 봉투의 평문은 `…/events?after=` 와 **같은**
  `{ events, cursor, generation }` 이고 같은 세션 키·같은 송신 `seq` 카운터로 봉인된다. 커서 뒤에 무엇이 있으면 즉시,
  없으면 롱폴 대기(25초) 뒤 `events: []` 로 답한다(§4.3 — 빈 페이지가 세대 교체를 알리는 수단이다). 브라우저는 받은
  커서로 다시 `pull` 한다.
- **오류**: `{ "type": "error", "conversationId", "status", "reason" }` — HTTP 경로와 같은 상태값
  (`404 unknown-conversation`, `503 storage-unavailable`, 한 소켓에 `pull` 이 256개를 넘으면 `429 too-many-pulls`).
- **수명**: 소켓은 연결을 연 요청보다 오래 살므로, 앱은 롱폴 주기(25초)마다 세션·브라우저 승인·일시정지를 다시 확인하고
  핑을 보낸다. 실패하면 닫는다 — `4401` 세션 종료, `4403` 브라우저 키 폐기, `4503` 연결 일시정지.
- **브라우저 쪽 규칙**: 소켓은 **최적화이지 필수가 아니다.** 열 수 없거나(업그레이드 거부·브라우저 차단·구버전 앱),
  `pull` 중에 닫히거나, 40초 동안 답이 없으면 그 `pull` 은 HTTP 롱폴로 다시 묻고 다음 `pull` 때 다시 연결한다(실패가
  이어지면 1초부터 60초까지 늘려 가며 기다린다). 세션이 바뀌면 옛 소켓을 닫고 새 세션으로 연다. 명령(`POST`)은 소켓으로
  보내지 않는다 — 수신 확인과 유실 복구가 요청·응답에 묶여 있다. 중계(서버 경유) 경로에는 소켓이 없다.

#### 6.1.1. 브라우저 명령의 `envelope` 필드는 프레임 전체다 (2026-09-12 확정)

`POST /relay/conversations/:id/commands` 의 `envelope` 는 §2.2 의 명령 프레임 `{ binding, envelope }` 전체다. 서명이 덮는
`clientRequestId`·`targetDeviceId`·`generation` 은 바깥 봉투에도 암호문에도 없으므로 `binding` 이 함께 실려야 앱이 서명을
검증할 수 있다. 서버는 라우팅 필드(§6.1 여섯 개)를 `envelope.envelope` 에서 읽고, 이벤트·결과처럼 바깥 봉투만 오는 경우에는
객체 자체에서 읽는다. 앱은 저장된 문자열을 `Frame` 으로 파싱한다.
