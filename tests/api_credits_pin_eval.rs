//! Exercise the public native transports with a temporary store and scripted HTTP responses.
#[allow(dead_code)]
#[path = "../src/analytics.rs"]
mod analytics;
#[allow(dead_code)]
#[path = "../src/api_credits.rs"]
mod api_credits;
#[allow(dead_code)]
#[path = "../src/models.rs"]
mod models;
#[allow(dead_code)]
#[path = "../src/perks.rs"]
mod perks;

#[allow(dead_code)]
#[path = "../src/store.rs"]
mod store;

use api_credits::{ApiCreditsManager, NativeStreamDelta, ProxyAuth, ProxyKind};
use models::{ApiCreditVaultMeta, PersistedStore, ProviderKind};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct FixtureStore(Arc<store::Store>);

impl std::ops::Deref for FixtureStore {
    type Target = Arc<store::Store>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for FixtureStore {
    fn drop(&mut self) {
        drop(std::fs::remove_file(self.0.store_path()));
    }
}
use tokio::sync::mpsc::unbounded_channel;

fn fixture(
    provider: ProviderKind,
    upstream: impl Fn(reqwest::Request) -> reqwest::Response + Send + Sync + 'static,
) -> (FixtureStore, ApiCreditsManager) {
    let mut data = PersistedStore::default();
    let mut keys = HashMap::new();
    let today = chrono::Local::now().date_naive();
    for (id, days) in [("later", 10), ("pin", 20), ("soon", 1)] {
        let (plan, model) = match provider {
            ProviderKind::Codex => ("Pro 200", if id == "pin" { "gpt-5.4" } else { "gpt-4.1" }),
            ProviderKind::Antigravity => ("Ultra 20x", "gemini-2.5-flash"),
            ProviderKind::Claude => ("Max 5x", "claude-sonnet-4-6"),
        };
        data.accounts.push(serde_json::from_value(json!({
            "id":id, "label":id, "provider":provider, "source":"manual", "plan":plan,"enabled":true,
            "billing":{"next_renewal_date":(today + chrono::Duration::days(days)).to_string(), "auto_renew":true}
        })).unwrap());
        data.api_credit_vaults.insert(
            id.into(),
            ApiCreditVaultMeta {
                has_key: true,
                verified_models: vec![model.into()],
                ..Default::default()
            },
        );
        keys.insert(id.into(), format!("synthetic-{id}"));
    }
    data.active_api_accounts.insert(provider, "pin".into());
    (
        FixtureStore(Arc::new(store::Store::test_fixture(data))),
        ApiCreditsManager::native_test_fixture(keys, upstream),
    )
}

fn response(status: u16, body: String) -> reqwest::Response {
    axum::http::Response::builder()
        .status(status)
        .body(body)
        .unwrap()
        .into()
}

fn events(values: &[Value]) -> String {
    values
        .iter()
        .map(|v| format!("data: {v}\r\n\r\n"))
        .collect()
}

#[tokio::test]
async fn openai_http_exhaustion_fails_over_once_and_charges_only_the_accepted_key() {
    let output = json!([{"type":"function_call","call_id":"c","name":"clock","arguments":"{}"}]);
    let tools = json!([{"type":"function","name":"clock","parameters":{"type":"object"}}]);
    let payload =
        json!({"input":"hello","tools":tools,"instructions":"Use the clock","store":true});
    let expected_tools = tools.clone();
    let expected_output = output.clone();
    let (store, manager) = fixture(ProviderKind::Codex, move |request| {
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(
            request.url().as_str(),
            "https://api.openai.com/v1/responses"
        );
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["input"], "hello");
        assert_eq!(body["instructions"], "Use the clock");
        assert_eq!(body["tools"], expected_tools);
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        match request.headers()["authorization"].to_str().unwrap() {
            "Bearer synthetic-pin" => {
                assert_eq!(body["model"], "gpt-5.4");
                assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
                assert_eq!(body["reasoning"], json!({"effort":"high","summary":"auto"}));
                response(
                    429,
                    json!({"error":{"code":"insufficient_quota","message":"synthetic-pin"}})
                        .to_string(),
                )
            }
            "Bearer synthetic-soon" => {
                assert_eq!(body["model"], "gpt-4.1");
                assert!(body.get("include").is_none());
                assert!(body.get("reasoning").is_none());
                response(
                    200,
                    events(&[
                        json!({"type":"response.reasoning_summary_text.delta","delta":"thinking"}),
                        json!({"type":"response.completed","response":{"output":expected_output,"usage":{
                            "input_tokens":100,"output_tokens":20,"input_tokens_details":{"cached_tokens":30},
                            "output_tokens_details":{"reasoning_tokens":5}
                        }}}),
                    ]),
                )
            }
            _ => panic!("unexpected account"),
        }
    });
    let (tx, mut rx) = unbounded_channel();
    let reply = manager
        .execute_native_openai_responses_stream(
            &store,
            "auto",
            None,
            Some("high"),
            None,
            payload,
            tx,
        )
        .await
        .unwrap();
    assert!(matches!(rx.recv().await, Some(NativeStreamDelta::Reasoning(s)) if s == "thinking"));
    assert_eq!(reply.account_id, "soon");
    assert!(!reply.account_label.is_empty());
    assert_eq!(reply.model, "gpt-4.1");
    assert_eq!(reply.failovers, 1);
    assert_eq!(reply.raw_output, output);
    assert_eq!(reply.tool_calls[0].name, "clock");
    let snap = store.snapshot().await;
    let pin = &snap.api_credit_vaults["pin"];
    assert!(pin.exhausted_cycle_key.is_some());
    assert_eq!(pin.spent_usd, 0.0);
    assert!(!pin.last_error.as_ref().unwrap().contains("synthetic-pin"));
    assert_eq!(pin.request_count, 0);
    assert_eq!(snap.active_api_accounts[&ProviderKind::Codex], "pin");
    let used = &snap.api_credit_vaults["soon"];
    assert_eq!(
        (used.request_count, used.input_tokens, used.output_tokens),
        (1, 100, 20)
    );
    let calls = manager.recent_calls().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].source, "session_openai_api");
    assert_eq!(calls[0].failovers, 1);
    assert_eq!(used.spent_usd, calls[0].est_cost_usd);
}

