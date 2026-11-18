기록 키·수신자별 키 봉투 벡터다 — RLY-4-4, 조건 **C4**. 릴레이 프로토콜 v1 **봉투 메시지가 아니므로** 상위 `fixtures/` 가 아니라 이 하위 디렉터리에 둔다. `check-fixtures.mjs` 와 Rust `protocol.rs` 의 fixture 계약 테스트는 `fixtures/` 바로 아래 `*.json` 만 읽으므로 이 파일들은 그 검사 대상이 아니다.

설계서 §7.2: **통신용 세션 키와 보관 기록용 키는 분리한다.** 서버에 보관하는 대화는 `(대화, 키 세대)` 마다 앱이 만든 32바이트 난수로 봉인하고, 그 키를 승인된 브라우저의 **검증된** 키에만 봉투로 암호화해 전달하며, 봉투 전체를 앱 신원 키로 서명해 수신자가 검증한다.

## `key-envelope.json` — 봉투 하나

| 필드 | 뜻 |
|---|---|
| `deploymentId`·`browserKeyId` | **봉투에 없는** 두 값. 수신자가 자기 것으로 채운다 — AAD 와 서명에는 들어 있으므로 다른 배포·다른 브라우저 경로로 재전달하면 열리지 않는다(D8) |
| `recordKey` | 봉투 안에 든 기록 키의 평문(base64url). 벡터 검증용이며 실제로는 어디에도 이렇게 놓이지 않는다 |
| `appIdentityPrivateJwk`·`appIdentityPublicJwk` | 봉투를 서명한 앱 신원 키(ECDSA) |
| `appAgreementPrivateJwk` | 봉투를 감싼 앱 합의 키(ECDH). 신원 키와 **다른 키다** — 한 스칼라를 서명과 키합의에 겸용하지 않는다 |
| `browserIdentityPublicJwk` | 앱이 승인한 브라우저 서명 키. 합의 키 주장을 검증하는 키 |
| `browserAgreementPrivateJwk`·`browserAgreementPublicJwk` | 브라우저가 봉투를 여는 장기 ECDH 키. 세션 합의 키가 아니다(아래) |
| `envelope` | 실제 봉투. `nonce` 는 벡터 재현을 위해 고정값이며, 운영에서는 매번 난수다 |

봉투 조립:

```
aad     = "SITKRELAY-RECENV-v1" ‖ u8(protocolVersion) ‖ lp(deploymentId) ‖ lp(conversationId)
          ‖ u32(keyGeneration) ‖ lp(browserKeyId) ‖ lp(appAgreePub SEC1) ‖ lp(browserAgreePub SEC1)
salt    = SHA-256("SITKRELAY-RECWRAP-v1" ‖ 위와 같은 6개 필드)
wrapKey = HKDF-SHA256(salt, ikm = ECDH(appAgree, browserAgree), info = "SITKRELAY-RECWRAP-v1", 32B)
ct      = AES-256-GCM(wrapKey, nonce 12B, aad, recordKey)        # 32 + 16 = 48바이트
sig     = ECDSA-P256-SHA256(appIdentity, aad ‖ lp(nonce) ‖ lp(ct))
```

서명이 기록 키가 아니라 **암호문**을 덮는 이유는 명령 서명과 같다 — 수신자가 봉투를 열기 전에 위조본을 거르므로, 위조된 봉투는 wrap 키를 유도하는 데까지 가지 않는다.

## `sealed-records.json` — 그 키로 열리는 기록

같은 `seq` 의 **이벤트와 스냅샷 한 쌍**이다. 이 조합이 벡터에 있는 이유가 있다: nonce 는 `u32(종류 태그) ‖ u64(seq)` 이고 종류가 태그를 고른다(이벤트 3, 스냅샷 4). 종류를 AAD 에만 넣었다면 같은 `seq` 의 두 기록이 한 키에서 nonce 를 공유했을 것이고, **AAD 는 nonce 를 분리하지 못한다**. 1·2 는 세션 방향이 쓰므로 이 층은 3부터 시작한다.

