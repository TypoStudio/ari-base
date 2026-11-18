# Simple Issue Tracker 배포 절차

> 이 문서는 아직 출발점 제품(Simple Issue Tracker)의 배포 절차를 설명한다. 설계 §11 P8 에서 아리베이스 절차로 다시 쓴다.

`standalone/` 코드로 만드는 **Simple Issue Tracker**의 릴리스 절차다.
`standalone/` 은 IST-86-2 에서 `relay/` 를 복사해 시작한 별도 앱이고, **`relay/` 의 릴레이 앱은 그대로
따로 개발·배포한다**(배포 절차 `desktop/README-release.md`). 이 앱은 옛 데스크톱 셸(`desktop/`)의 식별자를
이어받는다 — 같은 번들 ID·딥 링크·업데이트 채널·조직 설정 필드를 쓰므로, **설치된 옛 데스크톱 앱이
자동 업데이트로 이 앱이 된다**(설계 IST-1 §2). 옛 `desktop/` 코드는 빌드·배포하지 않는다.

프로토콜 fixture(`desktop/protocol/`)와 암호 벡터(`desktop/spike/crypto/`)는 복사하지 않고 `relay/` 의 것을
같이 읽는다 — 두 앱이 같은 와이어 포맷을 말해야 하므로 정본은 한 곳에 둔다.

| 항목 | 값 | 비고 |
|---|---|---|
| 제품명 | `Simple Issue Tracker` | `productName` — `.app`·설치 파일 이름 |
| 번들 ID | `kr.typostudio.issue-tracker` | 옛 데스크톱 값 |
| 고객사 번들 ID | `com.example.customer-app` | 옛 데스크톱 값 |
| 딥 링크 | `sitk://` | 릴레이 앱은 `sitk-relay://` 그대로 |
| 업데이트 매니페스트 | `latest-darwin.json` · `latest-windows.json` · `latest.json` | 옛 데스크톱 채널 |
| 조직 설정 필드 | `desktopApp` | 릴레이 앱은 `relayApp` 그대로 |
| 키체인 서비스명 | `issue-tracker-desktop` | 옛 데스크톱 자격 증명은 읽지 않는다 |
| 데이터 폴더 | `<번들 폴더>/agent/` | 옛 데스크톱 파일과 이름이 겹치지 않게 하위 폴더 |
| MSI 업그레이드 코드 | `63e84c7d-614f-55bd-93dc-f159e56a0171` | 옛 데스크톱(`Simple Issue Tracker`)의 기본값을 고정 — 바꾸면 Windows 에서 옆에 따로 설치된다 |
| 설치 파일 이름 | `Issue-Tracker-Desktop_<ver>_…` | 옛 `Simple-Issue-Tracker_<ver>_…` 와 겹치지 않는다 |
| 배포 스크립트 | `desktop/scripts/publish-release.sh` | |
| Windows 워크플로 | `.github/workflows/standalone-windows.yml` | |

**버전은 옛 데스크톱 마지막 릴리스(0.2.64)보다 커야 한다.** 매니페스트를 공유하므로 낮은 번호를 내면
옛 데스크톱 설치본에는 업데이트가 안 보이고, 반대로 이 앱이 매니페스트에 남아 있는 옛 데스크톱을
"새 버전"으로 받게 된다. IST-86-2 에서 0.3.0 으로 올렸다.