#[tokio::test]
async fn gemini_initial_sse_429_cools_the_pin_and_preserves_signed_replay() {
    let parts = json!([{"thought":true,"text":"think"},{"functionCall":{"id":"t","name":"clock","args":{}},
        "thoughtSignature":"opaque+signature/="}]);
    let expected = parts.clone();
    let (store, manager) = fixture(ProviderKind::Antigravity, move |request| {
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(
            request.url().as_str(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        );
        assert!(request.headers().get("authorization").is_none());
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert!(body["contents"].is_array());
        match request.headers()["x-goog-api-key"].to_str().unwrap() {
            "synthetic-pin" => response(
                200,
                events(&[json!({"error":{"code":429,"status":"RESOURCE_EXHAUSTED"}})]),
            ),
            "synthetic-later" => response(
                200,
                events(&[
                    json!({"candidates":[{"content":{"parts":expected},"finishReason":"STOP"}]}),
                    json!({"usageMetadata":{"promptTokenCount":50,"candidatesTokenCount":8,"thoughtsTokenCount":3,"cachedContentTokenCount":7}}),
                ]),
            ),
            _ => panic!("unexpected Gemini key"),
        }
    });
    let (tx, _rx) = unbounded_channel();
    let r = manager
        .execute_native_gemini_stream(&store, "pin", None, None, json!({"contents":[]}), tx)
        .await
        .unwrap();
    assert_eq!(r.raw_output, json!({"role":"model","parts":parts}));
    assert_eq!(
        (
            r.input_tokens,
            r.output_tokens,
            r.cached_input_tokens,
            r.reasoning_tokens
        ),
        (50, 8, 7, 3)
    );
    assert_eq!(r.failovers, 1);
    assert!(manager.is_in_cooldown("pin").await);
    let snap = store.snapshot().await;
    assert!(snap.api_credit_vaults["pin"].exhausted_cycle_key.is_none());
    assert_eq!(snap.api_credit_vaults["pin"].request_count, 0);
    assert_eq!(snap.api_credit_vaults["later"].request_count, 1);
    assert_eq!(snap.api_credit_vaults["later"].output_tokens, 11);
    let calls = manager.recent_calls().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].source, "session_gemini_api");
}

#[tokio::test]
async fn native_rejection_preserves_status_and_scrubbed_reason_and_flags_only_invalid_requests() {
    for status in [400, 413, 422, 404, 401, 429, 503] {
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            let key = req.headers()["authorization"].to_str().unwrap();
            response(status, json!({"error":{"message":format!("provider reason for {key}")}}).to_string())
        });
        let (tx, _rx) = unbounded_channel();
        let err = manager.execute_native_openai_responses_stream(&store, "auto", None, None, None, json!({}), tx)
            .await.unwrap_err();
        assert_eq!(err.request_refused, matches!(status, 400 | 413 | 422));
        assert_eq!(err.message, format!("OpenAI Codex rejected the request (status {status}): provider reason for Bearer [REDACTED]"));
    }
}

#[tokio::test]
async fn gemini_only_refuses_the_input_for_a_prompt_block_or_fatal_validation() {
    for (status, body, refused) in [
        (200, events(&[json!({"promptFeedback":{"blockReason":"SAFETY"}})]), true),
        (200, events(&[json!({"candidates":[{"finishReason":"SAFETY"}]})]), false),
        (400, json!({"error":{"message":"invalid prompt"}}).to_string(), true),
        (400, json!({"error":{"message":"API key not valid"}}).to_string(), false),
    ] {
        let (store, manager) = fixture(ProviderKind::Antigravity, move |_| response(status, body.clone()));
        let (tx, _rx) = unbounded_channel();
        let err = manager.execute_native_gemini_stream(&store, "auto", None, None, json!({}), tx)
            .await.unwrap_err();
        assert_eq!(err.request_refused, refused, "{}", err.message);
    }
}

#[tokio::test]
async fn native_stream_failures_show_the_scrubbed_provider_reason_after_output() {
    for provider in [ProviderKind::Codex, ProviderKind::Antigravity] {
        let (store, manager) = fixture(provider, move |_| {
            let error = json!({"message":"provider reason for synthetic-pin"});
            let frames = if provider == ProviderKind::Codex {
                [json!({"type":"response.output_text.delta","delta":"visible"}),
                 json!({"type":"response.failed","response":{"error":error}})]
            } else {
                [json!({"candidates":[{"content":{"parts":[{"text":"visible"}]}}]}), json!({"error":error})]
            };
            response(200, events(&frames))
        });
        let (tx, _rx) = unbounded_channel();
        let (result, frame) = if provider == ProviderKind::Codex {
            (manager.execute_native_openai_responses_stream(&store, "auto", None, None, None, json!({}), tx).await, "OpenAI response failed")
        } else {
            (manager.execute_native_gemini_stream(&store, "auto", None, None, json!({}), tx).await, "Gemini stream failed")
        };
        let err = result.unwrap_err();
        assert_eq!(err.message, format!("{frame}: provider reason for [REDACTED]"));
        assert!(!err.request_refused);
    }
}

#[tokio::test]
async fn failures_after_a_delta_never_route_to_another_key() {
    for tail in [
        None,
        Some(
            json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}),
        ),
        Some(
            json!({"type":"response.failed","response":{"error":{"code":"server_error","message":"synthetic-pin"}}}),
        ),
        Some(
            json!({"type":"response.completed","response":{"output":[{"type":"function_call","name":"bad","call_id":"t","arguments":"not JSON"}]}}),
        ),
    ] {
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            assert_eq!(req.headers()["authorization"], "Bearer synthetic-pin");
            let mut frames = vec![json!({"type":"response.output_text.delta","delta":"visible"})];
            frames.extend(tail.clone());
            response(200, events(&frames))
        });
        let (tx, mut rx) = unbounded_channel();
        let err = manager
            .execute_native_openai_responses_stream(&store, "auto", None, None, None, json!({}), tx)
            .await
            .unwrap_err();
        assert!(!err.message.contains("synthetic-pin"));
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Text(s)) if s == "visible"));
        let snap = store.snapshot().await;
        assert_eq!(snap.api_credit_vaults["pin"].request_count, 1);
        assert_eq!(snap.api_credit_vaults["soon"].request_count, 0);
        assert_eq!(manager.recent_calls().await.len(), 1);
    }
}

#[tokio::test]
async fn gemini_invalid_model_blocked_finish_and_premature_eof() {
    for (event, expected) in [
        (
            json!({"promptFeedback":{"blockReason":"SAFETY"}}),
            "blocked",
        ),
        (
            json!({"candidates":[{"finishReason":"MAX_TOKENS"}]}),
            "MAX_TOKENS",
        ),
        (
            json!({"candidates":[{"content":{"parts":[{"text":"partial"}]}}]}),
            "before completion",
        ),
    ] {
        let (store, manager) = fixture(ProviderKind::Antigravity, move |req| {
            assert_eq!(req.headers()["x-goog-api-key"], "synthetic-pin");
            response(200, events(std::slice::from_ref(&event)))
        });
        let (tx, _rx) = unbounded_channel();
        assert!(
            manager
                .execute_native_gemini_stream(
                    &store,
                    "auto",
                    Some("../../bad?key=x"),
                    None,
                    json!({}),
                    tx.clone()
                )
                .await
                .is_err()
        );
        assert!(manager.recent_calls().await.is_empty());
        let err = manager
            .execute_native_gemini_stream(&store, "auto", None, None, json!({}), tx)
            .await
            .unwrap_err();
        assert!(err.message.contains(expected), "{err:?}");
        assert_eq!(manager.recent_calls().await.len(), 1);
    }
}

