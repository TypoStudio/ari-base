`GET /v1/capabilities` 의 **기능표**다. 봉투 메시지가 아니므로 상위 `fixtures/` 가 아니라 이 하위 디렉터리에 둔다
(`check-fixtures.mjs` 와 Rust 계약 테스트는 `fixtures/` 바로 아래 `*.json` 을 전부 `{ outer, inner }` 로 읽는다).

**정본은 `app/src-tauri/src/base/capabilities.rs` 의 `capabilities()` 이고, 이 파일은 그 함수가 쓴다.**
재생성은 의도적으로만:

```
cd app/src-tauri && RELAY_REGEN_FIXTURES=1 cargo test capabilities
```

환경변수 없이 돌리면 **비교만 하고 어긋나면 실패**한다. 기능 하나를 `direct` 로 바꾸는 것은 페이지에게
"이 버튼을 그려도 된다"고 말하는 것이므로, 같은 커밋에서 이 파일이 함께 바뀌어야 한다.

v2 의 행은 12개다. 표에 없는 행은 그 빌드에 그 모듈이 없다는 뜻이다 — 나중에 돌아오는 모듈(`jobs`·`git` 등)은
자기 행을 더한다. `instructions` 는 P3 에서 `unsupported` 다: `conversation.start.instructions` 를 받아 봉인해
두지만 아직 러너에 적용하지 않는다(P4 가 적용하고 이 행을 바꾼다).

## 양쪽이 읽는다

- Rust `app/src-tauri/src/base/capabilities.rs` — 위 테스트가 `capabilities()` 와 대조한다.
- TS `packages/agent-client/src/transport/LocalRelayTransport.test.ts` — 앱 대역
  (`packages/agent-client/src/relay/deviceDouble.ts`)의 `capabilitiesBody()` 를 이 표와 대조한다.

손으로 두 번 적은 표는 어긋나는 쪽이 정상이므로, 한쪽만 고치면 테스트가 깨진다.

`appVersion` 과 `protocolVersions` 는 담지 않는다 — 전자는 릴리스마다 바뀌고 후자는 Rust 의 버전 테스트가 본다.
