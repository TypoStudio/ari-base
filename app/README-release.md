# 릴리스 절차

아리베이스와 그 포크가 앱·화면 번들(그리고 선택 모듈 `standalone` 을 켠 제품은 단독버전 패키지)을 내는 절차다. 제품마다 다른 값(이름, 번들 ID, 릴리스 저장소, 업데이터 공개키)은
모두 저장소 루트의 `brand.json` 에서 나오고, 아래 명령과 스크립트는 그 값을 읽는다. 이 문서에 특정 제품의 저장소나 이름은 적지 않는다 —
명령의 `<updateRepo>`·`<standaloneRepo>` 는 `brand.json` 의 그 필드다.

> **지금은 macOS 만 낸다.** 1차 대상은 macOS 이고, 앱은 Apple silicon·Intel 을 함께 담는 유니버설 번들 하나로 낸다.
> Windows 는 이 코드를 출발점 제품에서 떼어 낸 뒤 한 번도 컴파일하지 않았다. Windows 를 맡게 되면 먼저
> `app/src-tauri/Cargo.toml` 의 `windows` 크레이트 기능 목록부터 본다(Windows 빌드 없이 줄였다). Windows 조건부 코드는 남아 있지만
> 검증되지 않았고, 스크립트의 Windows 갈래(`publish-github.sh --exe`, `build-package.sh --platform windows`)도 마찬가지다.
>
> **첫 릴리스 전에 남은 일** — 보안성 검토 `docs/internal/security-review-ari-base.md` S-05: 서명 대상(화면 번들의 `ui.json`)에 제품 이름이 없어
> 같은 키로 서명된 다른 제품의 번들도 유효하고, 앱 업데이트의 버전 비교가 서명되지 않은 값으로 이뤄진다. 키를 제품마다 따로 쓰는 것(아래 1절)이
> 앞의 문제를 막는 지금의 방어다.

## 0. 무엇이 어디로 가나

**기본 릴리스는 앱과 화면 번들 둘뿐이다.** 기본 빌드(`brand.json` 의 `modules` 가 빈 목록)에는 단독버전이 없어 앱이 단독버전 패키지를 찾거나
내려받지 않고, 그 패키지를 만들거나 올리지 않는다 — 아래 표의 셋째 줄과 4절은 `modules` 에 `standalone` 을 넣은 제품만의 것이다.
앱과 화면 번들은 같은 모듈 목록으로 빌드한다(`yarn build`·`build-ui-bundle.sh` 가 `node scripts/modules.mjs` 로 같은 목록을 읽는다). 이 앱의 페이지가
빠지거나 남는 번들은 앱이 받지 않는다(`ui_update::PAGES`).

| 무엇 | 만드는 것 | 올리는 곳 | 설치된 앱이 읽는 주소 |
|---|---|---|---|
| 앱(설치 파일 + 업데이트 매니페스트) | `yarn tauri build` → `app/scripts/publish-github.sh` | `<updateRepo>` 의 `v<버전>` 릴리스, **Latest** | `https://github.com/<updateRepo>/releases/latest/download/latest-{{target}}.json`, 없으면 `latest.json` |
| 화면 번들(앱에 내장된 화면만) | `app/scripts/build-ui-bundle.sh` → `publish-github.sh --ui-dir` | `<updateRepo>` 의 고정 태그 `ui` 릴리스, **Latest 아님** | `https://github.com/<updateRepo>/releases/download/ui/ui-latest.json` |
| 단독버전 패키지(`standalone` 만) | `server/scripts/build-package.sh` → `gh release create`(4절) | `<standaloneRepo>` 의 릴리스, **Latest** | `https://github.com/<standaloneRepo>/releases/latest/download/standalone-<플랫폼>-<arch>.json` |