세션 nonce 와 겹치지 않는 근거는 태그가 아니라 **키가 다르다는 것**이다. 기록 키는 OS CSPRNG 32바이트이고 세션 키는 핸드셰이크 전사본에 대한 HKDF 출력이라, 한쪽이 다른 쪽을 만들어 내는 입력이 없다. AES-GCM 의 요구는 키마다이지 nonce 값마다가 아니다.

```
aad   = "SITKRELAY-REC-v1" ‖ u8(protocolVersion) ‖ lp(deploymentId) ‖ lp(conversationId)
        ‖ u32(keyGeneration) ‖ u64(seq) ‖ lp(kind)
nonce = u32(kind == event ? 3 : 4) ‖ u64(seq)
ct    = AES-256-GCM(recordKey, nonce, aad, plaintext)
```

`commandKeys` 는 RLY-4-5 의 이음매다. 중계 경로에는 루프백 핸드셰이크가 없어 세션 키가 없으므로, 명령은 기록 키에서 **유도한** 키 쌍으로 다닌다.

```
salt = SHA-256("SITKRELAY-RECCMD-v1" ‖ lp(deploymentId) ‖ lp(conversationId) ‖ u32(keyGeneration))
k    = HKDF-SHA256(salt, ikm = recordKey, info = "SITKRELAY-KEY-v1:device-to-browser" | ":browser-to-device", 32B)
```

세 번째 nonce 태그를 더하지 않고 **키를 유도한** 이유: 명령은 §2.1 의 평범한 봉투이고 그 nonce 는 이미 `u32(1|2) ‖ u64(seq)` 다. 기록 키로 명령까지 봉인하면 한 키 아래에 서로 독립인 두 카운터가 생기는데, 그것이 RLY-4-1 결함 1 의 모양 그대로다. HKDF 확장 한 번으로 다른 키가 되므로 봉투 배치·`direction` 값·`parseFixture`·`protocolVersion` 이 전부 그대로다. 부수 효과가 하나 있고 바람직하다 — salt 가 세대를 묶으므로 **명령 키도 세대와 함께 교체**되고, 회수된 브라우저는 읽기만이 아니라 보내기도 잃는다.

## 브라우저의 장기 합의 키에 대하여

`browserAgreementPrivateJwk` 는 RLY-4-1 결함 6 이 없앤 **세션** 합의 키가 아니다. 결함 6 은 흐르는 트래픽 이야기이고 거기서 임시성은 공짜다. 기록 키는 **서버에 놓인 것**을 보호하고, 설계서 §7.2 는 승인된 브라우저가 새로고침 뒤에도 읽을 수 있기를 요구한다 — 핸드셰이크마다 새로 만드는 키에 감싼 기록 키는 핸드셰이크가 끝나는 순간 못 읽으며, 그건 전방향 안전성이 아니라 데이터를 잃는 것이다. 정직한 서술은 **전송에는 전방향 안전성, 저장된 기록 접근에는 없음**이고, 피해를 제한하는 것은 임시성이 아니라 **회수 시 세대 교체**다.

## 재생성

봉인 대상을 의도적으로 바꿀 때만:

```
cd desktop/src-tauri && RELAY_REGEN_FIXTURES=1 cargo test --test record_keys
```

**양쪽이 이 파일을 읽는다** — Rust `desktop/src-tauri/tests/record_keys.rs`, 브라우저 `web/src/agent/relay/crypto/records.test.ts`. Rust 의 ECDSA 는 RFC 6979 결정적이라 같은 입력이면 같은 서명이 나오고, 봉투의 nonce 는 벡터에서 고정이므로 파일 전체가 바이트 단위로 재현된다. 브라우저의 ECDSA 는 난수 `k` 라 같은 서명을 만들지 못하므로 브라우저 쪽은 **검증과 복호화만** 한다.
