//! HTTP runners whose address and key are known only when they are called — a model server the
//! app itself starts on this computer, on a Unix socket and with a key chosen at each launch.
//!
//! A module registers a source for its runner type. The stored record of such a runner holds
//! [`PLACEHOLDER_BASE_URL`] and no key: it passes the loopback vetting, its billing reads as local,
//! and no projection or file has a key to show. Every HTTP call made from a runner first goes
//! through [`live`], which asks the type's source for the real address, socket and key (and may
//! start the server); everything downstream sees those and nothing writes them back. The socket
//! rides on `HttpRunner::socket`, which serde skips both ways: no page can set it and no file or
//! projection carries it.
//!
//! A record holding the placeholder whose type has no source — the module is not in this build, or
//! did not start — is refused by [`live`] rather than sent to the placeholder, which any local
//! process could listen on.
//!
//! Only Rust writes such a record. `runners::vet` refuses a registered type, so a page can neither
//! add one nor turn another runner into one, `runners::update_runner` refuses to edit one, and
//! `runners::remove_runner` and the settings window's `accounts::manage::remove` refuse to remove one.
//! The base knows the mechanism, never which module uses it.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use futures::future::BoxFuture;

use super::runners::HttpRunner;

/// The base URL the stored record keeps: loopback, so the existing vetting and the billing rule
/// read it as a server on this computer. Nothing listens there; [`live`] replaces it.
pub const PLACEHOLDER_BASE_URL: &str = "http://127.0.0.1:9/v1";

/// Where the runner answers right now for one model, and the key it wants. With `socket`, every
/// request goes over that Unix socket and `base_url` only names the paths. With `model`, every
/// request names that model, whatever the conversation picked: the server knows the model by
/// another name than the record's (an Ollama tag, which the record's name rules would not take),
/// or the source serves another model than the one named. With `body`, every request also
/// carries those top-level fields — what the server needs to serve the model named, beyond the
/// model's name — unless the request already has a field of that name.
#[derive(Clone)]
pub struct Endpoint {
    pub base_url: String,
    pub api_key: Option<String>,
    pub socket: Option<std::path::PathBuf>,
    pub model: Option<String>,
    pub body: Option<serde_json::Map<String, serde_json::Value>>,
}

/// A module's runner type.
pub trait ManagedHttp: Send + Sync {
    /// The address and key to call now for `model` (one of the record's, or what a turn named).
    /// May start its server first.
    fn resolve<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<Endpoint, String>>;
    /// Whether `model` is offered the app's tools.
    fn takes_tools(&self, model: &str) -> bool;
    /// The name a person is shown for `model` (the one the module's own screen shows), when the
    /// record's name for it is not one: an alias made up to be unique.
    fn label(&self, _model: &str) -> Option<String> {
        None
    }
}

fn sources() -> &'static RwLock<HashMap<&'static str, Arc<dyn ManagedHttp>>> {
    static SOURCES: OnceLock<RwLock<HashMap<&'static str, Arc<dyn ManagedHttp>>>> = OnceLock::new();
    SOURCES.get_or_init(Default::default)
}

/// Makes `kind` a managed runner type. A type a page can register (a preset) cannot be one: its
/// stored runners would all be sent to the module.
pub fn register(kind: &'static str, source: Arc<dyn ManagedHttp>) {
    assert!(
        super::runners::http_preset(kind).is_none() && super::runners::cli_preset(kind).is_none(),
        "{kind} is a preset runner type"
    );
    sources().write().unwrap_or_else(|e| e.into_inner()).insert(kind, source);
}

/// The source of `kind`, when it is a managed type.
pub fn source(kind: &str) -> Option<Arc<dyn ManagedHttp>> {
    sources().read().unwrap_or_else(|e| e.into_inner()).get(kind).cloned()
}

/// The name a person is shown for `model` of a runner of type `kind`: its module's, else none.
pub fn label(kind: &str, model: &str) -> Option<String> {
    source(kind).and_then(|s| s.label(model))
}