주소는 앱이 빌드될 때 `brand.json` 에서 정해진다(`updater.rs` `UPDATE_BASE`·`UI_UPDATE_BASE`, `standalone` 모듈의 `standalone/release.rs` `RELEASE_BASE`).
**저장소가 만들어지고 첫 릴리스가 올라가야 앱이 무언가를 받는다.** 태그에는 커밋이 필요하므로 저장소에 커밋이 하나는 있어야 한다.

## 1. 서명 키 — 제품마다 자기 것

업데이터 키 하나(minisign)가 그 제품의 앱 업데이트·화면 번들·단독버전 패키지를 모두 서명한다. 앱은 `brand.json` 의 `updaterPubkey` 로
세 가지를 모두 확인한다.

- **포크는 자기 키 쌍을 새로 만든다.** 템플릿이나 다른 제품의 키를 쓰면 그 제품이 서명한 번들을 이 제품의 설치본이 받아들인다(S-05).
  `app/` 에서 `yarn tauri signer generate` 로 만들고, 공개키(base64 한 줄)를 `brand.json` 의 `updaterPubkey` 에 넣은 뒤 루트에서 `yarn gen:tauri-conf` 를 돌린다.
  개인키에는 비밀번호를 건다 — `build-ui-bundle.sh` 는 비밀번호가 비어 있으면 멈춘다.
- **빌드는 템플릿 값을 거부한다.** `identifier` 를 템플릿 값에서 바꿨는데 `keychainService`·`updateRepo`·`standaloneRepo`·`updaterPubkey`·`msiUpgradeCode`
  중 하나라도 템플릿 값이면 `app/src-tauri/build.rs` 가 그 키 이름을 대며 멈춘다(S-06). 개발 가이드 `docs/public/dev-guide-ari-base.md` §6.1 "The product's name — `brand.json`".
- 개인키와 그 비밀번호는 **릴리스하는 사람이 환경 변수로 준다** — `TAURI_SIGNING_PRIVATE_KEY`(키 내용), `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
  스크립트에는 기본값이 없고, 키를 파일이나 다른 곳에서 찾지 않는다.

macOS 코드 서명은 별개다. 설정(`tauri.conf.template.json` `bundle.macOS.signingIdentity: "-"`)은 임시(ad-hoc) 서명이고, Developer ID 서명·공증은
들어 있지 않다. 내려받은 앱을 Gatekeeper 가 막지 않게 하려면 제품이 자기 Apple 인증서로 따로 설정한다.

## 2. 앱

### 2.1 버전 올리기

앱 버전은 세 파일 — `app/package.json`, `app/src-tauri/Cargo.toml`, `app/src-tauri/tauri.conf.json` — 이 같아야 한다. 어긋나면 앱·설치 파일·
업데이트 매니페스트가 말하는 버전이 서로 달라진다. 이 스크립트로만 바꾼다.

```bash
bash app/scripts/bump-version.sh            # 패치 +1 (세 파일 함께)
bash app/scripts/bump-version.sh 0.4.0      # 버전 지정
bash app/scripts/bump-version.sh --check    # 세 값 확인만 (쓰기 없음)
```

다음에 한 번 빌드해 `Cargo.lock` 이 따라오게 하고, 기능 커밋 위에 릴리스 커밋(`chore(release): <버전>`)을 따로 둔다.
새 버전은 이미 낸 버전보다 커야 한다 — 앱은 매니페스트의 버전이 자기보다 클 때만 업데이트로 본다.

### 2.2 빌드 — macOS 유니버설

유니버설이 표준이다. Apple silicon 만으로 내면 Intel Mac 의 다운로드와 `darwin-x86_64` 업데이트가 함께 깨진다.
rustup 에 두 대상(`aarch64-apple-darwin`, `x86_64-apple-darwin`)이 있어야 한다.

```bash
cd app
TAURI_SIGNING_PRIVATE_KEY=… TAURI_SIGNING_PRIVATE_KEY_PASSWORD=… \
RELAY_BUILD_ID="$(date -u +%y%m%d.%H%M).$(git rev-parse --short HEAD)" \
  yarn tauri build -c src-tauri/tauri.prod.conf.json --target universal-apple-darwin
