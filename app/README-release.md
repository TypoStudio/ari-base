# Release procedure

This is how this template and its forks ship the app and the screen bundle (and, for products that turn on the optional module `standalone`, the standalone package). Every value that differs per product (name, bundle ID, release repository, updater public key)
comes from `brand.json` at the repository root, and the commands and scripts below read it. This document names no specific product or repository.
`<updateRepo>` and `<standaloneRepo>` in the commands are those fields of `brand.json`.

> **For now only macOS is released.** The first target is macOS, and the app ships as one universal bundle that holds both Apple silicon and Intel.
> This code has never been compiled on Windows since it was cut out of the starting product. If you take on Windows, first look at
> the `windows` crate feature list in `app/src-tauri/Cargo.toml` (it was trimmed without a Windows build). The Windows conditional code is still there
> but unverified, and so are the Windows branches of the scripts (`publish-github.sh --exe`, `build-package.sh --platform windows`).
>
> **What is left before the first release** — security review `docs/internal/security-review-ari-base.md` S-05: the signed content (`ui.json` in the screen bundle) has no product name,
> so a bundle of another product signed with the same key is also valid, and the app update's version comparison uses an unsigned value. Using a separate key per product (section 1 below)
> is the current defence against the first problem.

## 0. What goes where

**The default release is only two things: the app and the screen bundle.** The default build (`modules` in `brand.json` is an empty list) has no standalone, so the app neither looks for nor
downloads a standalone package, and you neither build nor upload one. The third row of the table below and section 4 apply only to products that put `standalone` in `modules`.
The app and the screen bundle are built from the same module list (`yarn build` and `build-ui-bundle.sh` read the same list through `node scripts/modules.mjs`). The app rejects a bundle
that lacks any of this app's pages or has extra ones (`ui_update::PAGES`).

| What | What builds it | Where it goes | Address the installed app reads |
|---|---|---|---|
| App (installer + update manifest) | `yarn tauri build` → `app/scripts/publish-github.sh` | Release `v<version>` of `<updateRepo>`, **Latest** | `https://github.com/<updateRepo>/releases/latest/download/latest-{{target}}.json`, else `latest.json` |
| Screen bundle (only the screens built into the app) | `app/scripts/build-ui-bundle.sh` → `publish-github.sh --ui-dir` | Release with the fixed tag `ui` of `<updateRepo>`, **not Latest** | `https://github.com/<updateRepo>/releases/download/ui/ui-latest.json` |
| Standalone package (`standalone` only) | `server/scripts/build-package.sh` → `gh release create` (section 4) | Release of `<standaloneRepo>`, **Latest** | `https://github.com/<standaloneRepo>/releases/latest/download/standalone-<platform>-<arch>.json` |

The addresses are fixed from `brand.json` when the app is built (`UPDATE_BASE` and `UI_UPDATE_BASE` in `updater.rs`, `RELEASE_BASE` in `standalone/release.rs` of the `standalone` module).
**The app downloads nothing until the repository exists and the first release is uploaded.** A tag needs a commit, so the repository must have at least one commit.

## 1. Signing key — each product has its own

One updater key (minisign) signs the product's app updates, screen bundles and standalone packages. The app checks all three
with `updaterPubkey` in `brand.json`.

- **A fork makes a new key pair of its own.** If you use the template's key or another product's key, installs of this product accept bundles signed by that product (S-05).
  Make it with `yarn tauri signer generate` in `app/`, put the public key (one base64 line) into `updaterPubkey` in `brand.json`, then run `yarn gen:tauri-conf` at the root.
  Protect the private key with a password — `build-ui-bundle.sh` stops if the password is empty.
- **The build refuses template values.** If you changed `identifier` from the template value but any of `keychainService`, `updateRepo`, `standaloneRepo`, `updaterPubkey` and `msiUpgradeCode`
  is still a template value, `app/src-tauri/build.rs` stops and names that key (S-06). See the development guide `docs/public/dev-guide-ari-base.md` §6.1 "The product's name — `brand.json`".
