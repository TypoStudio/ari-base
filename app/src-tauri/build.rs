// Only `registered` is read here; the groups are for the crate.
#[allow(dead_code)]
mod command_names {
    include!("src/base/command_names.rs");
}

/// The app's own feature's command group: the file `lib.rs`'s `APP_FEATURE` takes its `commands`
/// from. Like `lib.rs`, this is where the base and the feature are put together.
const FEATURE_COMMAND_NAMES: &str = "src/notes/command_names.rs";
mod feature_command_names {
    include!("src/notes/command_names.rs");
}

/// The optional modules this build carries, from the Cargo features. `scripts/modules.mjs` is the
/// resolver every other consumer uses; `modules()` below repeats its rules so a build whose features
/// differ from `brand.json` (or from `ARI_MODULES`) stops here instead of shipping a binary whose
/// pages and commands disagree.
fn enabled_features() -> Vec<&'static str> {
    MODULES
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| std::env::var_os(format!("CARGO_FEATURE_{}", name.to_ascii_uppercase())).is_some())
        .collect()
}

/// Every module, in dependency order, with the modules it needs (`scripts/modules.mjs` `MODULES`).
const MODULES: [(&str, &[&str]); 2] = [("servers", &[]), ("standalone", &["servers"])];

/// Former modules, now in every build: still accepted where a module is named, and ignored there
/// (`scripts/modules.mjs` `RETIRED`).
const RETIRED: [&str; 1] = ["localmodel"];

/// `ARI_MODULES` (`all`, `none`, or a comma list) when set, else `brand.json` `modules`.
fn modules(brand: &serde_json::Value) -> Vec<&'static str> {
    println!("cargo:rerun-if-env-changed=ARI_MODULES");
    let (listed, from): (Vec<String>, &str) = match std::env::var("ARI_MODULES").ok().filter(|v| !v.trim().is_empty()) {
        Some(v) if v.trim() == "all" => (MODULES.iter().map(|(n, _)| n.to_string()).collect(), "ARI_MODULES"),
        Some(v) if v.trim() == "none" => (Vec::new(), "ARI_MODULES"),
        Some(v) => (v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(), "ARI_MODULES"),
        None => match brand.get("modules") {
            Some(serde_json::Value::Array(items)) => (
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_else(|| panic!("brand.json: \"modules\" holds module names")).to_string())
                    .collect(),
                "brand.json \"modules\"",
            ),
            _ => panic!("brand.json: \"modules\" is missing or not a list"),
        },
    };
    let listed: Vec<String> = listed.into_iter().filter(|n| !RETIRED.contains(&n.as_str())).collect();
    for name in &listed {
        let Some((_, needs)) = MODULES.iter().find(|(n, _)| n == name) else {
            panic!("{from}: unknown module {name:?}");
        };
        for need in *needs {
            if !listed.iter().any(|l| l == need) {
                panic!("{from}: module {name:?} needs {need:?}");
            }
        }
    }
    MODULES.iter().map(|(n, _)| *n).filter(|n| listed.iter().any(|l| l == n)).collect()
}

/// Fails the build when the Cargo features are not the modules `brand.json` (or `ARI_MODULES`) names.
fn verify_modules(brand: &serde_json::Value) -> Vec<&'static str> {
    let wanted = modules(brand);
    let features = enabled_features();
    if wanted != features {
        let flag = if wanted.is_empty() { "no --features".to_string() } else { format!("--features {}", wanted.join(",")) };
        panic!(
            "the optional modules and the Cargo features disagree: brand.json/ARI_MODULES names {wanted:?}, this build has {features:?}.\n  \
             Build with {flag} (scripts/verify.sh and the yarn scripts pass it from `node scripts/modules.mjs --features`), \
             or set ARI_MODULES to the modules you mean to build."
        );
    }
    features
}