```

- `tauri.prod.conf.json` 이 번들과 업데이터 산출물(`.app.tar.gz` + `.sig`)을 켠다.
- `RELAY_BUILD_ID` 는 앱이 보여 주는 버전 뒤에 붙는 빌드 식별자다. 빼면 `build.rs` 가 커밋 해시로 채운다.
- 화면 번들은 React 페이지 일곱 개만 포함합니다. 갤러리는 별도 빌드이며 서명 번들에 넣을 수 없습니다.
- 키 비밀번호를 빠뜨리면 번들까지 만든 뒤 서명에서만 실패하고 **옛 `.sig` 가 남아 성공처럼 보인다.** `publish-github.sh` 가 `.sig` 가 번들보다
  오래되면 멈춘다.

산출물(`app/src-tauri/target/universal-apple-darwin/release/bundle/`): `dmg/<productName>_<버전>_universal.dmg`,
`macos/<productName>.app.tar.gz` 와 `.sig`.

### 2.3 올리기 — `publish-github.sh`

```bash
app/scripts/publish-github.sh \
  --dmg  "app/src-tauri/target/universal-apple-darwin/release/bundle/dmg/<productName>_<버전>_universal.dmg" \
  --mac-tar "app/src-tauri/target/universal-apple-darwin/release/bundle/macos/<productName>.app.tar.gz" \
  --notes <릴리스 노트.md> --out <스테이징 폴더> [--ui-dir app/dist-ui] [--publish]