- The private key and its password are **given by the person releasing, as environment variables** — `TAURI_SIGNING_PRIVATE_KEY` (the key content) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
  The scripts have no defaults and do not look for the key in a file or anywhere else.

macOS code signing is a separate matter. The setting (`bundle.macOS.signingIdentity: "-"` in `tauri.conf.template.json`) is an ad-hoc signature, and it contains no
Developer ID signing or notarization. To keep Gatekeeper from blocking the downloaded app, the product sets this up separately with its own Apple certificate.

## 2. App

### 2.1 Raising the version

The app version must be the same in three files — `app/package.json`, `app/src-tauri/Cargo.toml` and `app/src-tauri/tauri.conf.json`. If they differ, the versions that the app, the installer and
the update manifest report will differ from each other. Change it only with this script.

```bash
bash app/scripts/bump-version.sh            # patch +1 (all three files together)
bash app/scripts/bump-version.sh 0.4.0      # set the version
bash app/scripts/bump-version.sh --check    # only check the three values (no writes)
```

Build once afterwards so `Cargo.lock` follows, and put a separate release commit (`chore(release): <version>`) on top of the feature commits.
The new version must be higher than the versions already released — the app treats a manifest as an update only when its version is higher than its own.

### 2.2 Build — macOS universal

Universal is the standard. If you ship Apple silicon only, the download for Intel Macs and the `darwin-x86_64` update both break.
rustup needs both targets (`aarch64-apple-darwin`, `x86_64-apple-darwin`).

```bash
cd app
TAURI_SIGNING_PRIVATE_KEY=… TAURI_SIGNING_PRIVATE_KEY_PASSWORD=… \
RELAY_BUILD_ID="$(date -u +%y%m%d.%H%M).$(git rev-parse --short HEAD)" \
  yarn tauri build -c src-tauri/tauri.prod.conf.json --target universal-apple-darwin
```

- `tauri.prod.conf.json` turns on the bundle and the updater artifacts (`.app.tar.gz` + `.sig`).
- `RELAY_BUILD_ID` is a build identifier appended to the version the app shows. If you leave it out, `build.rs` fills it with the commit hash.
- The screen bundle contains only the seven React pages. The gallery is a separate build and cannot go into a signed bundle.
- If you forget the key password, the build makes the bundle and then fails only at signing, and **an old `.sig` is left, so it looks like a success.** `publish-github.sh` stops if the `.sig` is
  older than the bundle.

Output (`app/src-tauri/target/universal-apple-darwin/release/bundle/`): `dmg/<productName>_<version>_universal.dmg`,
`macos/<productName>.app.tar.gz` and its `.sig`.

### 2.3 Uploading — `publish-github.sh`

```bash
app/scripts/publish-github.sh \
  --dmg  "app/src-tauri/target/universal-apple-darwin/release/bundle/dmg/<productName>_<version>_universal.dmg" \
  --mac-tar "app/src-tauri/target/universal-apple-darwin/release/bundle/macos/<productName>.app.tar.gz" \
  --notes <release-notes.md> --out <staging folder> [--ui-dir app/dist-ui] [--publish]
```

Without `--publish` it only stages — it writes the renamed installer and the manifests to `<out>/v<version>/` and prints the `gh` commands it would run. Check this way first,
then run again with `--publish`. `gh` must be logged in with an account that may upload.

What the script reads from `brand.json`, and what it blocks:

| What it reads | Used for |
|---|---|
| `updateRepo` | The repository to upload to. Every `gh` call writes `github.com/<updateRepo>` directly (it is not moved by `GH_HOST`). There is no option to pick another target |
| `productName` | Finds the bundle names tauri made, `<productName>.app` and `<productName>_<version>_…`. The release title |
| `slug` | The names of the uploaded assets, such as `<slug>_<version>_macOS_universal.dmg` (a name without spaces, because GitHub changes spaces) |
| `identifier` | Must equal `CFBundleIdentifier` in the `.app`'s `Info.plist` |

