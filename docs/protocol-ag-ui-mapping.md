# 에이전트 프로토콜 v2 ↔ AG-UI 대응표

작성 2026-11-18 · 우리 쪽: [`protocol/README.md`](../protocol/README.md)(`protocolVersion: 2`) · AG-UI 쪽: 1.0 명세
(스키마 `$id` 가 `https://ag-ui.com/spec/1.0/schema.json`, `RUN_STARTED.protocolVersion` 의 예가 `"1.0"`).

이 문서는 **대응표일 뿐 채택이 아니다.** 아리베이스는 자기 봉투 프로토콜을 유지하고(설계서 정해진 것), AG-UI 의 이벤트·
입력 형식은 넣지 않으며 코드도 바꾸지 않는다. 표는 나중에 누군가 AG-UI 소비자(예: AG-UI 를 말하는 화면 라이브러리)와
우리 앱 사이에 변환 계층을 둘 때 무엇이 그대로 옮겨지고 무엇이 잃어지는지를 적는다. 변환 규칙은 그 계층이 따를 제안이다.

## 읽은 문서

같은 날 읽었다. 근거 열은 아래 약칭을 쓴다. `R§n` 은 [`../protocol/README.md`](../protocol/README.md) 의 절이다 —
[§2 봉투](../protocol/README.md#2-봉투) · [§3.2 명령](../protocol/README.md#32-명령-목록-33) ·
[§4.2 이벤트](../protocol/README.md#42-목록-13) · [§4.3 스냅샷·커서](../protocol/README.md#43-순번과-스냅샷커서) ·
[§5 검증 순서](../protocol/README.md#5-검증-순서-수신자) · [§8 읽기 경로](../protocol/README.md#8-루프백-읽기-경로의-응답-본문).

| 약칭 | 주소 |
|---|---|
| `A:model` | https://docs.ag-ui.com/spec/1.0/basic/index.md (이벤트 모델 — `EventType` 31개) |
| `A:schema` | https://docs.ag-ui.com/spec/1.0/schema.md · https://docs.ag-ui.com/spec/1.0/schema.json |
| `A:life` | https://docs.ag-ui.com/spec/1.0/events/lifecycle.md |
| `A:ir` | https://docs.ag-ui.com/spec/1.0/basic/patterns/interrupt-resume.md · https://docs.ag-ui.com/concepts/interrupts |
| `A:rsn` | https://docs.ag-ui.com/spec/1.0/events/reasoning.md |
| `A:sub` | https://docs.ag-ui.com/spec/1.0/events/subagents.md |
| `A:sse` | https://docs.ag-ui.com/spec/1.0/basic/transports/http-sse.md |
| `A:chg` | https://docs.ag-ui.com/spec/1.0/changelog.md · https://docs.ag-ui.com/spec/1.0/index.md · https://docs.ag-ui.com/spec/1.0/events/index.md |
| `A:concepts` | https://docs.ag-ui.com/concepts/events · https://docs.ag-ui.com/concepts/state.md · https://docs.ag-ui.com/concepts/tools.md |
| `A:sdk` | https://docs.ag-ui.com/sdk/js/core/types · https://docs.ag-ui.com/sdk/js/core/events · https://docs.ag-ui.com/sdk/js/client/abstract-agent |

**AG-UI 1.0 의 `EventType`(31, 여덟 갈래)** — `schema.json` 의 열거값으로 확인했다.
실행·단계 `RUN_STARTED` `RUN_FINISHED` `RUN_ERROR` `STEP_STARTED` `STEP_FINISHED` ·
텍스트 `TEXT_MESSAGE_START` `TEXT_MESSAGE_CONTENT` `TEXT_MESSAGE_END` `TEXT_MESSAGE_CHUNK` ·
도구 `TOOL_CALL_START` `TOOL_CALL_ARGS` `TOOL_CALL_END` `TOOL_CALL_CHUNK` `TOOL_CALL_RESULT` ·
추론 `REASONING_START` `REASONING_MESSAGE_START` `REASONING_MESSAGE_CONTENT` `REASONING_MESSAGE_END`
`REASONING_MESSAGE_CHUNK` `REASONING_END` `REASONING_ENCRYPTED_VALUE` ·
상태 `STATE_SNAPSHOT` `STATE_DELTA` `MESSAGES_SNAPSHOT` · 활동 `ACTIVITY_SNAPSHOT` `ACTIVITY_DELTA` ·
하위 에이전트 `SUBAGENT_STARTED` `SUBAGENT_FINISHED` `SUBAGENT_ERROR` · 통과 `RAW` `CUSTOM`.
0.x 의 `THINKING_*` 는 1.0 에서 빠졌다(`REASONING_*` 로 대체).

**확인하지 못한 것.**
- 명세 1.0 의 상태(초안/확정)와 발표일은 어느 페이지에도 없다.
- **클라이언트가 실행 취소를 요청하는 방법은 명세에 없다.** 명세가 정한 것은 생산자 쪽뿐이다 — 실패가 아닌 이유로 멈춘
  실행은 `RUN_FINISHED{ outcome: { type: "cancelled" } }` 로 닫는다(`A:life`). 스트림을 버리는 것은 취소가 아니라
  "잘린 실행"이고, 소비자는 `RUN_FINISHED` 를 합성하면 안 된다. JS SDK 의 `abortRun()` 은 "현재 실행을 취소한다"고만
  적혀 있고 전송 위의 동작은 문서에 없다(`A:sdk`).
- SDK 참조 페이지(`A:sdk` 의 events)는 `EventType` 29개(`*_CHUNK` 둘 없음)와 `outcome` 없는 `RunFinishedEvent` 를
  보여 준다. 1.0 스키마와 어긋나므로 이 표는 스키마를 따른다. 개념 페이지는 `TEXT_MESSAGE_CONTENT.delta` 가 비면 안
  된다고 하고 1.0 스키마는 빈 문자열을 허용한다 — 역시 스키마를 따른다.

## 1. 우리 → AG-UI

방향: `앱→페이지` 는 이벤트, `페이지→앱` 은 명령. 수준: 같음 / 부분 / 없음.

| 우리 메시지 | 방향 | AG-UI 대응 | 수준 | 차이와 변환 규칙 | 근거 |
|---|---|---|---|---|---|
| `conversationId` | 양쪽 | `threadId` | 같음 | 둘 다 대화 단위. 우리 값은 페이지가 제안하고 앱이 확정하며 origin 아래에서만 유일하다(표 3) | R§1 · `A:schema` |
| `turn.started{ turnId, commandId, role, revision }` | 앱→페이지 | `RUN_STARTED{ threadId, runId }` | 부분 | `role: "assistant"` 턴만 실행이다. 사용자 턴(`turnId` = 그 `cmd_` ID)은 실행이 아니라 입력 메시지다. AG-UI 는 `runId` 를 **입력이 정하고** 그 값이 `RUN_STARTED` 에 그대로 나와야 하므로 `runId` ← `commandId`, `turnId` 는 `metadata` 에 둔다. `revision` 대응 없음 | R§4.2 · `A:life` |
| `turn.ended{ outcome, usage? }` | 앱→페이지 | `RUN_FINISHED` / `RUN_ERROR` | 부분 | `completed` → `RUN_FINISHED{ outcome: { type: "success" } }`, `interrupted` → `RUN_FINISHED{ outcome: { type: "cancelled" } }`, `failed` → `RUN_ERROR{ message }`. `unknown` 은 대응 없음 — 잘린 실행으로 두고 `RUN_FINISHED` 를 합성하지 않는다. `usage{ inputTokens, outputTokens }` → `usage: [ { provider?, model, inputTokens, outputTokens } ]`(필드 이름이 같다, 배열 하나로 감싼다) | R§4.2 · `A:life` · `A:schema` |
| `turn.unverified{ reason, nativeSessionFound? }` | 앱→페이지 | — | 없음 | 앱 재시작으로 확인할 수 없게 된 턴이라는 사실 자체가 AG-UI 에 없다. `CUSTOM{ name: "turn.unverified", value }` 로만 나른다. 가까운 개념은 "잘린 실행" | R§4.2 · `A:life` |
| `conversation.delta{ channel: "assistant" }` | 앱→페이지 | `TEXT_MESSAGE_START/CONTENT/END`(`role: "assistant"`) | 부분 | 우리 델타에는 메시지 경계가 없다. 한 턴에서 같은 `channel` 이 이어지는 구간을 메시지 하나로 보고, 채널이 바뀌거나 도구 호출·`turn.ended` 가 오면 `END` 를 낸다. `messageId` 는 `turnId` 와 구간 번호로 합성한다. `textDelta` → `delta` | R§4.2 · `A:schema` |
| `conversation.delta{ channel: "user" }` | 앱→페이지 | `TEXT_MESSAGE_*`(`role: "user"`) 또는 `MESSAGES_SNAPSHOT` | 부분 | AG-UI 에서 사용자 메시지는 입력에 실려 오므로 보통 다시 흘리지 않는다. 기록 재생일 때만 낸다 | R§4.2 |
| `conversation.delta{ channel: "thought" }` | 앱→페이지 | `REASONING_START` → `REASONING_MESSAGE_START{ role: "reasoning" }/CONTENT/END` → `REASONING_END` | 부분 | 시작·끝이 없으므로 위와 같은 규칙으로 감싼다. 구간과 메시지는 같은 `messageId` 를 써도 된다(`A:rsn`). 지금 런타임은 ACP 러너의 생각 조각만 이 채널로 낸다 — `channel` 의 값 목록은 README 가 고정하지 않는다 | R§4.2 · `A:rsn` |
| `conversation.delta{ channel: "system" }` | 앱→페이지 | `RAW{ event, source? }` | 부분 | CLI 가 JSON 이 아닌 줄을 찍은 진단 출력이다. `TextMessageRole` 의 `system` 은 지시문이라 뜻이 다르므로 쓰지 않는다 | R§4.2 · `A:schema` |
| `conversation.tool-call{ toolUseId, name, input, inputTruncated? }` | 앱→페이지 | `TOOL_CALL_START{ toolCallId, toolCallName, parentMessageId? }` + `TOOL_CALL_ARGS{ delta }` + `TOOL_CALL_END` | 부분 | 우리는 인자를 한 번에, 객체로 보낸다. `ARGS` 하나에 `JSON.stringify(input)` 를 싣는다. `inputTruncated` 는 대응 필드가 없어 이벤트 `metadata` 에 둔다(잘린 인자는 원래 인자가 아니다) | R§4.2 · `A:schema` |
| `conversation.tool-result{ toolUseId, ok, text, truncated? }` | 앱→페이지 | `TOOL_CALL_RESULT{ messageId, toolCallId, content, role: "tool" }` | 부분 | `messageId` 는 합성한다. `ok: false` 는 이벤트에 자리가 없어 `metadata` 로, 스냅샷의 `ToolMessage` 에서는 `error` 로 간다. 둘 다 서버 쪽 도구다 — 러너가 실행한다 | R§4.2 · `A:schema` |
| `conversation.snapshot` | 앱→페이지 | `MESSAGES_SNAPSHOT{ messages }` + `STATE_SNAPSHOT{ snapshot }` | 부분 | `turns[].parts` → `UserMessage`·`AssistantMessage{ toolCalls[] }`. 스냅샷은 도구 결과 본문을 싣지 않으므로 `ToolMessage` 는 만들 수 없다. `state`·`model`·`mode`·`title`·`context`·`pendingPermissions[]` 은 에이전트 상태가 아니라 앱이 가진 대화 정보다 — 넣는다면 `STATE_SNAPSHOT` 에. `seq`(커서)·`revision`·`truncatedBeforeSeq`·`historyBefore` 는 대응 없음(표 3) | R§4.2 · R§4.3 · `A:concepts` |
| `permission.requested{ permissionId, requestHash, toolName, summary, options[], expiresAtMs, native?, questions? }` | 앱→페이지 | `RUN_FINISHED{ outcome: { type: "interrupt", interrupts: [Interrupt] } }` | 부분 | `Interrupt{ id: permissionId, reason: "tool_call"`(질문이면 `"input_required"`)`, message: summary, expiresAt: ISO-8601(expiresAtMs), responseSchema: optionId 열거, metadata: { requestHash, turnId, toolName, options, native } }`. **AG-UI 는 실행을 닫고 새 실행으로 잇는다**, 우리 턴은 열린 채 CLI 가 기다린다. 닫기 전에 `STATE_SNAPSHOT`·`MESSAGES_SNAPSHOT` 을 먼저 내야 한다. 우리 요청에는 `toolUseId` 가 없어 `toolCallId` 를 채울 수 없다 | R§4.2 · `A:ir` |
| `permission.respond{ permissionId, turnId, requestHash, decision, optionId, answers? }` | 페이지→앱 | `RunAgentInput.resume[]: ResumeEntry{ interruptId, status, payload?, metadata? }` | 부분 | `status: "resolved"` 와 `payload{ optionId, answers }` → 우리 필드. 거절도 AG-UI 에서는 `payload` 안의 값이다 → `decision: "deny"`. `status: "cancelled"`(포기)는 대응 없음 — 우리 요청은 답이 없으면 `expiresAtMs` 에 만료된다. AG-UI 는 열린 인터럽트 **전부**를 한 입력에서 덮어야 하지만 우리는 하나씩 답하고 첫 응답만 적용한다. 우리 앱은 `requestHash`·`turnId`·`optionId` 를 다시 검사하고, `native: true` 인 요청은 `native_confirm_required` 로 거부한다 | R§3.2 · R§3.3 · `A:ir` |
| `permission.decided` | 앱→페이지 | — | 없음 | 한 결정을 다른 탭에 알리는 이벤트다. AG-UI 는 실행 하나에 소비자 하나라 이런 전파가 없다. 다음 실행의 `RUN_STARTED.input.resume` 이 가장 가깝다 | R§4.2 |
| `command.accepted/rejected/completed` | 앱→페이지 | HTTP 응답 상태 · `RUN_ERROR{ code }` | 없음 | AG-UI 에는 명령 수신 확인이 없다. 실행 전에 거절된 입력은 HTTP 오류 상태이고 이벤트 스트림이 없다(`A:sse`). 실행 뒤의 거절만 `RUN_ERROR{ code }` 로 옮길 수 있다. 읽기 명령의 `result` 는 대응 없음 | R§4.2 · R§8 · `A:sse` |
| `runtime.error{ code, message, fatal, commandId? }` | 앱→페이지 | `RUN_ERROR{ message, code? }` | 부분 | `RUN_ERROR` 는 실행을 끝낸다. 실행 중이고 `fatal: true` 일 때만 옮긴다. 실행 밖이거나 `fatal: false` 면 `CUSTOM` | R§4.2 · `A:life` |
| `conversation.start` + `conversation.prompt` | 페이지→앱 | `RunAgentInput{ threadId, runId, messages, tools?, context?, state?, forwardedProps?, resume? }` | 부분 | AG-UI 에는 대화를 여는 따로 된 입력이 없다 — 새 `threadId` 의 첫 실행이 곧 시작이다. `text` → 마지막 `UserMessage`. `runnerId`·`model`·`mode`·`workspaceId` 는 대응 필드가 없어 `forwardedProps` 에. 우리 `context{ kind, id, title?, meta? }` 는 앱이 해석하지 않는 도메인 객체라 `forwardedProps` 가 가깝다 — AG-UI `context[]` 는 모델에게 주는 `{ description, value }` 문자열이라 뜻이 다르다. `instructions` ↔ `SystemMessage`/`DeveloperMessage`. AG-UI 는 실행마다 `messages` 전체를 보내고, 우리는 새 텍스트만 보내고 기록은 앱이 갖는다 | R§3.2 · `A:schema` |
| `attachment.put`·`attachment.pick` + `attachmentIds[]` | 페이지→앱 | `UserMessage.content: ContentPart[]`(`ImagePart`·`DocumentPart` 등의 `source`) | 부분 | 우리는 청크 업로드나 선택 창으로 먼저 올리고 ID 로 가리킨다. AG-UI 는 `DataSource{ value, mimeType }` 로 바이트를 메시지에 싣거나 `FileSource{ value }` 로 불투명 핸들을 가리킨다 — `attachmentId` 는 `FileSource.value` 에 둘 수 있다. 업로드 자체는 대응 없음 | R§3.2 · `A:schema` |
| `conversation.interrupt{ turnId, reason }` | 페이지→앱 | (요청 방식은 정의 없음) → `RUN_FINISHED{ outcome: { type: "cancelled" } }` | 부분 | 결과는 `turn.ended{ outcome: "interrupted" }` 와 같은 뜻이다. 요청 쪽은 위 "확인하지 못한 것" | R§3.2 · `A:life` |
| `conversation.stop{ reason }` | 페이지→앱 | — | 없음 | CLI 프로세스를 내린다(세대가 끝난다). 진행 중인 턴이 있으면 결과는 위와 같고, 스레드 수명을 끝내는 개념은 AG-UI 에 없다 | R§3.2 |
| `conversation.resume{ runnerId, resumeFromEventSeq }` | 페이지→앱 | — | 없음 | 이름만 같다. AG-UI `resume[]` 은 인터럽트의 답이고, 우리 것은 새 세대로 CLI 세션을 다시 띄우는 명령이다. AG-UI 는 끊긴 스트림에 다시 들어가지 않는다 — 남은 입력으로 새 실행을 연다(`A:sse`) | R§3.2 · `A:sse` |
| `conversation.set-model`·`set-mode`·`set-effort` | 페이지→앱 | — | 없음 | 다음 실행의 `forwardedProps` 로만 흉내 낸다. 권한을 넓히는 모드의 네이티브 확인은 옮길 수 없다 | R§3.2 · R§3.4 |
| `capabilities.get` | 페이지→앱 | 스키마의 `AgentCapabilities` | 부분 | 우리는 기능별 `direct`/`native`/`unsupported` 와 정수 버전 목록이다. AG-UI 능력 객체의 전송 방식은 이번에 읽지 않았다 | R§8 · `A:chg` |

나머지 명령(`workspace.*`·`runners.*`·`settings.*`·`metrics.get`·`conversation.remove`·`attachment.list/preview/remove`)은 이
컴퓨터의 앱 관리이고 AG-UI 에 대응이 없다.

## 2. AG-UI → 우리 (대응이 없거나 부분인 것)

| AG-UI | 방향 | 우리 대응 | 수준 | 차이와 변환 규칙 | 근거 |
|---|---|---|---|---|---|
| `STEP_STARTED/FINISHED{ stepName }` | 에이전트→클라이언트 | — | 없음 | 러너가 단계를 알리지 않는다. 버린다 | `A:life` |
| `TEXT_MESSAGE_CHUNK`·`TOOL_CALL_CHUNK` | 에이전트→클라이언트 | `conversation.delta`·`conversation.tool-call` | 부분 | 첫 조각이 여는 필드를 싣는 축약형. 우리 쪽에는 열기·닫기가 처음부터 없다 | `A:chg` · `A:schema` |
| `TOOL_CALL_ARGS` 의 스트리밍 | 에이전트→클라이언트 | `conversation.tool-call.input` | 부분 | 우리는 인자를 다 모은 뒤 한 번에 낸다. 조각을 모아 JSON 으로 파싱한 뒤 넘긴다 | R§4.2 |
| `RUN_FINISHED` 의 `result`·`pendingToolCallIds` | 에이전트→클라이언트 | — | 없음 | 실행의 반환값도, 화면 쪽 도구 호출도 없다 | `A:schema` |
| `RUN_STARTED` 의 `parentRunId`·`input`·`protocolVersion` | 에이전트→클라이언트 | — | 없음 | 실행 사이의 부모 관계와 입력 메아리가 없다. 버전은 이벤트가 아니라 기능표·봉투에 있다(표 3) | `A:life` |
| `REASONING_START/END`(구간) | 에이전트→클라이언트 | — | 없음 | 생각 조각은 `channel: "thought"` 델타뿐이고 구간 경계가 없다 | `A:rsn` |
| `REASONING_ENCRYPTED_VALUE{ subtype, entityId, encryptedValue }` | 에이전트→클라이언트 | — | 없음 | 제공자의 불투명 값을 화면이 보관했다가 돌려주는 경로가 없다. 버린다 | `A:rsn` |
| `STATE_SNAPSHOT`·`STATE_DELTA`(JSON Patch) | 에이전트→클라이언트 | `conversation.snapshot` 일부 | 없음 | 에이전트와 화면이 공유하는 상태가 없다. 스냅샷은 대화 정보이고 증분 패치가 없다 | `A:concepts` |
| `MESSAGES_SNAPSHOT` | 에이전트→클라이언트 | `conversation.snapshot.turns[]` | 부분 | 우리 턴은 `user`·`assistant` 뿐이고 도구 결과 본문이 없다. `developer`·`system`·`tool`·`activity`·`reasoning` 역할은 만들지 않는다 | R§4.2 · `A:sdk` |
| `ACTIVITY_SNAPSHOT/DELTA` | 에이전트→클라이언트 | — | 없음 | 구조화된 진행 표시가 없다 | `A:chg` |
| `SUBAGENT_STARTED/FINISHED/ERROR`(`subagentRunId`, 결과 `success`/`suspended`) | 에이전트→클라이언트 | — | 없음 | CLI 의 하위 에이전트는 평범한 `conversation.tool-call` 하나로 보이고 그 안의 이벤트는 오지 않는다. 다른 이벤트의 `subagentRunId` 속성도 없다 | `A:sub` |
| `RAW{ event, source? }` | 에이전트→클라이언트 | `delta{ channel: "system" }` | 부분 | 우리는 JSON 이 아닌 CLI 줄만 텍스트로 낸다. 원본 이벤트를 통째로 싣지 않는다 | `A:schema` |
| `CUSTOM{ name, value }` | 에이전트→클라이언트 | — | 없음 | 확장 이벤트 자리가 없다. 우리는 `type` 을 더하면 버전을 올린다(R§7) | `A:schema` |
| 이벤트 공통 `timestamp`·`rawEvent`·`metadata` | 에이전트→클라이언트 | `emittedAtMs` | 부분 | `emittedAtMs` 만 있다. 순서는 둘 다 시각이 아니라 순번·도착 순서로 정한다 | R§4.1 · `A:model` |
| `RunAgentInput.tools`(화면 쪽 도구) | 클라이언트→에이전트 | — | 없음 | 도구는 러너와 `ToolHost` 가 가진다. 화면이 도구를 내밀고 그 결과를 다음 입력의 `ToolMessage` 로 돌려주는 길이 없다 | `A:concepts` |
| `RunAgentInput.context[]{ description, value }` | 클라이언트→에이전트 | `instructions` | 부분 | 모델에게 주는 문장이라는 점은 `instructions` 가 가깝다. `conversation.start.context` 와는 이름만 같다 | R§3.2 · `A:schema` |
| `RunAgentInput.state` | 클라이언트→에이전트 | — | 없음 | 공유 상태가 없다 | `A:schema` |
| `RunAgentInput.forwardedProps` | 클라이언트→에이전트 | `conversation.start` 의 설정 필드 | 부분 | 표 1 의 역방향. 변환 계층이 아는 키만 해당 필드로 옮기고 나머지는 버린다 | R§3.2 |
| `RunAgentInput.parentRunId` | 클라이언트→에이전트 | — | 없음 | 실행 계보가 없다 | `A:schema` |
| `TokenUsage` 의 `provider`·`reasoningTokens`·`cachedInputTokens`·`cacheWriteInputTokens`·`totalTokens` | 에이전트→클라이언트 | `turn.ended.usage` | 부분 | 우리는 `inputTokens`·`outputTokens` 만 싣는다. `totalTokens` 는 합으로 만들 수 있다 | R§4.2 · `A:life` |

## 3. 구조 차이

| 우리 | 방향 | AG-UI | 수준 | 차이와 변환 규칙 | 근거 |
|---|---|---|---|---|---|
| 봉투 암호화 — 방향별 세션 키의 AES-256-GCM, 바깥 9필드가 AAD, 명령은 서명 | 양쪽 | — | 없음 | AG-UI 는 평문 이벤트 스트림이고 보안은 전송(그리고 인증 실패 시 HTTP 오류)에 맡긴다. 변환 계층은 봉투를 연 **뒤**에만 있을 수 있고, 평문으로 내려가지 않는다는 규칙(R§7)을 넘지 않는다 | R§2 · R§5 · R§7 · `A:sse` |
| 바깥 `outer.seq`(세션·방향별, nonce·재전송 방지) | 양쪽 | — | 없음 | 전송 단위 순번이다. AG-UI 에는 대응이 없다 | R§3.1 |
| 안쪽 이벤트 `seq`(세대별, 공백 불허) | 앱→페이지 | 도착 순서 | 부분 | AG-UI 는 "도착 순서가 곧 프로토콜 순서"이고 순번이 없다. SSE `id:` 도 무시한다 | R§4.3 · `A:model` · `A:sse` |
| `generation`(CLI 프로세스 세대) | 앱→페이지 | — | 없음 | 실행(`runId`)과 다른 축이다. 세대가 바뀌면 `seq` 가 0부터 다시 시작한다 | R§1 · R§4.3 |
| `revision` / `expectedRevision` | 양쪽 | — | 없음 | 여러 탭이 같은 대화를 고치는 경쟁을 낙관적 잠금으로 푼다. AG-UI 는 입력이 `messages`·`state` 를 통째로 들고 오므로 서버 쪽 버전 검사가 없다 | R§3.3 |
| 스냅샷 + 커서 + 공백 규칙 | 앱→페이지 | `MESSAGES_SNAPSHOT`·`STATE_SNAPSHOT` | 부분 | 우리는 스냅샷의 `seq` 부터 `events?after=` 로 이어 받고, 공백이 보이면 스냅샷부터 다시 읽는다. AG-UI 는 끊긴 스트림에 다시 들어가지 않고 새 실행을 연다. 스레드 기록을 요청 실행 앞에 재생할 수는 있다 | R§4.3 · R§8 · `A:sse` |
| `command.accepted/rejected/completed` 분리, `(origin, commandId)` 중복 제거 | 앱→페이지 | HTTP 응답 = 그 실행의 이벤트 스트림 | 없음 | 우리는 "받아 저장했다"와 "끝났다"를 따로 알리고, 같은 `commandId` 의 재전송은 기록된 결과를 돌려준다. AG-UI 의 멱등성 요구는 같은 값의 `resume` 재전송이 안전해야 한다는 것뿐이다 | R§3.5 · R§4.2 · `A:ir` |
| origin 범위 — 모든 ID 는 `(origin, id)` 아래에서만 유일 | 양쪽 | — | 없음 | AG-UI 의 `threadId`·`runId` 에는 소유 범위 규칙이 없다. 변환 계층은 한 origin 에 묶여야 한다 | R§1 · R§5 |
| 네이티브 확인 — 쓰기·실행 승인, 권한을 넓히는 모드, `native: true` 요청 | 앱→페이지 | — | 없음 | 이 컴퓨터의 창으로만 답할 수 있는 요청이 있다. AG-UI 인터럽트는 모두 클라이언트가 답할 수 있다고 본다. 변환 계층은 이런 요청을 `Interrupt` 로 보여 줄 수는 있어도 답을 대신 보낼 수 없다 | R§3.4 · R§4.2 |
| 전송 — 루프백 `POST …/commands` + `GET …/events?after=` 롱폴, 대화 하나에 스트림 하나 | 양쪽 | `POST` 로 `RunAgentInput` → 응답이 SSE(또는 Protobuf) 이벤트 스트림, 실행 하나에 스트림 하나 | 부분 | 우리 스트림은 턴을 가로질러 이어지고 명령은 따로 간다. 변환 계층은 `turn.started` ~ `turn.ended`(또는 인터럽트)를 실행 하나의 스트림으로 잘라 낸다 | R§8 · `A:sse` |
| 버전 — 정수 목록 광고, 교집합 최대값, 내리기 없음 | 양쪽 | `RunAgentInput.protocolVersion`·`RUN_STARTED.protocolVersion` 문자열(`"1.0"`) | 부분 | 둘 다 각자 선언한다. 우리 버전은 봉투 AAD 에도 들어간다 | R§7 · `A:chg` |