#[tokio::test]
async fn retryable_http_statuses_and_fatal_validation_use_distinct_policies() {
    for status in [400, 401, 402, 403, 429, 500, 504] {
        let (store, manager) = fixture(ProviderKind::Codex, move |request| {
            match request.headers()["authorization"].to_str().unwrap() {
                "Bearer synthetic-pin" => response(
                    status,
                    json!({"error":{"message":"synthetic-pin"}}).to_string(),
                ),
                "Bearer synthetic-soon" if status != 400 => response(
                    200,
                    events(&[json!({"type":"response.completed","response":{"output":[]}})]),
                ),
                _ => panic!("unexpected retry for {status}"),
            }
        });
        let (tx, _rx) = unbounded_channel();
        let result = manager
            .execute_native_openai_responses_stream(
                &store,
                "auto",
                Some("gpt-4.1"),
                None,
                None,
                json!({}),
                tx,
            )
            .await;
        if status == 400 {
            let error = result.unwrap_err();
            assert!(error.message.contains("400"));
            assert!(!error.message.contains("synthetic-pin"));
            assert!(manager.recent_calls().await.is_empty());
        } else {
            let reply = result.unwrap();
            assert_eq!(reply.account_id, "soon");
            assert_eq!(reply.failovers, 1);
        }
        assert_eq!(
            manager.is_in_cooldown("pin").await,
            !matches!(status, 400 | 402)
        );
        let snap = store.snapshot().await;
        assert_eq!(
            snap.api_credit_vaults["pin"].exhausted_cycle_key.is_some(),
            status == 402
        );
        assert_eq!(snap.api_credit_vaults["pin"].request_count, 0);
    }
}

#[tokio::test]
async fn cooling_singleton_returns_rate_limit_without_an_upstream_request() {
    let (store, manager) = fixture(ProviderKind::Codex, |_| {
        panic!("cooling key reached upstream")
    });
    for id in ["soon", "later"] {
        store.delete_account(id).await.unwrap();
    }
    manager
        .set_cooldown("pin", std::time::Duration::from_secs(60))
        .await;
    for selector in ["auto", "pin"] {
        let (tx, _rx) = unbounded_channel();
        let err = manager
            .execute_native_openai_responses_stream(
                &store,
                selector,
                None,
                None,
                None,
                json!({}),
                tx,
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("cooldown"));
    }
    assert!(manager.recent_calls().await.is_empty());
}

#[tokio::test]
async fn openai_history_is_sanitized_on_a_mismatch_or_a_retry() {
    let original = json!([
        {"type":"reasoning","id":"r1","encrypted_content":"opaque"},
        {"type":"message","id":"m1","content":"hello"},
        {"type":"function_call","id":"f1","call_id":"call1","name":"clock","arguments":"{}"},
        {"type":"function_call_output","id":"f2","call_id":"call1","output":"noon"}
    ]);
    let sanitized = json!([
        {"type":"message","content":"hello"},
        {"type":"function_call","call_id":"call1","name":"clock","arguments":"{}"},
        {"type":"function_call_output","call_id":"call1","output":"noon"}
    ]);
    for (owner, retry) in [(Some("later"), false), (Some("pin"), true), (None, true)] {
        let original_input = original.clone();
        let sanitized_input = sanitized.clone();
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            let input: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            let first = req.headers()["authorization"] == "Bearer synthetic-pin";
            if first && retry {
                assert_eq!(input["previous_response_id"], "prev");
                assert_eq!(input["input"], original_input);
                return response(
                    429,
                    json!({"error":{"code":"rate_limit_exceeded"}}).to_string(),
                );
            }
            assert_eq!(
                req.headers()["authorization"],
                if retry {
                    "Bearer synthetic-soon"
                } else {
                    "Bearer synthetic-pin"
                }
            );
            assert!(input.get("previous_response_id").is_none());
            assert_eq!(input["input"], sanitized_input);
            response(
                200,
                events(&[json!({"type":"response.completed","response":{"output":[]}})]),
            )
        });
        let (tx, _rx) = unbounded_channel();
        let reply = manager
            .execute_native_openai_responses_stream(
                &store,
                "auto",
                None,
                None,
                owner,
                json!({"input":original, "previous_response_id":"prev"}),
                tx,
            )
            .await
            .unwrap();
        assert_eq!(reply.failovers, usize::from(retry));
    }
}

