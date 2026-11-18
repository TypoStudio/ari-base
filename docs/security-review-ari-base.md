# 보안성 검토: 아리베이스 (P0 시점)

> 검토일: 2026-11-18. 대상: P0(복사 + 브랜드 전환) 직후의 저장소 전체와 설계서 `design-ari-base.md` 의 계획.
> 방법: 영역을 넷으로 나눠 각각 읽기 전용으로 검토했다 — ① 신뢰 경계(ACL·창·CSP) ② 에이전트 런타임·로컬 실행 ③ 암호·비밀·업데이트 ④ 서버·JS·공급망·저장소 위생.
> 근거 수준은 항목마다 적는다 — **실행**(도구·하네스를 돌려 확인), **코드**(경로를 끝까지 읽어 확인), **추정**(읽은 것에서 추론, 미확인).
> 앱을 띄워서 확인한 항목은 없다. 줄 번호는 2026-11-18 의 코드 기준이라 이후 단계에서 밀릴 수 있다.
> 이 문서의 "상태" 칸은 조치할 때마다 고친다.
>
> **재검증·조치(2026-11-18)**: 독립 검토자가 S-01~S-09·S-19 를 다시 확인했다. 그 결과로 S-04~S-08 을 상에서 중으로, S-19 를 중에서 하로 내렸고(이유는 각 행에),
> 같은 날 "지금" 항목을 고쳤고, P1 이 S-03·S-27 을, P2 가 S-10·S-30 을 닫고 S-01 을 일부 조치했고, P7(서버 재작성과 앱 쪽 통합)이 S-09·S-17·S-21·S-34 를 닫고 S-33 을 일부 조치했고, P3(프로토콜 v2·저장소 재시작)이 S-14·S-28·S-29·S-31·S-35 를 닫고 S-18 을 일부 조치했다. 39건 중 **조치됨 23, 일부 조치 7, 열림 9**다 — 상 3건(조치됨 2·일부 1), 중 18건(조치됨 9·일부 3·열림 6), 하 18건(조치됨 12·일부 3·열림 3).
> "열림"에는 규칙만 기록했거나 해당 단계를 기다리는 항목이 들어 있다.

## 1. 결론

- **개발자 컴퓨터에서 앱을 띄워도 되나 — 된다.** 브랜드 전환으로 식별자·키체인·데이터 폴더·업데이트 주소가 이슈트래커와 분리됐고, 업데이터 공개키도 아리베이스 전용이 됐다. 조건은 둘이다: 앱 자체 화면과 자기 단독버전만 연결하고(다른 원격 서버를 서버 목록에 넣지 않는다), 작업 폴더로는 믿는 저장소만 등록한다.
- **지금 가장 심각한 것은 상으로 남은 두 건이다.** 둘 다 연결된 페이지(공격자 (a))가 출발점이다.
  - **권한 상자(S-01)** — 연결된 페이지가 자기 도구 요청을 스스로 승인하고 승인 자체를 끌 수 있었다. P2 가 CLI 러너의 대화에 규칙(§4.1)을 넣었다. 남은 것(MCP 도구의 `write:true`, HTTP 도구 루프, 일회성 러너)은 P4 이고, T3(원격 서버)를 붙이기 전에 끝낸다.
  - **git 옵션 주입(S-03)** — 사용자 소유 파일을 덮어쓰거나 비운다. 덮는 내용을 에이전트가 일부 정할 수 있어 셸 설정 파일을 덮으면 코드 실행에 가깝다. P1 이 git 모듈을 지우면 사라진다.
  - 지금은 번들 화면과 자기 단독버전 화면만 연결할 수 있으므로, 둘 중 하나가 XSS 를 당해야 닿는다. 위 두 조건이 이 때문이다.
- 세 번째 상이던 **`runners.ask` 의 임의 폴더 삭제(S-02)는 고쳤다.**
- **릴리스·키·포크 묶음(S-04~S-06)은 중으로 내렸다.** 한 번에 실행·파괴로 이어지는 공격이 아니라 운영 실수·이미 서명된 것의 재생·포크 설정 실수다. 포크 검사(S-06)는 들어갔고 업데이터 키는 분리됐다. 첫 릴리스 전에 남은 일은 서명 대상의 제품 묶기와 앱 업데이트의 버전 비교(S-05), `app/README-release.md` 를 아리베이스 절차로 다시 쓰는 것(S-04)이다.
- **"지금"으로 잡았던 항목 중 남은 것**은 S-04 의 문서, S-37 의 남은 이슈트래커 이름, S-38 의 `crypto-bigint` 다.
- **저장소는 공개한다(결정됨).** §5 의 위생 항목 중 남은 것은 라이선스와 P8 의 이름 정리다.
- 물려받은 코드의 기본 통제(루프백 전용 바인딩, Host 검사, 서명·봉인 프레임, 문서 커밋 게이트, 비밀의 평문 저장 거부, 다운로드 서명 검증)는 유지되고 있다. §6 은 이후 단계가 실수로 없애면 안 되는 통제 목록이다.

## 2. 공격자 모델

| 기호 | 공격자 | 가진 것 |
|---|---|---|
| (a) | 연결된 페이지 — 정상적으로 연결됐지만 악성이거나 XSS 를 당한 화면 | 봉투 프로토콜의 모든 명령 |
| (b) | 같은 컴퓨터의 다른 프로세스·다른 OS 사용자 | 루프백 접근, 포트 선점 |
| (c) | 사용자의 일반 브라우저에 뜬 웹 페이지 | 루프백으로 가는 교차 출처 요청 |
| (d) | 에이전트가 읽는 내용(저장소 파일·도구 결과·모델 응답)에 심은 지시 | 프롬프트 주입 |
| (e) | 업데이트 주소의 바이트를 바꿀 수 있는 쪽(미러 운영자·계정 탈취·배포 실수) | 서명 없는 매니페스트 |

## 3. 발견 사항

심각도: **상**(한 번에 임의 코드 실행·파일 파괴·다른 제품 침해) · **중** · **하**. "출처"는 물려받음(복사해 온 코드) / P0(이번 작업) / 설계(계획된 변경의 위험).
상태: **조치됨**(덮는 테스트 이름과 함께) · **일부 조치**(남은 것을 적는다) · 그 밖(미조치·규칙 기록·단계 대기)은 열림이다.

### 3.1 상