/// The commands this build registers, checked against `generate_handler!` in lib.rs.
///
/// The whole point of the shared list is that it cannot drift from the implementation. Nothing
/// enforces that by itself — `generate_handler!` takes paths, this file takes strings — so the
/// check is done by reading the macro's contents and comparing. A mismatch here is exactly the
/// bug that would otherwise reach runtime as "Command X not allowed by ACL". An entry may carry one
/// `#[cfg(feature = "<module>")]` line; it counts only when that module is on, and the expected list
/// is `command_names::registered` for the same modules — so a module that is off has neither its
/// handlers nor, through `AppManifest::commands`, a generated permission.
fn verify_command_list(features: &[&str]) -> Vec<&'static str> {
    let lib = std::fs::read_to_string("src/lib.rs").expect("read src/lib.rs");
    let start = lib.find("generate_handler!").expect("generate_handler! not found");
    let open = lib[start..].find('[').expect("generate_handler! bracket") + start;
    // The list's own closing bracket, not the first `]` after it: a `#[cfg(…)]` line has one too.
    let mut depth = 0usize;
    let close = lib[open..]
        .char_indices()
        .find(|&(_, c)| {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            depth == 0
        })
        .expect("generate_handler! bracket")
        .0
        + open;

    let mut registered: Vec<String> = Vec::new();
    let mut gate: Option<String> = None;
    for line in lib[open + 1..close].lines() {
        // Strip line comments before splitting; the macro body is commented in places.
        let line = line.split("//").next().unwrap_or("").trim();
        if let Some(attr) = line.strip_prefix("#[") {
            let feature = attr
                .strip_prefix("cfg(feature = \"")
                .and_then(|rest| rest.strip_suffix("\")]"))
                .unwrap_or_else(|| panic!("generate_handler!: only `#[cfg(feature = \"<module>\")]` is understood here, not `{line}`"));
            gate = Some(feature.to_string());
            continue;
        }
        for token in line.split(',') {
            let name = token.trim().rsplit("::").next().unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            let on = gate.as_deref().is_none_or(|f| features.contains(&f));
            gate = None;
            if on {
                registered.push(name.to_string());
            }
        }
    }

    let mut listed = command_names::registered(features.contains(&"servers"), features.contains(&"standalone"));
    // The feature's commands are its page's alone (`window_login::passes_gate`): one that is also the
    // base's would take the base command's gate away.
    let shared: Vec<&&str> = feature_command_names::COMMANDS.iter().filter(|c| command_names::ALL.contains(c)).collect();
    if !shared.is_empty() {
        panic!("{FEATURE_COMMAND_NAMES} names commands of the base: {shared:?}");
    }
    listed.extend(feature_command_names::COMMANDS);
    // The feature's server-window commands, which exist only with the module that has server windows.
    let shared: Vec<&&str> = feature_command_names::SERVER_COMMANDS
        .iter()
        .filter(|c| command_names::ALL.contains(c) || feature_command_names::COMMANDS.contains(c))
        .collect();
    if !shared.is_empty() {
        panic!("{FEATURE_COMMAND_NAMES} SERVER_COMMANDS names commands of the base or of COMMANDS: {shared:?}");
    }
    if features.contains(&"servers") {
        listed.extend(feature_command_names::SERVER_COMMANDS);
    }
    // The feature's external-window commands, the same way: none of another group's.
    let shared: Vec<&&str> = feature_command_names::EXTERNAL_COMMANDS
        .iter()
        .filter(|c| {
            command_names::ALL.contains(c)
                || feature_command_names::COMMANDS.contains(c)
                || feature_command_names::SERVER_COMMANDS.contains(c)
        })
        .collect();
    if !shared.is_empty() {
        panic!("{FEATURE_COMMAND_NAMES} EXTERNAL_COMMANDS names commands of the base, COMMANDS or SERVER_COMMANDS: {shared:?}");
    }
    if features.contains(&"servers") {
        listed.extend(feature_command_names::EXTERNAL_COMMANDS);
    }
    // The external-window commands on their own: the only ones `servers::external_capability` may
    // grant to an `ext-*` window (second security review L7), whatever `AppFeature::external_commands`
    // says — a test holds the two equal.
    let external: &[&str] = if features.contains(&"servers") { feature_command_names::EXTERNAL_COMMANDS } else { &[] };
    println!("cargo:rustc-env=ARI_FEATURE_EXTERNAL_COMMANDS={}", external.join(","));
    let missing: Vec<&String> = registered.iter().filter(|c| !listed.contains(&c.as_str())).collect();
    let extra: Vec<&&str> = listed.iter().filter(|c| !registered.iter().any(|r| r == **c)).collect();

    // What the invoke handler registers beyond the base: the feature's commands, which the base's
    // gate holds to the feature's page whatever the feature lists, and which a test of the base holds
    // equal to `AppFeature::commands`.
    let beyond_base: Vec<&str> =
        registered.iter().map(String::as_str).filter(|c| !command_names::ALL.contains(c)).collect();
    println!("cargo:rustc-env=ARI_FEATURE_COMMANDS={}", beyond_base.join(","));

    if !missing.is_empty() || !extra.is_empty() {
        panic!(
            "src/base/command_names.rs and {FEATURE_COMMAND_NAMES} are out of sync with generate_handler! in src/lib.rs (modules {features:?})\n  \
             registered but not listed (would be denied by the ACL at runtime): {missing:?}\n  \
             listed but not registered (stale): {extra:?}"
        );
    }
    listed
}