#[tokio::test]
async fn openai_reasoning_fields_follow_the_selected_model() {
    for (model, effort, expected_effort) in [
        ("gpt-4.1", "high", None),
        ("gpt-4o", "low", None),
        ("gpt-4.1-mini", "medium", None),
        ("gpt-5.4", "xhigh", Some("xhigh")),
        ("o4-mini", "xhigh", Some("high")),
        ("codex-mini", "medium", Some("medium")),
        ("codex-mini-latest", "high", Some("high")),
        ("gpt-5.4", "medium", Some("medium")),
        ("gpt-5.4", "invalid", None),
    ] {
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            let body: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            if matches!(
                model,
                "gpt-5.4" | "o4-mini" | "codex-mini" | "codex-mini-latest"
            ) {
                assert_eq!(body["input"][2]["id"], "msg");
                assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
                assert!(
                    body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|item| item["type"] == "reasoning")
                );
            } else {
                assert!(body.get("include").is_none());
                assert!(
                    body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|i| i.get("id").is_none())
                );
                assert_eq!(body["input"][2]["call_id"], "c1");
                assert!(
                    body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|item| item["type"] != "reasoning"),
                    "non-reasoning models must not receive reasoning input items: {body}"
                );
            }
            assert_eq!(
                body.get("reasoning").cloned(),
                expected_effort.map(|e| json!({"effort":e,"summary":"auto"}))
            );
            response(
                200,
                events(&[json!({"type":"response.completed","response":{"output":[]}})]),
            )
        });
        let payload = json!({
            "input": [
                {"role": "user", "content": "hi"},
                {"type": "reasoning", "id": "rs_1", "encrypted_content": "enc"},
                {"type": "message", "id":"msg", "role": "assistant", "content": "hello"},
                {"type":"function_call", "id":"fc", "call_id":"c1", "name":"clock", "arguments":"{}"}
            ],
            "include": ["reasoning.encrypted_content"],
            "reasoning": {"effort": "stale"}
        });
        let (tx, _rx) = unbounded_channel();
        manager
            .execute_native_openai_responses_stream(
                &store,
                "auto",
                Some(model),
                Some(effort),
                None,
                payload,
                tx,
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn gemini_effort_preserves_existing_generation_options() {
    for (model, effort, budget) in [
        ("gemini-2.5-flash", Some("low"), Some(1024)),
        ("gemini-3-pro-preview", Some("medium"), Some(8192)),
        ("gemini-2.5-pro", Some("high"), Some(24576)),
        ("gemini-2.5-pro", Some("max"), Some(32768)),
        ("gemini-2.5-flash", Some("xhigh"), Some(24576)),
        ("gemini-3.1-pro-preview", Some("xhigh"), Some(32768)),
        ("gemini-4-pro", Some("max"), Some(32768)),
        ("gemini-2.0-flash", Some("high"), None),
        ("gemini-2.5-pro", None, None),
    ] {
        let (store, manager) = fixture(ProviderKind::Antigravity, move |req| {
            let body: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            let config = &body["generationConfig"];
            assert_eq!(config["maxOutputTokens"], 800);
            assert_eq!(config["thinkingConfig"]["includeThoughts"], true);
            assert_eq!(config["thinkingConfig"]["thinkingBudget"].as_u64(), budget);
            response(
                200,
                events(&[json!({"candidates":[{"finishReason":"STOP"}]})]),
            )
        });
        let payload = json!({"generationConfig":{"maxOutputTokens":800,"thinkingConfig":{"includeThoughts":true}}});
        let (tx, _rx) = unbounded_channel();
        manager
            .execute_native_gemini_stream(&store, "auto", Some(model), effort, payload, tx)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn openai_metadata_before_a_rejection_allows_failover_but_tool_output_commits() {
    for (error, tool_output) in [
        (
            json!({"type":"response.failed","response":{"error":{"code":"rate_limit_exceeded"}}}),
            false,
        ),
        (
            json!({"type":"response.failed","response":{"error":{"code":"insufficient_quota"}}}),
            false,
        ),
        (json!({"type":"error","code":"server_error"}), false),
        (json!({"type":"error","code":"server_error"}), true),
    ] {
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            if req.headers()["authorization"] == "Bearer synthetic-pin" {
                let mut prelude = vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({}),
                    json!({"type":"response.in_progress"}),
                    json!({"type":"response.output_item.added","item":{"type":"message","content":[]}}),
                    json!({"type":"response.output_text.delta","delta":""}),
                ];
                if tool_output {
                    prelude.push(json!({"type":"response.output_item.added","item":{"type":"function_call","call_id":"c"}}));
                }
                let mut data = error.clone();
                let name = data.as_object_mut().unwrap().remove("type").unwrap();
                let body = format!(
                    "{}event: {}\ndata: {data}\n\n",
                    events(&prelude),
                    name.as_str().unwrap()
                );
                return response(200, body);
            }
            assert!(!tool_output);
            assert_eq!(req.headers()["authorization"], "Bearer synthetic-soon");
            response(
                200,
                events(&[json!({"type":"response.completed","response":{"output":[]}})]),
            )
        });
        let (tx, mut rx) = unbounded_channel();
        let result = manager
            .execute_native_openai_responses_stream(&store, "auto", None, None, None, json!({}), tx)
            .await;
        if tool_output {
            assert!(result.is_err());
        } else {
            let reply = result.unwrap();
            assert_eq!((reply.account_id.as_str(), reply.failovers), ("soon", 1));
        }
        assert!(rx.try_recv().is_err());
        let data = store.snapshot().await;
        assert_eq!(
            data.api_credit_vaults["pin"].request_count,
            u64::from(tool_output)
        );
        assert_eq!(
            data.api_credit_vaults["soon"].request_count,
            u64::from(!tool_output)
        );
    }
}

#[tokio::test]
async fn invalid_gemini_key_400_fails_over_without_charging_the_key() {
    for err in [
        json!({"status":"INVALID_ARGUMENT","message":"API key not valid.","details":[{"reason":"API_KEY_INVALID"}]}),
        json!({"status":"INVALID_ARGUMENT","details":[{"reason":"API_KEY_EXPIRED"}]}),
        json!({"message":"API key expired. Please renew the API key."}),
        json!({"message":"API key not valid."}),
        json!({"details":[{"reason":"API_KEY_INVALID"}]}),
    ] {
        let (store, manager) = fixture(ProviderKind::Antigravity, move |req| {
            match req.headers()["x-goog-api-key"].to_str().unwrap() {
                "synthetic-pin" => response(400, json!({"error":err}).to_string()),
                "synthetic-later" => response(
                    200,
                    events(&[json!({"candidates":[{"finishReason":"STOP"}]})]),
                ),
                _ => panic!("unexpected account"),
            }
        });
        let (tx, _rx) = unbounded_channel();
        let reply = manager
            .execute_native_gemini_stream(&store, "auto", None, None, json!({"contents":[]}), tx)
            .await
            .unwrap();
        assert_eq!((reply.account_id.as_str(), reply.failovers), ("later", 1));
        let data = store.snapshot().await;
        let pin = &data.api_credit_vaults["pin"];
        assert_eq!((pin.request_count, pin.spent_usd), (0, 0.0));
        assert!(pin.last_error.is_some());
        assert!(manager.is_in_cooldown("pin").await);
    }
}

#[tokio::test]
async fn aborted_native_stream_estimates_a_10_mib_image_or_settles_observed_usage_once() {
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;
    use tower_http::services::fs::AsyncReadBody;

    for provider in [ProviderKind::Codex, ProviderKind::Antigravity] {
        let (mut writer, reader) = tokio::io::duplex(4096);
        let reader = std::sync::Mutex::new(Some(reader));
        let (store, manager) = fixture(provider, move |_| {
            let read = reader.lock().unwrap().take().expect("unexpected failover");
            axum::http::Response::new(reqwest::Body::wrap(AsyncReadBody::with_capacity(
                read, 4096,
            )))
            .into()
        });
        let (tx, mut rx) = unbounded_channel();
        let st = Arc::clone(&store);
        let mgr = manager.clone();
        let task = tokio::spawn(async move {
            match provider {
                ProviderKind::Codex => {
                    mgr.execute_native_openai_responses_stream(
                        &st,
                        "auto",
                        None,
                        None,
                        None,
                        json!({"input":[{"role":"user","content":[{"type":"input_image",
                            "image_url":format!("data:image/png;base64,{}", "A".repeat(10 * 1024 * 1024))
                        }]}]}),
                        tx,
                    )
                    .await
                }
                ProviderKind::Antigravity => {
                    mgr.execute_native_gemini_stream(
                        &st,
                        "auto",
                        None,
                        None,
                        json!({"contents":[]}),
                        tx,
                    )
                    .await
                }
                ProviderKind::Claude => unreachable!(),
            }
        });
        let chunk = "delta during streaming";
        let frames = if provider == ProviderKind::Codex {
            vec![json!({"type":"response.output_text.delta","delta":chunk})]
        } else {
            vec![
                json!({"usageMetadata":{"promptTokenCount":120,"candidatesTokenCount":7,"thoughtsTokenCount":3,"cachedContentTokenCount":40},
                "candidates":[{"content":{"parts":[{"text":chunk}]}}]}),
            ]
        };
        writer.write_all(events(&frames).as_bytes()).await.unwrap();
        assert!(matches!(rx.recv().await, Some(NativeStreamDelta::Text(s)) if s == chunk));
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(5), async {
            while manager.recent_calls().await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let snap = store.snapshot().await;
        let pin = &snap.api_credit_vaults["pin"];
        assert_eq!(pin.request_count, 1);
        assert!(pin.spent_usd > 0.0);
        if provider == ProviderKind::Codex {
            assert!(
                (1_600..=2_000).contains(&pin.input_tokens),
                "{}",
                pin.input_tokens
            );
            assert_eq!(pin.output_tokens, (chunk.len() / 4) as u64);
        } else {
            assert_eq!((pin.input_tokens, pin.output_tokens), (120, 10));
            let expected = api_credits::estimate_cost_usd_usage(
                provider,
                "gemini-2.5-flash",
                api_credits::ApiUsage {
                    input_tokens: 120,
                    output_tokens: 10,
                    cache_read_tokens: 40,
                    cache_write_tokens: 0,
                },
            );
            assert_eq!(pin.spent_usd, expected);
        }
        let calls = manager.recent_calls().await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].est_cost_usd, pin.spent_usd);
    }
}

