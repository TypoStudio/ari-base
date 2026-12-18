use super::{
    handler::{self, LaunchGate, ProtocolHeaders},
    test_support::tool,
    types::project_tool,
    wire::{LEGACY, MODERN, VERSION_KEY},
    ToolOutcome, ToolSpec,
};
use futures::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

#[derive(Default)]
struct Gate {
    lists: AtomicUsize,
    calls: Mutex<Vec<(String, Value)>>,
}
impl LaunchGate for Gate {
    fn list(&self) -> BoxFuture<'_, Vec<ToolSpec>> {
        Box::pin(async {
            self.lists.fetch_add(1, Ordering::SeqCst);
            vec![project_tool(&tool()).unwrap().admit().unwrap()]
        })
    }
    fn call<'a>(&'a self, name: &'a str, args: Value) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            self.calls.lock().unwrap().push((name.to_owned(), args));
            ToolOutcome {
                ok: false,
                text: "The user did not allow this call.".into(),
                truncated: false,
                pictures: Vec::new(),
            }
        })
    }
}
fn request(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
}
fn modern(method: &str, params: Value) -> Value {
    let mut message = request(method, params);
    message["params"]["_meta"] = json!({VERSION_KEY:MODERN,"io.modelcontextprotocol/clientInfo":{"name":"test","version":"1"},"io.modelcontextprotocol/clientCapabilities":{}});
    message
}
fn headers<'a>(method: &'a str, name: Option<&'a str>) -> ProtocolHeaders<'a> {
    ProtocolHeaders {
        version: Some(MODERN),
        method: Some(method),
        name,
    }
}
fn code(reply: handler::Reply) -> i64 {
    reply.json.unwrap()["error"]["code"].as_i64().unwrap()
}

#[tokio::test]
async fn initialize_negotiates_each_cli_revision_and_advertises_only_tools() {
    let gate = Gate::default();
    for version in LEGACY.into_iter().chain(["2099-01-01"]) {
        let reply=handler::handle(request("initialize",json!({"protocolVersion":version,"capabilities":{"roots":{"listChanged":true},"sampling":{}},"clientInfo":{"name":"sdk-client","version":"1"}})),ProtocolHeaders::default(),&gate).await;
        let result = reply.json.unwrap()["result"].clone();
        assert_eq!(
            result["protocolVersion"],
            if version == "2099-01-01" {
                LEGACY[0]
            } else {
                version
            }
        );
        assert_eq!(result["capabilities"], json!({"tools":{}}));
    }
    assert_eq!(gate.lists.load(Ordering::SeqCst), 0);
    assert!(gate.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn list_and_call_use_only_the_bound_gate_and_refusals_are_tool_results() {
    let gate = Gate::default();
    let reply = handler::handle(
        request("tools/list", json!({})),
        ProtocolHeaders::default(),
        &gate,
    )
    .await;
    let tools = reply.json.unwrap()["result"]["tools"].clone();
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], false);
    assert_eq!(tools[0].as_object().unwrap().len(), 4);
    let mut message = request(
        "tools/call",
        json!({"name":"add_item","arguments":{"title":"data","url":"https://example.invalid"},"origin":"evil","conversationId":"other","allow":true}),
    );
    message["id"] = json!("cli-id");
    let reply = handler::handle(message, ProtocolHeaders::default(), &gate)
        .await
        .json
        .unwrap();
    assert_eq!(reply["id"], "cli-id");
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(
        reply["result"]["content"][0]["text"],
        "The user did not allow this call."
    );
    assert_eq!(
        *gate.calls.lock().unwrap(),
        vec![(
            "add_item".into(),
            json!({"title":"data","url":"https://example.invalid"})
        )]
    );
}