// The windows load remote pages, and Tauri v2 ACL-checks app commands whenever the origin is not
// local. Declaring the commands here autogenerates an `allow-<command>` permission for each, and
// also makes the ACL apply to local pages: the settings windows and the picker get theirs from the
// static capability files, and a connected server from `servers::server_capability` at runtime.
fn main() {
    stamp_build();
    standalone_floor();
    let brand = brand();
    let features = verify_modules(&brand);
    launch(&brand, &features);
    let commands: &'static [&'static str] = Vec::leak(verify_command_list(&features));
    println!("cargo:rerun-if-changed=src/lib.rs");
    println!("cargo:rerun-if-changed=src/base/command_names.rs");
    println!("cargo:rerun-if-changed={FEATURE_COMMAND_NAMES}");
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .windows_attributes(windows_attributes())
            .app_manifest(tauri_build::AppManifest::new().commands(commands)),
    )
    .expect("failed to run tauri-build");
}

/// What opening the app opens (`shell::open_app`): brand.json `launch`, `"feature"` (the app feature's
/// window — the default, also when the key is absent) or `"servers"` (the server windows: the saved
/// session, or the picker), which needs the `servers` module (`scripts/modules.mjs` `launchOf` says
/// the same). Goes to the crate as `BRAND_LAUNCH_SERVERS`, `1` or empty.
fn launch(brand: &serde_json::Value, modules: &[&str]) {
    let servers = match brand.get("launch") {
        None => false,
        Some(serde_json::Value::String(v)) if v == "feature" => false,
        Some(serde_json::Value::String(v)) if v == "servers" => true,
        Some(other) => panic!("brand.json: \"launch\" is {other}, not \"feature\" or \"servers\""),
    };
    if servers && !modules.contains(&"servers") {
        panic!(
            "brand.json: \"launch\": \"servers\" opens the server windows, which need the `servers` module (brand.json \"modules\", or ARI_MODULES)"
        );
    }
    println!("cargo:rustc-env=BRAND_LAUNCH_SERVERS={}", if servers { "1" } else { "" });
}

/// Windows (MSVC): the application manifest, linked into every executable of this package.
///
/// It asks for Common Controls v6, the only version with the `TaskDialogIndirect` the dialog plugin
/// imports. tauri-build links its copy into the binaries alone, so the unit-test executable, which
/// imports it too, failed to start (`STATUS_ENTRYPOINT_NOT_FOUND`). The same manifest as
/// tauri-build's default, given to the linker for every target instead.
fn windows_attributes() -> tauri_build::WindowsAttributes {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return tauri_build::WindowsAttributes::new();
    }
    let manifest = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("app.manifest");
    std::fs::write(&manifest, WINDOWS_MANIFEST).expect("write the Windows application manifest");
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    tauri_build::WindowsAttributes::new_without_app_manifest()
}

const WINDOWS_MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*" />
    </dependentAssembly>
  </dependency>
</assembly>
"#;

const REGENERATE: &str = "yarn gen:tauri-conf (node scripts/gen-tauri-conf.mjs) at the repo root";