- The version is read from the installer file name and must equal `CFBundleShortVersionString` of the `.app`. The tag can only be `v<version>`.
- The executable name is read from `CFBundleExecutable` in `Info.plist` — it follows the Cargo package name, so if a fork renames the package, the script needs no change.
  If that executable does not hold both `x86_64` and `arm64` (it is not universal), the script stops.
- A bundle built with another `brand.json` (a different name or bundle ID) stops before anything is staged.
- The manifests are `latest-darwin.json` (`darwin-aarch64` and `darwin-x86_64` point to the same universal bundle) and `latest.json`.
- The release is made with `--latest`. The app reads `releases/latest/download/`, so at the end the script checks that the repository's Latest is the new tag, and fails if it is not.
- `--exe <setup.exe>` (the Windows NSIS installer and its `.sig`) keeps the Windows branch of the starting product — it is unverified. If given, it also writes `latest-windows.json` and
  adds `windows-x86_64` to `latest.json`.

### 2.4 What to check by hand

1. Open the installer, move the app and run it. Check that the app version in the settings window is the version you just released.
2. On a computer with the previous version installed, check that the tray's update check finds the new version, and that the app restarted after installing is the new version.
3. Do the second check on both an Apple silicon Mac and an Intel Mac — the Intel side of a universal bundle is not checked automatically.

## 3. Screen bundle

The screens built into the app (the Vite build of `app/src`) can be changed without reinstalling the app. On the next launch the app uses the new bundle **without asking**. The standalone server's
`web/` and the screens of a remote server are not covered.

```bash
TAURI_SIGNING_PRIVATE_KEY=… TAURI_SIGNING_PRIVATE_KEY_PASSWORD=… app/scripts/build-ui-bundle.sh
```

- The working tree must be clean — the commit ID goes into the bundle's `ui.json`.
- It builds with `build` in `app/ui-version.json` plus 1, and that value must be higher than the `build` already in the `ui` release of `<updateRepo>`. If the lookup fails, the script stops.
  Add `UI_FIRST_PUBLISH=1` only when nothing has been uploaded yet (404) — because it cannot be told apart from a mistyped address.
- `UI_PUBLISH_BASE` is accepted only when it repeats the address in `brand.json` exactly. Any other value stops the script before it starts.
- The result is `app/dist-ui/ui-<build>.tar.xz` and `ui-latest.json` (the signature is inside). On success it raises `build` in `ui-version.json` —
  **commit this change to the branch you make the app release from.** If you forget, the next app builds in a lower `build`, and the old bundle gets ahead of the app's new screens.
- If a screen starts to use a native command that the installed app does not have, raise `api` in `ui-version.json` by hand. Old apps do not accept that bundle and wait for an app update.

Uploading is `publish-github.sh --ui-dir app/dist-ui` (together with the app release). If there is no `ui` release, it makes one with `--latest=false`, and uploads the bundle first and
`ui-latest.json` last. Before uploading it reads `ui-latest.json` on GitHub again, and if `build` is not higher it uploads nothing and stops.
**The `ui` release must never become the repository's Latest** — if it does, `releases/latest/download/latest-*.json` becomes a 404 and app updates stop.

If a new bundle's screen ends the run twice in a row without reporting that it started, the app skips that build and uses the built-in screens. A skipped build is not
tried again, so release the fixed bundle with the next `build`.

## 4. Standalone package — only for products that turn on the optional module `standalone`

The default build skips this section. `standaloneRepo` is also used only then (you still change the value to your own, because of the fork check).

It bundles the server (`server/`) that the app downloads and starts, a Node binary and, if present, `web/dist`. The build runs on macOS. Details are in `server/README.md`, "Package", and the package format in `docs/public/standalone-run-contract.md` §7.