| ID | 내용 | 위치 | 공격자 → 결과 | 출처 | 근거 | 조치 시점 | 상태 |
|---|---|---|---|---|---|---|---|
| S-01 | 페이지가 자기 도구 요청을 승인하고, `conversation.start.mode`·`conversation.set-mode` 로 `bypassPermissions` 를 켤 수 있다. claude 자식은 항상 `--allow-dangerously-skip-permissions` 로 뜬다. 이미 있는 `native` 게이트(`decide` 가 `native` 인 요청을 `NativeOnly` 로 거절)는 CLI 가 요청 자체에 `native` 를 실을 때만 걸리고 앱은 이 표시를 붙이지 않아, 보통의 도구 요청(Bash·Write…)은 전부 페이지가 답할 수 있다. codex 는 bypass 에서도 sandbox `workspace-write` 를 유지해 작업 폴더 안의 무확인 실행이고, 제한 없이 열리는 것은 claude 다 | `transport/routes/permissions.rs:34`, `runtime/permissions.rs:369-453`(게이트 `:420-424`), `bridge.rs:529,691-705`, `commands.rs:1459,1835-1855`, `sessions.rs:1232,1499-1535`, `codex.rs:46,60-64` | (a) → 화면에 아무것도 뜨지 않은 채 사용자 권한으로 셸 실행 | 물려받음 | 코드 | **T3 전 필수**(P2~P4). 규칙은 §4.1 — 기존 `native` 게이트를 넓혀 쓴다 | **일부 조치**(P2) — CLI 러너 대화에 §4.1 을 넣었다(어디인지는 §4.1). 덮는 테스트: `permissions::tests::{the_page_may_refuse_any_prompt_and_approve_only_a_read_only_one, which_requests_the_page_may_approve, an_elevation_belongs_to_one_conversation_and_ends_with_it, a_refused_elevation_is_not_asked_again_at_once, one_elevation_question_at_a_time_per_origin, only_the_safe_modes_need_nothing}`, `sessions::tests::{the_skip_permissions_flag_goes_only_to_an_elevated_launch, a_deny_is_never_sent_to_the_cli_as_an_allow, always_allow_is_kept_to_this_session}`, `tests/remote_permissions.rs`·`tests/m3_gaps.rs` 의 승격·bypass 테스트, `headless_session::only_an_elevated_launch_carries_the_skip_flag`. P2 뒤 독립 검증이 찾은 구멍도 고쳤다 — 승격된 대화 ID 로 다른 폴더에서 다시 시작하면 승격이 따라가던 것(시작을 거절하고 승격을 확인 창이 보여 준 폴더에 묶음), 확인 창이 떠 있는 동안의 중지, 빠른대화 중지 뒤에 남던 상주 자식, 모드를 잘랐을 때 CLI 의 사용자 기본 모드로 떨어지던 것(`default` 를 명시), ACP 의 "항상 허용": `m3_gaps::{a_second_start_of_an_elevated_conversation_is_refused_and_moves_nothing, a_grant_does_not_follow_the_workspace_to_another_folder, stopping_a_conversation_ends_its_resident_child, a_tool_call_the_cli_raises_cannot_be_approved_by_the_page_alone}`, `remote_permissions::{a_stop_while_the_question_is_up_leaves_nothing_for_the_yes_to_grant, an_elevation_granted_in_one_conversation_is_not_held_in_another}`, `permissions::tests::a_grant_is_for_one_folder_and_not_after_its_conversation_ended`, `sessions::tests::{a_launch_with_no_mode_names_the_safe_mode, an_always_answer_reaches_no_further_than_this_session}`. ACP 러너는 실행할 때 모드를 보내지 않는다(일반적인 안전 모드 ID 가 없다). 남은 것(P4): MCP 도구를 `write:true` 로 가르기(지금은 `mcp__*` 전부 승격 필요), HTTP 러너 도구 루프·`quick.approve`, 일회성 러너(S-11), 프록시 쪽 강제(S-15) |
| S-02 | `runners.ask` 가 페이지가 준 `commandId` 를 경로로 써서 그 폴더에서 러너를 돌린 뒤 `remove_dir_all` 한다. `commandId` 형식 검사가 없고 절대 경로면 기준 폴더를 대체한다. 러너 자체도 작업 폴더 루트 검사 없이 그 폴더에서 돈다. 같은 패턴인 `quickchat.rs:2113-2117` 의 `conversation_id` 는 지우지 않고, 그 폴더를 만들어 `stdout.log`·`stderr.log` 를 덮어쓴다(이것만이면 중) | `commands.rs:2259-2262`, `runner_ask.rs:30-37` | (a) → 모델·승인 없이 임의 폴더 삭제 | 물려받음 | 실행(고치기 전 테스트로 재현) | 2026-11-18 | **조치됨** — 임시 폴더는 앱이 지은 UUID, 대화 로그 폴더는 대화 ID 의 SHA-256. `runners_ask_never_runs_in_or_removes_a_folder_the_command_id_names`(`tests/runners_routes.rs`), `oneshot::tests::a_one_shot_turn_never_writes_its_logs_where_the_conversation_id_points`. 첨부 ID 도 `is_safe_component` 로 거른다 — `attachments::tests::an_attachment_id_that_is_not_one_path_component_is_refused` |
| S-03 | git 옵션 주입 — `workspace.git-diff` 의 `ref`, `git-file-diff` 의 `commit` 이 검사 없이 `--` 앞 인자로 간다(`--output=<경로>`). 덮는 내용은 diff 텍스트라 에이전트가 일부를 정할 수 있다 | `gitdiff.rs:265-270,303-309`, `gitroutes.rs:325-350,538` | (a) → 사용자 소유 임의 파일 덮어쓰기·0 바이트로 비우기. 셸 설정 파일이면 코드 실행에 가깝다 | 물려받음 | 실행(임시 저장소에서 git 으로 재현) | P1 에서 git 모듈을 지우면 사라진다. 남기면 그때 수정 | **조치됨**(P1) — git 모듈 여섯 파일(`gitdiff.rs`·`gitroutes.rs` 포함)을 지웠고 `workspace.git-*` 는 P3(v2)에서 형식째 없어져 디코드에서 거절된다(`m3_gaps::a_type_v2_removed_is_refused_at_decode_and_leaves_no_row`) |

### 3.2 중

