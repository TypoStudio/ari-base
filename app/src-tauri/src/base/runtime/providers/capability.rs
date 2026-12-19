//! Whether a local server's model was made for tools (plan P4 §2.2), and whether it sees pictures,
//! asked of the server itself and remembered per `(runner, endpoint, model)` for the life of the
//! process.
//!
//! - Ollama: `POST {root}/api/show { model }` → `capabilities` contains `"tools"`. Without it the
//!   model is asked without tools — Ollama answers a tools request to such a model with a `400`.
//!   Pictures: `"vision"`.
//! - LM Studio: `GET {root}/api/v1/models` → the model's `capabilities.trained_for_tool_use`. A
//!   model not trained for it gets no tools: LM Studio would otherwise inject a text format of its
//!   own and turn `tool` messages into `user` ones, which rule 3 forbids. Pictures:
//!   `capabilities.vision`.
//!
//! A probe that fails — the server down, an answer of another shape — is "no tools" for this turn
//! and is not remembered, so the next turn asks again. Neither answer shape was confirmed against a
//! running server here: Ollama's docs example lists only `completion`, `thinking`, `vision`, and
//! LM Studio's REST list was read from its docs. Both readers accept only the documented field.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;

use crate::runtime::runners::HttpRunner;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// What a probe reads of an answer.
const PROBE_BYTES: usize = 1024 * 1024;

/// What a probe found a model takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Caps {
    tools: bool,
    pictures: bool,
}

fn cache() -> &'static Mutex<HashMap<(String, String, String), Caps>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, String, String), Caps>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The server root: the runner's base URL without a trailing `/v1` (the presets end in it).
fn root(base_url: &str) -> &str {
    let base = base_url.trim_end_matches('/');
    base.strip_suffix("/v1").unwrap_or(base)
}

/// Whether `model` on this Ollama or LM Studio runner takes tools. `false` for any other type.
pub(crate) async fn model_takes_tools(runner: &HttpRunner, model: &str) -> bool {
    caps(runner, model).await.tools
}

/// Whether `model` on this runner takes pictures as image input (`runtime::pictures`): every
/// `anthropic` runner (each Claude model reads images); an Ollama or LM Studio model its server says
/// sees them; no other type — an OpenAI-compatible server says nothing of it, and a model without
/// vision answers an image with an error or ignores it.
pub(crate) async fn model_takes_pictures(runner: &HttpRunner, model: &str) -> bool {
    runner.r#type == "anthropic" || caps(runner, model).await.pictures
}

/// What `model` on an Ollama or LM Studio runner takes, asked once; nothing for any other type. A
/// failed probe is nothing now and is not remembered.
async fn caps(runner: &HttpRunner, model: &str) -> Caps {
    if model.trim().is_empty() || !matches!(runner.r#type.as_str(), "ollama" | "lmstudio") {
        return Caps::default();
    }
    let key = (runner.id.clone(), runner.base_url.clone(), model.to_string());
    if let Some(known) = cache().lock().expect("capability cache").get(&key) {
        return *known;
    }
    let answer = match runner.r#type.as_str() {
        "ollama" => ollama(runner, model).await,
        _ => lmstudio(runner, model).await,
    };
    match answer {
        Some(caps) => {
            cache().lock().expect("capability cache").insert(key, caps);
            caps
        }
        None => Caps::default(),
    }
}

async fn fetch(request: reqwest::RequestBuilder) -> Option<Value> {
    let mut response = tokio::time::timeout(PROBE_TIMEOUT, request.send()).await.ok()?.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = tokio::time::timeout(PROBE_TIMEOUT, response.chunk()).await.ok()?.ok()? {
        body.extend_from_slice(&chunk);
        if body.len() > PROBE_BYTES {
            return None;
        }
    }
    serde_json::from_slice(&body).ok()
}