#[tokio::test]
async fn zero_allowance_pin_is_ineligible_and_unpin_distinguishes_unknown_accounts() {
    use store::{ActivateApiCreditError, ApiCreditPinReason};

    let (store, _) = fixture(ProviderKind::Codex, |_| panic!("unexpected upstream call"));
    store
        .update_account("soon", |a| a.plan = Some("Free".into()))
        .await
        .unwrap();
    let err = store
        .activate_api_credit_account("soon", chrono::Utc::now())
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ActivateApiCreditError::Ineligible(ApiCreditPinReason::NoAllowance)
    ));
    assert!(err.message("en").contains("no monthly free API credits"));
    assert!(err.message("ko").contains("월간 무료"));
    assert!(matches!(
        store.clear_api_credit_pin("unknown").await,
        Err(ActivateApiCreditError::NotFound)
    ));
    assert!(!store.clear_api_credit_pin("soon").await.unwrap());
    assert_eq!(
        store.snapshot().await.active_api_accounts[&ProviderKind::Codex],
        "pin"
    );
    assert!(store.clear_api_credit_pin("pin").await.unwrap());
    assert!(!store.clear_api_credit_pin("pin").await.unwrap());
    assert!(store.snapshot().await.active_api_accounts.is_empty());
    assert_eq!(
        store
            .activate_api_credit_account("pin", chrono::Utc::now())
            .await
            .unwrap(),
        ProviderKind::Codex
    );
}

#[tokio::test]
async fn exhausted_paid_key_is_excluded_even_when_preferred() {
    let (store, _) = fixture(ProviderKind::Codex, |_| panic!("unexpected upstream call"));
    store
        .update_account("soon", |a| a.plan = Some("Free".into()))
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let cycle = {
        let snap = store.snapshot().await;
        let acc = snap.accounts.iter().find(|a| a.id == "soon").unwrap();
        api_credits::current_cycle_key(acc, &snap, now)
    };
    store
        .update_api_credit_vault("soon", |v| {
            v.get_or_insert_default().exhausted_cycle_key = Some(cycle);
        })
        .await
        .unwrap();
    let snap = store.snapshot().await;
    let chosen = api_credits::select_candidates_preferred_first(
        &snap,
        ProviderKind::Codex,
        Some("soon"),
        now,
    );
    assert!(
        chosen.iter().all(|c| c.account_id != "soon"),
        "hard-exhausted zero-allowance key must not be retried: {chosen:?}"
    );
}

async fn proxy(
    manager: &ApiCreditsManager,
    store: &Arc<store::Store>,
    kind: ProxyKind,
    auth: ProxyAuth,
    payload: Value,
) -> axum::response::Response {
    manager
        .proxy_request(
            store.clone(),
            kind,
            auth,
            axum::http::HeaderMap::new(),
            payload.to_string().into(),
        )
        .await
}

fn sse_response(body: String) -> reqwest::Response {
    axum::http::Response::builder()
        .header("content-type", "text/event-stream")
        .body(body)
        .unwrap()
        .into()
}

