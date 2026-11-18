# 루프백 호환성 스파이크 (RLY-0-3)

설계서 [`docs/design-browser-desktop-agent.md`](../../../docs/design-browser-desktop-agent.md) §2.1·§6 ·
계획 [`docs/browser-desktop-agent-dev-plan.md`](../../../docs/browser-desktop-agent-dev-plan.md) D2·D8·RLY-0-3 ·
결과표 [`docs/relay-browser-support.md`](../../../docs/relay-browser-support.md)

**HTTPS 로 배포된 페이지가 `http://127.0.0.1:<포트>` 를 직접 부를 수 있는가**를 브라우저별로 사실로 확인하기 위한
일회용 도구다. 암호화·세션·인증은 들어 있지 않다 — 그건 RLY-2-1·RLY-2-8 의 실제 구현이 맡는다.
여기서 얻는 것은 오직 **브라우저 동작의 관측값**이다.

```
server/   최소 HTTP 서버 (Rust, 단독 크레이트)
page/     버튼 4개짜리 정적 HTML (빌드 없음)
```

## 왜 `tiny_http` 인가 (hyper 1.x + tokio 아님)

| | 직접 의존 | 전체 크레이트 | 비동기 런타임 |
|---|---|---|---|
| `tiny_http 0.12` | 1 | **5** (`tiny_http` · `ascii` · `chunked_transfer` · `httpdate` · `log`) | 없음 |
| `hyper 1 + tokio + http-body-util` | 3 | 40+ | tokio 전체 |

측정 대상은 브라우저지 서버가 아니다. 서버는 요청 한 줄을 로그로 남기고 정해진 헤더를 돌려주기만 하면 되며,
동시 연결도 SSE 1~2개 수준이다. 그래서 스레드 기반의 가장 작은 트리를 골랐다 — 테스트 머신에서
`cargo build` 가 몇 초 안에 끝나고, 락파일에 검토할 크레이트가 5개뿐이다. 실제 앱의 루프백 서버는 Tauri 런타임
안에서 돌기 때문에 어차피 이 선택을 물려받지 않는다.

SSE 응답만 `Request::into_writer()` 로 소켓을 직접 잡아 쓴다. 응답 버퍼링이 끼면 "스트림이 살아 있는가"라는
질문 자체가 흐려지기 때문에, 매 tick 을 그 자리에서 flush 한다.

## 1. 서버 실행

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd desktop/spike/loopback/server
cargo run -- --port 27411 --origin https://<스테이징 도메인>
```

| 플래그 | 뜻 |
|---|---|
| `--port N` | 수신 포트. 기본 `27411` (D2 제안 포트) |
| `--origin U` | **허용 origin. 반복 가능.** D8 의 배포처별 허용 목록을 모델링한다. 하나도 안 주면 모든 요청이 403 |
| `--v6` | `[::1]` 도 같은 포트로 바인딩 |

`127.0.0.1`(그리고 `--v6` 일 때 `::1`) 에만 바인딩한다. `0.0.0.0` 으로는 절대 열지 않는다(설계서 §6).

요청마다 stderr 에 한 줄이 찍힌다. **결과표의 `Origin 헤더 값` 칸은 이 줄에서 그대로 복사한다.**

```
[req] GET /v1/capabilities | Origin=https://staging.example.com | Host=127.0.0.1:27411 | Sec-Fetch-Site=cross-site | Sec-Fetch-Mode=cors | Sec-Fetch-Dest=empty | Access-Control-Request-Private-Network=- | User-Agent=... -> 200 capabilities
```

### 엔드포인트

| 경로 | 동작 |
|---|---|
| `GET /v1/capabilities` | `{"protocolVersions":[1],"spike":true}` + `Access-Control-Allow-Origin: <요청 origin>` · `Vary: Origin` |
| `OPTIONS *` | 204, 본문 없음. 허용 origin 이면 `Allow-Methods`·`Allow-Headers`·`Max-Age`, 브라우저가 물으면 `Access-Control-Allow-Private-Network: true` |
| `GET /v1/events` | `text/event-stream`. 1초마다 `event: tick` + 카운터. 연결을 계속 잡고 있는다 |
| `POST /v1/echo` | 받은 JSON 본문을 그대로 돌려준다. `Content-Type: application/json` 이라 사전요청이 강제된다 |

허용 목록에 없는 origin · `Origin` 헤더 없음 · `Origin: null` 은 **본문 없는 403**이다. 사전요청도 마찬가지로
데이터를 돌려주지 않는다(설계서 §6-5). 허용 목록의 `*` 항목은 무시한다 — 와일드카드로 넓어지지 않는다.

## 2. 페이지 열기

`page/index.html` 은 **반드시 HTTPS 배포 origin 에서** 열어야 한다. `file://` 로 열면 `Origin: null` 이 되고,
평문 `http://` 로 열면 혼합 콘텐츠 판정이 적용되지 않아 측정값이 무의미해진다. 두 가지 방법이 있다(페이지 상단에도
같은 안내가 있다).

