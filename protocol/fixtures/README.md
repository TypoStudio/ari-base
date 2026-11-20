각 파일은 에이전트 프로토콜 v2 메시지 1건의 스키마 예시다 — `outer` 는 평문으로 오가는 봉투 메타데이터(= AAD 필드), `inner` 는 읽기 편하도록 **평문으로 적어 둔** 봉투 속 메시지이며 실제 암호문 샘플이 아니다. 필드 의미는 [`../README.md`](../README.md).

Rust `app/src-tauri/src/base/runtime/protocol.rs` 와 TS `packages/agent-client/src/relay/protocol.ts` 의 테스트는 이 디렉터리의 **모든 파일을 빠짐없이 파싱**해야 하며, 새 메시지 유형을 더하면 fixture 도 같이 추가한다. 최상위는 유형당 한 파일 — 명령 33개, 이벤트 13개.

`variants/` 는 최상위에 이미 fixture 가 있는 유형의 **두 번째 예시**(선택 필드를 비우거나 채운 모양)다. 최상위는 유형당 한 파일이고
읽는 쪽이 모두 그것을 세므로 여기에 둔다. 이름은 `<type>.<보여 주는 것>.json`, 검사기와 Rust 왕복 테스트가 읽는다.

검사: `yarn check-fixtures` (= `node protocol/check-fixtures.mjs`)