/// The product's identity, from `brand.json` at the repo root (design §8).
///
/// Every value the Rust code needs goes out as a `BRAND_*` env var that the constants take through
/// `env!`. `tauri.conf.json` is generated from the same file and checked in, so it is checked here
/// too: a stale one would give the app one identity and its keychain, feeds and folders another.
fn brand() -> serde_json::Value {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = dir.join("../../brand.json");
    println!("cargo:rerun-if-changed={}", path.display());
    println!("cargo:rerun-if-changed=tauri.conf.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let brand: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));

    let get = |key: &str, ok: fn(&str) -> bool| -> String {
        match brand.get(key).and_then(|v| v.as_str()) {
            Some(v) if !v.is_empty() && !v.chars().any(char::is_control) && ok(v) => v.to_string(),
            _ => panic!("brand.json: \"{key}\" is missing or malformed"),
        }
    };
    let any = |_: &str| true;
    let slug_like = |v: &str| v.split('-').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    let repo = |v: &str| {
        let parts: Vec<&str> = v.split('/').collect();
        parts.len() == 2
            && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
    };

    let product_name = get("productName", |v| !v.contains('/'));
    let slug = get("slug", slug_like);
    let identifier = get("identifier", |v| {
        v.split('.').count() >= 2 && v.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    });
    let keychain_service = get("keychainService", any);
    let tabbing_id = get("tabbingId", any);
    let update_repo = get("updateRepo", repo);
    let standalone_repo = get("standaloneRepo", repo);
    let upgrade_code = get("msiUpgradeCode", |v| {
        let lens: Vec<usize> = v.split('-').map(str::len).collect();
        lens == [8, 4, 4, 4, 12] && v.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
    });
    let pubkey = get("updaterPubkey", any);
    // The app feature's window label, page and capability file (`scripts/modules.mjs` `appFeature`,
    // which also keeps it off the base's names; the crate holds `APP_FEATURE.label` to it).
    let app_feature = get("appFeature", |v| {
        v.split('-').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase()))
    });
    feature_capability(dir, &app_feature);
    fork_guard(&brand, &identifier);
    let scheme = match brand.get("deepLinkScheme") {
        Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s))
            if s.starts_with(|c: char| c.is_ascii_lowercase())
                && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+.-".contains(c)) =>
        {
            Some(s.clone())
        }
        _ => panic!("brand.json: \"deepLinkScheme\" is missing or malformed (a scheme without `://`, or null)"),
    };

    // Whether the app has a tray/menu-bar icon (`tray::ENABLED`). Off in the template: the app is its
    // windows and the Dock. A product that lives in the background serving pages turns it on.
    let tray = match brand.get("tray") {
        Some(serde_json::Value::Bool(on)) => *on,
        _ => panic!("brand.json: \"tray\" is missing or not true/false"),
    };

    // Plan P4 §5.7: the CLI types for which the settings window offers "add account → sign in".
    // Empty in the template — a provider is listed only after whoever answers for the product has
    // read that vendor's terms. Each entry is a runner type; the runtime ignores one it has no
    // managed-account support for.
    let managed_login: Vec<String> = match brand.pointer("/accounts/managedLogin") {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .map(|item| match item.as_str() {
                Some(v) if slug_like(v) => v.to_string(),
                _ => panic!("brand.json: \"accounts.managedLogin\" holds runner types such as \"claude\""),
            })
            .collect(),
        _ => panic!("brand.json: \"accounts.managedLogin\" is missing or not a list"),
    };

    // The fields `scripts/gen-tauri-conf.mjs` writes, compared with what it would write.
    let conf_path = dir.join("tauri.conf.json");
    let conf: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&conf_path).expect("read tauri.conf.json"))
        .expect("tauri.conf.json is not JSON");
    let deep_link = scheme.as_ref().map(|s| serde_json::json!({ "desktop": { "schemes": [s] } }));
    // The template's placeholder for the app feature, filled in as the generator fills it.
    let template_path = dir.join("tauri.conf.template.json");
    println!("cargo:rerun-if-changed={}", template_path.display());
    let template: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&template_path).expect("read tauri.conf.template.json"))
            .expect("tauri.conf.template.json is not JSON");
    let fill = |value: Option<&serde_json::Value>| -> Option<serde_json::Value> {
        let fill_str = |v: &serde_json::Value| match v.as_str() {
            Some(s) => s.replace("(brand.json appFeature)", &app_feature).into(),
            None => v.clone(),
        };
        value.map(|v| match v.as_array() {
            Some(items) => items.iter().map(fill_str).collect(),
            None => fill_str(v),
        })
    };
    let generated = [
        ("productName", conf.get("productName").cloned(), Some(product_name.clone().into())),
        ("identifier", conf.get("identifier").cloned(), Some(identifier.clone().into())),
        ("bundle.windows.wix.upgradeCode", conf.pointer("/bundle/windows/wix/upgradeCode").cloned(), Some(upgrade_code.into())),
        ("plugins.updater.pubkey", conf.pointer("/plugins/updater/pubkey").cloned(), Some(pubkey.into())),
        ("plugins.deep-link", conf.pointer("/plugins/deep-link").cloned(), deep_link),
        ("build.devUrl", conf.pointer("/build/devUrl").cloned(), fill(template.pointer("/build/devUrl"))),
        (
            "app.security.capabilities",
            conf.pointer("/app/security/capabilities").cloned(),
            fill(template.pointer("/app/security/capabilities")),
        ),
    ];
    for (field, has, want) in generated {
        if has != want {
            panic!(
                "app/src-tauri/tauri.conf.json is out of date with brand.json ({field}: has {has:?}, brand.json gives {want:?}).\n  \
                 Regenerate it: {REGENERATE}"
            );
        }
    }

    for (name, value) in [
        // The product name as one word, for the scratch folder in the home directory.
        ("BRAND_SCRATCH_DIR", product_name.replace(' ', "")),
        ("BRAND_PRODUCT_NAME", product_name),
        ("BRAND_SLUG", slug),
        // The bundle identifier: the folder under the OS data folder that `app_data_dir()` names,
        // which the app's own binary in `--mcp` mode reads without a Tauri app (`base/external`).
        ("BRAND_IDENTIFIER", identifier),
        ("BRAND_KEYCHAIN_SERVICE", keychain_service),
        ("BRAND_TABBING_ID", tabbing_id),
        ("BRAND_UPDATE_REPO", update_repo),
        ("BRAND_STANDALONE_REPO", standalone_repo),
        // Comma-separated, empty when no provider is offered.
        ("BRAND_MANAGED_LOGIN", managed_login.join(",")),
        // `<scheme>://`, empty when `deepLinkScheme` is null: then the app has no deep links.
        ("BRAND_DEEP_LINK_PREFIX", scheme.map(|s| format!("{s}://")).unwrap_or_default()),
        // `1` with a tray, empty without.
        ("BRAND_TRAY", if tray { "1" } else { "" }.to_string()),
        // `crate::APP_FEATURE.label` must be this (`base/feature.rs`).
        ("BRAND_APP_FEATURE", app_feature),
    ] {
        println!("cargo:rustc-env={name}={value}");
    }
    brand
}