1. **스테이징에 임시로 얹기** — `web/public/relay-spike.html` 로 복사 → 스테이징 배포 →
   `https://<스테이징>/relay-spike.html`. 측정이 끝나면 파일을 지운다. `web/public/` 은 그대로 정적 배포되므로
   빌드 설정을 고치지 않아도 된다.
2. **로컬 TLS 프록시** — `python3 -m http.server 8000 --directory desktop/spike/loopback/page` 앞에 TLS 종단을 둔다
   (예: `caddy reverse-proxy --from https://localhost:8443 --to 127.0.0.1:8000`). 페이지 origin 은
   `https://localhost:8443` 이 된다.

어느 쪽이든 **페이지 origin 을 그대로** `--origin` 에 넘긴다. 페이지 상단의 "서버 실행 명령" 칸이 복사용 문자열을
만들어 준다.

## 3. 버튼별로 무엇을 보는가

| 버튼 | 확인하는 것 |
|---|---|
| **fetch capabilities** | 단순 교차 출처 GET. HTTPS → 평문 루프백이 아예 되는가. D2 가 걸려 있는 유일한 질문 |
| **POST echo** | `Content-Type: application/json` 이 강제하는 **사전요청(OPTIONS)** 이 통과하는가. Chromium 의 사설망 접근 권한도 여기서 물어본다 |
| **open SSE** | 장기 평문 스트림이 유지되는가. tick 번호가 끊기지 않고 올라가는지, `onerror` 가 언제 뜨는지 본다. D2 의 "SSE 는 검증 결과가 허용할 때만" 조건 |
| **poll 1s ×10** | D2 기본안인 짧은 폴링. 10회 성공률과 회당 지연. 사전요청이 매번 다시 도는지, 백그라운드 탭에서 조여지는지 |
| **close SSE** | 서버 쪽 `[sse] stream closed after N ticks` 로그와 짝을 맞춰 연결 정리를 확인 |

각 결과는 `<pre>` 에 `OK/FAIL · 지연 · 본문 또는 오류 문자열` 로 쌓인다. 교차 출처 실패는 브라우저가 이유를 감추므로
**오류 문자열을 그대로** 결과표 비고 칸에 옮긴다 — 브라우저마다 문구가 다르고, 그 문구가 차단 원인을 가리키는 유일한
단서다. 콘솔 경고도 같이 챙긴다.

## 4. 테스트

```bash
cd desktop/spike/loopback/server
cargo test
```

origin 허용 판정(정확 일치 · `null` · 와일드카드 거부 · 스킴/호스트/포트 불일치 거부)과 인자 파싱을 덮는다.
브라우저 쪽 동작은 단위 테스트로 확인할 수 없다 — 그래서 이 스파이크가 있다.

## 5. 끝나면

결과를 [`docs/relay-browser-support.md`](../../../docs/relay-browser-support.md) 표에 채우고 "결정" 절의 두 줄을
확정한다. 그 전까지 D2 는 미확정이다. 이 디렉터리는 결정이 끝나면 지워도 된다 — 실제 구현은 RLY-2-8 에서 새로 쓴다.