```bash
yarn --cwd web build                          # when putting the web into the package
TAURI_SIGNING_PRIVATE_KEY=… TAURI_SIGNING_PRIVATE_KEY_PASSWORD=… \
  server/scripts/build-package.sh --out <out>   # both darwin-arm64 and darwin-x64
node server/scripts/run-package.mjs --pkg <out>/stage/darwin-arm64   # check the run contract
```

- The package name and the archive name come from `slug` in `brand.json` (`<slug>-standalone-<version>-darwin-<arch>.tar.xz`). The version is from `server/package.json`.
- If the key is not in the environment, the package is made without a signature (`signature: null`). Such a package is not installed from a release, so **do not upload it.**
- The app never goes below the highest version it has installed, and **never below the `version` in `app/standalone-floor.json` at the time the app was built** (S-33 —
  this holds on a first install on this computer too). A new package must be higher than the versions already released, and `build-package.sh` stops if the version is below that floor.

There is no upload script. Check that both are signed, then upload both architectures to `<standaloneRepo>` as one Latest release:

```bash
for f in <out>/standalone-darwin-*.json; do jq -e '.signature != null' "$f" >/dev/null || echo "not signed: $f"; done
REPO="$(jq -r .standaloneRepo brand.json)"; VER="$(jq -r .version server/package.json)"
gh release create "v$VER" --repo "github.com/$REPO" --latest --title "Standalone $VER" --notes-file <notes.md> \
  <out>/*-standalone-"$VER"-darwin-*.tar.xz <out>/standalone-darwin-arm64.json <out>/standalone-darwin-x64.json
```

**One manual step after uploading — raise the floor.** Once the release is up as Latest, write that version as the floor and **commit it on the branch that makes the next app release**:

```bash
jq --arg v "$VER" '.version = $v' app/standalone-floor.json > app/standalone-floor.json.tmp && mv app/standalone-floor.json.tmp app/standalone-floor.json
```

`build.rs` puts this value into the app binary (`standalone/release.rs` `BUILT_IN_FLOOR`). It is part of the signed app, so it is a floor the app can trust without the network —
that app will not take a signed package older than this, even on a computer installing for the first time or after the data folder was deleted. It protects only up to when that app was built:
an app built before the floor was raised keeps the old floor. **Never write a version that has not been uploaded** — if you do, that app cannot install any package until that version becomes Latest.
The value is `x.y.z` or `null` (no package released yet); anything else stops the build. A fork keeps it `null` until it releases the first package to its own `standaloneRepo`
(the template's value belongs to the template's releases).

The app reads `standalone-<platform>-<arch>.json` and downloads the `archive.file` inside it from the same release.
The `--platform windows` branch only builds and has never been run.

## 5. License and third-party notices

This repository's license is the template's own license, version 1.0 (`LICENSE` at the root — derivative works may be sold freely, but selling the template itself or a mere reskin of it is forbidden). A release also contains other people's code besides this repository's, and most of those licenses (MIT, BSD, Apache-2.0 and so on) require
the copyright and license notices to be included when distributing. What the scripts include now, and what they do not:

| Release | Other people's code inside | Notices included now |
|---|---|---|
| Standalone package | The Node executable (V8, OpenSSL, ICU and others inside it), the npm dependencies bundled into `web/dist` (React, Astryx and others) | The Node distribution's `LICENSE` (`node/LICENSE` — it holds Node's and its inner third-party notices), the repository's `LICENSE` |
| App (`.app`, dmg) | Rust crates (Tauri and others), the npm dependencies bundled into the screens | None |
| Screen bundle | The npm dependencies bundled into the screens | None |

The dependency notices for `web/dist`, the app and the screen bundle are not collected yet. Before a public release, decide a step that collects the notice of each license from the dependency lists (`yarn.lock`, `app/src-tauri/Cargo.lock`)
and puts them into the release.