| ID | 내용 | 위치 | 출처 | 근거 | 조치 시점 | 상태 |
|---|---|---|---|---|---|---|
| S-04 | 릴리스 스크립트가 이슈트래커의 실제 배포 채널을 가리켰다. `publish-github.sh` 는 그 저장소를 박아 두었고, `build-ui-bundle.sh` 는 그 매니페스트를 버전 검사에만 읽고 build+1 로 서명할 뿐 올리지는 않는다. 현실적인 경로는 `app/README-release.md` 의 수동 `gh release upload` 다. "build 3 은 3 보다 크지 않다"는 방어는 성립하지 않는다 — api 3·build 4 번들은 build 3 인 이슈트래커가 받는다. (처음 적은 `server/scripts/build-package.sh:108` 은 로컬 파일 이름이라 해당 없다.) **중으로 내림**: 소유자의 쓰기 권한과 서명 키가 함께 있어야 하는 운영 실수다 | `app/scripts/publish-github.sh:17`, `build-ui-bundle.sh:45-67`, `app/README-release.md`, `ui_update.rs:552,566-570` | P0(복사) | 코드 | 2026-11-18 | **일부 조치** — 두 스크립트는 `brand.json` 의 `updateRepo` 만 쓰고 다른 대상·잘못된 값은 아무것도 부르기 전에 거부한다(`app/scripts/test-release-target.sh`). `publish-release.sh`·`dev-bundle.sh`·`publish.example.env` 는 지웠다. 남은 것: `app/README-release.md` 의 수동 `gh release` 명령이 아직 이슈트래커 저장소를 가리킨다(P8 에서 다시 쓴다) |
| S-05 | 업데이터 공개키가 이슈트래커의 공개키와 같았다. 서명된 화면 번들(`ui.json`)에는 `api`·`build`·`commit` 만 있고 제품 이름이 없어, 같은 키로 서명된 다른 제품의 번들이 유효하다. 앱 업데이트는 매니페스트의 `version` 이 서명 대상이 아니라 되돌리기가 된다 — tauri-plugin-updater 2.11.0 이 `version_comparator` 가 없으면 서명 없는 `version` 으로 비교하고(`src/updater.rs:576-579`) 우리 `updater.rs` 는 그것을 두지 않는다(**추정이 아니라 코드로 확인**). **중으로 내림**: GitHub 릴리스나 저장된 자체 호스팅 주소를 쥔 쪽이 이미 서명된 것만 다시 내려줄 수 있다 | `brand.json` `updaterPubkey`, `ui_update.rs:104-142,553-567`, `updater.rs:202-226,371-377` | P0(키를 그대로 옮김) | 실행(키 비교)·코드 | **첫 릴리스 전** | **일부 조치** — 2026-11-18 아리베이스 전용 키로 바꿨고, 포크가 이 키를 그대로 쓰면 빌드가 실패한다(S-06). 남은 것: 서명 대상에 `product: <slug>` 를 넣고 검사, 앱 업데이트의 버전 비교. 업데이터는 그 뒤 2.14.1 로 올렸고(S-38) 2.14.1 의 비교 동작은 다시 보지 않았다 |
| S-06 | `keychainService` 가 제품마다 달라야 한다는 강제가 없었다. 모든 비밀이 키체인 항목 하나(`app/vault`)에 있어서, 포크가 `"ari-base"` 를 그대로 두면 같은 컴퓨터의 두 제품이 서로의 금고를 읽고 덮어쓴다(Windows·Linux 는 확인 창도 없다). **중으로 내림**: 원인은 포크한 쪽의 설정 실수이고 두 앱이 같은 사용자의 것이라 코드 실행은 없다 | `build.rs`, `storage/secrets.rs:27,57,115-116` | 설계 §8 | 코드 | 2026-11-18 | **조치됨** — `build.rs` `fork_guard()`: `identifier` 가 템플릿과 다른데 `keychainService`·`updateRepo`·`standaloneRepo`·`updaterPubkey`·`msiUpgradeCode` 중 하나라도 템플릿 값이면 빌드 실패. 덮는 것은 빌드 자체(식별자만 바꾼 `brand.json` 으로 빌드가 실패하는 것을 실험으로 확인). 템플릿 값 상수는 템플릿 값이 바뀌면 손으로 맞춘다 |
| S-07 | Astryx `Markdown` 은 원격 이미지를 클릭 없이 불러오고, `file://`·`vscode://`·`tauri://` 링크를 그대로 건다(새 창이 아니라 같은 창 이동). 원시 HTML·`javascript:`·`data:` 는 막힌다. 원인은 차단 목록 방식이다. **중으로 내림**: 모델이 고른 URL 로 내용이 새는 것이지 실행·파괴가 아니고, 지금 `Markdown` 은 P0 확인 화면(`app/src/astryx-check/`)에서만 쓰여 P5 전에는 살아 있지 않다 | `@astryxdesign/core` `Markdown.tsx:1117-1189`(링크)·`1211`(이미지)·`2214`, `src/utils/safeUrl.ts:25-36`, `src/Markdown/url.ts:24-27` | 설계(UI 결정) | 실행(파서 탐침) | P5(`agent-ui`)·P7(서버 CSP). 번들 화면(T1)은 CSP `img-src 'self' data:` 가 막는다. 서버가 내려주는 화면(T2·T3)은 CSP 가 없어 그대로 뚫린다 | 규칙 기록(§4.3) |
| S-08 | 앱의 HTTPS 클라이언트가 신뢰 해제된 중간 인증서를 믿었다 — `webpki-roots 1.0.9`(RUSTSEC-2026-0381), `rustls-webpki 0.103.15`(RUSTSEC-2026-0382), 처음 목록에서 빠진 `webpki-root-certs 1.0.9`(RUSTSEC-2026-0383)와 `rustls 0.23.44` 의 권고 5건. **중으로 내림**: 경로상의 공격자가 앱 통신(토큰 포함)을 보고 바꿀 수 있지만 코드 실행은 아니다(업데이트 본문은 서명 검사가 따로 있다) | `Cargo.lock`, `src/http.rs` | 물려받음 | 실행(cargo-audit) | 2026-11-18 | **조치됨** — rustls 0.23.46, rustls-webpki 0.103.17, webpki-roots·webpki-root-certs 1.0.12. 덮는 것은 전체 `cargo test` |
| S-09 | T2 를 origin 으로만 믿으면 그 origin 의 모든 문서가 신뢰된다. 지금 `local-s3.js` 는 서명 없는 GET 에 `response-content-type` 을 받아 주고, 공개 읽기 검사가 경로 정규화 **전**에 돌아 `..%2F` 로 임의 객체를 `text/html` 로 내려준다 | `server/local-s3.js:143-144,205` | 물려받음 | 실행(모듈 하네스, 재검증에서도 재현) | P7 이 `local-s3.js` 를 지운다. **이슈트래커 단독버전 0.1.2 에는 지금 살아 있다 — 그쪽 저장소에서 따로 고칠 것** | **조치됨**(이 저장소) — P7 서버 재작성이 `local-s3.js` 를 지웠고 업로드 경로가 없다. 이슈트래커 단독버전 0.1.2 는 그쪽 저장소에서 따로 고칠 것 |
| S-10 | 설계의 "T1 은 Tauri ACL 이 보장"만으로는 부족하다. 번들 화면과 원격 페이지가 같은 창을 쓰고, Tauri 는 호출한 프레임의 URL 로 Local 을 판정한다. P2 가 에이전트 명령을 로컬 capability 에 넣기만 하면 문서 커밋 게이트·epoch 바인딩을 건너뛴다 | `shell/window_login.rs:237,254`, `agent_window.rs:136,894` | 설계 | 코드 | P2. 규칙은 §4.2 | **조치됨**(P2) — 에이전트 명령 셋만 로컬 capability(`agent-local`)에 넣되 문서 커밋 게이트를 거친다: 로컬 호출자이면서 창의 커밋된 문서가 번들 화면일 때만 통과하고 epoch 에 묶인다. 덮는 테스트: `acl_tests::a_bundled_page_reaches_the_agent_commands_only_as_the_committed_local_document`, `agent_window::tests::the_decision_is_bundled_standalone_or_a_refusal`, `window_login::tests::a_bundled_page_has_a_document_of_its_own_and_loses_it_on_the_next_commit`, `tests/trust_attach.rs`. 독립 검증 뒤 두 겹을 더했다 — `http://tauri.localhost` 는 Windows(WebView2)에서만 번들 화면으로 보고 단독버전 화면 명령도 로컬 호출자를 요구한다(`trust_attach::http_tauri_localhost_is_the_bundle_only_on_windows`, Windows 분기는 컴파일해 보지 않음). 전송 계층이 요청마다(소켓·창 중계 모두) 배포가 번들 화면이거나 실행 중인 단독버전 origin 인지 묻는다(`transport::deployment_live`) — 자식이 멈추면 감시가 `end_origin` 을 부르기 전에도 거절한다(`trust_attach::the_socket_refuses_a_standalone_session_once_the_child_stops_without_end_origin`) |
| S-11 | 일회성 CLI 러너와 `runners.ask` 에 승인 경로가 없다. claude 만 `--tools Read` 로 제한되고 나머지는 등록된 그대로 돈다(aider 는 `--yes`) | `quickchat.rs:2098-2152`, `runner_ask.rs:66-75`, `runners.rs:368` | 물려받음·설계(P4) | 코드(CLI 동작은 추정) | P4. 규칙은 §4.4 | 규칙 기록 |
| S-12 | 모델·effort·mode 문자열이 검사 없이 argv 로 갔다(`model: "--yolo"`). `-` 로 시작하는 프롬프트도 플래그로 읽힐 수 있었다 | `sessions.rs:1201-1206`, `transports/cli.rs` | 물려받음 | 코드(CLI 파서 동작은 추정) | 2026-11-18 | **조치됨** — 명령 입구에서 `-` 로 시작하거나 제어 문자가 있는 값을 거부하고, gemini 모델과 aider 프롬프트는 한 낱말(`--model=`·`--message=`), codex 프롬프트 앞에 `--`, 파서를 모르는 러너는 `-` 로 시작하는 프롬프트를 거부한다. `a_dash_led_model_or_mode_is_refused_before_anything_runs_or_is_stored`(`tests/runners_routes.rs`), `cli::model_flag_tests::*` 2건, `sessions::tests::a_gemini_session_gets_its_model_as_one_word`. 이미 저장된 값은 실행 때 다시 검사하지 않는다 |
| S-13 | 도구 루프가 모델 출력을 그대로 믿는다 — 응답 어디에서든 첫 `{"tool":…}` 를 집고, 도구 이름을 목록과 대조하지 않고, 사용자 글·도구 결과로 `[tool_result]` 줄을 위조할 수 있다 | `quickchat.rs:1052,1157,1620-1692` | 물려받음·설계(§4.4 가 이 루프를 살린다) | 코드 | P4 — 파서를 그대로 옮기지 않는다. 규칙은 §4.4 | 규칙 기록 — P3 이 빠른대화의 도구 루프와 그 파서(`find_tool_json`·`parse_tool_call`)를 지웠다. P4 의 도구 루프는 이것을 옮기지 않는다 |
| S-14 | 폴더 선택 창을 페이지가 띄우고 제목도 페이지가 정한다. `too_broad` 는 정확히 같은 경로만 막아 `/System/Volumes/Data/Users/<나>`(홈과 같은 폴더)·`~/.ssh`·`~/.aws` 를 놓친다 | `projects.rs:270`, `picked.rs:96-124` | 물려받음 | 코드 | P3(작업 폴더 재설계와 함께 — 페이지가 정하는 제목 부분이 P3 에서 키로 바뀐다). T3 전 필수 | **조치됨**(P3) — 폴더 선택 창은 `workspace.register-root{key}` 하나에서만 뜨고 제목을 앱이 쓴다(`<origin 이름> — 작업 폴더 선택 (<key>)`, key 는 디코드에서 `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$`). 폴더·파일 선택 창은 한 번에 하나. `picked::refusal` 이 홈·그 조상·표준 폴더를 파일 신원(장치·inode)으로, 홈 바로 아래 점 폴더와 그 아래·`~/Library`·앱 데이터 폴더·시스템 폴더를 거절하고 쓸 때(`sandbox`)도 다시 적용한다. 덮는 테스트: `picked::tests::{another_spelling_of_home_is_still_home, credentials_app_data_and_ancestors_of_home_are_refused, only_one_dialog_is_open_at_a_time}`, `workspaces::tests::the_folder_dialog_title_is_the_apps_and_only_one_is_up_at_a_time`, `tests/workspaces.rs` › `a_malformed_key_is_refused_before_any_dialog`. Windows 쪽 신원 비교는 경로 비교로 대신하고 확인하지 않았다 |
| S-15 | MCP 프록시의 capability URL 은 소지자 토큰이다. Bash 가 허용된 에이전트는 설정 파일에서 URL 을 읽어 CLI 의 도구별 승인을 건너뛰고 직접 부를 수 있다 | `mcp_proxy.rs:196-226` | 물려받음·설계(P4) | 추정 | P4 — `write:true` 승인을 CLI 가 아니라 `ToolHost`·프록시에서 강제 | 규칙 기록 |
| S-16 | 계정별 설정 폴더(§6.5)에는 실행되는 내용이 있다(훅·`apiKeyHelper`·MCP 서버 명령). `CLAUDE_CONFIG_DIR`·`CODEX_HOME`·`HOME` 이 거부 환경변수 목록에 없어 페이지가 `runners.update` 로 바꿀 수 있다(네이티브 확인 창은 뜬다) | `runners.rs:762-791` | 설계(P4) | 코드 | P4. 규칙은 §4.4 | 규칙 기록 |
| S-17 | 단독버전 관리자 토큰이 30일 유효하고 서명 비밀이 바뀌지 않는다. 서버가 멈춘 뒤 다른 프로세스가 그 포트를 잡으면 열린 창이 토큰을 계속 보낸다 | `standalone/server.rs:26`, `standalone/mod.rs:393-410`, `server/start.js:207-213,375` | 물려받음 | 코드(창이 계속 보낸다는 부분은 추정) | P7 — 시작할 때마다 새 비밀, 수명은 분 단위 | **조치됨** — 시작할 때마다 새 비밀(앱이 만들어 자식 환경으로만 넘기고 키체인에 두지 않는다), 수명 15분, `aud` 는 창 `web`·프록시 `mcp` 이고 서버가 필수로 본다. 창은 `resolve_window_login` 때마다 새로 서명받고, 도중의 401 은 `standalone_renew_login` 이 앱에서 서명한다. 덮는 테스트: `server::tests::{ready_stop_and_token, every_start_signs_with_a_new_secret, no_token_before_ready}`, `standalone::commands::tests::a_renewal_is_for_the_running_servers_window_only_and_is_filed_first`, `window_login::tests::only_a_server_window_on_the_running_standalone_origin_is_signed_in_by_the_app`, `tests/standalone_lifecycle.rs` `the_app_side_of_the_run_contract`(재시작 뒤 이전 실행의 토큰은 401), `server/test/http.test.js` "every /api route needs a valid token"(`aud` 없음·다른 `aud`) |
| S-18 | 봉인한 대화 내용이 DB 옆에 평문으로도 쌓인다(`stream.jsonl`, `quick-logs/*`, 첨부 원본, `permissions.summary`) | `sessions.rs:1312-1325,2242`, `quickchat.rs:2113-2129`, `attachments.rs:893`, `db.rs:496-497` | 물려받음 | 코드 | §7 스키마 v1 을 새로 만들 때(P2~P3) | **일부 조치**(P3) — 새 스키마(`agent.sqlite3` v1)에서 `permissions.summary`·`workspaces.meta`·`attachments.name` 을 봉인 열로, `context`·`instructions` 는 `context_blob` 에 봉인. CLI 원문 흐름(`stream.jsonl`)은 더 쓰지 않고, 단발 턴의 출력 폴더는 턴마다 UUID 로 만들어 끝나면 지우며, `projects.json` 은 없어졌고, `sessions/index.json` 에는 제목·이슈 필드와 경로가 없다. 첨부는 대화를 지우면 함께 지운다. 덮는 테스트: `headless_session` 의 (c) 단계(데이터 폴더 아래 어디에도 프롬프트·답이 평문으로 없다), `conversations::tests::context_and_instructions_are_sealed_and_returned_by_snapshot_and_list`, `oneshot::tests::a_one_shot_turn_never_writes_its_logs_where_the_conversation_id_points`, `attachments::tests::removing_a_conversation_removes_its_files`, `db::tests::a_blob_moved_to_another_row_column_or_table_cannot_be_opened`. 남은 것: 첨부 원본 바이트는 평문이다(러너가 경로로 연다) |
| S-20 | 데이터 폴더 권한을 좁히지 않았다(기본 umask). 다른 OS 계정이 DB·대화 기록·`mcp.json` 의 capability URL 을 읽는다. Linux 에서 중, macOS·Windows 에서 하 | `storage/mod.rs:140`, `db.rs:35`, `vault.rs:99-103` | 물려받음 | 코드 | 2026-11-18 | **조치됨(Unix)** — 데이터 폴더 0700, DB 파일 0600 으로 만든다(`-wal` 도 0600). `storage::tests::the_data_directory_and_the_database_are_created_owner_only`. Windows 쪽은 읽어서만 확인했고, 이미 있던 폴더의 권한은 바꾸지 않는다 |
| S-21 | `npx tauri signer sign` 이 서명 키를 환경에 둔 채 돈다. 로컬 CLI 가 없으면 npx 가 npm 의 무관한 `tauri` 패키지를 받아 실행한다 | `server/scripts/build-package.sh:247` | 물려받음 | 코드 | P7(스크립트 재작성) — 로컬 바이너리를 경로로 직접 호출 | **조치됨** — `build-package.sh` 가 키가 환경에 있을 때만 저장소의 `node_modules/@tauri-apps/cli/tauri.js` 를 경로로 부르고, 없으면 멈춘다(`npx` 없음). 스크립트라 자동 테스트는 없다 |
| S-22 | Windows 자격 증명 관리자의 크기 한도(약 2,560바이트)를 금고 항목 하나가 넘을 수 있다. 넘으면 저장이 전부 거부된다(닫힌 쪽으로 실패) | `secrets.rs:216-219`, `login_vault.rs:61` | 물려받음 | **미확인**(한도 값을 소스에서 확인 못 함) | 계정 모델(P4) 전에 Windows 에서 확인 | 미확인 |

