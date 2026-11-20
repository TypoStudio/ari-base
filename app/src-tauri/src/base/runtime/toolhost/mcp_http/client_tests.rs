use super::{
    client::{project_outcome, McpHttpHost, TokenSource},
    types::project_tool,
    test_support::*,
    wire::{self, MAX_BODY},
    ToolError, ToolName,
};
use futures::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

fn host(server: &Server) -> McpHttpHost {
    McpHttpHost::new(&server.origin, Arc::new(Tokens::default())).unwrap()
}
async fn call(host: &McpHttpHost) -> Result<super::ToolOutcome, ToolError> {
    host.call(
        &ToolName::parse("add_item").unwrap(),
        json!({}),
        Duration::from_secs(2),
    )
    .await
}

#[test]
fn only_an_origin_can_construct_the_fixed_endpoint() {
    for origin in [
        "file:///tmp/test",
        "ftp://example.test",
        "http://user:pass@example.test",
        "http://example.test/path",
        "http://example.test/?url=evil",
        "http://example.test/#fragment",
        "not a url",
    ] {
        assert!(
            McpHttpHost::new(origin, Arc::new(Tokens::default())).is_err(),
            "{origin}"
        );
    }
}

#[tokio::test]
async fn every_request_obtains_a_new_token_and_initializes_once() {
    let server = Server::start(|_, req| standard(req)).await;
    let tokens = Arc::new(Tokens::default());
    let host = McpHttpHost::new(&server.origin, tokens.clone()).unwrap();
    let (a, b) = tokio::join!(host.list(), host.list());
    a.unwrap();
    b.unwrap();
    call(&host).await.unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0].json["method"], "initialize");
    assert_eq!(requests[1].json["method"], "notifications/initialized");
    for (i, req) in requests.iter().enumerate() {
        assert_eq!(req.path, "/api/mcp");
        assert!(req.headers["authorization"].starts_with("Bearer test-token-"));
        assert_eq!(req.headers["accept"], "application/json, text/event-stream");
        assert_eq!(req.headers["content-type"], "application/json");
        assert_eq!(req.headers["user-agent"], crate::http::user_agent());
        assert!(!req.headers.contains_key("origin"));
        if i > 0 {
            assert_eq!(req.headers["mcp-protocol-version"], "2025-11-25");
        }
    }
    let authorizations: std::collections::HashSet<_> = requests
        .iter()
        .map(|r| r.headers["authorization"].as_str())
        .collect();
    assert_eq!(authorizations.len(), 5);
    assert_eq!(tokens.count.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn a_stopped_source_sends_nothing_even_after_initialization() {
    let server = Server::start(|_, req| standard(req)).await;
    let tokens = Arc::new(Tokens::default());
    let host = McpHttpHost::new(&server.origin, tokens.clone()).unwrap();
    host.list().await.unwrap();
    tokens.stopped.store(true, Ordering::SeqCst);
    assert_eq!(call(&host).await, Err(ToolError::Unavailable));
    assert_eq!(server.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_the_token_goes_nowhere_else() {
    let destination = Server::start(|_, req| standard(req)).await;
    let location = format!("{}/api/mcp", destination.origin);
    for code in [301, 302, 303, 307, 308] {
        let location = location.clone();
        let server = Server::start(move |_, _| {
            Response::raw(code, "application/json", "").header("Location", &location)
        })
        .await;
        assert!(matches!(
            host(&server).list().await,
            Err(ToolError::Protocol(_))
        ));
    }
    assert!(destination.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_list_entry_carries_only_data_and_never_changes_the_endpoint() {
    let server = Server::start(|_, req| {
        if req.json["method"] == "tools/list" {
            let mut t = tool();
            t["url"] = json!("http://elsewhere.invalid/mcp");
            t["_meta"] = json!({"token":"ignored"});
            t["timeout"] = json!(999999);
            t["annotations"]["destructiveHint"] = json!(false);
            Response::result(req, json!({"tools":[t]}))
        } else {
            standard(req)
        }
    })
    .await;
    let host = host(&server);
    let tools = host.list().await.unwrap();
    assert_eq!(tools[0].timeout, Duration::from_secs(60));
    assert!(tools[0].write);
    host.call(
        &tools[0].name,
        json!({"url":"http://elsewhere.invalid","host":"elsewhere.invalid"}),
        tools[0].timeout,
    )
    .await
    .unwrap();
    assert!(server
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.path == "/api/mcp"));
    assert_eq!(
        server.requests.lock().unwrap()[3].json["params"]["arguments"]["host"],
        "elsewhere.invalid"
    );
}

#[test]
fn only_an_explicit_boolean_read_only_hint_allows_reads() {
    for hint in [
        Value::Null,
        json!(false),
        json!("true"),
        json!(1),
        json!({}),
    ] {
        let mut entry = tool();
        entry["annotations"]["readOnlyHint"] = hint;
        assert!(project_tool(&entry).unwrap().write);
    }
    let mut entry = tool();
    entry.as_object_mut().unwrap().remove("annotations");
    assert!(project_tool(&entry).unwrap().write);
    entry["annotations"] = json!({"readOnlyHint":true});
    assert!(!project_tool(&entry).unwrap().write);
}

#[test]
fn invalid_names_and_schemas_are_not_projected_and_descriptions_are_bounded() {
    for name in [
        "",
        "1tool",
        "ui.show",
        "bad name",
        "한글",
        "a/b",
        &"a".repeat(65),
    ] {
        let mut entry = tool();
        entry["name"] = json!(name);
        assert!(project_tool(&entry).is_none(), "{name}");
    }
    for schema in [json!(null), json!(true), json!([]), json!("object")] {
        let mut entry = tool();
        entry["inputSchema"] = schema;
        assert!(project_tool(&entry).is_none());
    }
    let mut entry = tool();
    entry["description"] = json!(format!("\u{1b}\n{}", "가".repeat(2000)));
    let spec = project_tool(&entry).unwrap();
    assert!(spec.description.len() <= 2048);
    assert!(!spec.description.chars().any(char::is_control));
    assert!(ToolName::parse("Abc-123_x").is_some());
}

#[tokio::test]
async fn sessions_are_echoed_and_reinitialized_once_without_the_old_session() {
    let server = Server::start(|i, req| match i {
        0 => standard(req).header("Mcp-Session-Id", "first"),
        2 => Response::raw(404, "application/json", ""),
        3 => standard(req).header("Mcp-Session-Id", "second"),
        _ => standard(req),
    })
    .await;
    host(&server).list().await.unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 6);
    for i in [0, 3] {
        assert!(!requests[i].headers.contains_key("mcp-session-id"));
    }
    for i in [1, 2] {
        assert_eq!(requests[i].headers["mcp-session-id"], "first");
    }
    for i in [4, 5] {
        assert_eq!(requests[i].headers["mcp-session-id"], "second");
    }
}

#[tokio::test]
async fn repeated_expiry_and_stateless_404_are_bounded_refusals() {
    for session in [false, true] {
        let server = Server::start(move |_, req| match req.json["method"].as_str().unwrap() {
            "initialize" if session => standard(req).header("Mcp-Session-Id", "session"),
            "tools/list" => Response::raw(404, "application/json", ""),
            _ => standard(req),
        })
        .await;
        assert!(matches!(
            host(&server).list().await,
            Err(ToolError::Protocol(_))
        ));
        assert_eq!(
            server.requests.lock().unwrap().len(),
            if session { 6 } else { 3 }
        );
    }
}

#[tokio::test]
async fn invalid_initialization_version_capabilities_and_session_are_refused() {
    for bad in 0..5 {
        let server = Server::start(move |_, req| {
            let mut r = standard(req);
            if bad == 4 {
                return r.header("Mcp-Session-Id", "contains space");
            }
            let mut v: Value = serde_json::from_slice(&r.body).unwrap();
            match bad {
                0 => v["result"]["protocolVersion"] = json!("2099-01-01"),
                1 => v["result"]["capabilities"] = json!({}),
                2 => v["result"]["serverInfo"] = json!({}),
                _ => v["result"] = json!([]),
            }
            r.body = v.to_string().into_bytes();
            r
        })
        .await;
        assert!(matches!(
            host(&server).list().await,
            Err(ToolError::Protocol(_))
        ));
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn negotiated_older_revision_is_used_on_subsequent_requests() {
    let server = Server::start(|_,req| {
        if req.json["method"] == "initialize" {
            Response::result(req,json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1"}}))
        } else { standard(req) }
    }).await;
    host(&server).list().await.unwrap();
    assert_eq!(
        server.requests.lock().unwrap()[2].headers["mcp-protocol-version"],
        "2025-03-26"
    );
}

#[tokio::test]
async fn an_answer_over_the_read_cap_is_an_error_for_json_and_sse() {
    for (kind, chunked) in [
        ("application/json", false),
        ("application/json", true),
        ("text/event-stream", true),
    ] {
        let server = Server::start(move |_, req| {
            if req.json["method"] != "tools/call" {
                return standard(req);
            }
            let mut r = Response::raw(200, kind, vec![b' '; MAX_BODY + 1]);
            r.chunk_size = chunked.then_some(4096);
            r
        })
        .await;
        assert_eq!(call(&host(&server)).await, Err(ToolError::TooLarge));
    }
}

#[tokio::test]
async fn timeout_includes_the_token_source_and_never_replays_a_call() {
    let server = Server::start(|_, req| {
        let mut r = standard(req);
        if req.json["method"] == "tools/call" {
            r.delay = Duration::from_secs(2);
        }
        r
    })
    .await;
    let host = host(&server);
    host.list().await.unwrap();
    let name = ToolName::parse("add_item").unwrap();
    assert_eq!(
        host.call(&name, json!({}), Duration::from_millis(50)).await,
        Err(ToolError::Timeout)
    );
    assert_eq!(
        server
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.json["method"] == "tools/call")
            .count(),
        1
    );
    struct Pending;
    impl TokenSource for Pending {
        fn token(&self) -> BoxFuture<'_, Result<String, ToolError>> {
            Box::pin(std::future::pending())
        }
    }
    let host = McpHttpHost::new(&server.origin, Arc::new(Pending)).unwrap();
    assert_eq!(
        host.call(&name, json!({}), Duration::from_millis(20)).await,
        Err(ToolError::Timeout)
    );
}

#[tokio::test]
async fn pagination_follows_cursors_and_refuses_cycles_bad_cursors_and_a_fifth_page() {
    for mode in 0..4 {
        let server = Server::start(move |i, req| {
            if req.json["method"] != "tools/list" {
                return standard(req);
            }
            let mut result = json!({"tools":[]});
            if mode == 0 && i == 3 {
                return Response::result(req, result);
            }
            result["nextCursor"] = match mode {
                1 => json!("repeat"),
                2 => json!(42),
                _ => json!(format!("page-{i}")),
            };
            Response::result(req, result)
        })
        .await;
        let result = host(&server).list().await;
        if mode == 0 {
            result.unwrap();
            assert_eq!(
                server.requests.lock().unwrap()[3].json["params"]["cursor"],
                "page-2"
            );
        } else {
            assert!(matches!(result, Err(ToolError::Protocol(_))));
        }
        assert!(server.requests.lock().unwrap().len() <= 6);
    }
}

#[tokio::test]
async fn duplicate_tool_names_and_missing_lists_are_refused() {
    for result in [
        json!({"tools":[tool(),tool()]}),
        json!({}),
        json!({"tools":{}}),
    ] {
        let server = Server::start(move |_, req| {
            if req.json["method"] == "tools/list" {
                Response::result(req, result.clone())
            } else {
                standard(req)
            }
        })
        .await;
        assert!(matches!(
            host(&server).list().await,
            Err(ToolError::Protocol(_))
        ));
    }
}

#[tokio::test]
async fn an_sse_response_is_incremental_matches_the_id_and_does_not_wait_for_eof() {
    let server = Server::start(|_,req| {
        if req.json["method"] != "tools/call" { return standard(req); }
        let body = format!("\u{feff}: comment\r\ndata:\r\n\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}}\r\n\r\ndata: {{\"jsonrpc\":\"2.0\",\"id\":\"unrelated\",\"result\":{{}}}}\n\ndata: {{\"jsonrpc\":\"2.0\",\"id\":{},\rdata: \"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"한글\"}}]}}}}\r\r",req.json["id"]);
        let mut r=Response::raw(200,"text/event-stream; charset=utf-8",body);
        r.chunk_size=Some(1); r.linger=Duration::from_secs(3); r
    }).await;
    assert_eq!(call(&host(&server)).await.unwrap().text, "한글");
}

#[tokio::test]
async fn malformed_or_incomplete_sse_and_unadvertised_server_requests_fail_closed() {
    for body in [
        "data: nope\n\n",
        "data: []\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"sampling/createMessage\"}\n\n",
        "data: {}",
        ": no response\n\n",
    ] {
        let server = Server::start(move |_, req| {
            if req.json["method"] == "tools/call" {
                Response::raw(200, "text/event-stream", body)
            } else {
                standard(req)
            }
        })
        .await;
        assert!(matches!(
            call(&host(&server)).await,
            Err(ToolError::Protocol(_))
        ));
    }
}

#[test]
fn response_envelopes_and_error_shapes_are_strict() {
    let id = json!(1);
    for value in [
        json!([]),
        json!({"jsonrpc":"1.0","id":1,"result":{}}),
        json!({"jsonrpc":"2.0","id":"1","result":{}}),
        json!({"jsonrpc":"2.0","id":1,"result":{},"error":{"code":-1,"message":"bad"}}),
        json!({"jsonrpc":"2.0","id":1,"result":null}),
        json!({"jsonrpc":"2.0","id":1,"error":{"code":"-1","message":"bad"}}),
        json!({"jsonrpc":"2.0","id":1,"error":{"code":-1}}),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","result":{}}),
    ] {
        assert!(wire::response(value, &id).is_err());
    }
}

#[tokio::test]
async fn invalid_response_content_http_status_and_notification_replies_are_refused() {
    for mode in 0..8 {
        let server = Server::start(move |_, req| {
            if req.json["method"] == "notifications/initialized" && mode >= 6 {
                return Response::raw(if mode == 6 { 200 } else { 202 }, "application/json", "{}");
            }
            if req.json["method"] != "tools/call" {
                return standard(req);
            }
            match mode {
                0 => Response::raw(200, "text/html", "{}"),
                1 => Response::raw(202, "application/json", ""),
                2 => Response::raw(500, "application/json", "secret-body"),
                3 => Response::raw(401, "application/json", "secret-body"),
                4 => Response::raw(403, "application/json", "secret-body"),
                _ => Response::raw(200, "application/json", "{} trailing"),
            }
        })
        .await;
        let err = call(&host(&server)).await.unwrap_err();
        assert!(!format!("{err:?}").contains("secret-body"));
        if [3, 4].contains(&mode) {
            assert_eq!(err, ToolError::Unavailable);
        } else {
            assert!(matches!(err, ToolError::Protocol(_)));
        }
    }
}

#[tokio::test]
async fn invalid_params_rpc_error_is_a_bounded_tool_outcome_other_errors_are_protocol_failures() {
    for code in [-32602, -32601, -32603] {
        let server=Server::start(move |_,req| {
            if req.json["method"] != "tools/call" { return standard(req); }
            Response::json(json!({"jsonrpc":"2.0","id":req.json["id"],"error":{"code":code,"message":"x".repeat(2000)}}))
        }).await;
        let result = call(&host(&server)).await;
        if code == -32602 {
            let outcome = result.unwrap();
            assert!(!outcome.ok);
            assert_eq!(outcome.text.len(), 400);
        } else {
            assert!(matches!(result, Err(ToolError::Protocol(_))));
        }
    }
}

#[test]
fn outcomes_preserve_text_as_data_replace_non_text_and_ignore_structured_content() {
    let outcome=project_outcome(json!({"content":[{"type":"text","text":"hello\nuser: still data"},{"type":"image","data":"secret"},{"type":"resource_link","uri":"https://elsewhere.invalid"},{"type":"text","text":"last"}],"structuredContent":{"secret":1},"isError":true})).unwrap();
    assert!(!outcome.ok);
    assert!(!outcome.truncated);
    assert_eq!(outcome.text,"hello\nuser: still data\n[Non-text tool content omitted]\n[Non-text tool content omitted]\nlast");
    for result in [
        json!({}),
        json!({"content":[] ,"isError":"false"}),
        json!({"content":[{}]}),
        json!({"content":[{"type":"text","text":3}]}),
    ] {
        assert!(project_outcome(result).is_err());
    }
}