```

`--publish` 없이 돌리면 스테이징만 한다 — 이름을 바꾼 설치 파일과 매니페스트를 `<out>/v<버전>/` 에 쓰고, 실행할 `gh` 명령을 출력한다. 먼저 이렇게
확인하고 `--publish` 를 붙여 다시 돌린다. `gh` 는 올릴 권한이 있는 계정으로 로그인돼 있어야 한다.

스크립트가 `brand.json` 에서 읽는 것과 막는 것:

| 읽는 것 | 쓰임 |
|---|---|
| `updateRepo` | 올리는 저장소. 모든 `gh` 호출이 `github.com/<updateRepo>` 를 직접 적는다(`GH_HOST` 로 옮겨지지 않는다). 다른 대상을 고르는 옵션은 없다 |
| `productName` | tauri 가 붙인 번들 이름 `<productName>.app`, `<productName>_<버전>_…` 을 찾는다. 릴리스 제목 |
| `slug` | 올리는 자산 이름 `<slug>_<버전>_macOS_universal.dmg` 등(GitHub 가 공백을 바꾸므로 공백 없는 이름) |
| `identifier` | `.app` 의 `Info.plist` `CFBundleIdentifier` 와 같아야 한다 |

- 버전은 설치 파일 이름에서 읽고, `.app` 의 `CFBundleShortVersionString` 과 같아야 한다. 태그는 `v<버전>` 만 될 수 있다.
- 실행 파일 이름은 `Info.plist` 의 `CFBundleExecutable` 에서 읽는다 — Cargo 패키지 이름을 따르므로 포크가 패키지 이름을 바꿔도 스크립트는 고칠 것이 없다.
  그 실행 파일이 `x86_64`·`arm64` 를 모두 담지 않으면(유니버설이 아니면) 멈춘다.
- 다른 `brand.json` 으로 빌드한 번들(이름·번들 ID 가 다른 것)은 아무것도 스테이징하기 전에 멈춘다.
- 매니페스트는 `latest-darwin.json`(`darwin-aarch64`·`darwin-x86_64` 가 같은 유니버설 번들을 가리킨다)과 `latest.json` 이다.
- 릴리스는 `--latest` 로 만든다. 앱은 `releases/latest/download/` 를 읽으므로, 끝에 저장소의 Latest 가 새 태그인지 확인하고 아니면 실패로 끝난다.
- `--exe <setup.exe>`(Windows NSIS 설치 파일과 `.sig`)는 출발점 제품의 Windows 갈래를 남겨 둔 것이다 — 검증되지 않았다. 주면 `latest-windows.json` 을
  더 쓰고 `latest.json` 에 `windows-x86_64` 를 넣는다.

### 2.4 손으로 볼 것

1. 설치 파일을 열어 앱을 옮기고 실행한다. 설정 창의 앱 버전이 방금 낸 버전인지 본다.
2. 앞 버전을 설치한 컴퓨터에서 트레이의 업데이트 확인으로 새 버전이 잡히고, 설치 뒤 다시 시작한 앱이 새 버전인지 본다.
3. 두 번째 확인은 Apple silicon 과 Intel Mac 에서 각각 한다 — 유니버설 번들의 Intel 쪽은 자동으로 확인되지 않는다.

## 3. 화면 번들

앱에 내장된 화면(`app/src` 의 Vite 빌드)은 앱을 다시 설치하지 않고 바꿀 수 있다. 앱은 다음 실행에서 **묻지 않고** 새 번들을 쓴다. 단독버전 서버의
`web/` 과 원격 서버의 화면은 대상이 아니다.

```bash
TAURI_SIGNING_PRIVATE_KEY=… TAURI_SIGNING_PRIVATE_KEY_PASSWORD=… app/scripts/build-ui-bundle.sh
```

- 작업 트리가 깨끗해야 한다 — 번들의 `ui.json` 에 커밋 ID 가 들어간다.
- `app/ui-version.json` 의 `build` + 1 로 만들고, 그 값이 `<updateRepo>` 의 `ui` 릴리스에 이미 있는 `build` 보다 커야 한다. 조회가 실패하면 멈춘다.
  아직 아무것도 올리지 않았을 때(404)만 `UI_FIRST_PUBLISH=1` 을 붙인다 — 주소를 잘못 적은 경우와 구별되지 않아서다.
- `UI_PUBLISH_BASE` 는 `brand.json` 의 주소를 그대로 다시 적을 때만 받는다. 다른 값이면 시작하기 전에 멈춘다.
- 결과는 `app/dist-ui/ui-<build>.tar.xz` 와 `ui-latest.json`(서명이 안에 들어 있다)이다. 성공하면 `ui-version.json` 의 `build` 를 올린다 —
  **이 변경을 앱 릴리스를 만드는 브랜치에 커밋한다.** 빠뜨리면 다음 앱이 더 낮은 `build` 를 내장해, 예전 번들이 앱의 새 화면보다 앞선다.
- 화면이 설치된 앱에 없는 네이티브 명령을 쓰게 되면 `ui-version.json` 의 `api` 를 손으로 올린다. 옛 앱은 그 번들을 받지 않고 앱 업데이트를 기다린다.

올리기는 `publish-github.sh --ui-dir app/dist-ui` 다(앱 릴리스와 함께). `ui` 릴리스가 없으면 `--latest=false` 로 만들고, 번들을 먼저, `ui-latest.json` 을
나중에 올린다. 올리기 전에 GitHub 의 `ui-latest.json` 을 다시 읽어 `build` 가 더 크지 않으면 아무것도 올리지 않고 멈춘다.
**`ui` 릴리스는 그 저장소의 Latest 가 되면 안 된다** — 그러면 `releases/latest/download/latest-*.json` 이 404 가 되어 앱 업데이트가 끊긴다.

새 번들의 화면이 시작을 알리지 못한 채 실행이 끝나는 일이 연속 두 번 일어나면, 앱은 그 빌드를 건너뛰고 내장 화면을 쓴다. 건너뛴 빌드는 다시
시도하지 않으므로 고친 번들은 다음 `build` 로 낸다.

## 4. 단독버전 패키지 — 선택 모듈 `standalone` 을 켠 제품만

기본 빌드는 이 절을 건너뛴다. `standaloneRepo` 도 그때만 쓰인다(값은 포크 검사 때문에 그래도 자기 것으로 바꾼다).

앱이 내려받아 띄우는 서버(`server/`)와 Node 바이너리, 있으면 `web/dist` 를 묶은 것이다. 빌드는 macOS 에서 한다. 상세는 `server/README.md` "패키지".

```bash
yarn workspace @ari/web build                 # 패키지에 웹을 넣을 때
TAURI_SIGNING_PRIVATE_KEY=… TAURI_SIGNING_PRIVATE_KEY_PASSWORD=… \
  server/scripts/build-package.sh --out <out>   # darwin-arm64·darwin-x64 둘