### 3.3 하

| ID | 내용 | 위치 | 조치 시점 | 상태 |
|---|---|---|---|---|
| S-19 | TS 클라이언트가 AES-GCM nonce 를 재사용할 수 있었다. 송신 카운터가 세션 키가 아니라 클라이언트에 붙어 있어, `sealCommand` 가 기다리는 사이 재협상(401 재시도·`reopen()`)이 끼면 옛 키로 seq 0 을 다시 쓴다. **하로 내림**: 루프백 클라이언트에만 있고, 명령 봉인은 `sendTurn` 으로 직렬화돼 재협상이 끼는 좁은 경우뿐이며, 프레임은 ECDSA 서명도 받아 위조가 앱을 통과하지 못한다 | `packages/agent-client/src/relay/client.ts:498,521-525,933-944` | 2026-11-18 | **조치됨** — 카운터를 세션 객체로 옮겼다. `client.test.ts` › `never repeats a seq under one key when a re-negotiation lands mid-seal`. 남아 있던 정합성 버그(`postCommand` 가 봉인 뒤 세션 헤더를 다시 읽던 것)도 P3 에서 고쳤다 — `client.test.ts` › `names in the header the session whose key sealed the frame, when a re-negotiation lands mid-seal` |
| S-23 | 단독버전 자식이 죽어도 창 승인이 남았다(`end_origin` 을 부르지 않았다). 죽은 뒤 약 2초간 `is_origin` 도 참이었다 | `standalone/server.rs:423`, `standalone/mod.rs:242` | 2026-11-18 | **조치됨** — `server::tests::a_server_that_died_is_not_the_origin_while_its_pipe_drains`, `standalone::tests::the_origin_a_run_leaves_is_the_one_whose_windows_end`. 감시 배선 자체는 테스트가 없지만, P2 부터 중계 프레임마다 실행 중인 자식의 origin 인지 다시 본다(`agent_window::frame_allowed`, `trust_attach::when_the_standalone_child_is_gone_its_window_cannot_attach_or_relay`) |
| S-24 | `ready.origin` 을 자식 stdout 에서 받은 그대로 믿었다. 나중에 온 `ready` 줄이 origin 을 바꾸고, `http://127.0.0.1:<port>` 인지 검사하지 않았다 | `standalone/server.rs:360-396` | 2026-11-18 | **조치됨** — `server::tests::a_ready_line_whose_origin_is_not_the_loopback_at_its_port_is_a_boot_failure`, `server::tests::a_second_ready_line_does_not_replace_the_origin` |
| S-25 | `yarn astryx-check` 는 개발 모드라 CSP 가 적용되지 않는다. Astryx 가 `script-src 'self'` 아래에서 도는지는 빌드된 화면으로 따로 봐야 한다 | `tauri-2.12.5/src/protocol/tauri.rs:183` | P0 수동 확인(설명서 §3) | 미조치 |
| S-26 | Astryx 확인 페이지가 릴리스 빌드 입력에 들어 있었다(IPC 권한은 없다) | `app/vite.config.ts:18-21` | 2026-11-18 | **조치됨** — `ASTRYX_CHECK=1` 일 때만 입력에 넣는다. 덮는 자동 테스트는 없고 `yarn vite:build` 출력(세 페이지)으로 확인했다. `ASTRYX_CHECK=1` 을 둔 채 `tauri build` 하면 들어간다(`build-ui-bundle.sh` 는 이 변수를 비운다) |
| S-27 | macOS 에서 연결된 서버 페이지가 모든 딥 링크를 듣는다. `deepLinkScheme` 이 null 인 지금은 영향이 없다. **이슈트래커에는 살아 있다**(`sitk://oauth?code=` 를 연결된 페이지가 받는다) | `lib.rs:544`, `servers.rs:1158` | P1(위젯 삭제 뒤 `core:event:allow-listen` 제거) | **조치됨**(P1) — 위젯을 지운 뒤 앱이 원격 페이지로 보내는 Tauri 이벤트가 없어 서버 capability 에서 `core:event:allow-listen`·`unlisten` 을 뺐다(`acl_tests::a_connected_servers_page_reaches_the_window_commands_and_nothing_else` 가 거부를 확인) |
| S-28 | 작업 폴더 루트가 origin 사이에 공유된다(`ensure_allowed_cwd` 가 전체 합집합) | `sandbox.rs:122,141`, `context.rs:237` | P3 — `(origin, workspace_key)` 재설계가 origin 별로 나눠야 한다(스키마 재시작과 함께). T3 전 필수 | **조치됨**(P3) — 허용 폴더는 묻는 origin 의 작업 폴더뿐이고(`sandbox::allowed_roots`), 기본 폴더는 앱 자체 화면·단독버전 origin 만 쓴다. 작업 폴더는 `(origin, key)` 로 등록되고 다른 origin 의 ID 는 `workspace_not_found`. 덮는 테스트: `sandbox::tests::{a_root_registered_by_one_origin_is_refused_from_another, the_default_folder_is_for_bundled_and_standalone_origins_only}`, `tests/workspaces.rs` › `another_servers_workspace_is_not_found_rather_than_refused`, `m3_gaps::a_start_in_a_foreign_or_rootless_workspace_is_refused_not_defaulted`, `picked::tests::a_picked_path_is_accepted_for_its_origin_only` |
| S-29 | cwd 를 쓰는 시점에 다시 검사하지 않는다(심볼릭 링크 바꿔치기) | `sessions.rs:988` | P3 — 실행 시점 재검사가 P3 이 다시 키를 거는 sandbox 함수를 불러야 한다 | **조치됨**(P3) — `sandbox::cwd_for` 가 시작·재개·재실행·대체 세션·단발 턴마다 폴더를 다시 풀고 정규화해 그 origin 의 허용 집합과 대조하며, 등록한 뒤 정규 경로가 바뀐(심볼릭 링크로 바뀐) 루트는 아무것도 허락하지 않는다. 세션은 경로 대신 `workspaceId` 를 저장한다. 덮는 테스트: `sandbox::tests::a_root_swapped_for_a_symlink_after_registration_is_refused_at_spawn`, `m3_gaps::a_root_swapped_for_a_symlink_after_start_is_refused_at_the_next_spawn`(아무것도 띄우지 않음). 남는 창: 검사와 자식의 `current_dir` 사이에 같은 사용자 프로세스가 경로 구성 요소를 바꾸는 경우 |
| S-30 | `confirm_answer` 에 질문 ID 가 없어 늦은 클릭이 다음 질문을 승인할 수 있다. `settings`·`logs` 창도 이 명령을 가진다 | `confirm_window.rs:124-130,207-211` | P2 | **조치됨**(P2) — 질문마다 ID, `confirm_answer(id, approved)` 는 그 질문에만 답하고 두 확인 명령은 `confirm` 창 말고는 거절한다. `confirm_window::tests::{a_late_answer_to_an_earlier_question_does_not_decide_the_next_one, only_the_confirm_window_may_read_or_answer_the_question}` |
| S-31 | 첨부 — 한도가 대화 ID 별인데 ID 를 페이지가 정한다. 대소문자만 다른 ID 가 APFS 에서 충돌한다 | `attachments.rs` | P3(ID 형식 검사와 함께) | **조치됨**(P3) — 파일 이름은 대화 ID·첨부 ID 의 SHA-256(소문자 16진)이라 페이지 ID 가 경로가 되지 않고 대소문자만 다른 ID 는 두 파일이다. 대화별 한도 옆에 origin 한도(파일 200개·500 MiB)를 쓰기 전에 센다. ID 는 디코드에서 형식을 검사한다. 덮는 테스트: `attachments::tests::{ids_differing_only_in_case_are_two_files_named_by_digest, the_origin_ceiling_refuses_before_anything_is_written, the_attachment_directories_are_owner_only}`, `ids::tests::*`, `transport_routes::a_malformed_id_is_refused_where_it_is_decoded_and_stores_nothing` |
| S-32 | 브라우저 쪽이 수신 `seq` 를 검사하지 않는다(앱은 한다). T3 가 생기면 중 | `client.ts:594-647` | T3 전 | 미조치 |
| S-33 | 단독버전 패키지 되돌리기 — 설치된 것과만 비교해서, 지운 뒤나 첫 설치 때 옛 서명본이 깔린다 | `standalone/release.rs:330-337` | P7 | **일부 조치** — 릴리스 설치가 남기는 `standalone/highest-version`(패키지·데이터 밖, 올리기만 한다)보다 낮은 패키지도 거절한다. 덮는 테스트: `release::tests::a_downgrade_is_refused`(패키지를 지운 뒤에도), `package::tests::the_highest_version_only_rises_and_outlives_both_deletions`. 남은 것: 이 컴퓨터의 첫 설치는 막지 못한다(서명된 최소 버전이 필요) |
| S-34 | 서명 비밀이 Node 프로세스 환경에 계속 남아 자식 프로세스가 물려받는다 | `server/start.js:97,374` | P7 | **조치됨** — `config.js` 가 읽은 직후 `process.env` 에서 지운다. 덮는 테스트: `server/test/config.test.js` "the secret leaves the environment" |
| S-35 | 저장 키를 잃으면 조용히 새 키를 만든다 — 기존 행이 이유 없이 하나씩 실패한다 | `storage/mod.rs:276-286` | 스키마 v1 | **조치됨**(P3) — 데이터베이스가 있는데 키가 없으면 새 키를 만들지 않고 `StorageKeyLost` 로 저장소를 열지 않는다(앱은 뜨고 로그가 이유를 적는다). 복구는 P6 설정 화면 전까지 파일을 지우는 것이다. 덮는 테스트: `storage::tests::a_database_without_its_key_is_not_given_a_new_one` |
| S-36 | 프롬프트가 argv 에 실려 다른 로컬 사용자가 `ps` 로 본다 | `runners.rs:311-376` | P4 | 미조치 |
| S-37 | 개발 빌드가 같은 브랜드의 설치본과 데이터 폴더·키체인을 함께 쓴다. 개발 빌드의 실행 파일 이름이 `issue-tracker-desktop` 이라 WebKit 저장소를 이슈트래커 개발 빌드와 함께 썼다(추정) | `Cargo.toml:2`, `dev-sign-run.sh` | 2026-11-18(패키지 이름) · 개발용 식별자 분리는 P8 | **일부 조치** — Cargo 패키지를 `ari-base-desktop` 으로 바꿨다(User-Agent 도 따라 바뀜, `http.rs` `the_agent_names_itself_on_the_wire`). 남은 이름: codex `clientInfo`(`runtime/codex.rs:73`), `RULE_LIST_IDENTIFIER`(`shell/content_filter.rs:54`), `app/package.json` `name`, `publish-github.sh` `BINARY`. 개발용 식별자 분리는 P8 |
| S-38 | 그 밖의 권고 — `zip 4.6.1`, `libsqlite3-sys 0.35`, `crypto-bigint 0.5.5`, `vite 8.3.0`(개발 서버만). 재검증에서 처음 목록이 놓친 것: `tokio`, `quinn-proto`, `chrono`, `rustix`(S-08 에 넣은 rustls 계열 외). `yarn audit` 는 devDependencies 를 놓치므로 OSV 로 본다 | `Cargo.lock`, `yarn.lock` | 2026-11-18(Rust 쪽) | **일부 조치** — zip 9.7.0(업데이터 2.14.1), libsqlite3-sys 0.39.1(rusqlite 0.41), ctutils 0.4.8. 남은 것: `crypto-bigint`(RUSTSEC-2026-0387, p256 0.14 계열로 올려야 한다), `quinn-proto`·`quinn-udp`(잠금 파일에만 있고 컴파일되지 않는다), `tokio`·`rustix`·`glib` 의 unsound 경고와 unmaintained 경고, `vite` 와 JS 쪽 OSV 확인 |
| S-39 | `@astryxdesign/core` 의 `postinstall` 이 상위 폴더들에서 `@astryxdesign/cli` 모듈을 찾아 import 한다 | `node_modules/@astryxdesign/core/scripts/postinstall.mjs:55-66` | 2026-11-18 | **조치됨** — `.yarnrc` 에 `ignore-scripts true`, 설치는 `--frozen-lockfile`. 덮는 자동 테스트는 없고 `node_modules` 를 지운 뒤 다시 설치해 테스트가 도는 것으로 확인했다. 설치 스크립트가 필요한 의존성은 없다 |