fn client() -> Option<reqwest::Client> {
    crate::http::builder()
        .connect_timeout(PROBE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()
}

async fn ollama(runner: &HttpRunner, model: &str) -> Option<Caps> {
    let mut request = client()?.post(format!("{}/api/show", root(&runner.base_url))).json(&serde_json::json!({ "model": model }));
    if let Some(key) = runner.api_key.as_deref().filter(|k| !k.is_empty()) {
        request = request.bearer_auth(key);
    }
    let answer = fetch(request).await?;
    let capabilities = answer.get("capabilities")?.as_array()?;
    let has = |name: &str| capabilities.iter().any(|c| c.as_str() == Some(name));
    Some(Caps { tools: has("tools"), pictures: has("vision") })
}

async fn lmstudio(runner: &HttpRunner, model: &str) -> Option<Caps> {
    let mut request = client()?.get(format!("{}/api/v1/models", root(&runner.base_url)));
    if let Some(key) = runner.api_key.as_deref().filter(|k| !k.is_empty()) {
        request = request.bearer_auth(key);
    }
    let answer = fetch(request).await?;
    let models = answer.get("models")?.as_array()?;
    let entry = models.iter().find(|m| m.get("key").and_then(Value::as_str) == Some(model))?;
    let has = |name: &str| entry.get("capabilities").and_then(|c| c.get(name)).and_then(Value::as_bool) == Some(true);
    Some(Caps { tools: has("trained_for_tool_use"), pictures: has("vision") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::providers::fake_server::{FakeModelServer, Reply};

    fn runner(kind: &str, server: &FakeModelServer) -> HttpRunner {
        HttpRunner {
            id: format!("rnr_{kind}"),
            r#type: kind.into(),
            name: kind.into(),
            base_url: format!("{}/v1", server.base_url()),
            api_key: None,
            models: vec![],
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        }
    }

    #[tokio::test]
    async fn ollama_says_per_model_and_the_answer_is_remembered() {
        let server = FakeModelServer::start().await;
        server.route("/api/show", Reply::status(200, r#"{"capabilities":["completion","tools"]}"#));
        let ollama = runner("ollama", &server);
        assert!(model_takes_tools(&ollama, "qwen3:8b").await);
        assert!(model_takes_tools(&ollama, "qwen3:8b").await);
        assert_eq!(server.seen_at("/api/show").len(), 1, "asked once per model");
        assert_eq!(server.seen_at("/api/show")[0].body, serde_json::json!({ "model": "qwen3:8b" }));

        server.route("/api/show", Reply::status(200, r#"{"capabilities":["completion","vision"]}"#));
        assert!(!model_takes_tools(&ollama, "gemma3").await);
    }

    #[tokio::test]
    async fn lmstudio_reads_trained_for_tool_use() {
        let server = FakeModelServer::start().await;
        server.route(
            "/api/v1/models",
            Reply::status(
                200,
                r#"{"models":[{"type":"llm","key":"qwen/qwen3-8b","capabilities":{"vision":false,"trained_for_tool_use":true}},
                              {"type":"llm","key":"google/gemma-3","capabilities":{"vision":true,"trained_for_tool_use":false}}]}"#,
            ),
        );
        let lms = runner("lmstudio", &server);
        assert!(model_takes_tools(&lms, "qwen/qwen3-8b").await);
        assert!(!model_takes_tools(&lms, "google/gemma-3").await);
        assert!(!model_takes_tools(&lms, "not/listed").await);
    }

    /// Pictures: every Anthropic runner; an Ollama or LM Studio model its server says has vision;
    /// no other type, and nothing for a model the server does not list.
    #[tokio::test]
    async fn pictures_go_to_a_model_that_sees_them() {
        let server = FakeModelServer::start().await;
        server.route("/api/show", Reply::status(200, r#"{"capabilities":["completion","vision"]}"#));
        let ollama = runner("ollama", &server);
        assert!(model_takes_pictures(&ollama, "gemma3:4b").await);
        server.route("/api/show", Reply::status(200, r#"{"capabilities":["completion","tools"]}"#));
        assert!(!model_takes_pictures(&ollama, "qwen3:4b").await);

        let other = FakeModelServer::start().await;
        other.route(
            "/api/v1/models",
            Reply::status(200, r#"{"models":[{"key":"google/gemma-3","capabilities":{"vision":true,"trained_for_tool_use":false}}]}"#),
        );
        let lms = runner("lmstudio", &other);
        assert!(model_takes_pictures(&lms, "google/gemma-3").await);
        assert!(!model_takes_tools(&lms, "google/gemma-3").await, "one probe answers both");
        assert!(!model_takes_pictures(&lms, "not/listed").await);

        assert!(model_takes_pictures(&runner("anthropic", &other), "").await, "no probe for Claude");
        assert!(!model_takes_pictures(&runner("llamacpp", &other), "m").await);
        assert!(!model_takes_pictures(&runner("openai-compat", &other), "m").await);
        assert_eq!(other.seen_at("/api/v1/models").len(), 2, "the listed model once, the unlisted one");
    }

    /// A failed probe is "no tools" now and is asked again next time; another runner type is never
    /// probed.
    #[tokio::test]
    async fn a_failed_probe_is_no_tools_and_not_remembered() {
        let server = FakeModelServer::start().await;
        server.route("/api/show", Reply::status(500, "{}"));
        let ollama = runner("ollama", &server);
        assert!(!model_takes_tools(&ollama, "m").await);
        server.route("/api/show", Reply::status(200, r#"{"capabilities":["tools"]}"#));
        assert!(model_takes_tools(&ollama, "m").await);
        let other = runner("vllm", &server);
        assert!(!model_takes_tools(&other, "m").await);
        assert_eq!(server.seen().len(), 2);
    }
}