async fn response_text(res: axum::response::Response) -> String {
    String::from_utf8(
        axum::body::to_bytes(res.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

async fn wait_for_ledger(manager: &ApiCreditsManager) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while manager.recent_calls().await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn gemini_empty_stop_has_no_replay_message() {
    for candidate in [
        json!({"finishReason":"STOP"}),
        json!({"finishReason":"STOP","content":{"role":"model","parts":[]}}),
    ] {
        let (store, manager) = fixture(ProviderKind::Antigravity, move |_| {
            response(
                200,
                events(&[
                    json!({"candidates":[candidate]}),
                    json!({"usageMetadata":{"promptTokenCount":17}}),
                ]),
            )
        });
        let (tx, mut rx) = unbounded_channel();
        let reply = manager
            .execute_native_gemini_stream(&store, "auto", None, None, json!({}), tx)
            .await
            .unwrap();
        assert_eq!(reply.raw_output, Value::Null);
        assert!(reply.assistant_text.is_empty() && reply.tool_calls.is_empty());
        assert!(rx.recv().await.is_none());
        assert_eq!(reply.input_tokens, 17);
    }
}

#[tokio::test]
async fn gemini_thoughts_default_respects_explicit_options_and_skips_media_models() {
    for (model, existing, expected) in [
        (
            "gemini-2.5-flash",
            None,
            Some(json!({"includeThoughts":true})),
        ),
        (
            "gemini-3-pro",
            Some(json!({"includeThoughts":false,"thinkingLevel":"LOW"})),
            Some(json!({"includeThoughts":false,"thinkingLevel":"LOW"})),
        ),
        ("gemini-4-pro", None, Some(json!({"includeThoughts":true}))),
        ("gemini-2.0-flash", None, None),
        ("gemini-2.5-flash-image", None, None),
        (
            "gemini-2.5-pro-preview-tts",
            Some(json!({"includeThoughts":true})),
            None,
        ),
        ("gemini-3-flash-native-audio", None, None),
        ("gemini-4-live-preview", None, None),
    ] {
        let effort = expected.is_none().then_some("max");
        let (store, manager) = fixture(ProviderKind::Antigravity, move |req| {
            let body: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(body["generationConfig"]["temperature"], 0.5);
            assert_eq!(
                body["generationConfig"].get("thinkingConfig"),
                expected.as_ref(),
                "{model}"
            );
            response(
                200,
                events(&[json!({"candidates":[{"finishReason":"STOP"}]})]),
            )
        });
        let mut payload = json!({"generationConfig":{"temperature":0.5}});
        if let Some(existing) = existing {
            payload["generationConfig"]["thinkingConfig"] = existing;
        }
        let (tx, _rx) = unbounded_channel();
        manager
            .execute_native_gemini_stream(&store, "auto", Some(model), effort, payload, tx)
            .await
            .unwrap();
    }
}

fn responses_history() -> Value {
    json!({"model":"gpt-5.4","previous_response_id":"resp_old","input":[
        {"type":"reasoning","id":"r1","encrypted_content":"opaque"},
        {"type":"message","id":"m1","content":"hello"},
        {"type":"function_call","id":"f1","name":"clock","arguments":"{}","call_id":"call1"},
        {"type":"reasoning","id":"r2"},
        {"type":"function_call_output","id":"f2","call_id":"call1","output":"noon"}
    ]})
}

fn assert_clean_responses_history(body: &Value) {
    assert_eq!(
        body,
        &json!({"model":"gpt-5.4","input":[
            {"type":"message","content":"hello"},
            {"type":"function_call","name":"clock","arguments":"{}","call_id":"call1"},
            {"type":"function_call_output","call_id":"call1","output":"noon"}
        ]})
    );
}

#[tokio::test]
async fn responses_proxy_sanitizes_failover_and_cools_only_the_unsupported_account() {
    for (status, error) in [
        (404, json!({"code":"model_not_found"})),
        (400, json!({"code":"unsupported_value","param":"stream"})),
        (
            400,
            json!({"code":"unsupported_value","param":"reasoning.summary"}),
        ),
    ] {
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            assert_eq!(req.url().path(), "/v1/responses");
            let body: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            match req.headers()["authorization"].to_str().unwrap() {
                "Bearer synthetic-pin" => {
                    assert_eq!(body, responses_history());
                    response(status, json!({"error":error}).to_string())
                }
                "Bearer synthetic-soon" => {
                    assert_clean_responses_history(&body);
                    response(
                        200,
                        json!({"usage":{"input_tokens":3,"output_tokens":2}}).to_string(),
                    )
                }
                _ => panic!("unexpected account"),
            }
        });
        let res = proxy(
            &manager,
            &store,
            ProxyKind::OpenAiResponses,
            ProxyAuth::LocalClient,
            responses_history(),
        )
        .await;
        assert_eq!(res.status(), 200);
        assert_eq!(res.headers()["x-nocap-failovers"], "1");
        assert!(manager.is_in_cooldown("pin").await);
        let snap = store.snapshot().await;
        let rejected = &snap.api_credit_vaults["pin"];
        assert!(rejected.last_error.is_none() && rejected.exhausted_cycle_key.is_none());
        assert_eq!((rejected.request_count, rejected.spent_usd), (0, 0.0));
        let calls = manager.recent_calls().await;
        assert_eq!(calls.len(), 1);
        assert_eq!(
            (calls[0].account_id.as_str(), calls[0].failovers),
            ("soon", 1)
        );
    }
}

#[tokio::test]
async fn responses_proxy_retries_stale_history_on_the_same_account_only_once() {
    for (marker, final_status) in [
        ("encrypted_content", 200),
        ("previous_response_id", 200),
        ("previous_response", 400),
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = attempts.clone();
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            assert_eq!(req.headers()["authorization"], "Bearer synthetic-pin");
            let body: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            let rejection = json!({"error":{"message":format!("Invalid {marker}")}}).to_string();
            match observed.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    assert_eq!(body, responses_history());
                    response(400, rejection)
                }
                1 => {
                    assert_clean_responses_history(&body);
                    response(
                        final_status,
                        if final_status == 400 {
                            rejection
                        } else {
                            "{}".into()
                        },
                    )
                }
                _ => panic!("third attempt"),
            }
        });
        let res = proxy(
            &manager,
            &store,
            ProxyKind::OpenAiResponses,
            ProxyAuth::LocalClient,
            responses_history(),
        )
        .await;
        assert_eq!(res.status().as_u16(), final_status);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        if final_status == 200 {
            assert_eq!(res.headers()["x-nocap-failovers"], "0");
        }
        assert_eq!(
            manager.recent_calls().await.len(),
            usize::from(final_status == 200)
        );
        assert!(!manager.is_in_cooldown("pin").await);
    }
}

#[tokio::test]
async fn native_openai_capability_failover_uses_only_structured_code_and_param() {
    for (status, error, should_retry) in [
        (404, json!({"code":"model_not_found"}), true),
        (
            400,
            json!({"code":"unsupported_value","param":"reasoning.summary"}),
            true,
        ),
        (
            400,
            json!({"code":"unsupported_value","param":"stream"}),
            true,
        ),
        (404, json!({"message":"model_not_found"}), false),
        (
            400,
            json!({"code":"unsupported_value","param":"model","message":"stream"}),
            false,
        ),
        (
            400,
            json!({"code":"invalid_request_error","param":"reasoning.summary","message":"unsupported_value"}),
            false,
        ),
    ] {
        let (store, manager) =
            fixture(
                ProviderKind::Codex,
                move |req| match req.headers()["authorization"].to_str().unwrap() {
                    "Bearer synthetic-pin" => response(status, json!({"error":error}).to_string()),
                    "Bearer synthetic-soon" if should_retry => response(
                        200,
                        events(&[json!({"type":"response.completed","response":{"output":[]}})]),
                    ),
                    _ => panic!("unexpected retry"),
                },
            );
        let (tx, _rx) = unbounded_channel();
        let result = manager
            .execute_native_openai_responses_stream(&store, "auto", None, None, None, json!({}), tx)
            .await;
        if should_retry {
            let r = result.unwrap();
            assert_eq!((r.account_id.as_str(), r.failovers), ("soon", 1));
        } else {
            assert!(result.is_err());
        }
        let snap = store.snapshot().await;
        let pin = &snap.api_credit_vaults["pin"];
        assert!(pin.exhausted_cycle_key.is_none() && pin.last_error.is_none());
        assert_eq!(pin.request_count, 0);
        assert_eq!(manager.is_in_cooldown("pin").await, should_retry);
    }
}

#[tokio::test]
async fn universal_model_not_found_does_not_lock_out_accounts() {
    let (store, manager) = fixture(ProviderKind::Codex, |req| {
        let body: Value =
            serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
        if body["model"] == "gpt-5.4-typo" {
            response(404, json!({"error":{"code":"model_not_found"}}).to_string())
        } else {
            response(
                200,
                json!({"usage":{"input_tokens":3,"output_tokens":2}}).to_string(),
            )
        }
    });
    let res = proxy(
        &manager,
        &store,
        ProxyKind::OpenAiResponses,
        ProxyAuth::LocalClient,
        json!({"model":"gpt-5.4-typo","input":[]}),
    )
    .await;
    assert_eq!(res.status(), 404);
    assert!(!manager.is_in_cooldown("pin").await);
    assert!(!manager.is_in_cooldown("soon").await);
    let ok = proxy(
        &manager,
        &store,
        ProxyKind::OpenAiResponses,
        ProxyAuth::LocalClient,
        json!({"model":"gpt-5.4","input":[]}),
    )
    .await;
    assert_eq!(ok.status(), 200);
}

