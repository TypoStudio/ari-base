기기 자격 증명(`Authorization: Relay-Device …`) 서명 벡터다 — RLY-2-11. 릴레이 프로토콜 v1 **봉투 메시지가 아니므로** 상위 `fixtures/` 가 아니라 이 하위 디렉터리에 둔다. `check-fixtures.mjs` 와 Rust `protocol.rs` 의 fixture 계약 테스트는 `fixtures/` 바로 아래 `*.json` 만 읽으므로 이 파일들은 그 검사 대상이 아니다.

한 파일이 한 요청의 서명 1건이다.

라벨은 **v2** 다 — RLY-4-1 검토의 결함 5 로 본문 해시(`lp(sha256(body))`)를 페이로드에 더하면서
`SITKRELAY-DEVAUTH-v1` → `v2` 로 올렸다. 본문을 덮지 않던 v1 헤더가 새 검증기에서 통과하지 못하게
하려면 라벨을 같이 바꿀 수밖에 없다(협상은 없다 — 앱과 배포 서버는 같이 릴리스된다).

| 필드 | 뜻 |
|---|---|
| `deploymentOrigin`·`deviceId`·`tsMs`·`method`·`path` | 서명 대상 5개 필드 |
| `body` | 서명이 덮는 요청 본문 바이트(UTF-8 문자열로 기록). 본문 없는 요청은 빈 문자열이고, 그때도 `sha256("")` 가 페이로드에 들어간다 |
| `payloadHex` | `"SITKRELAY-DEVAUTH-v2" ‖ lp(…) × 5 ‖ lp(sha256(body))` 의 바이트. `lp` 는 u16 big-endian 길이 ‖ 내용 |
| `privateJwk`·`publicJwk` | 이 파일 전용으로 만든 P-256 키. 비밀 키를 같이 두는 건 양쪽이 벡터를 다시 만들 수 있게 하기 위해서다 |
| `authorization` | 완성된 헤더 값 `Relay-Device <deviceId>.<tsMs>.<sig>`. `sig` 는 ECDSA P-256/SHA-256 r‖s(64바이트) base64url |

**양쪽이 이 파일을 읽는다** — Rust `desktop/src-tauri/tests/lease.rs`(헤더를 다시 만들어 문자열 일치), api `api/test/relayLease.test.js`(페이로드 바이트 일치 + 서명 검증). 한쪽만 고치면 테스트가 깨진다.

서명 대상을 의도적으로 바꿀 때만 재생성한다:

```
cd desktop/src-tauri && RELAY_REGEN_FIXTURES=1 cargo test --test lease
```

Rust 서명은 RFC 6979 결정적 서명이라 같은 입력이면 같은 바이트가 나온다. Node 의 ECDSA 는 난수라 같은 서명을 재현하지 못하므로, api 쪽은 **검증만** 한다.