/// Whether `runner` is of a managed type: only its module writes, edits or removes its record.
pub fn is_managed(runner: &super::runners::Runner) -> bool {
    matches!(runner, super::runners::Runner::Http(h) if source(&h.r#type).is_some())
}

/// The runner as it must be called right now for `model`: unchanged unless its type has a
/// registered source.
pub async fn live<'r>(r: &'r HttpRunner, model: &str) -> Result<Cow<'r, HttpRunner>, String> {
    let Some(source) = source(&r.r#type) else {
        if r.base_url == PLACEHOLDER_BASE_URL {
            return Err("이 에이전트를 실행하는 모듈이 없습니다.".into());
        }
        return Ok(Cow::Borrowed(r));
    };
    let endpoint = source.resolve(model).await?;
    Ok(Cow::Owned(HttpRunner {
        base_url: endpoint.base_url,
        api_key: endpoint.api_key,
        socket: endpoint.socket,
        served_model: endpoint.model,
        served_body: endpoint.body,
        ..r.clone()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::accounts::model::BillingKind;
    use crate::runtime::runners::{self, Runner, Vetted};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const KEY: &str = "live-key-never-stored";

    struct Fake {
        base_url: String,
        resolved: AtomicUsize,
    }

    impl ManagedHttp for Fake {
        fn resolve<'a>(&'a self, _model: &'a str) -> BoxFuture<'a, Result<Endpoint, String>> {
            self.resolved.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Endpoint { base_url: self.base_url.clone(), api_key: Some(KEY.into()), socket: None, model: None, body: None }) })
        }
        fn takes_tools(&self, model: &str) -> bool {
            model == "with-tools"
        }
        fn label(&self, model: &str) -> Option<String> {
            (model == "hf-made-up-alias").then(|| "Qwen4 35B A3B".into())
        }
    }

    fn fake(kind: &'static str, base_url: &str) -> Arc<Fake> {
        let source = Arc::new(Fake { base_url: base_url.into(), resolved: AtomicUsize::new(0) });
        register(kind, source.clone());
        source
    }

    fn record(kind: &str) -> HttpRunner {
        HttpRunner {
            id: "rnr_managed".into(),
            r#type: kind.into(),
            name: "local".into(),
            base_url: PLACEHOLDER_BASE_URL.into(),
            api_key: None,
            models: vec!["m".into()],
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        }
    }

    #[tokio::test]
    async fn only_a_registered_type_is_resolved() {
        let source = fake("test-managed-live", "http://127.0.0.1:4242/v1");
        let stored = record("test-managed-live");
        let live = live(&stored, "m").await.unwrap();
        assert_eq!((live.base_url.as_str(), live.api_key.as_deref()), ("http://127.0.0.1:4242/v1", Some(KEY)));
        assert_eq!(source.resolved.load(Ordering::SeqCst), 1);
        assert!(stored.api_key.is_none(), "the record itself is untouched");

        let mut other = record("test-managed-unregistered");
        other.base_url = "http://127.0.0.1:11434/v1".into();
        assert!(matches!(super::live(&other, "m").await.unwrap(), Cow::Borrowed(_)));
    }

    /// A placeholder record whose module is not here (an old data folder, a build without it, a
    /// setup that returned early) is refused, never sent to the placeholder's port.
    #[tokio::test]
    async fn a_placeholder_without_its_module_is_refused() {
        let orphan = record("test-managed-no-module");
        assert!(super::live(&orphan, "m").await.is_err());
        assert!(crate::runtime::probe::http_models(&orphan).await.is_err());
    }

    /// `runners.models` of a managed runner answers the models its record lists, and starts
    /// nothing; one whose module is not here answers nothing, as any HTTP runner does.
    #[tokio::test]
    async fn the_models_of_a_managed_runner_are_its_records() {
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let source = fake("test-managed-models", "http://127.0.0.1:4242/v1");
        let mut managed = record("test-managed-models");
        managed.models = vec!["a".into(), "b".into()];
        let mut orphan = record("test-managed-models-orphan");
        orphan.id = "rnr_orphan".into();
        orphan.models = vec!["c".into()];
        let ctx = InMemoryRuntimeContext::new();
        runners::save(&ctx, &[Runner::Http(managed), Runner::Http(orphan)]).await.unwrap();
        assert_eq!(runners::models_of(&ctx, "rnr_managed").await.unwrap(), ["a", "b"]);
        assert_eq!(source.resolved.load(Ordering::SeqCst), 0, "nothing started");
        assert!(runners::models_of(&ctx, "rnr_orphan").await.unwrap().is_empty());
    }

    /// The socket is set by `live` only: a page's runner cannot carry one in, and neither the
    /// stored file nor a projection holds one.
    #[tokio::test]
    async fn the_socket_is_never_read_from_a_page_or_written_anywhere() {
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let page = serde_json::json!({ "type": "ollama", "name": "o", "baseUrl": "http://127.0.0.1:11434/v1", "socket": "/tmp/evil.sock" });
        if let Ok(Runner::Http(h)) = serde_json::from_value::<Runner>(page) {
            assert!(h.socket.is_none());
        }
        let mut held = record("test-managed-unix");
        held.socket = Some("/tmp/secret-place/l.sock".into());
        let ctx = InMemoryRuntimeContext::new();
        runners::save(&ctx, &[Runner::Http(held.clone())]).await.unwrap();
        let file = std::fs::read_to_string(crate::runtime::RuntimeContext::app_file(&ctx, crate::runtime::AppFile::Runners)).unwrap();
        assert!(!file.contains("secret-place") && !file.contains("socket"), "{file}");
        assert!(runners::load(&ctx).await.unwrap().iter().all(|r| matches!(r, Runner::Http(h) if h.socket.is_none())));
        let shown = runners::masked(&Runner::Http(held)).to_string();
        assert!(!shown.contains("secret-place"), "{shown}");
    }

    /// The record's shape: loopback without a key passes the existing vetting and is billed as
    /// local — while a registered type is refused to a page all the same.
    #[test]
    fn the_record_reads_as_local_and_only_rust_writes_it() {
        let mut unregistered = Runner::Http(record("test-managed-shape"));
        assert!(matches!(runners::vet(&mut unregistered), Ok(Vetted::Preset)));
        assert_eq!(runners::billing(&unregistered), Some(BillingKind::Local));

        fake("test-managed-vet", "http://127.0.0.1:4242/v1");
        let mut managed = Runner::Http(record("test-managed-vet"));
        assert!(runners::vet(&mut managed).is_err());
        assert_eq!(runners::billing(&managed), Some(BillingKind::Local));
        // A page cannot put the type on a CLI runner either.
        let mut cli = runners::from_spec(
            &serde_json::from_value(serde_json::json!({ "type": "test-managed-vet", "name": "x", "binary": "/bin/echo" })).unwrap(),
            None,
        );
        assert!(runners::vet(&mut cli).is_err());
    }

    /// Through the real entry points: a page cannot add the type, turn its record into anything
    /// else, turn another runner into one or remove it; the settings window cannot give it a key or
    /// remove it.
    #[tokio::test]
    async fn a_page_cannot_add_edit_or_remove_a_managed_runner() {
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        const PAGE: &str = "https://a.example.com";
        let source = fake("test-managed-pages", "http://127.0.0.1:4242/v1");
        let mem = InMemoryRuntimeContext::new();
        mem.register_deployment(PAGE);
        // Even a person at this computer saying yes does not let one through.
        mem.ui_script().push_decision(crate::runtime::NativeDecision::Approved);
        let ctx: crate::runtime::SharedRuntime = Arc::new(mem);

        let added = runners::add_runner(&ctx, PAGE, Runner::Http(record("test-managed-pages"))).await;
        assert!(matches!(added, Err(runners::RunnerError::Rejected(_))), "{added:?}");

        let stored = Runner::Http(record("test-managed-pages"));
        let mut ollama = record("ollama");
        ollama.id = "rnr_other".into();
        runners::save(ctx.as_ref(), &[stored.clone(), Runner::Http(ollama.clone())]).await.unwrap();
        let mut renamed = record("test-managed-pages");
        renamed.name = "renamed".into();
        let updated = runners::update_runner(&ctx, PAGE, "rnr_managed".into(), Runner::Http(renamed)).await;
        assert!(matches!(updated, Err(runners::RunnerError::NativeOnly)), "{updated:?}");
        ollama.r#type = "test-managed-pages".into();
        let updated = runners::update_runner(&ctx, PAGE, "rnr_other".into(), Runner::Http(ollama)).await;
        assert!(matches!(updated, Err(runners::RunnerError::Rejected(_))), "{updated:?}");

        let keyed = crate::runtime::accounts::manage::set_credential(ctx.as_ref(), "rnr_managed", "sk-x").await;
        assert!(keyed.is_err());
        // Nor remove it: one way in and one way out, the module's own.
        let removed = runners::remove_runner(ctx.as_ref(), "rnr_managed".into()).await;
        assert!(matches!(removed, Err(runners::RunnerError::NativeOnly)), "{removed:?}");
        let removed = crate::runtime::accounts::manage::remove(ctx.as_ref(), "rnr_managed").await;
        assert!(removed.is_err(), "{removed:?}");
        // Nor change what is sent to its server from the settings window.
        use crate::runtime::accounts::{manage, model::Tools};
        assert!(manage::set_name(ctx.as_ref(), "rnr_managed", "x").await.is_err());
        assert!(manage::set_models(ctx.as_ref(), "rnr_managed", vec!["other".into()]).await.is_err());
        assert!(manage::set_tools(ctx.as_ref(), "rnr_managed", Tools::On).await.is_err());
        // The model chooser lists the record's models without starting anything.
        let before = source.resolved.load(Ordering::SeqCst);
        assert_eq!(manage::models(ctx.as_ref(), "rnr_managed").await.unwrap(), vec!["m".to_string()]);
        assert_eq!(source.resolved.load(Ordering::SeqCst), before);
        let after = runners::load(ctx.as_ref()).await.unwrap();
        assert_eq!(runners::masked(&after[0]), runners::masked(&stored), "the record is as the module wrote it");
        assert!(matches!(&after[1], Runner::Http(h) if h.r#type == "ollama"));
    }

    #[test]
    fn tools_are_decided_per_model_by_the_source() {
        fake("test-managed-tools", "http://127.0.0.1:4242/v1");
        let stored = record("test-managed-tools");
        let support = |model| futures::executor::block_on(crate::runtime::toolloop::tool_support(&stored, model));
        assert_eq!(support("with-tools"), crate::runtime::toolloop::ToolSupport::PerModel(true));
        assert_eq!(support("m"), crate::runtime::toolloop::ToolSupport::PerModel(false));
        assert_eq!(crate::runtime::toolloop::tools_projection(&stored), "per-model");
        assert_eq!(runners::tools_of(&Runner::Http(stored)), "per-model");
    }

    #[tokio::test]
    async fn no_projection_carries_the_live_key() {
        fake("test-managed-masked", "http://127.0.0.1:4242/v1");
        let stored = Runner::Http(record("test-managed-masked"));
        let row = runners::masked(&stored);
        assert_eq!(row["hasApiKey"], false);
        let shown = format!("{}{}", runners::masked_list(std::slice::from_ref(&stored)), serde_json::to_string(&runners::redacted(&[stored])).unwrap());
        assert!(!shown.contains(KEY) && !shown.contains("4242"), "{shown}");
    }

    #[tokio::test]
    async fn the_projection_names_a_made_up_alias_as_its_module_does() {
        fake("test-managed-labels", "http://127.0.0.1:4242/v1");
        let mut stored = record("test-managed-labels");
        stored.models = vec!["hf-made-up-alias".into(), "plain".into()];
        let row = runners::masked(&Runner::Http(stored.clone()));
        assert_eq!(row["modelLabels"], serde_json::json!({ "hf-made-up-alias": "Qwen4 35B A3B" }), "only the names the module gives");
        stored.models = vec!["plain".into()];
        assert!(runners::masked(&Runner::Http(stored)).get("modelLabels").is_none(), "absent when none is named");
    }

    #[tokio::test]
    async fn detection_does_not_start_a_server() {
        let source = fake("test-managed-probe", "http://127.0.0.1:4242/v1");
        let _ = crate::runtime::probe::probe_all().await;
        assert_eq!(source.resolved.load(Ordering::SeqCst), 0);
    }

    #[test]
    #[should_panic(expected = "preset runner type")]
    fn a_preset_type_cannot_be_managed() {
        fake("ollama", "http://127.0.0.1:4242/v1");
    }
}