#[tokio::test]
async fn gemini_flash_caps_max_effort_budget_at_24576() {
    let (store, manager) = fixture(ProviderKind::Antigravity, |req| {
        let body: Value =
            serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            json!(24576)
        );
        response(
            200,
            events(&[json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"ok"}]}}]})]),
        )
    });
    let (tx, _rx) = unbounded_channel();
    manager
        .execute_native_gemini_stream(
            &store,
            "auto",
            Some("gemini-2.5-flash"),
            Some("max"),
            json!({"contents":[]}),
            tx,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn bom_only_first_line_preserves_first_sse_data_field() {
    let (store, manager) = fixture(ProviderKind::Codex, |_| {
        let event = events(&[
            json!({"type":"response.completed","response":{"output":[],"usage":{"input_tokens":11}}}),
        ]);
        response(200, format!("\u{feff}\r\n{event}"))
    });
    let (tx, _rx) = unbounded_channel();
    let r = manager
        .execute_native_openai_responses_stream(&store, "auto", None, None, None, json!({}), tx)
        .await
        .unwrap();
    assert_eq!(r.input_tokens, 11);
}

#[tokio::test]
async fn translated_anthropic_errors_and_truncation_are_terminal() {
    for (tail, expected) in [
        (
            events(&[
                json!({"type":"error","error":{"type":"overloaded_error","message":"private upstream detail"}}),
                json!({"type":"message_stop"}),
            ]),
            json!({"type":"overloaded_error","message":"Upstream stream error"}),
        ),
        (
            String::new(),
            json!({"type":"stream_truncated","message":"Upstream stream ended before completion"}),
        ),
    ] {
        let upstream = events(&[
            json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"partial"}}),
        ]) + &tail;
        let (store, manager) = fixture(ProviderKind::Claude, move |req| {
            let sent: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(sent["messages"], json!([{"role":"user","content":"hello"}]));
            sse_response(upstream.clone())
        });
        let res = proxy(&manager, &store, ProxyKind::OpenAiChat, ProxyAuth::LocalClient,
            json!({"model":"claude-sonnet-4-6","stream":true,"messages":[{"role":"user","content":"hello"}]})).await;
        assert_eq!(res.status(), 200);
        let text = response_text(res).await;
        let chunks: Vec<Value> = text
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .map(|s| serde_json::from_str(s).expect("unexpected non-JSON terminal chunk"))
            .collect();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0]["choices"][0]["delta"]["content"], "partial");
        assert_eq!(chunks[1], json!({"error":expected}));
    }
}

#[tokio::test]
async fn anthropic_translation_rejects_unsupported_tools_and_image_parts_before_sending() {
    let (store, manager) = fixture(ProviderKind::Claude, |_| {
        panic!("unsupported request reached upstream")
    });
    let messages = json!([{"role":"user","content":"hi"}]);
    for (field, value) in [
        ("tools", json!([])),
        ("tool_choice", json!("auto")),
        ("functions", json!([])),
        ("function_call", Value::Null),
        (
            "image_url",
            json!([{"role":"user","content":[{"type":"text","text":"hi"},
            {"type":"image_url","image_url":{"url":"https://example.invalid/img.png"}}]}]),
        ),
        (
            "function_call",
            json!([{"role":"assistant","function_call":{"name":"clock","arguments":"{}"}}]),
        ),
    ] {
        let mut body = json!({"model":"claude-sonnet-4-6","messages":messages});
        if field == "image_url" || (field == "function_call" && value.is_array()) {
            body["messages"] = value;
        } else {
            body[field] = value;
        }
        let res = proxy(
            &manager,
            &store,
            ProxyKind::OpenAiChat,
            ProxyAuth::LocalClient,
            body,
        )
        .await;
        assert_eq!(res.status(), 400);
        let err: Value = serde_json::from_str(&response_text(res).await).unwrap();
        assert_eq!(err["error"]["type"], "unsupported_parameter");
        assert_eq!(err["error"]["param"], field);
    }
    assert!(manager.recent_calls().await.is_empty());
}

#[tokio::test]
async fn anthropic_translation_saturates_streaming_and_json_token_totals() {
    for streaming in [false, true] {
        let (store, manager) = fixture(ProviderKind::Claude, move |_| {
            if streaming {
                sse_response(events(&[
                    json!({"type":"message_start","message":{"usage":{"input_tokens":u64::MAX}}}),
                    json!({"type":"message_delta","usage":{"output_tokens":1}}),
                    json!({"type":"message_stop"}),
                ]))
            } else {
                response(
                    200,
                    json!({"usage":{"input_tokens":u64::MAX,"output_tokens":1}}).to_string(),
                )
            }
        });
        let res = proxy(
            &manager,
            &store,
            ProxyKind::OpenAiChat,
            ProxyAuth::LocalClient,
            json!({"model":"claude-sonnet-4-6","stream":streaming}),
        )
        .await;
        let text = response_text(res).await;
        let translated: Value = if streaming {
            assert!(text.ends_with("data: [DONE]\n\n"));
            let usage_line = text
                .lines()
                .find(|line| line.contains("total_tokens"))
                .unwrap();
            serde_json::from_str(usage_line.strip_prefix("data: ").unwrap()).unwrap()
        } else {
            serde_json::from_str(&text).unwrap()
        };
        assert_eq!(translated["usage"]["total_tokens"].as_u64(), Some(u64::MAX));
    }
}

#[tokio::test]
async fn openai_chat_forwards_usage_only_on_request_but_always_bills_it() {
    use tower_http::services::fs::AsyncReadBody;

    let text = concat!(
        ": ping\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"b\"}}],\"usage\":null}\n\n",
    );
    let usage = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":12}}\r\n\r\n";
    let done = "data: [DONE]\r\n\r\n";
    for (provider, model, include, cost) in [
        (ProviderKind::Codex, "gpt-4o", None, 0.00037),
        (ProviderKind::Codex, "gpt-4o", Some(false), 0.00037),
        (ProviderKind::Codex, "gpt-4o", Some(true), 0.00037),
        (ProviderKind::Antigravity, "gemini-2.5-flash", None, 0.00006),
    ] {
        let upstream = format!("{text}{usage}{done}");
        let reply = upstream.clone();
        let (store, manager) = fixture(provider, move |req| {
            let body: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(body["stream_options"]["include_usage"], true);
            let reader = std::io::Cursor::new(reply.clone().into_bytes());
            axum::http::Response::builder()
                .header("content-type", "text/event-stream")
                .body(reqwest::Body::wrap(AsyncReadBody::with_capacity(reader, 7)))
                .unwrap()
                .into()
        });
        let mut payload = json!({"model":model,"stream":true});
        if let Some(value) = include {
            payload["stream_options"] = json!({"include_usage":value});
        }
        let res = proxy(
            &manager,
            &store,
            ProxyKind::OpenAiChat,
            ProxyAuth::LocalClient,
            payload,
        )
        .await;
        let expected = if include == Some(true) { upstream } else { format!("{text}{done}") };
        assert_eq!(response_text(res).await, expected);
        let snap = store.snapshot().await;
        let pin = &snap.api_credit_vaults["pin"];
        assert_eq!((pin.request_count, pin.input_tokens, pin.output_tokens, pin.spent_usd), (1, 100, 12, cost));
    }
}