확인했고 문제없는 것: 팝업 기본 거부, iframe(프레임 origin 기준 ACL + 커밋 게이트), `127.0.0.1`·`localhost`·IPv6 구분(정확 일치), DNS 리바인딩(양쪽 서버의 Host 검사), 리다이렉트·이동(커밋마다 새 epoch), 루프백 리스너(바인딩·Host·Origin·서명 프레임·seq·본문 한도), 정적 파일 경로 탈출, 브라우저 키(추출 불가), 화면의 `v-html`(상수 아이콘만), Astryx 확인 창(일치하는 capability 가 없어 IPC 0), 딥 링크 블록이 없는 중간 상태(플러그인이 아무것도 등록하지 않음), 저장소에 커밋될 비밀 없음(걸린 것은 전부 고정값 테스트 데이터).

## 4. 이후 단계가 지켜야 할 규칙

### 4.1 권한 상자 (S-01) — P2~P4, T3 전 필수
- 페이지는 어떤 요청이든 **거절**할 수 있고, **읽기 전용** 도구만 승인할 수 있다.
- 쓰기·실행 도구의 승인, `bypassPermissions`·`dontAsk`·`auto` 모드 설정은 네이티브 확인 창이나 로컬 전용 설정으로만 한다.
- 이미 있는 `native` 게이트(`runtime/permissions.rs` `decide`)를 넓혀 쓴다. 두 번째 게이트를 따로 만들지 않는다.
- `--allow-dangerously-skip-permissions` 는 그 승격이 있었던 세션에만 붙인다.
- 설계서 §5.1 의 "공통 완화: 권한 상자"는 이 규칙이 들어간 뒤에야 성립한다.
- **P2 구현**(CLI 러너 대화): 요청을 올릴 때 `permissions::gate_for` 가 세 갈래(`Page`·`NativeOnly`·`Elevated`, 기존 `permissions.native` 열)로 가른다. 페이지 혼자 승인하는 것은 질문(`AskUserQuestion`)과 `TodoWrite` 뿐이다 — claude 는 작업 폴더 밖을 읽을 때만 묻기 때문에 읽기 도구도 승격이 필요하다. 강제는 `PermissionTable::decide` 한 곳(거절은 `NativeOnly` 말고 어디서나 통과). 승격은 대화마다 한 번 네이티브 확인 창에서(`CommandCore::ask_elevation`), 메모리에만, 확인 창이 보여 준 작업 폴더에만, origin 마다 질문 하나·거절 뒤 60초 쉼. 확인 창이 떠 있는 동안 대화가 끝나면 "허용"은 아무것도 주지 않는다. 이미 있는 대화 ID 로 오는 `conversation.start` 는 거절한다. 번들 화면(T1)은 기본이 승인 단계이고 bypass 계열 모드는 어느 단계든 묻는다(`permissions::{baseline, mode_needs}` — 모르는 모드는 bypass). 시작·모드 변경·재실행·이어 하기·빠른대화가 모두 호출자 단계로 모드를 자르고, 자른 claude 실행에는 `--permission-mode default` 를 명시한다. 빠른대화 중지는 상주 자식을 끝낸다. `--allow-dangerously-skip-permissions` 는 `sessions::launch_args` 가 bypass 승격일 때만 붙인다. 페이지의 거절은 `option_id` 와 상관없이 거절로 간다(`sessions::permission_reply`). "항상 허용"은 CLI 세션 범위로만 돌려준다(claude 는 규칙의 `destination` 을 `session` 으로, ACP 는 한 번 허용으로, codex 는 원래 세션 범위뿐). 남은 것은 S-01 의 상태 칸.

