확인 코드(SAS) 벡터다 — RLY-4-4, 조건 **C3**. 릴레이 프로토콜 v1 **봉투 메시지가 아니므로** 상위 `fixtures/` 가 아니라 이 하위 디렉터리에 둔다. `check-fixtures.mjs` 와 Rust `protocol.rs` 의 fixture 계약 테스트는 `fixtures/` 바로 아래 `*.json` 만 읽으므로 이 파일들은 그 검사 대상이 아니다.

한 파일이 한 확인 코드다.

**서버가 코드를 뽑지 않는다.** RLY-4-1 검토의 결함 3 까지는 배포 서버가 난수 6자리를 만들어 양쪽에 같은 값을 내려보냈고, 그래서 서버가 브라우저 공개 키를 바꿔치기해도 사용자에게 보이는 두 코드는 여전히 같았다. 이제 코드는 **양쪽 공개 키에서 유도**되므로, 앱 화면의 숫자는 앱이 신뢰하려는 키의 함수이고 브라우저 화면의 숫자는 브라우저가 실제로 가진 키의 함수다. 둘이 같다는 것은 아무것도 바뀌지 않았다는 뜻이다(설계서 §7.2).

```
SAS = SHA-256("SITKRELAY-SAS-v1" ‖ lp(deploymentId) ‖ lp(pairingId) ‖ lp(browserPub SEC1) ‖ lp(devicePub SEC1))
      → 앞 4바이트 big-endian u32 mod 10^6, 6자리 zero padding
```

`lp` 는 u16 big-endian 길이 ‖ 내용이고, SEC1 은 비압축 65바이트다. 두 키 자리는 **교환되지 않는다** — 브라우저가 먼저, 기기가 나중이다.

| 필드 | 뜻 |
|---|---|
| `deploymentId`·`pairingId` | 코드가 묶이는 두 개의 범위 필드(D8) |
| `browserPrivateJwk`·`browserPublicJwk` | 브라우저 서명 키. 개인 키를 같이 두는 건 양쪽이 벡터를 다시 만들 수 있게 하기 위해서다 — 이 파일 전용이고 아무것도 보호하지 않는다 |
| `devicePrivateJwk`·`devicePublicJwk` | 앱의 기기 신원 키. 같은 이유로 개인 키 포함 |
| `confirmCode` | 사용자가 두 화면에서 비교하는 6자리 |
| `browserFingerprint`·`deviceFingerprint` | `SHA-256(SEC1)` 의 base64url 앞 8자. 코드가 다를 때 **어느 쪽 키가 다른지**를 사용자가 말할 수 있게 하는 값이라 두 화면에 같이 띄운다 |

세 케이스가 있고, 가운데가 이 벡터의 존재 이유다.

| 파일 | 확인하는 것 |
|---|---|
| `sas-baseline.json` | 기준값 |
| `sas-substituted-browser-key.json` | 같은 페어링·같은 기기에 **브라우저 키만 다른** 경우. 코드가 달라야 한다 — 사용자가 비교에 실패하는 바로 그 상황 |
| `sas-other-deployment.json` | 다른 배포 서버. 한 서버의 코드가 다른 서버에서 재사용되지 않는다(D8) |

**양쪽이 이 파일을 읽는다** — Rust `desktop/src-tauri/tests/record_keys.rs`(코드를 다시 만들어 문자열 일치), 브라우저 `web/src/agent/relay/crypto/records.test.ts`(`sasCode`·`keyFingerprint` 로 같은 값 재현). 한쪽만 고치면 테스트가 깨진다.

유도 대상을 의도적으로 바꿀 때만 재생성한다:

```
cd desktop/src-tauri && RELAY_REGEN_FIXTURES=1 cargo test --test record_keys
```

코드는 해시 절단이라 결정적이다 — 서명이 아니므로 Rust 와 브라우저가 같은 바이트를 낸다.