서명 키는 옛 데스크톱과 **같다** — GitHub 시크릿
`TAURI_SIGNING_PRIVATE_KEY` · `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. 그래서
`desktop/src-tauri/tauri.conf.json` 의 `plugins.updater.pubkey` 가 데스크톱과 같은 값이고, 옛 설치본이
새 번들의 서명을 받아들인다.
공개 키는 `tauri.prod.conf.json` 이 아니라 **기본 설정**에 둔다 — 업데이터 플러그인은 설정에
`plugins.updater` 섹션이 없으면 앱 자체가 뜨지 않아서, `tauri dev` 도 이 값을 필요로 한다.
`endpoints` 는 비워 둔다. 실제 주소는 실행 시점에 `src-tauri/src/updater.rs` 가 만든다: 기본은 GitHub 릴리스
(`UPDATE_BASE`), 자체 배포 조직은 설정 창의 **업데이트 주소** 아래에서 같은 이름(`latest-{{target}}.json`, `latest.json`)을 읽는다.

기본 위치는 공개 저장소 `TypoStudio/issue-tracker-desktop` 이다. 설치 파일, 앱 업데이트 매니페스트, 화면 번들을 모두 여기에
둔다. **이 저장소가 만들어지고 첫 릴리스가 올라가야 앱이 무언가를 받을 수 있다.** 그 전에는 모든 요청이 404 이고, 설정 창은
`아직 배포된 업데이트가 없습니다` 와 `아직 배포된 화면 업데이트가 없습니다` 로 표시한다.

---

## 1. 버전 올리기

빌드마다 패치 +1. 세 파일이 **같은 값**이어야 한다 — `desktop/package.json`,
`desktop/src-tauri/Cargo.toml`, `desktop/src-tauri/tauri.conf.json`. 어긋나면 앱이 말하는 버전,
설치 파일이 말하는 버전, 업데이트 매니페스트가 말하는 버전이 각각 달라져 어느 빌드가 돌고 있는지
확인할 방법이 없다.

```bash
bash desktop/scripts/bump-version.sh            # 패치 +1 (세 파일 동시)
bash desktop/scripts/bump-version.sh 0.2.0      # 버전 명시
bash desktop/scripts/bump-version.sh --check    # 세 값 확인만 (쓰기 없음)
```

스크립트 자체의 테스트는 `bash desktop/scripts/test-bump.sh` 다(실제 트리는 건드리지 않는다).

버전을 올린 뒤 `cargo build` 를 한 번 돌려 `Cargo.lock` 을 따라오게 하고, 기능·수정 커밋 위에
릴리스 커밋을 따로 둔다.

```
chore(release): standalone 0.3.1
```

`main` 을 origin 에 push.

## 2. macOS 빌드 — 로컬, 유니버설

유니버설이 **표준**이다. aarch64 단독으로 내면 Intel 사용자의 다운로드와 `darwin-x86_64`
자동업데이트가 함께 깨진다.

```bash
export PATH="$HOME/.cargo/bin:$PATH"        # brew rust 는 aarch64 std 만 있다
cd standalone
RELAY_BUILD_ID="$(date -u +%y%m%d.%H%M).$(git rev-parse --short HEAD)" \
TAURI_SIGNING_PRIVATE_KEY="$(cat <서명 키 파일>)" \
TAURI_SIGNING_PRIVATE_KEY_PASSWORD="<키 비밀번호>" \
  yarn tauri build -c src-tauri/tauri.prod.conf.json --target universal-apple-darwin
```

`RELAY_BUILD_ID` 는 메뉴바의 버전 줄에 붙는 빌드 식별자다(RLY-5-81). 빼도 빌드는 되며 그때는
`build.rs` 가 커밋 해시로 대신 채운다 — 같은 커밋을 두 번 빌드하면 구분이 안 되므로 배포 빌드에는
위처럼 시각을 함께 준다. 메뉴바에는 `v0.1.1 · 250917.1832.a1b2c3d` 로 보인다.

고객사 빌드는 번들 식별자만 다르다. `yarn build:<고객사>` 가
`tauri.<고객사>.conf.json` 을 prod 설정 위에 덧씌운다(유니버설로 내려면 위 명령의
`-c` 를 두 개 이어 붙이고 `--target universal-apple-darwin` 을 유지한다). 식별자는 `Info.plist`·
서명에 박히고 macOS 설정 폴더(`~/Library/Application Support/<identifier>`)를 가르므로, 잘못 내면
사용자의 서버 목록·기기 키·로그인·에이전트 세션이 통째로 빈다.

`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 를 빼면 dmg·tar.gz 까지 만든 뒤 서명에서만 죽는데,
**옛 `.sig` 가 그대로 남아 있어 성공처럼 보인다**. 3절의 배포 스크립트가 이 경우를 막지만,
손으로 확인하는 습관을 들이는 편이 낫다(아래 수동 점검표).