### 4.2 신뢰 판정 (S-10, S-09) — P2
- T1 판정은 `on_bundled_page(label)` 로만 한다. `is_picker_url` 이나 `committed_origin().is_none()` 은 `about:blank`·`blob:` 문서에도 참이라 쓰지 않는다.
- T1 에도 고정 가상 origin 을 `deployment_id` 로 주고 `approve_window` 로 epoch 에 묶는다 — 같은 탭이 원격 페이지로 이동하면 승인이 끝나야 한다.
- 번들 에이전트 화면은 URL 쿼리·해시, `postMessage`, `window.name` 을 입력으로 쓰지 않는다.
- T2 origin 은 앱의 정적 번들과 API 만 내려준다. 사용자 콘텐츠는 다른 origin 으로 보내거나 `Content-Disposition: attachment` + `CSP: sandbox` 로 내려준다.
- 프로토콜 ID(`commandId`·`conversationId`·`clientRequestId`·첨부 ID)는 디코드 시점에 `config::is_safe_component` 로 검사한다(P3).
- **P2 구현**: 판정은 `shell/agent_window.rs` `decide` 하나다. T1 은 가상 origin `app://bundled`(`deployments::BUNDLED_ORIGIN`)로, `window_login::on_bundled_page` 가 참이고 창이 서버 창이나 설정 창일 때만. T2 는 서버 창의 커밋된 origin 이 실행 중인 단독버전 자식의 origin 과 정확히 같을 때만(`standalone::is_live_origin` — 멈추는 중·끝난 자식은 아니다). 나머지는 `not_trusted` 로 거절하고, 원격 서버 창도 T3 전까지는 그렇다. 창 게이트(`window_login::passes_gate`)는 에이전트 명령 셋에만 "로컬 호출자 + 번들 화면" 갈래를 더했고, 문서 도장은 `agent_document` 다. 승인은 `install_if_current` 가 epoch 에 묶고, 중계 프레임마다 `frame_allowed` 가 문서·신뢰·epoch 를 다시 본다. 전송 계층도 요청마다 배포가 살아 있는지 본다(`transport::deployment_live`). 번들 화면 판정의 `http://tauri.localhost` 는 Windows 에서만이고, 단독버전 화면 명령도 로컬 호출자일 때만 통과한다. 세 번째 줄(번들 에이전트 화면의 입력)은 화면이 생기는 P6 의 규칙이다 — 원격 페이지가 서버 창을 번들 화면으로 이동시킬 수 있으므로 그 화면이 URL·`postMessage`·`window.name` 을 입력으로 쓰면 안 된다. 네 번째 줄은 P7.