/// Fails the build unless the feature's capability file is `capabilities/<appFeature>.json`, named
/// after it and granted to its windows (`<appFeature>`, `<appFeature>-*`): the generated
/// `tauri.conf.json` lists it by that identifier, and the base opens the feature's windows under
/// those labels. Said here, before tauri-build reports a missing identifier without the fix.
fn feature_capability(dir: &std::path::Path, feature: &str) {
    let path = dir.join(format!("capabilities/{feature}.json"));
    println!("cargo:rerun-if-changed={}", path.display());
    let file: Option<serde_json::Value> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok());
    let want = serde_json::json!([feature, format!("{feature}-*")]);
    let ok = file.as_ref().is_some_and(|f| f["identifier"] == feature && f["windows"] == want);
    if !ok {
        panic!(
            "brand.json \"appFeature\" is {feature:?}, but app/src-tauri/capabilities/{feature}.json is missing or not the \
             feature's: it needs \"identifier\": {feature:?} and \"windows\": {want}. Rename the feature's capability \
             file and those two values with it (and AppFeature.label, the feature's page app/src/<feature>/{feature}.html)."
        );
    }
}

/// The template's own identity. Its key and repositories, not anyone else's: a fork that keeps them
/// is the template to every machine it is installed on. Kept in step with `brand.json` by hand when
/// the template's own values change.
const TEMPLATE_IDENTIFIER: &str = "kr.typostudio.ari-base";
const TEMPLATE_VALUES: [(&str, &str); 5] = [
    ("keychainService", "ari-base"),
    ("updateRepo", "TypoStudio/ari-base-desktop"),
    ("standaloneRepo", "TypoStudio/ari-base-standalone"),
    (
        "updaterPubkey",
        "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEQ1RTJCRkQzNjk4MjQxNzkKUldSNVFZSnAwNy9pMVNzSTR5eDc2MzdaSnhFMWNRTG04Wi85OTJWQlRHUTBKSFB5WFhkeUdxMDcK",
    ),
    ("msiUpgradeCode", "2aeff3e4-5199-40f8-91a5-a622b74b4893"),
];