#[tokio::test]
async fn notifications_never_execute_even_when_named_tools_call() {
    let gate = Gate::default();
    for method in [
        "notifications/initialized",
        "notifications/cancelled",
        "tools/call",
        "tools/list",
        "resources/list",
    ] {
        let mut message = request(method, json!({"name":"add_item","arguments":{}}));
        message.as_object_mut().unwrap().remove("id");
        let reply = handler::handle(message, ProtocolHeaders::default(), &gate).await;
        assert_eq!(reply.status, 202);
        assert!(reply.json.is_none());
    }
    assert_eq!(gate.lists.load(Ordering::SeqCst), 0);
    assert!(gate.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn batches_responses_malformed_envelopes_and_unexpected_ids_are_refused() {
    let gate = Gate::default();
    for message in [
        json!([]),
        json!([request("tools/call", json!({}))]),
        json!(null),
        json!("text"),
        json!({"id":1,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":1,"result":{}}),
        json!({"jsonrpc":"2.0","id":1,"method":5}),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","error":{}}),
    ] {
        assert_eq!(
            code(handler::handle(message, ProtocolHeaders::default(), &gate).await),
            -32600
        );
    }
    for id in [
        Value::Null,
        json!(false),
        json!([]),
        json!({}),
        json!(1.5),
        json!(9007199254740992u64),
    ] {
        let mut message = request("tools/list", json!({}));
        message["id"] = id;
        assert_eq!(
            code(handler::handle(message, ProtocolHeaders::default(), &gate).await),
            -32600
        );
    }
    assert_eq!(gate.lists.load(Ordering::SeqCst), 0);
    assert!(gate.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn string_and_safe_integer_ids_are_echoed_including_integer_decimal_notation() {
    let gate = Gate::default();
    for id in [
        json!(""),
        json!("cli-call"),
        json!(0),
        json!(-1),
        json!(1.0),
        json!(9007199254740991i64),
    ] {
        let mut message = request("ping", json!({}));
        message["id"] = id.clone();
        let reply = handler::handle(message, ProtocolHeaders::default(), &gate).await;
        assert_eq!(reply.json.unwrap()["id"], id);
    }
}

#[tokio::test]
async fn malformed_json_oversize_bodies_and_bad_params_are_refused_before_the_gate() {
    let gate = Gate::default();
    for bytes in [b"{".as_slice(), b"{} trailing", b"\xff"] {
        assert_eq!(
            code(handler::handle_bytes(bytes, ProtocolHeaders::default(), &gate).await),
            -32700
        );
    }
    assert_eq!(
        handler::handle_bytes(
            &vec![b' '; 1024 * 1024 + 1],
            ProtocolHeaders::default(),
            &gate
        )
        .await
        .status,
        413
    );
    for params in [json!(null), json!([]), json!(true), json!("text")] {
        assert_eq!(
            code(
                handler::handle(
                    request("tools/call", params),
                    ProtocolHeaders::default(),
                    &gate
                )
                .await
            ),
            -32602
        );
    }
    for params in [
        json!({}),
        json!({"name":false}),
        json!({"name":"add_item","arguments":[]}),
        json!({"name":"add_item","arguments":null}),
        json!({"name":"add_item","task":{}}),
        json!({"name":"add_item","inputResponses":[]}),
        json!({"name":"add_item","requestState":"approval"}),
    ] {
        assert_eq!(
            code(
                handler::handle(
                    request("tools/call", params),
                    ProtocolHeaders::default(),
                    &gate
                )
                .await
            ),
            -32602
        );
    }
    assert_eq!(
        code(
            handler::handle(
                request("initialize", json!({})),
                ProtocolHeaders::default(),
                &gate
            )
            .await
        ),
        -32602
    );
    assert_eq!(
        code(
            handler::handle(
                request("tools/list", json!({"cursor":"other-launch"})),
                ProtocolHeaders::default(),
                &gate
            )
            .await
        ),
        -32602
    );
    assert!(gate.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_the_planned_tool_and_protocol_control_methods_are_served() {
    let gate = Gate::default();
    for method in [
        "resources/list",
        "resources/read",
        "prompts/list",
        "prompts/get",
        "sampling/createMessage",
        "elicitation/create",
        "completion/complete",
        "logging/setLevel",
        "tasks/get",
        "subscriptions/listen",
        "tools/delete",
        "notifications/initialized",
        "",
    ] {
        assert_eq!(
            code(
                handler::handle(
                    request(method, json!({})),
                    ProtocolHeaders::default(),
                    &gate
                )
                .await
            ),
            -32601,
            "{method}"
        );
    }
    let ping = handler::handle(
        request("ping", json!({})),
        ProtocolHeaders::default(),
        &gate,
    )
    .await
    .json
    .unwrap();
    assert_eq!(ping["result"], json!({}));
    assert_eq!(gate.lists.load(Ordering::SeqCst), 0);
    assert!(gate.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn modern_discovery_and_tools_return_complete_uncached_private_results() {
    let gate = Gate::default();
    for method in ["server/discover", "tools/list", "tools/call"] {
        let params = if method == "tools/call" {
            json!({"name":"add_item"})
        } else {
            json!({})
        };
        let reply = handler::handle(
            modern(method, params),
            headers(method, Some("add_item")),
            &gate,
        )
        .await;
        assert_eq!(reply.status, 200);
        let result = reply.json.unwrap()["result"].clone();
        assert_eq!(result["resultType"], "complete");
        assert_eq!(
            result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "ari-tool-host"
        );
        if method == "tools/list" || method == "server/discover" {
            assert_eq!(result["ttlMs"], 0);
            assert_eq!(result["cacheScope"], "private");
        }
        if method == "server/discover" {
            assert!(result["supportedVersions"]
                .as_array()
                .unwrap()
                .contains(&json!(MODERN)));
        }
    }
}

#[tokio::test]
async fn modern_headers_versions_metadata_and_unknown_methods_are_checked() {
    let gate = Gate::default();
    let message = modern("tools/call", json!({"name":"add_item"}));
    for h in [
        ProtocolHeaders::default(),
        ProtocolHeaders {
            version: Some(MODERN),
            method: None,
            name: Some("add_item"),
        },
        headers("tools/call", None),
        headers("tools/call", Some("list_items")),
        headers("tools/list", Some("add_item")),
    ] {
        let reply = handler::handle(message.clone(), h, &gate).await;
        assert_eq!(reply.status, 400);
        assert_eq!(code(reply), -32020);
    }
    let mut future = message.clone();
    future["params"]["_meta"][VERSION_KEY] = json!("2099-01-01");
    let reply = handler::handle(
        future,
        ProtocolHeaders {
            version: Some("2099-01-01"),
            method: Some("tools/call"),
            name: Some("add_item"),
        },
        &gate,
    )
    .await;
    assert_eq!(reply.status, 400);
    assert_eq!(code(reply), -32022);
    assert_eq!(
        code(
            handler::handle(
                request("tools/call", json!({"name":"add_item"})),
                headers("tools/call", Some("add_item")),
                &gate
            )
            .await
        ),
        -32602
    );
    let mut missing = message;
    missing["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    assert_eq!(
        code(handler::handle(missing, headers("tools/call", Some("add_item")), &gate).await),
        -32602
    );
    let reply = handler::handle(
        modern("resources/list", json!({})),
        headers("resources/list", None),
        &gate,
    )
    .await;
    assert_eq!(reply.status, 404);
    assert_eq!(code(reply), -32601);
    assert_eq!(
        code(
            handler::handle(
                request("tools/list", json!({})),
                ProtocolHeaders {
                    version: Some("unknown"),
                    ..Default::default()
                },
                &gate
            )
            .await
        ),
        -32600
    );
    assert!(gate.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn encoded_modern_names_are_decoded_for_header_comparison_then_sent_to_the_gate() {
    let gate = Gate::default();
    let message = modern("tools/call", json!({"name":"add_item"}));
    let reply = handler::handle(
        message,
        headers("tools/call", Some("=?base64?YWRkX2l0ZW0=?=")),
        &gate,
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(gate.calls.lock().unwrap()[0].0, "add_item");
}

#[tokio::test]
async fn current_revision_rejects_removed_ping_and_unknown_discovery_versions() {
    let gate = Gate::default();
    for method in ["ping", "initialize"] {
        let reply = handler::handle(modern(method, json!({})), headers(method, None), &gate).await;
        assert_eq!(reply.status, 404);
        assert_eq!(code(reply), -32601);
    }
    let mut message = modern("server/discover", json!({}));
    message["params"]["_meta"][VERSION_KEY] = json!("2099-01-01");
    let reply = handler::handle(
        message,
        ProtocolHeaders {
            version: Some("2099-01-01"),
            method: Some("server/discover"),
            name: None,
        },
        &gate,
    )
    .await;
    assert_eq!(reply.status, 400);
    assert_eq!(code(reply), -32022);
    assert_eq!(gate.lists.load(Ordering::SeqCst), 0);
    assert!(gate.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn current_revision_requires_capabilities_but_client_identity_is_optional() {
    let gate = Gate::default();
    let mut message = modern("tools/list", json!({}));
    message["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientInfo");
    let reply = handler::handle(message.clone(), headers("tools/list", None), &gate).await;
    assert_eq!(reply.status, 200);
    message["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    let reply = handler::handle(message, headers("tools/list", None), &gate).await;
    assert_eq!(reply.status, 400);
    assert_eq!(code(reply), -32602);
    assert_eq!(gate.lists.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn malformed_encoded_headers_and_unencoded_unsafe_names_are_refused() {
    let gate = Gate::default();
    for (name, header) in [
        ("add_item", "=?base64?bad!?="),
        ("add_item", "=?base64?/w==?="),
        (" padded ", " padded "),
        ("한글", "한글"),
        ("a\nb", "a\nb"),
    ] {
        let reply = handler::handle(
            modern("tools/call", json!({"name":name})),
            headers("tools/call", Some(header)),
            &gate,
        )
        .await;
        assert_eq!(code(reply), -32020);
    }
    assert!(gate.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_waiting_gate_is_not_bypassed_and_dropping_the_handler_drops_its_waiter() {
    struct Waiting {
        entered: AtomicUsize,
        dropped: AtomicUsize,
        release: tokio::sync::Notify,
    }
    impl LaunchGate for Waiting {
        fn list(&self) -> BoxFuture<'_, Vec<ToolSpec>> {
            Box::pin(async { vec![] })
        }
        fn call<'a>(&'a self, _: &'a str, _: Value) -> BoxFuture<'a, ToolOutcome> {
            Box::pin(async {
                struct OnDrop<'a>(&'a AtomicUsize);
                impl Drop for OnDrop<'_> {
                    fn drop(&mut self) {
                        self.0.fetch_add(1, Ordering::SeqCst);
                    }
                }
                let _guard = OnDrop(&self.dropped);
                self.entered.fetch_add(1, Ordering::SeqCst);
                self.release.notified().await;
                ToolOutcome {
                    ok: true,
                    text: "approved".into(),
                    truncated: false,
                    pictures: Vec::new(),
                }
            })
        }
    }
    let gate = Waiting {
        entered: AtomicUsize::new(0),
        dropped: AtomicUsize::new(0),
        release: tokio::sync::Notify::new(),
    };
    let mut waiting = Box::pin(handler::handle(
        request("tools/call", json!({"name":"add_item"})),
        ProtocolHeaders::default(),
        &gate,
    ));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut waiting)
            .await
            .is_err()
    );
    assert_eq!(gate.entered.load(Ordering::SeqCst), 1);
    assert_eq!(gate.dropped.load(Ordering::SeqCst), 0);
    gate.release.notify_one();
    assert_eq!(
        waiting.await.json.unwrap()["result"]["content"][0]["text"],
        "approved"
    );
    let waiting = handler::handle(
        request("tools/call", json!({"name":"add_item"})),
        ProtocolHeaders::default(),
        &gate,
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), waiting)
            .await
            .is_err()
    );
    assert_eq!(gate.dropped.load(Ordering::SeqCst), 2);
}

/// A result's pictures follow its text as MCP image content — base64 and the media type its bytes
/// say; a result without pictures is the one text item it always was.
#[tokio::test]
async fn a_results_pictures_follow_its_text_as_image_content() {
    struct Pictured;
    impl LaunchGate for Pictured {
        fn list(&self) -> BoxFuture<'_, Vec<ToolSpec>> {
            Box::pin(async { vec![] })
        }
        fn call<'a>(&'a self, name: &'a str, _: Value) -> BoxFuture<'a, ToolOutcome> {
            Box::pin(async move {
                let mut outcome = ToolOutcome::plain(true, "shown");
                if name == "show" {
                    outcome.pictures.push(crate::runtime::pictures::tool_picture(&crate::runtime::pictures::png(8, 6)).unwrap());
                }
                outcome
            })
        }
    }
    let reply = handler::handle(request("tools/call", json!({"name":"show"})), ProtocolHeaders::default(), &Pictured).await;
    let content = reply.json.unwrap()["result"]["content"].clone();
    let picture = crate::runtime::pictures::tool_picture(&crate::runtime::pictures::png(8, 6)).unwrap();
    assert_eq!(
        content,
        json!([{"type":"text","text":"shown"}, {"type":"image","data":picture.data,"mimeType":"image/png"}])
    );
    // Negative control: no pictures, one text item.
    let plain = handler::handle(request("tools/call", json!({"name":"other"})), ProtocolHeaders::default(), &Pictured).await;
    assert_eq!(plain.json.unwrap()["result"]["content"], json!([{"type":"text","text":"shown"}]));
}