### 4.3 대화 화면 (S-07) — P5·P7
- `AgentChatWindow` 는 원격 이미지를 "눌러서 불러오기" 자리표시로 그린다. 같은 origin·`blob:`·첨부 URL 만 바로 그린다.
- 링크는 `http`·`https` 만 허용하고 앱의 opener 로 시스템 브라우저에 넘긴다.
- T1 CSP 는 `script-src 'self'`, `img-src 'self' data:`, IPC 전용 `connect-src`, `frame-ancestors 'none'` 을 유지한다.

### 4.4 도구 호스트·일회성 러너·`agent.ask` — P4
1. `write:true` 도구 승인은 HTTP 루프·MCP 프록시·CLI 모두 `PermissionTable::raise` 를 거친다(4.1 규칙).
2. 도구 호출은 목록과 대조한다 — 이름이 그 origin 의 `tools/list` 에 있어야 하고, 인자는 `inputSchema` 로 검증해 오류를 모델에 돌려주며, 턴당 호출 수·인자 크기·결과 크기·시간 한도를 앱이 건다.
3. 엄격하게 읽는다 — 네이티브 tool-call 필드나 JSON 객체 하나뿐인 응답만 받는다. 산문에서 찾지 않는다. 도구 결과는 사용자 턴처럼 보이지 않게 감싸고 사용자 글은 이스케이프한다.
4. 대상은 대화가 속한 origin 의 `/api/mcp` 로 고정한다. 도구 인자나 목록 항목이 URL·호스트를 실을 수 없고, 자격 증명을 실은 리다이렉트는 따라가지 않는다. T1 대화가 단독버전 도구를 빌리는 연결은 앱이 정한다.
5. 우회로를 두지 않는다 — HTTP 러너·일회성 세션이 `ToolHost` 를 건너뛰는 CLI 내장 도구를 갖지 않는다.
6. `agent.ask` 는 도구도 MCP 도 없다. 앱이 이름을 지은 0700 임시 폴더에서 돌고, 페이지의 mode 를 쓰지 않고, 모델 문자열을 검사하고, 제한할 수 없는 러너(aider `--yes`·goose·cursor-agent)는 거부한다. 240초 제한을 유지하고 프롬프트·답 크기 한도를 더한다.
7. 계정 폴더는 앱이 앱 데이터 아래에 0700 으로 만든다. 경로는 검증된 계정 ID 에서만 나오고, 내용은 고정 템플릿에서만 나오며, 작업 폴더·임시 폴더 아래에 두지 않는다. `CLAUDE_CONFIG_DIR`·`CODEX_HOME`·`HOME`·`XDG_CONFIG_HOME`·`GEMINI_*` 는 페이지가 준 러너 env 에서 거부하고 계정 모델만 설정한다.

### 4.5 서버 재작성 — P7
- **바인딩**: 기본 `127.0.0.1`. 루프백이 아닌 주소에서 `AUTH_MODE=none` 이면 시작을 거부한다. Docker 이미지는 `AUTH_MODE=token` 이 기본이고 비밀이 없으면 닫힌 쪽으로 실패한다.
- **Host**: 정확 일치 421 검사를 유지한다. 원격 배포는 설정된 공개 호스트와 비교한다.
- **Origin·CORS**: 단독버전은 CORS 헤더를 내지 않는다. `Origin` 헤더가 있는데 자기 origin 이 아니면 거부한다(CLI MCP 클라이언트는 `Origin` 을 보내지 않는다).
- **CSRF**: 인증은 `Authorization: Bearer` 헤더로만 하고 쿠키를 쓰지 않는다. 상태를 바꾸는 라우트와 `/api/mcp` 는 `Content-Type: application/json` 을 요구한다.
- **토큰**: `alg` 를 HS256 으로 고정하고 `exp` 를 검사한다. 화면용(`web`)과 프록시용(`mcp`) `aud` 를 나눈다. 수명은 분 단위. 비밀은 읽은 직후 `process.env` 에서 지운다.
- **`/api/mcp`**: 자격 증명은 `mcp_proxy` 나 코어 도구 루프만 넣는다. 인자는 서버에서 `inputSchema` 로 검증한다. `write:true` 는 클라이언트가 보낸 플래그가 아니라 앱의 권한 상자가 강제한다. 크기·빈도 한도와 호출 로그를 둔다. 임의 URL 을 가져오거나 데이터 폴더 밖 경로를 만지는 도구를 두지 않는다.
- **정적 파일**: `web/dist` 에 CSP(`default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'`)와 `X-Content-Type-Options: nosniff` 를 붙인다. 인라인 스타일만 허용한다 — Astryx 가 실행 중에 `<style>` 요소(테마 층·겹침 화면 동작·스크롤 고정·코드 색)를 넣기 때문이고, 앱 자체 화면의 CSP 도 같다. 스타일은 코드를 실행하지 못하고 그것이 부르는 자원은 나머지 지시어(`img-src`·`connect-src`·`default-src`)에 그대로 묶인다. 스크립트는 `'self'` 만이다 — 인라인 스크립트를 열면 끼어든 마크업 한 조각이 그대로 코드가 된다. 업로드는 서버가 정한 content-type 과 `attachment` 로만 내려준다.
- **경로**: 허용·거부 판단 전에 정규화하고 가둔다.
- **빌드**: 서명 도구는 경로로 직접 부른다(`npx` 금지). Node 바이너리 체크섬 고정과 `--ignore-scripts` 를 유지한다.

### 4.6 프로토콜 v2 — P3 (지켰다)
- `SITKRELAY-*` 라벨은 바꾸지 않았다(제품 구분은 키가 한다). 헤더는 `x-agent-session` 이고 Rust 는 상수 `transport::session::SESSION_HEADER` 하나, 테스트도 그 상수를 쓴다. 소켓(`/v1/ws`)은 없어졌다.
- 명령의 `commandId`·`clientRequestId`·`conversationId`·`generation` 은 그대로 서명·교차 검사 대상이다. 이제 셋은 디코드에서 형식도 검사한다(`runtime/ids.rs`, 경로·프레임·안쪽 메시지).
- **벡터는 다시 만들지 않았다.** `vectors.json` 은 바이트 그대로이고, v2 봉투 사례 8개를 `vectors-v2.json` 에 더했다(`gen-v2-envelope-cases.mjs` 가 v1 을 먼저 재현한 뒤 만든다). 양쪽 구현이 두 파일을 다 재현한다.
- 스키마 v1 의 봉인 AAD 는 `SITKRELAY-DB-v2 ‖ 표 ‖ 열 ‖ 기본 키` 다 — 한 행의 봉인 열(`start_blob`·`context_blob`, `permissions` 의 셋)을 서로 바꿔 읽을 수 없다.
- `transport/remote.rs` 를 지우면 "로그에 키가 없다" 테스트(`tests/remote_transport.rs:1338`)가 함께 사라진다 — 대체 테스트를 둔다.

## 5. 저장소 위생 — 첫 커밋·공개 전

저장소는 공개한다(2026-11-18 결정).