/// Fails a fork's build that still carries any of the template's values (security review S-06).
///
/// A product with its own `identifier` but the template's `keychainService` reads and overwrites the
/// template's vault on the same machine — every secret is one keychain item; the template's feeds
/// and key would offer it the template's updates; the template's upgrade code would let one MSI
/// replace the other. The template itself, under its own identifier, builds as it is.
fn fork_guard(brand: &serde_json::Value, identifier: &str) {
    if identifier == TEMPLATE_IDENTIFIER {
        return;
    }
    let kept: Vec<&str> = TEMPLATE_VALUES
        .iter()
        .filter(|(key, value)| brand.get(*key).and_then(|v| v.as_str()) == Some(*value))
        .map(|(key, _)| *key)
        .collect();
    if !kept.is_empty() {
        panic!(
            "brand.json: \"identifier\" is {identifier:?}, not the template's, but these keys still hold the \
             template's values: {}.\n  A product built from this template needs its own for each of them \
             (its own keychain service, release repositories, updater key pair and MSI upgrade code), then {REGENERATE}.",
            kept.join(", ")
        );
    }
}

/// Bakes in the lowest Standalone package version this app installs (security review S-33).
///
/// `standalone/highest-version` only knows what this computer has installed, so on a first install
/// — or after the app data is gone — a forged release manifest could still offer an old signed
/// package. This floor travels inside the signed app instead: `app/standalone-floor.json` `version`
/// is the package last published (`app/README-release.md` §4), `null` before any. Plain `x.y.z`, as
/// `server/package.json` versions are.
fn standalone_floor() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../standalone-floor.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let file: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let floor = match file.get("version") {
        Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(v))
            if v.split('.').count() == 3
                && v.split('.').all(|p| !p.is_empty() && p.len() <= 9 && p.chars().all(|c| c.is_ascii_digit())) =>
        {
            v.clone()
        }
        _ => panic!("{}: \"version\" is a published package version (`x.y.z`) or null", path.display()),
    };
    println!("cargo:rustc-env=ARI_STANDALONE_FLOOR={floor}");
}

/// Bakes in which build this is (RLY-5-81).
///
/// The version in `Cargo.toml` changes once per release; a development day is dozens of bundles, and
/// "is the app I am looking at the one I just built" has been an open question all through this
/// work — twice a fix looked broken because the old bundle was still running.
///
/// The value comes from `RELAY_BUILD_ID` when a build script or CI sets one. Without it, the local
/// time of the build and what git says: `<yyMMdd>.<HHmm>.<short commit>`, with `-dirty` when the
/// tree had uncommitted changes. With no git either, `unknown` — a guess dressed as a stamp would be
/// worse than admitting it.
///
/// Stamped again whenever git's HEAD, the branch it points at or the index changes — a commit, a
/// checkout, a staged or (through `git status` refreshing the index) an edited file — so a stamp
/// never outlives the commit it names.
fn stamp_build() {
    // A changed value is a changed binary, so cargo has to look at it every time.
    println!("cargo:rerun-if-env-changed=RELAY_BUILD_ID");
    for path in git_files() {
        println!("cargo:rerun-if-changed={path}");
    }
    let id = std::env::var("RELAY_BUILD_ID")
        .ok()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .or_else(git_stamp)
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=RELAY_BUILD_ID={id}");
}

/// `<yyMMdd>.<HHmm>.<short sha>`, `-dirty` added for a changed tree; `None` outside a checkout.
fn git_stamp() -> Option<String> {
    let sha = run(&["rev-parse", "--short", "HEAD"])?;
    let dirty = run(&["status", "--porcelain"]).is_some_and(|out| !out.is_empty());
    let when = std::process::Command::new("date")
        .arg("+%y%m%d.%H%M")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    let id = match when {
        Some(when) => format!("{when}.{sha}"),
        None => sha,
    };
    Some(if dirty { format!("{id}-dirty") } else { id })
}

/// The files of git's that say which commit is checked out and what is staged.
fn git_files() -> Vec<String> {
    let mut paths = Vec::new();
    for name in ["HEAD", "index", "packed-refs"] {
        paths.extend(run(&["rev-parse", "--path-format=absolute", "--git-path", name]));
    }
    if let Some(branch) = run(&["symbolic-ref", "-q", "HEAD"]) {
        paths.extend(run(&["rev-parse", "--path-format=absolute", "--git-path", &branch]));
    }
    paths
}

fn run(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