## 3. Windows 빌드 — GitHub Actions

개발 머신에 Windows 툴체인이 없으므로 msi 를 로컬에서 만들려 하지 말 것.

```bash
gh workflow run standalone-windows.yml --ref main
gh run list --workflow=standalone-windows.yml       # 완료 확인
gh run download <id>                           # msi/nsis + .sig
```

워크플로는 정본(`prod`)과 고객사 변형 두 벌을 만든다. 서명 시크릿
`TAURI_SIGNING_PRIVATE_KEY` · `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 는 리포에 이미 등록돼 있다
(데스크톱 워크플로와 같은 것을 쓴다).

## 4. 업로드 — `publish-release.sh`

배포처마다 설정 파일을 하나 두고(`desktop/scripts/publish.example.env` 복사, gitignore 대상)
아래처럼 실행한다.

```bash
desktop/scripts/publish-release.sh desktop/scripts/publish.<name>.env \
  --mac "desktop/src-tauri/target/universal-apple-darwin/release/bundle/dmg/Simple Issue Tracker_<ver>_universal.dmg" \
  --win "<gh run download 로 받은>/msi/Simple Issue Tracker_<ver>_x64_en-US.msi"
```

설치 파일 업로드 → 업데이트 매니페스트 → 조직 설정(`desktopApp`)까지 한 번에 처리한다.
`--dry-run` 으로 먼저 확인할 수 있다. 막아 주는 것 세 가지:

- 유니버설이 아닌 macOS 번들 (`lipo -archs` 에 `x86_64` 가 없으면 중단)
- 번들보다 오래된 `.sig` (서명 단계가 돌지 않은 빌드)
- mac·win 버전이 어긋날 때의 `latest.json` 갱신

**매니페스트는 플랫폼별로 갈라져 있다.** 앱은 `latest-{{target}}.json` 을 읽고 없으면
`latest.json` 으로 폴백한다. `latest.json` 은 옛 데스크톱 0.2.51 이하가 읽는 파일이라 mac·win 이
**같은 버전일 때만** 갱신한다.

조직 설정(`desktopApp`)은 빌드에서 오지 않으므로 안 고치면 다운로드 화면에 예전 버전이 그대로
보인다. 스크립트를 쓰지 않을 때는 조직 관리 화면, MCP `set_desktop_app`, 또는 `PATCH /api/orgs/:orgId`
(`{ desktopApp: { version, macUrl, winUrl, releaseNotesUrl } }`, 객체 통째 교체)로 설정한다.

## 5. 고객사 트리

정본을 당겨 같은 버전으로 맞춘 뒤 해당 트리의 배포 절차를 따른다. 이 앱은 웹/api 배포와 별개이며
`web/package.json`·`api/package.json` 을 올리지 않는다.

---

## 손으로 확인할 것

배포 스크립트가 잡아 주지 못하는 것들이다. 릴리스마다 한 번씩.

1. **유니버설인지** — `lipo -archs "desktop/src-tauri/target/universal-apple-darwin/release/bundle/macos/Simple Issue Tracker.app/Contents/MacOS/issue-tracker-desktop"`
   가 `x86_64 arm64` 를 출력해야 한다.
2. **`.sig` 가 새것인지** — `ls -l "…/bundle/macos/Simple Issue Tracker.app.tar.gz"*` 로
   `.sig` 의 타임스탬프가 `.tar.gz` 보다 같거나 나중인지 본다. 옛 서명이 남아 있으면 빌드는
   성공처럼 보이고 자동 업데이트만 전부 실패한다.
3. **번들 식별자** — `plutil -p "…/Simple Issue Tracker.app/Contents/Info.plist" | grep -E 'CFBundleIdentifier|CFBundleURLSchemes' -A1`
   가 정본은 `kr.typostudio.issue-tracker`, 고객사 빌드는 `com.example.customer-app`,
   URL 스킴은 `sitk` 여야 한다. `…-relay` 가 나오면 릴레이 앱 설정으로 빌드된 것이니 버린다.
4. **dmg 가 열리는지** — dmg 를 열어 앱을 응용 프로그램으로 옮기고 실행한다. 창은 뜨지 않는 것이
   정상이고, 메뉴바에 트레이 아이콘이 생겨야 한다. 트레이 → 설정… 으로 창을 연다.
5. **설정 창** — 기기 섹션의 앱 버전이 방금 낸 버전인지, `시작 프로그램` 체크박스를 켰다 껐다 할 때
   오류 없이 상태가 유지되는지(켠 뒤 앱을 재시작해 로그인 항목에 남아 있는지). 기본값은 꺼짐이다.
6. **업데이트 0.3.0 → 0.3.1** — 0.3.0 을 설치한 상태에서 0.3.1 을 위 절차로 배포한 뒤,
   트레이의 `업데이트 확인` 을 누르면 "0.3.0 · 0.3.1 로 업데이트할 수 있습니다" 창이 떠야 한다.
   `지금 설치` 를 누르면 내려받아 설치하고 앱이 다시 시작된다. 재시작 뒤 설정 창의 앱 버전이
   0.3.1 인지 확인한다. (시작 후 60초 뒤 자동으로도 한 번 확인하고, 이후 6시간마다 확인한다.
   자동 확인은 받을 것이 있을 때만 창을 띄운다.)
7. **다운로드 화면** — 웹의 다운로드 메뉴에 Simple Issue Tracker 카드 하나가 새 버전 배지로 보이는지.
8. **옛 데스크톱에서의 업데이트** — 옛 데스크톱(0.2.x)이 설치된 머신에서 업데이트를 확인하면 이 앱으로
   바뀌고, 번들 폴더의 `servers.json`·`session.json` 이 그대로 남아 있는지 본다(앱 데이터는 `agent/` 아래).
   Windows 는 msi 가 옛 설치본을 **대체**하는지(프로그램 목록에 둘이 남지 않는지) 본다.

## 화면만 업데이트하기 (IST-86-7)

앱에 내장된 화면(서버 선택·설정·로그·확인·단독버전)은 앱을 다시 설치하지 않고 바꿀 수 있다. 서버에서 불러오는 페이지와
단독버전 서버의 `web/` 은 대상이 아니다.

```
TAURI_SIGNING_PRIVATE_KEY="$(cat <서명 키 파일>)" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="<키 비밀번호>" \
  desktop/scripts/build-ui-bundle.sh
