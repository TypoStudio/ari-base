`GET /v1/capabilities` 의 **기능표**다 — RLY-3-11. 봉투 메시지가 아니므로 `fixtures/devauth/` 와 같은
이유로 상위 `fixtures/` 가 아니라 이 하위 디렉터리에 둔다(`check-fixtures.mjs` 와 Rust 계약 테스트는
`fixtures/` 바로 아래 `*.json` 을 전부 `{ outer, inner }` 로 읽는다).

**정본은 `desktop/src-tauri/src/capabilities.rs` 의 `capabilities()` 이고, 이 파일은 그 함수가 쓴다.**
재생성은 의도적으로만:

```
cd desktop/src-tauri && RELAY_REGEN_FIXTURES=1 cargo test -p simple-issue-tracker-relay capabilities
```

환경변수 없이 돌리면 **비교만 하고 어긋나면 실패**한다. 기능 하나를 `direct` 로 바꾸는 것은 브라우저에게
"이 버튼을 그려도 된다"고 말하는 것이므로, 같은 커밋에서 이 파일이 함께 바뀌어야 한다.

## 양쪽이 읽는다

- Rust `src/capabilities.rs` — 위 테스트가 `capabilities()` 와 대조한다.
- 웹 `web/src/agent/transport/LocalRelayTransport.test.ts` — 릴레이 대역
  (`web/src/agent/relay/deviceDouble.ts`)의 `capabilitiesBody()` 를 이 표와 대조한다.

두 번째가 이 파일이 생긴 이유다. RLY-3-10 검증(결함 D-2)이 대역의 기능표가 실앱과 **여섯 키에서** 달랐고
그래서 `expect(supports('projects')).toBe('unsupported')` 가 통과했다는 것을 찾아냈다 — 실앱은
`projects: direct` 를 답하는데 웹 구현 셋은 전부 던지고 있었다. 손으로 두 번 적은 표는 어긋나는 쪽이
정상이므로, 이제 한쪽만 고치면 테스트가 깨진다.

`appVersion` 과 `protocolVersions` 는 담지 않는다 — 전자는 릴리스마다 바뀌고 후자는
`the_declared_protocol_version_is_the_one_the_transport_speaks` 가 본다.