| 항목 | 위치 | 언제 | 상태 |
|---|---|---|---|
| 고객사 이름과 고객사 번들 식별자 | `app/README-release.md`, `docs/design-ari-base.md:390,440`, `docs/manual-ari-base.md`, `docs/research/*`, `protocol/README.md:42`, Rust 주석·테스트 라벨(`runtime/dedupe.rs:6`, `runtime/deployments.rs:1029,1034,1241`, `storage/db.rs:1196`, `tray.rs:427`, `state.rs:242` 등) | 첫 커밋 전 | 정리함(2026-11-18) |
| AWS 버킷·테이블 이름 | `app/scripts/publish.example.env:9`, `publish-release.sh:18,21` | 첫 커밋 전 | 정리함 — 두 파일을 지웠다(S-04) |
| 서명 키 보관에 관한 운영 정보 | `app/README-release.md:31,79-80,177`, `app/scripts/build-ui-bundle.sh` 사용 예 | 첫 커밋 전. 저장소 밖 일: 서명 키 보호를 점검한다 | 정리함 |
| 절대 경로·사용자 이름 | `CLAUDE.md:15`, `docs/design-ari-base.md:21`, `docs/manual-ari-base.md`, `docs/research/*` | 공개 전 | 정리함 |
| 라이선스 — `app/package.json` 은 `PolyForm-Internal-Use-1.0.0`, LICENSE 파일 없음. 내부 사용 전용 조건은 "다른 제품이 포크한다"와 맞지 않는다(법률 자문이 아니라 위험 항목이다) | `app/package.json` | 공개 전 | 미정 |
| `IST-`·`RLY-` 티켓 번호 약 2천 개, `issue-tracker-*` 패키지 이름, `server/CHANGELOG.md` | 전체 | P8 | P8 대기 |

## 6. 이후 단계에서 없애면 안 되는 통제

P1(삭제)·P2(신뢰 모델 교체)가 건드리는 영역에 있는 것들이다. 지울 코드와 섞여 있으므로, 지울 때 테스트를 함께 지우지 말고 옮긴다.

| 통제 | 위치 | 덮는 테스트 |
|---|---|---|
| 문서 커밋 게이트 | `window_login.rs:237,301-339` | `acl_tests` 의 `only_the_committed_documents_origin_passes_the_token_gate` 외 3 |
| 커밋마다 새 epoch, 창이 닫히면 문서 종료 | `window_login.rs:113,163` | `every_commit_and_the_window_closing_end_the_document`, `tests/app_window.rs` |
| 번들 화면의 양성 판정 | `window_login.rs:254`, `servers.rs:151` | `only_a_committed_bundled_page_opens_the_standalone_commands` |
| 승인 설치·사용(epoch 로 대체) | `agent_window.rs:111,267`(`install_if_current`·`frame_allowed`), `transport/session.rs` `approve_window` | `the_relay_speaks_for_the_committed_origin_only`, `tests/trust_attach.rs` |
| 신뢰 판정 T1·T2(그 밖은 거절) | `agent_window.rs:163`(`decide`), `window_login.rs:320`(`passes_gate`) | `the_decision_is_bundled_standalone_or_a_refusal`, `a_bundled_page_reaches_the_agent_commands_only_as_the_committed_local_document`, `tests/trust_attach.rs` |
| 권한 상자(S-01) — 게이트 세 갈래·승격·모드 게이트·skip 플래그·거절 존중 | `permissions.rs:161-313,681`, `commands.rs:940`, `sessions.rs:1150,2500` | S-01 의 상태 칸에 적은 테스트 |
| 창 중계 한도(`/v1/` 와 GET·POST 만, Origin 은 커밋된 origin) | `transport/local.rs:740-758` | `the_relay_refuses_what_is_not_a_v1_request` |
| `seq` 예약·재전송 거부 | `transport/session.rs:912-954` | `security_local.rs:929,959,1435,1463,1601` |
| 원격 페이지 capability(고정 목록, `local:false`) | `servers.rs:1154`, `build.rs` `verify_command_list` | `a_connected_servers_page_reaches_the_window_commands_and_nothing_else` 외 |
| 루프백 전용 바인딩, Host 검사 | `transport/local.rs:192-230,337`, `guard.rs` | `binding_never_lands_on_a_wildcard_address`, `security_local.rs:645` |
| 단독버전 origin 정확 일치 | `standalone/server.rs:216,423` | `ready_stop_and_token` |
| 자식 프로세스는 비운 환경으로, 비밀은 env 로(argv 금지) | `standalone/server.rs:35-37,259-271` | `the_child_gets_a_cleared_environment_…` |
| MCP 프록시 — 실행마다 무작위 capability, Origin 거부, 자격 증명은 대화의 origin 으로만 | `mcp_proxy.rs:93-126,189-200`, `sessions.rs:1006-1032` | `tests/mcp_proxy.rs:195,269,291` |
| 권한 조회 범위(배포·대화·ID), 해시·턴 재검사, 첫 답만 인정 | `permissions.rs:623-700` | `permissions.rs` 의 단위 테스트, `tests/remote_permissions.rs` |
| 작업 폴더 루트는 네이티브 선택 창에서만, 정규화 뒤 포함 검사 | `picked.rs:96-168`, `sandbox.rs:72-196` | `picked::tests::*`, `tests/workspaces.rs` |
| 러너 검증(프리셋 argv, 바이너리 위치, 외부 실행·env 는 네이티브 확인) | `runners.rs:762-841,871-916,1016-1047` | `tests/runners_routes.rs:318-421` |
| 비밀의 평문 대체 저장 없음 | `secrets.rs:79-106`, `storage/mod.rs:139-161` | `without_a_protected_store_the_app_gets_no_storage_at_all` |
| 봉인 AAD = 라벨 ‖ 테이블 ‖ PK | `db.rs:719-731` | `a_blob_moved_to_another_row_or_table_cannot_be_opened` |
| 화면 번들 — 내려받을 때와 매 실행 때 서명 검사, `build` 증가·`api` 일치 | `ui_update.rs:116-118,176-185,553-567` | `a_tampered_archive_falls_back` 외 7 |
| 단독버전 패키지 — 쓰기 전에 서명 검사, 이름·플랫폼·계약·버전 범위 | `package.rs:308-331,398-409` | `a_signature_from_another_key_is_no_install_…` 외 |
| `tauri.conf.json` 이 `brand.json` 과 다르거나, 포크가 템플릿 값을 그대로 두면 빌드 실패 | `build.rs` `brand()`·`fork_guard()` | 빌드 자체 |

P2 에서 `tests/security_local.rs` 를 비롯한 통합 테스트는 세션을 창 승인(`tests/common` 의 `approve_windows`)으로 만들도록 옮겼고 단언은 그대로다. 임대 이음매는 `auth::LeaseGate` 로 남아 `security_local::a_refused_lease_stops_a_new_turn_and_leaves_the_running_one_alone` 이 덮는다.

테스트가 없는 것: TS 쪽 버전·방향 검사(`client.ts:599,610`), 공개키가 없을 때의 동작. (`bypassPermissions` 거부·`confirm_answer` 의 질문 묶음·도구 이름 허용 목록은 P2 가 테스트를 더했고, git 리비전은 P1 이 모듈째 지웠다.)

## 7. 보지 않은 것

- Windows 고유 동작(경로·ACL·WebView2 의 `http://tauri.localhost` 이동·`icacls`). 전부 추정이다. S-20 의 Windows 쪽 코드도 컴파일해 보지 않았다.
- `auth/*`(등록·임대), `crypto/records.rs`·`transport/remote.rs`(삭제 예정이라 훑어만 봄), `device_identity.rs` 의 SAS 로직, `vc_runtime_win.rs`.
- Tauri 업데이터 플러그인 2.14.1 의 소스. 재검증은 2.11.0 의 소스를 읽었다(S-05).
- CLI 들의 실제 파서 동작(gemini `--yolo`, goose·cursor-agent 의 무인 모드). codex·aider 는 `--help` 로만 확인했다(S-12).
- GitHub 에 `TypoStudio/ari-base-*` 저장소가 있는지.
- 이슈트래커 저장소의 `api/`·`web/`(CORS 블록과 S3 키 형식만 봄).