node server/scripts/run-package.mjs --pkg <out>/stage/darwin-arm64   # 실행 계약 확인
```

- 패키지 이름과 archive 이름은 `brand.json` 의 `slug` 에서 나온다(`<slug>-standalone-<버전>-darwin-<arch>.tar.xz`). 버전은 `server/package.json`.
- 키가 환경에 없으면 서명 없이(`signature: null`) 만들어진다. 그런 패키지는 릴리스에서 설치되지 않으므로 **올리지 않는다.**
- 앱은 설치했던 가장 높은 버전 아래로 내려가지 않는다(S-33). 새 패키지는 이미 낸 버전보다 커야 한다.

올리는 스크립트는 없다. 둘 다 서명됐는지 확인하고, `<standaloneRepo>` 에 Latest 릴리스 하나로 두 아키텍처를 함께 올린다:

```bash
for f in <out>/standalone-darwin-*.json; do jq -e '.signature != null' "$f" >/dev/null || echo "서명 없음: $f"; done
REPO="$(jq -r .standaloneRepo brand.json)"; VER="$(jq -r .version server/package.json)"
gh release create "v$VER" --repo "github.com/$REPO" --latest --title "Standalone $VER" --notes-file <노트.md> \
  <out>/*-standalone-"$VER"-darwin-*.tar.xz <out>/standalone-darwin-arm64.json <out>/standalone-darwin-x64.json
```

앱은 `standalone-<플랫폼>-<arch>.json` 을 읽고, 그 안의 `archive.file` 을 같은 릴리스에서 받는다.
`--platform windows` 갈래는 빌드만 되고 돌려 보지 않았다.

## 5. 라이선스와 제3자 고지

이 저장소의 라이선스는 아리베이스 라이선스 1.0 이다(루트 `LICENSE` — 2차 저작물은 자유롭게 팔 수 있고, 아리베이스 자체나 겉만 바꾼 것을 파는 것은 금지). 배포물에는 이 저장소의 코드 말고도 남의 코드가 들어가고, 그 라이선스 대부분(MIT·BSD·Apache-2.0 등)이 배포할 때
저작권·라이선스 고지를 함께 넣으라고 요구한다. 지금 스크립트가 넣는 것과 넣지 않는 것:

| 배포물 | 들어 있는 남의 코드 | 지금 들어가는 고지 |
|---|---|---|
| 단독버전 패키지 | Node 실행 파일(그 안의 V8·OpenSSL·ICU 등), `web/dist` 에 묶인 npm 의존성(React·Astryx 등) | Node 배포판의 `LICENSE`(`node/LICENSE` — Node 와 그 안의 제3자 고지를 담고 있다), 저장소의 `LICENSE` |
| 앱(`.app`·dmg) | Rust 크레이트(Tauri 등), 번들 화면에 묶인 npm 의존성 | 없다 |
| 화면 번들 | 번들 화면에 묶인 npm 의존성 | 없다 |

`web/dist`·앱·화면 번들의 의존성 고지는 아직 모으지 않는다. 공개 배포 전에 의존성 목록(`yarn.lock`, `app/src-tauri/Cargo.lock`)에서 각 라이선스의
고지를 모아 배포물에 넣는 단계를 정한다.