```

화면 번들은 공개 저장소 `TypoStudio/issue-tracker-desktop` 의 고정 태그 `ui` 릴리스에 올린다. 앱은 업데이트 주소가
저장돼 있지 않으면 `https://github.com/TypoStudio/issue-tracker-desktop/releases/download/ui/ui-latest.json` 을 읽는다.
업데이트 주소가 저장돼 있으면 그 주소가 우선한다.

처음 한 번만 릴리스를 만든다. 빈 저장소에는 태그를 만들 수 없으므로 저장소에 커밋이 하나는 있어야 한다.

```
gh release create ui --repo TypoStudio/issue-tracker-desktop --latest=false \
  --title "Simple Issue Tracker UI bundles" \
  --notes "Signed screen bundles for Simple Issue Tracker. Not an app or Standalone package release."
```

이후에는 빌드할 때마다 두 파일을 **이 순서로** 올린다. 매니페스트가 먼저 올라가면 앱이 아직 없는 번들을 받으려다 실패한다.

```
gh release upload ui desktop/dist-ui/ui-*.tar.xz --repo TypoStudio/issue-tracker-desktop --clobber
gh release upload ui desktop/dist-ui/ui-latest.json --repo TypoStudio/issue-tracker-desktop --clobber
```

올리는 파일은 `ui-<build>.tar.xz` 와 `ui-latest.json` 둘뿐이다. 스크립트가 `dist-ui/` 를 매번 비우므로 위 glob 은 이번 빌드의
번들 하나만 가리킨다.