#[tokio::test]
async fn proxy_stream_options_and_aborted_input_estimates_handle_media_and_cap_text() {
    let image = format!("data:image/png;base64,{}", "A".repeat(64 * 1024));
    for (options, expected_options, content, range) in [
        (
            Value::Null,
            json!({"include_usage":true}),
            json!([{"type":"image_url","image_url":{"url":image,"detail":"low"}}]),
            1_600..=2_000,
        ),
        (
            json!(false),
            json!({"include_usage":true}),
            json!({"inlineData":{"data":"A".repeat(65_536),"mimeType":"image/jpeg"},"encrypted_content":"x".repeat(65_536)}),
            1_600..=2_000,
        ),
        (
            json!({"include_usage":false,"extra":3}),
            json!({"include_usage":true,"extra":3}),
            json!("x".repeat(900_000)),
            200_000..=200_000,
        ),
    ] {
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            let body: Value =
                serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(body["stream_options"], expected_options);
            sse_response(String::new())
        });
        let res = proxy(&manager, &store, ProxyKind::OpenAiChat, ProxyAuth::LocalClient,
            json!({"model":"gpt-4o","stream":true,"stream_options":options,"messages":[{"role":"user","content":content}]})).await;
        assert_eq!(res.status(), 200);
        drop(res); // Disconnect before the first upstream frame is polled.
        wait_for_ledger(&manager).await;
        let snap = store.snapshot().await;
        let pin = &snap.api_credit_vaults["pin"];
        assert_eq!(pin.request_count, 1);
        assert!(range.contains(&pin.input_tokens), "{}", pin.input_tokens);
        assert!(pin.spent_usd > 0.0);
    }
}

#[tokio::test]
async fn cancellation_while_proxy_settlement_is_pending_records_usage_once() {
    for streaming in [false, true] {
        let upstream_calls = Arc::new(AtomicUsize::new(0));
        let observed = upstream_calls.clone();
        let (store, manager) = fixture(ProviderKind::Codex, move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
            let result = json!({"usage":{"prompt_tokens":100,"completion_tokens":12}});
            if streaming {
                sse_response(events(&[result]))
            } else {
                response(200, result.to_string())
            }
        });
        let mut request = Box::pin(proxy(
            &manager,
            &store,
            ProxyKind::OpenAiChat,
            ProxyAuth::LocalClient,
            json!({"model":"gpt-4o","stream":streaming}),
        ));
        if streaming {
            let res = request.await;
            assert_eq!(res.status(), 200);
            let mut body = Box::pin(response_text(res));
            assert!(futures_util::poll!(&mut body).is_pending());
            drop(body);
        } else {
            assert!(futures_util::poll!(&mut request).is_pending());
            drop(request);
        }
        assert_eq!(upstream_calls.load(Ordering::SeqCst), 1);
        wait_for_ledger(&manager).await;
        let snap = store.snapshot().await;
        let pin = &snap.api_credit_vaults["pin"];
        assert_eq!(
            (pin.request_count, pin.input_tokens, pin.output_tokens),
            (1, 100, 12)
        );
        assert_eq!(manager.recent_calls().await.len(), 1);
    }
}

#[tokio::test]
async fn claude_session_exact_revocation_and_winning_route_hook_work_for_both_response_modes() {
    for streaming in [false, true] {
        let (store, manager) =
            fixture(
                ProviderKind::Claude,
                move |req| match req.headers()["x-api-key"].to_str().unwrap() {
                    "synthetic-pin" => response(503, "{}".into()),
                    "synthetic-soon" if streaming => {
                        sse_response(events(&[json!({"type":"message_stop"})]))
                    }
                    "synthetic-soon" => response(200, "{}".into()),
                    _ => panic!("unexpected candidate"),
                },
            );
        let old = manager.mint_session_proxy_token("thread", "pin");
        let fresh = manager.mint_session_proxy_token("thread", "auto");
        let other = manager.mint_session_proxy_token("other-thread", "pin");
        manager.revoke_session_proxy_token(&old);
        assert!(manager.authenticate_proxy_token(&old).is_none());
        let auth = manager.authenticate_proxy_token(&fresh).unwrap();
        assert!(
            matches!(&auth, ProxyAuth::ClaudeSession {thread_id, selector} if thread_id == "thread" && selector == "auto")
        );
        let routes = Arc::new(Mutex::new(Vec::new()));
        let observed = routes.clone();
        manager.set_claude_route_hook(Arc::new(move |thread, account, label, failovers| {
            observed
                .lock()
                .unwrap()
                .push((thread, account, label, failovers));
        }));
        let res = proxy(
            &manager,
            &store,
            ProxyKind::AnthropicMessages,
            auth,
            json!({"model":"claude-sonnet-4-6","stream":streaming}),
        )
        .await;
        assert_eq!(res.status(), 200);
        assert_eq!(res.headers()["x-nocap-failovers"], "1");
        let label = format!("{} · Max 5x", ProviderKind::Claude.display_name());
        assert_eq!(
            *routes.lock().unwrap(),
            vec![("thread".to_owned(), "soon".to_owned(), label, 1)]
        );
        response_text(res).await;
        assert_eq!(manager.recent_calls().await.len(), 1);
        manager.revoke_session_proxy_token(&fresh);
        assert!(manager.authenticate_proxy_token(&fresh).is_none());
        assert!(manager.authenticate_proxy_token(&other).is_some());
    }
}

#[tokio::test]
async fn responses_proxy_does_not_retry_unrelated_or_non_json_bad_requests() {
    for rejection in [
        "invalid encrypted_content".to_owned(),
        json!({"error":{"message":"bad temperature"}}).to_string(),
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = attempts.clone();
        let (store, manager) = fixture(ProviderKind::Codex, move |req| {
            assert_eq!(req.headers()["authorization"], "Bearer synthetic-pin");
            assert_eq!(observed.fetch_add(1, Ordering::SeqCst), 0);
            response(400, rejection.clone())
        });
        let res = proxy(
            &manager,
            &store,
            ProxyKind::OpenAiResponses,
            ProxyAuth::LocalClient,
            responses_history(),
        )
        .await;
        assert_eq!(res.status(), 400);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(!manager.is_in_cooldown("pin").await);
        assert!(manager.recent_calls().await.is_empty());
    }
}