**`ui` 릴리스는 절대 그 저장소의 Latest 가 되면 안 된다.** 그 저장소의 Latest 는 앱 릴리스라, `ui` 가 Latest 가 되면
`releases/latest/download/latest-{{target}}.json` 이 404 가 되어 앱 업데이트가 끊긴다. `--latest=false` 를 빼지 말고, 올린 뒤
아래 명령이 `ui` 를 출력하지 않는지 확인한다(앱 릴리스가 아직 없으면 404 로 끝난다).

```
gh api repos/TypoStudio/issue-tracker-desktop/releases/latest --jq .tag_name
```

첫 `ui` 릴리스를 만들기 전에는 앱이 `아직 배포된 화면 업데이트가 없습니다` 로 표시한다.

앱 본체는 같은 저장소의 `releases/latest/download/` 를 읽는다.

스크립트는 작업 트리가 깨끗하지 않으면, 또 새 `build` 가 이미 배포된 값보다 크지 않으면 멈춘다(조회 실패도 중단). 자체
배포처는 `UI_PUBLISH_BASE=<업데이트 주소>` 로 비교 대상을 지정한다. 번들의 `ui.json` 에는 커밋 ID 가 들어간다.

`ui-latest.json` 이 404 이거나 웹 페이지로 답하면(자체 배포처의 CloudFront) 역시 멈춘다. 주소를 잘못 적은 경우와 구별되지 않고,
그대로 진행하면 비교 대상이 0 이 되어 옛 빌드도 통과하기 때문이다. **그 위치에 처음 올리는 번들일 때만** `UI_FIRST_PUBLISH=1` 을
붙여 실행한다.

스크립트가 `ui-version.json` 의 `build` 를 올리므로 **그 변경을 앱 릴리스를 만드는 브랜치에 커밋한다**. 빠뜨리면 다음 앱이 더
낮은 `build` 를 내장하게 되어, 예전 번들이 앱에 내장된 더 새로운 화면보다 우선한다. 커밋해 두면 다음 앱 릴리스가 같은 빌드를
내장할 때 설치본에 남은 번들은 자동으로 지워진다. 자체 배포 조직은 같은 두 파일을 앱 업데이트 매니페스트 옆에 올린다.
`.sig` 는 `ui-latest.json` 안에 들어 있어 따로 올리지 않는다.

화면이 설치된 앱에 없는 네이티브 명령을 쓰게 되면 `ui-version.json` 의 `api` 를 손으로 올린다. 그러면 옛 앱은 새 번들을
받지 않고 앱 업데이트를 기다린다.

**화면 번들은 묻지 않고 다음 실행에 적용된다.** 앱 업데이트처럼 설치 여부를 확인하는 창이 없다. 서명 키는 앱 업데이트와
같다.

새 번들의 화면이 시작을 알리지 못한 채 실행이 끝나는 일이 **연속 두 번** 일어나면 그 빌드는 그다음 실행부터 건너뛰고 내장 화면을
쓴다(한 번은 시작 도중의 종료나 충돌일 수 있어 다시 시도하고, 그 사이에 한 번이라도 시작되면 횟수는 지워진다). 건너뛴 빌드는
다시 시도하지 않으므로, 망가진 번들은 다음 `build` 로 고쳐서 낸다.

`ui` 는 고정 태그이므로 새 앱 릴리스를 내도 화면 번들을 다시 올릴 필요가 없다.
