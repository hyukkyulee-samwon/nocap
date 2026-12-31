#[allow(dead_code)] // This standalone client exercises a subset of the harness.
#[path = "../src/harness/mod.rs"]
mod harness;

use chat_protocol::*;
use harness::{
    HarnessManager, NativeApiError, NativeApiModelRequest, NativeApiModelResponse, NativeApiStreamChunk,
    NativeApiToolCall, ReplayResult,
};
use serde_json::{Value, json};
use std::{fs, future::Future, os::unix::fs::symlink, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

struct Round {
    request: NativeApiModelRequest,
    stream: mpsc::UnboundedSender<NativeApiStreamChunk>,
    reply: oneshot::Sender<Result<NativeApiModelResponse, NativeApiError>>,
}

/// Long enough for a round of some twenty `sandbox-exec` launches on a busy machine.
async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .expect("native turn stalled")
}

struct Fixture {
    dir: PathBuf,
    manager: HarnessManager,
    rounds: mpsc::UnboundedReceiver<Round>,
}

fn settings(p: Provider, mode: &str) -> ProviderSettings {
    match p {
        Provider::Codex => ProviderSettings::Codex(CodexSettings {
            model: Some("fixture-model".into()),
            effort: Some("high".into()),
            api_credit_account_id: Some("auto".into()),
            approval_policy: Some(mode.into()),
            ..Default::default()
        }),
        Provider::Antigravity => ProviderSettings::Antigravity(AntigravitySettings {
            api_credit_account_id: Some("auto".into()),
            mode: Some(mode.into()),
            ..Default::default()
        }),
        _ => unreachable!(),
    }
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("api-harness-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("work")).unwrap();
        let manager = HarnessManager::with_binaries(
            "/nonexistent/codex",
            "/nonexistent/claude",
            "/nonexistent/agy",
        )
        .with_workspace_home(dir.clone());
        let rounds = Self::install_runner(&manager);
        Self {
            dir,
            manager,
            rounds,
        }
    }
    fn install_runner(manager: &HarnessManager) -> mpsc::UnboundedReceiver<Round> {
        let (tx, rounds) = mpsc::unbounded_channel();
        manager.set_native_api_runner(Arc::new(move |request, stream| {
            let (reply, rx) = oneshot::channel();
            tx.send(Round {
                request,
                stream,
                reply,
            })
            .unwrap();
            Box::pin(async move { rx.await.map_err(|_| "mock closed".to_owned())? })
        }));
        rounds
    }
    fn cwd(&self) -> Option<String> {
        Some(self.dir.join("work").display().to_string())
    }
    async fn create(&self, p: Provider, mode: &str) -> String {
        let thread = self
            .manager
            .create_thread(
                p,
                self.cwd(),
                None,
                Some(settings(p, mode)),
                None,
                &Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        assert!(thread.native_resume_id.is_none());
        thread.thread_id
    }
    async fn send(&self, id: &str, prompt: &str) -> String {
        bounded(
            self.manager
                .send_turn(id, prompt, None, &Uuid::new_v4().to_string()),
        )
        .await
        .unwrap()
        .turn_id
    }
    async fn next(&mut self) -> Round {
        bounded(self.rounds.recv()).await.unwrap()
    }
    async fn snapshot(
        &self,
        id: &str,
        predicate: impl Fn(&ThreadSnapshot) -> bool,
    ) -> ThreadSnapshot {
        let mut events = self.manager.subscribe_thread(id).unwrap();
        bounded(async {
            loop {
                let snap = self.manager.get_snapshot(id).unwrap();
                if predicate(&snap) {
                    return snap;
                }
                events.recv().await.unwrap();
            }
        })
        .await
    }
    async fn finished(&self, id: &str, turn: &str, status: &str) -> ThreadSnapshot {
        let snap = self
            .snapshot(id, |s| s.thread.active_turn_id.is_none())
            .await;
        let ReplayResult::Events(events) = self.manager.replay_since(id, Some(&snap.epoch), 0)
        else {
            panic!("missing replay")
        };
        let terminal: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.payload {
                HarnessEventPayload::TurnCompleted {
                    turn_id, status, ..
                } if turn_id == turn => Some(status.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(terminal, [status]);
        assert!(snap.pending_approvals.is_empty());
        snap
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn response() -> NativeApiModelResponse {
    NativeApiModelResponse {
        account_id: "account-2".into(),
        account_label: "Synthetic account".into(),
        model: "resolved-model".into(),
        failovers: 0,
        raw_output: Value::Null,
        tool_calls: vec![],
        assistant_text: "done".into(),
        input_tokens: 4,
        output_tokens: 2,
        cached_input_tokens: 1,
        reasoning_tokens: 1,
    }
}
fn call(id: &str, name: &str, args: Value) -> NativeApiToolCall {
    NativeApiToolCall {
        call_id: id.into(),
        name: name.into(),
        arguments: args,
    }
}
fn tool_response(calls: Vec<NativeApiToolCall>) -> NativeApiModelResponse {
    let mut raw = vec![json!({"type":"reasoning","id":"reason","encrypted_content":"synthetic"})];
    raw.extend(calls.iter().map(|c|json!({"type":"function_call","name":c.name,"arguments":c.arguments.to_string(),"call_id":c.call_id})));
    NativeApiModelResponse {
        raw_output: json!(raw),
        tool_calls: calls,
        assistant_text: String::new(),
        ..response()
    }
}
fn outputs(round: &Round) -> Vec<Value> {
    round.request.payload["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["type"] == "function_call_output")
        .map(|v| serde_json::from_str(v["output"].as_str().unwrap()).unwrap())
        .collect()
}
fn resolve(m: &HarnessManager, a: &ApprovalRequest, d: &str) -> Result<(), String> {
    m.resolve_approval(
        &a.approval_id,
        ApprovalResolution {
            decision: d.into(),
            revision: Some(a.revision),
            updated_input: None,
            answers: None,
        },
    )
}

#[tokio::test]
async fn responses_agent_streams_and_replays_native_tool_results_once() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "make a file").await;
    let first = f.next().await;
    assert_eq!(first.request.history_account_id, None);
    let instructions = first.request.payload["instructions"].as_str().unwrap();
    assert!(instructions.contains(f.dir.join("work").canonicalize().unwrap().to_str().unwrap()));
    assert!(instructions.contains("run_command"));
    assert_eq!(first.request.provider, Provider::Codex);
    assert_eq!(first.request.selector, "auto");
    assert_eq!(first.request.model.as_deref(), Some("fixture-model"));
    assert_eq!(first.request.effort.as_deref(), Some("high"));
    assert_eq!(
        (&first.request.thread_id, &first.request.turn_id),
        (&id, &turn)
    );
    let tools = first.request.payload["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    assert!(
        tools
            .iter()
            .all(|t| t["type"] == "function" && t["parameters"]["type"] == "object")
    );
    first
        .stream
        .send(NativeApiStreamChunk::ReasoningDelta("checking".into()))
        .unwrap();
    let write = call(
        "write",
        "write_file",
        json!({"path":"demo","content":"first\nsecond\n"}),
    );
    first
        .reply
        .send(Ok(NativeApiModelResponse {
            failovers: 1,
            ..tool_response(vec![write.clone()])
        }))
        .unwrap();
    let second = f.next().await;
    assert_eq!(
        second.request.history_account_id.as_deref(),
        Some("account-2")
    );
    assert_eq!(
        second.request.payload["input"][1]["encrypted_content"],
        "synthetic"
    );
    assert_eq!(second.request.payload["input"][3]["call_id"], "write");
    assert_eq!(outputs(&second)[0]["path"], "demo");
    second
        .reply
        .send(Ok(tool_response(vec![
            write,
            call("read", "read_file", json!({"path":"demo","start_line":2})),
        ])))
        .unwrap();
    let last = f.next().await;
    assert_eq!(outputs(&last).last().unwrap()["content"], "second\n");
    last.stream
        .send(NativeApiStreamChunk::TextDelta("do".into()))
        .unwrap();
    last.stream
        .send(NativeApiStreamChunk::TextDelta("ne".into()))
        .unwrap();
    last.reply.send(Ok(response())).unwrap();
    let snap = f.finished(&id, &turn, "completed").await;
    assert_eq!(snap.thread.model.as_deref(), Some("resolved-model"));
    assert_eq!(
        snap.thread.api_credit_route.unwrap(),
        ApiCreditRouteInfo {
            turn_id: turn.clone(),
            account_id: "account-2".into(),
            account_label: "Synthetic account".into(),
            failovers: 1
        }
    );
    let usage = snap.token_usage.unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.output_tokens,
            usage.cached_input_tokens,
            usage.reasoning_tokens,
            usage.total_tokens
        ),
        (12, 6, 3, 3, 18)
    );
    let changes: Vec<_> = snap
        .items
        .iter()
        .filter(|i| i.kind == ChatItemKind::FileChange)
        .collect();
    assert_eq!(changes.len(), 1);
    assert!(
        changes[0]
            .diff
            .as_ref()
            .unwrap()
            .contains("@@ -0,0 +1,2 @@\n+first\n+second")
    );
    assert_eq!(
        changes[0].metadata["diff"],
        changes[0].diff.as_deref().unwrap()
    );
    assert!(
        snap.items
            .iter()
            .any(|i| i.kind == ChatItemKind::Reasoning && i.text == "checking")
    );
    let said: Vec<_> = snap
        .items
        .iter()
        .filter(|i| i.kind == ChatItemKind::Message && i.role == ChatRole::Assistant)
        .map(|i| i.text.as_str())
        .collect();
    assert_eq!(said, ["done"]);
    assert_eq!(
        fs::read_to_string(f.dir.join("work/demo")).unwrap(),
        "first\nsecond\n"
    );
    let follow = f.send(&id, "again").await;
    let next = f.next().await;
    assert!(
        f.manager
            .get_snapshot(&id)
            .unwrap()
            .thread
            .api_credit_route
            .is_none()
    );
    assert_eq!(
        next.request.history_account_id.as_deref(),
        Some("account-2")
    );
    // The turn-local cache must not replay a stale result for a reused call ID.
    assert_eq!(outputs(&next).len(), 3);
    next.reply
        .send(Ok(tool_response(vec![call(
            "write",
            "read_file",
            json!({"path":"demo"}),
        )])))
        .unwrap();
    let next = f.next().await;
    assert_eq!(outputs(&next).last().unwrap()["content"], "first\nsecond\n");
    next.reply.send(Ok(response())).unwrap();
    f.finished(&id, &follow, "completed").await;
}

#[tokio::test]
async fn gemini_replays_signed_content_and_edits() {
    let mut f = Fixture::new();
    fs::write(f.dir.join("work/demo"), "before\n").unwrap();
    let id = f.create(Provider::Antigravity, "accept-edits").await;
    let turn = f.send(&id, "edit").await;
    let first = f.next().await;
    let instruction = first.request.payload["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(instruction.contains("write_file"));
    assert!(instruction.contains(f.dir.join("work").canonicalize().unwrap().to_str().unwrap()));
    let declarations = first.request.payload["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap();
    assert_eq!(declarations.len(), 6);
    assert!(
        declarations
            .iter()
            .all(|t| t.get("type").is_none() && t["parameters"]["type"] == "OBJECT")
    );
    let edit = call(
        "edit",
        "edit_file",
        json!({"path":"demo","target":"before","replacement":"after"}),
    );
    let content = json!({"role":"model","parts":[{"thoughtSignature":"signed synthetic bytes","functionCall":{"id":"edit","name":"edit_file","args":edit.arguments}}]});
    first
        .reply
        .send(Ok(NativeApiModelResponse {
            raw_output: content.clone(),
            tool_calls: vec![edit],
            ..response()
        }))
        .unwrap();
    let next = f.next().await;
    assert_eq!(next.request.payload["contents"][1], content);
    let reply = &next.request.payload["contents"][2]["parts"][0]["functionResponse"];
    assert_eq!(reply["name"], "edit_file");
    assert_eq!(reply["id"], "edit");
    assert_eq!(reply["response"]["path"], "demo");
    next.reply.send(Ok(response())).unwrap();
    let snap = f.finished(&id, &turn, "completed").await;
    assert!(snap.items.iter().any(|i| {
        i.diff
            .as_ref()
            .is_some_and(|d| d.contains("-before\n+after"))
    }));
    assert_eq!(
        fs::read_to_string(f.dir.join("work/demo")).unwrap(),
        "after\n"
    );
}

#[tokio::test]
async fn approval_gate_accepts_denies_and_interrupts() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "on-request").await;
    for decision in ["accept", "decline", "cancel", "interrupt"] {
        let turn = f.send(&id, "write").await;
        f.next()
            .await
            .reply
            .send(Ok(tool_response(vec![call(
                decision,
                "write_file",
                json!({"path":decision,"content":"example"}),
            )])))
            .unwrap();
        let snap = f
            .snapshot(&id, |s| s.thread.status == ThreadRunStatus::NeedsApproval)
            .await;
        let a = &snap.pending_approvals[0];
        assert_eq!(a.turn_id.as_deref(), Some(turn.as_str()));
        assert!(!f.dir.join("work").join(decision).exists());
        let mut sub = settings(Provider::Codex, "never");
        if let ProviderSettings::Codex(s) = &mut sub {
            s.api_credit_account_id = None;
        }
        assert_eq!(
            f.manager.update_settings(&id, sub).await.unwrap_err(),
            "turn_active"
        );
        assert_eq!(
            a.diff.as_deref().unwrap(),
            a.tool_input.as_ref().unwrap()["diff_preview"]
        );
        if decision == "cancel" {
            resolve(&f.manager, a, decision).unwrap();
            f.finished(&id, &turn, "interrupted").await;
            assert!(f.rounds.try_recv().is_err());
        } else if decision == "interrupt" {
            bounded(f.manager.interrupt_turn(&id, Some(&turn), "stop"))
                .await
                .unwrap();
            f.finished(&id, &turn, "interrupted").await;
            assert!(resolve(&f.manager, a, "accept").is_err());
        } else {
            resolve(&f.manager, a, decision).unwrap();
            let next = f.next().await;
            let results = outputs(&next);
            assert_eq!(
                results.last().unwrap()["error"].is_string(),
                decision == "decline"
            );
            next.reply.send(Ok(response())).unwrap();
            f.finished(&id, &turn, "completed").await;
        }
        assert_eq!(
            f.dir.join("work").join(decision).exists(),
            decision == "accept"
        );
    }
}

#[tokio::test]
async fn workspace_blocks_escape_aliases_and_config_store_searches() {
    let mut f = Fixture::new();
    let work = f.dir.join("work");
    fs::create_dir(work.join("nocap")).unwrap();
    fs::create_dir(work.join("token-radar")).unwrap();
    fs::write(work.join("nocap/store.json"), "synthetic needle").unwrap();
    fs::write(work.join("token-radar/store.json"), "synthetic needle").unwrap();
    fs::write(f.dir.join("outside"), "outside needle").unwrap();
    fs::write(work.join("safe.txt"), "public needle").unwrap();
    symlink(f.dir.join("outside"), work.join("alias")).unwrap();
    symlink(work.join("nocap/store.json"), work.join("store-alias")).unwrap();
    symlink(f.dir.join("missing"), work.join("dangling")).unwrap();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "security fixture").await;
    let mut calls = Vec::new();
    for path in [
        "../outside",
        "alias",
        "store-alias",
        "dangling",
        "nocap/store.json",
        "token-radar/store.json",
    ] {
        for tool in ["read_file", "write_file", "edit_file"] {
            calls.push(call(
                &format!("{path}-{tool}"),
                tool,
                json!({"path":path,"target":"needle","replacement":"changed","content":"changed"}),
            ));
        }
    }
    calls.push(call("search", "search_files", json!({"query":"needle"})));
    f.next().await.reply.send(Ok(tool_response(calls))).unwrap();
    let next = f.next().await;
    let results = outputs(&next);
    assert!(results[..18].iter().all(|r| r["error"].is_string()));
    let found = results[18]["matches"].as_array().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["path"], "safe.txt");
    assert_eq!(
        fs::read_to_string(f.dir.join("outside")).unwrap(),
        "outside needle"
    );
    assert!(!f.dir.join("missing").exists());
    next.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[tokio::test]
async fn native_history_keeps_interrupted_input_and_only_rolls_back_first_round_refusals() {
    for (provider, mode, key) in [
        (Provider::Codex, "never", "input"),
        (Provider::Antigravity, "auto", "contents"),
    ] {
        for (outcome, next_refused) in ["stop", "transport", "refused", "stop_after_tool", "refused_after_tool"].into_iter().flat_map(|o| [(o, false), (o, true)]) {
            let mut f = Fixture::new();
            let id = f.create(provider, mode).await;
            let path = f.dir.join("work").canonicalize().unwrap().join("example.png");
            fs::write(&path, [0, 1, 255]).unwrap();
            let image = harness::Attachment {
                id: "example.png".into(), path: path.display().to_string(), name: "example.png".into(),
                mime: "image/png", size: 3, kind: harness::AttachmentKind::Image,
            };
            let thread = f.manager.get_snapshot(&id).unwrap().thread;
            let turn = f.manager.start_native_turn_with_approval_timeout(
                thread, "first", &[image], Duration::from_secs(30),
            ).unwrap();
            let mut round = f.next().await;
            let input = round.request.payload[key][0].clone();
            if provider == Provider::Codex {
                assert_eq!(input["content"][0]["image_url"], "data:image/png;base64,AAH/");
                assert_eq!(input["content"][1]["text"], "first");
            } else {
                assert_eq!(input["parts"][0]["inlineData"]["data"], "AAH/");
                assert_eq!(input["parts"][1]["text"], "first");
            }
            if outcome.ends_with("_after_tool") {
                let mut answer = tool_response(vec![call("list", "list_dir", json!({}))]);
                if provider == Provider::Antigravity {
                    answer.raw_output = json!({"role":"model","parts":[{"functionCall":{"id":"list","name":"list_dir","args":{}}}]});
                }
                round.reply.send(Ok(answer)).unwrap();
                round = f.next().await;
                let history = &round.request.payload[key];
                assert_eq!(history[0], input);
                if provider == Provider::Codex {
                    assert_eq!(history.as_array().unwrap().len(), 4);
                    assert_eq!(history[2]["type"], "function_call");
                    assert_eq!(history[3]["type"], "function_call_output");
                } else {
                    assert_eq!(history.as_array().unwrap().len(), 3);
                    assert_eq!(history[1]["parts"][0]["functionCall"]["id"], "list");
                    assert_eq!(history[2]["parts"][0]["functionResponse"]["id"], "list");
                }
            }
            let mut expected = round.request.payload[key].as_array().unwrap().clone();
            if outcome == "refused" { expected.clear(); }
            if outcome.starts_with("stop") {
                round.stream.send(NativeApiStreamChunk::TextDelta("partial".into())).unwrap();
                f.snapshot(&id, |s| s.items.iter().any(|i| i.text == "partial")).await;
                bounded(f.manager.interrupt_turn(&id, Some(&turn), "stop")).await.unwrap();
                f.finished(&id, &turn, "interrupted").await;
            } else {
                let error = if outcome == "transport" {
                    "synthetic transport error".into()
                } else {
                    NativeApiError { message: "invalid input".into(), request_refused: true }
                };
                round.reply.send(Err(error)).unwrap();
                f.finished(&id, &turn, "failed").await;
            }
            if next_refused {
                let second = f.send(&id, "second").await;
                f.next().await.reply.send(Err(NativeApiError { message: "invalid input".into(), request_refused: true })).unwrap();
                f.finished(&id, &second, "failed").await;
                // The provider may have refused the unanswered first message. Tool results stay.
                if !outcome.ends_with("_after_tool") { expected.clear(); }
            }
            let follow = f.send(&id, "continue").await;
            let next = f.next().await;
            expected.push(if provider == Provider::Codex {
                json!({"role":"user","content":"continue"})
            } else {
                json!({"role":"user","parts":[{"text":"continue"}]})
            });
            assert_eq!(next.request.payload[key], Value::Array(expected), "{provider:?} {outcome} {next_refused}");
            next.reply.send(Ok(response())).unwrap();
            f.finished(&id, &follow, "completed").await;
        }
    }
}

#[tokio::test]
async fn live_api_settings_apply_before_each_write_and_model_request() {
    for readonly in [true, false] {
        let mut f = Fixture::new();
        let id = f.create(Provider::Codex, "never").await;
        let turn = f.send(&id, "inspect and write").await;
        f.next().await.reply.send(Ok(tool_response(vec![call("list", "list_dir", json!({}))]))).unwrap();
        let second = f.next().await;
        assert_eq!(second.request.model.as_deref(), Some("fixture-model"));
        assert_eq!(second.request.effort.as_deref(), Some("high"));
        let mut next = settings(Provider::Codex, if readonly { "never" } else { "on-request" });
        if let ProviderSettings::Codex(s) = &mut next {
            s.model = Some("new-model".into());
            s.effort = Some("low".into());
            if readonly { s.sandbox_mode = Some("read-only".into()); }
        }
        f.manager.update_settings(&id, next).await.unwrap();
        second.reply.send(Ok(tool_response(vec![call(
            "write", "write_file", json!({"path":"demo","content":"example"}),
        )]))).unwrap();
        if !readonly {
            let snap = f.snapshot(&id, |s| s.thread.status == ThreadRunStatus::NeedsApproval).await;
            let approval = &snap.pending_approvals[0];
            assert_eq!(approval.tool_name.as_deref(), Some("write_file"));
            resolve(&f.manager, approval, "decline").unwrap();
        }
        let third = f.next().await;
        assert_eq!(outputs(&third)[1]["error"], if readonly { "read-only workspace: tool denied" } else { "tool execution denied" });
        assert!(!f.dir.join("work/demo").exists());
        assert_eq!(third.request.model.as_deref(), Some("new-model"));
        assert_eq!(third.request.effort.as_deref(), Some("low"));
        third.reply.send(Ok(response())).unwrap();
        f.finished(&id, &turn, "completed").await;
    }
}

#[tokio::test]
async fn steer_redirects_inflight_api_request_without_ending_the_turn() {
    for provider in [Provider::Codex, Provider::Antigravity] {
        let mut f = Fixture::new();
        let id = f.create(provider, if provider == Provider::Codex { "on-request" } else { "auto" }).await;
        let turn = f.send(&id, "first").await;
        let old = f.next().await;
        old.stream.send(NativeApiStreamChunk::TextDelta("partial".into())).unwrap();
        f.snapshot(&id, |s| s.items.iter().any(|i| i.text == "partial")).await;
        assert_eq!(f.manager.steer_turn(&id, "stale", "wrong", "stale").await.unwrap_err(), "turn_mismatch");
        for _ in 0..2 {
            f.manager.steer_turn(&id, &turn, "방향 변경", "redirect").await.unwrap();
        }
        let next = f.next().await;
        assert!(old.reply.send(Ok(response())).is_err());
        assert_eq!(next.request.turn_id, turn);
        let payload = &next.request.payload;
        if provider == Provider::Codex {
            assert_eq!(payload["input"], json!([{"role":"user","content":"first"},{"role":"assistant","content":"partial"},{"role":"user","content":"방향 변경"}]));
        } else {
            assert_eq!(payload["contents"], json!([{"role":"user","parts":[{"text":"first"}]},{"role":"model","parts":[{"text":"partial"}]},{"role":"user","parts":[{"text":"방향 변경"}]}]));
        }
        next.reply.send(Ok(response())).unwrap();
        let snap = f.finished(&id, &turn, "completed").await;
        assert_eq!(snap.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["first", "partial", "방향 변경", "done"]);
    }
}

#[tokio::test]
async fn steer_withdraws_api_approval_and_skips_remaining_calls() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "on-request").await;
    let turn = f.send(&id, "write").await;
    f.next().await.reply.send(Ok(tool_response(vec![
        call("one", "write_file", json!({"path":"first","content":"example"})),
        call("two", "write_file", json!({"path":"second","content":"example"})),
    ]))).unwrap();
    let pending = f.snapshot(&id, |s| !s.pending_approvals.is_empty()).await;
    f.manager.steer_turn(&id, &turn, "explain only", "redirect").await.unwrap();
    let next = f.next().await;
    assert_eq!(next.request.turn_id, turn);
    assert_eq!(outputs(&next).len(), 2);
    assert_eq!(next.request.payload["input"].as_array().unwrap().last().unwrap()["content"], "explain only");
    assert!(resolve(&f.manager, &pending.pending_approvals[0], "accept").is_err());
    assert!(!f.dir.join("work/first").exists() && !f.dir.join("work/second").exists());
    next.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[tokio::test]
async fn interrupt_drops_inflight_runner_and_blocks_late_output() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Antigravity, "auto").await;
    let turn = f.send(&id, "wait").await;
    let round = f.next().await;
    round
        .stream
        .send(NativeApiStreamChunk::TextDelta("partial".into()))
        .unwrap();
    f.snapshot(&id, |s| s.items.iter().any(|i| i.text == "partial"))
        .await;
    assert_eq!(
        f.manager
            .run_thread_command(&id, "skills", None)
            .await
            .unwrap_err(),
        "unsupported_in_api_mode"
    );
    bounded(f.manager.interrupt_turn(&id, None, "stop"))
        .await
        .unwrap();
    assert!(round.reply.send(Ok(response())).is_err());
    assert!(
        round
            .stream
            .send(NativeApiStreamChunk::TextDelta("late".into()))
            .is_err()
    );
    f.finished(&id, &turn, "interrupted").await;
}

#[tokio::test]
async fn remote_cannot_enable_switch_or_consume_api_credit() {
    let f = Fixture::new();
    let remote = f.manager.with_remote_scope(true, true);
    for (p, mode) in [(Provider::Codex, "never"), (Provider::Antigravity, "auto")] {
        let api = settings(p, mode);
        assert_eq!(
            remote
                .create_thread(p, f.cwd(), None, Some(api.clone()), None, "create")
                .await
                .unwrap_err(),
            "api_credit_mode_desktop_only"
        );
        let id = f.create(p, mode).await;
        assert_eq!(
            remote.send_turn(&id, "go", None, "send").await.unwrap_err(),
            "api_credit_mode_desktop_only"
        );
        if let ProviderSettings::Codex(base) = &api {
            for edit in ["model", "effort", "approval_policy"] {
                let mut edited = base.clone();
                match edit {
                    "model" => edited.model = Some("another-model".into()),
                    "effort" => edited.effort = Some("low".into()),
                    _ => edited.approval_policy = Some("on-request".into()),
                }
                assert_eq!(
                    remote
                        .update_settings(&id, ProviderSettings::Codex(edited))
                        .await
                        .unwrap_err(),
                    "api_credit_mode_desktop_only",
                    "{edit}"
                );
                assert_eq!(f.manager.get_snapshot(&id).unwrap().thread.settings, api);
            }
        }
        let mut other = api.clone();
        match &mut other {
            ProviderSettings::Codex(s) => s.api_credit_account_id = Some("other".into()),
            ProviderSettings::Antigravity(s) => s.api_credit_account_id = Some("other".into()),
            _ => unreachable!(),
        }
        assert_eq!(
            remote.update_settings(&id, other).await.unwrap_err(),
            "api_credit_mode_desktop_only"
        );
        let sub = ProviderSettings::default_for(p);
        remote.update_settings(&id, sub).await.unwrap();
        assert_eq!(
            remote.update_settings(&id, api.clone()).await.unwrap_err(),
            "api_credit_mode_desktop_only"
        );
        assert_eq!(
            f.manager
                .create_thread(
                    p,
                    f.cwd(),
                    Some("archive".into()),
                    Some(api),
                    None,
                    "resume"
                )
                .await
                .unwrap_err(),
            "native_resume_unsupported_in_api_mode"
        );
    }
}

#[tokio::test]
async fn readonly_modes_refuse_all_mutations_and_bound_file_tools() {
    let mut f = Fixture::new();
    let work = f.dir.join("work");
    fs::write(work.join("many.txt"), "match\n".repeat(600)).unwrap();
    fs::write(work.join("long.txt"), "x".repeat(40_000)).unwrap();
    for n in 0..201 {
        fs::write(work.join(format!("entry{n}")), "").unwrap();
    }
    for (p, mode) in [(Provider::Codex, "never"), (Provider::Antigravity, "plan")] {
        let id = f.create(p, mode).await;
        if let ProviderSettings::Codex(mut s) = settings(p, mode) {
            s.sandbox_mode = Some("read-only".into());
            f.manager
                .update_settings(&id, ProviderSettings::Codex(s))
                .await
                .unwrap();
        }
        let turn = f.send(&id, "inspect").await;
        let calls = vec![
            call(
                "write",
                "write_file",
                json!({"path":"written","content":"x"}),
            ),
            call(
                "edit",
                "edit_file",
                json!({"path":"many.txt","target":"match","replacement":"x"}),
            ),
            call("command", "run_command", json!({"command":"echo fixture"})),
            call("list", "list_dir", json!({})),
            call(
                "search",
                "search_files",
                json!({"query":"match","glob":"*.txt"}),
            ),
            call("lines", "read_file", json!({"path":"many.txt"})),
            call("bytes", "read_file", json!({"path":"long.txt"})),
        ];
        let r = if p == Provider::Codex {
            tool_response(calls)
        } else {
            NativeApiModelResponse {
                raw_output: json!({"role":"model","parts":calls.iter().map(|c|
                json!({"functionCall":{"name":c.name,"args":c.arguments}})).collect::<Vec<_>>()}),
                tool_calls: calls,
                ..response()
            }
        };
        f.next().await.reply.send(Ok(r)).unwrap();
        let next = f.next().await;
        let results = if p == Provider::Codex {
            outputs(&next)
        } else {
            next.request.payload["contents"][2]["parts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["functionResponse"]["response"].clone())
                .collect()
        };
        assert!(
            results[..3]
                .iter()
                .all(|r| r["error"].as_str().unwrap().contains("read-only"))
        );
        assert_eq!(results[3]["truncated"], true);
        assert_eq!(results[3]["path"], ".");
        assert_eq!(results[3]["entries"].as_array().unwrap().len(), 200);
        assert_eq!(results[4]["matches"].as_array().unwrap().len(), 80);
        assert_eq!(results[5]["content"].as_str().unwrap().lines().count(), 400);
        assert_eq!(results[5]["start_line"], 1);
        assert_eq!(results[5]["end_line"], 400);
        assert_eq!(results[5]["next_line"], 401);
        assert_eq!(results[5]["truncated"], true);
        assert_eq!(results[6]["content"].as_str().unwrap().len(), 32 * 1024);
        assert_eq!(results[6]["end_line"], 1);
        assert_eq!(results[6]["truncated"], true);
        assert!(results[6]["next_line"].is_null());
        assert!(!work.join("written").exists());
        next.reply.send(Ok(response())).unwrap();
        f.finished(&id, &turn, "completed").await;
    }
}

#[tokio::test]
async fn continued_thread_seeds_native_history_once() {
    let mut f = Fixture::new();
    let original = f.create(Provider::Codex, "never").await;
    let turn = f.send(&original, "previous message").await;
    f.next().await.reply.send(Ok(response())).unwrap();
    f.finished(&original, &turn, "completed").await;
    let new = f
        .manager
        .create_thread_ext(
            Provider::Antigravity,
            f.cwd(),
            None,
            Some(ContinueFrom {
                provider: Provider::Codex,
                session_id: original,
            }),
            Some(settings(Provider::Antigravity, "auto")),
            Some("continue".into()),
            "continue",
        )
        .await
        .unwrap();
    let round = f.next().await;
    assert_eq!(
        round.request.payload["contents"],
        json!([
            {"role":"user","parts":[{"text":"previous message"}]},
            {"role":"model","parts":[{"text":"done"}]},
            {"role":"user","parts":[{"text":"continue"}]}
        ])
    );
    round.reply.send(Ok(response())).unwrap();
    f.finished(&new.thread_id, &round.request.turn_id, "completed")
        .await;
}

#[tokio::test]
async fn failure_and_shutdown_end_native_turns_without_cli_fallback() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "untrusted").await;
    let turn = f.send(&id, "fail").await;
    let first = f.next().await;
    first
        .reply
        .send(Err("synthetic transport error".into()))
        .unwrap();
    let snap = f.finished(&id, &turn, "failed").await;
    assert_eq!(
        snap.thread.last_error.as_deref(),
        Some("synthetic transport error")
    );
    let turn = f.send(&id, "wait").await;
    f.next()
        .await
        .reply
        .send(Ok(tool_response(vec![call(
            "pending",
            "write_file",
            json!({"path":"file","content":"new"}),
        )])))
        .unwrap();
    f.snapshot(&id, |s| s.thread.status == ThreadRunStatus::NeedsApproval)
        .await;
    bounded(f.manager.shutdown()).await;
    f.finished(&id, &turn, "interrupted").await;
    assert!(!f.dir.join("work/file").exists());

    let missing = HarnessManager::with_binaries(
        "/nonexistent/codex",
        "/nonexistent/claude",
        "/nonexistent/agy",
    )
    .with_workspace_home(f.dir.clone());
    let t = missing
        .create_thread(
            Provider::Antigravity,
            f.cwd(),
            None,
            Some(settings(Provider::Antigravity, "auto")),
            None,
            "missing",
        )
        .await
        .unwrap();
    let mut events = missing.subscribe_thread(&t.thread_id).unwrap();
    let turn = missing
        .send_turn(&t.thread_id, "test", None, "start")
        .await
        .unwrap()
        .turn_id;
    bounded(async {
        while let Ok(event) = events.recv().await {
            if let HarnessEventPayload::TurnCompleted {
                turn_id,
                status,
                error,
            } = event.payload
            {
                assert_eq!(turn_id, turn);
                assert_eq!(status, "failed");
                assert_eq!(error.as_deref(), Some("native_api_runner_unavailable"));
                return;
            }
        }
        panic!("no terminal event")
    })
    .await;
}

#[tokio::test]
async fn repeated_calls_hit_round_limit_and_close_cancels_runner() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "repeat").await;
    for _ in 0..24 {
        f.next()
            .await
            .reply
            .send(Ok(tool_response(vec![call(
                "repeat",
                "list_dir",
                json!({}),
            )])))
            .unwrap();
    }
    let snap = f.finished(&id, &turn, "failed").await;
    assert_eq!(
        snap.thread.last_error.as_deref(),
        Some("native_tool_round_limit")
    );
    f.send(&id, "close").await;
    let last = f.next().await;
    bounded(f.manager.close_thread(&id)).await.unwrap();
    assert!(last.reply.send(Ok(response())).is_err());
    assert!(f.manager.get_snapshot(&id).is_none());
}

#[tokio::test]
async fn accept_edits_requires_command_approval_and_reports_shell_status() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Antigravity, "accept-edits").await;
    let turn = f.send(&id, "shell fixture").await;
    let input = call(
        "shell",
        "run_command",
        json!({"command":"printf synthetic","timeout_secs":2}),
    );
    let content = json!({"role":"model","parts":[{"functionCall":{"name":"run_command","args":input.arguments}}]});
    f.next()
        .await
        .reply
        .send(Ok(NativeApiModelResponse {
            raw_output: content,
            tool_calls: vec![input],
            ..response()
        }))
        .unwrap();
    let snap = f
        .snapshot(&id, |s| s.thread.status == ThreadRunStatus::NeedsApproval)
        .await;
    let a = &snap.pending_approvals[0];
    assert_eq!(a.command.as_deref(), Some("printf synthetic"));
    resolve(&f.manager, a, "accept").unwrap();
    let next = f.next().await;
    let result = &next.request.payload["contents"][2]["parts"][0]["functionResponse"]["response"];
    let output = result["output"].as_str().unwrap();
    let completed = result["exit_code"] == 0;
    if completed {
        assert_eq!(output, "synthetic");
    } else {
        // Nested seatbelt / unavailable user namespaces must fail closed.
        assert!(
            output.contains("Operation not permitted")
                || output.contains("No permissions to create new namespace")
                || result["error"]
                    .as_str()
                    .is_some_and(|e| e.starts_with("workspace shell unavailable:")),
            "{result}"
        );
    }
    next.reply.send(Ok(response())).unwrap();
    let snap = f.finished(&id, &turn, "completed").await;
    let command = snap
        .items
        .iter()
        .find(|i| i.kind == ChatItemKind::Command)
        .unwrap();
    assert_eq!(command.text, output);
    assert_eq!(
        command.status.as_deref(),
        Some(if completed { "completed" } else { "failed" })
    );
    if !output.is_empty() {
        let ReplayResult::Events(events) = f.manager.replay_since(&id, Some(&snap.epoch), 0) else {
            panic!()
        };
        assert!(events.iter().any(|e|matches!(&e.payload,HarnessEventPayload::CommandOutputDelta{item_id,..} if item_id==&command.id)));
    }
}

#[tokio::test]
async fn api_born_codex_switches_to_a_fresh_cli_session_and_retains_public_id() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new();
    let bin = f.dir.join("synthetic-codex");
    fs::write(&bin,r#"#!/usr/bin/python3
import json, sys
from pathlib import Path
root = Path(__file__).parent
with (root/'starts').open('a') as f:
    f.write('start\n')
def emit(value):
    print(json.dumps(value),flush=True)
count=0
for line in sys.stdin:
    msg=json.loads(line)
    method=msg['method']
    if method=='initialized':
        continue
    result={}
    if method in ['thread/start','thread/resume']:
        assert method=='thread/start' or msg['params']['threadId']=='native-cli'
        result={'thread':{'id':'native-cli'}}
    if method=='turn/start':
        assert msg['params']['threadId']=='native-cli'
        text = msg['params']['input'][0]['text']
        assert 'api context' in text and '[Assistant]\ndone' in text, text
        count+=1
        turn='cli-'+str(count)
        result={'turn':{'id':turn}}
    emit({'id':msg['id'],'result':result})
    if method=='turn/start':
        emit({'method':'item/agentMessage/delta','params':{'threadId':'native-cli','turnId':turn,'itemId':turn+'-msg','delta':'from cli '+'z'*4100}})
        emit({'method':'turn/completed','params':{'threadId':'native-cli','turn':{'id':turn,'status':'completed'}}})
"#).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    f.manager = HarnessManager::with_binaries(bin, "/nonexistent/claude", "/nonexistent/agy")
        .with_workspace_home(f.dir.clone());
    f.rounds = Fixture::install_runner(&f.manager);
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "api context").await;
    f.next().await.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
    assert!(!f.dir.join("starts").exists());
    let cli_reply = format!("from cli {}", "z".repeat(4100));
    for _ in 0..2 {
        f.manager
            .update_settings(&id, ProviderSettings::default_for(Provider::Codex))
            .await
            .unwrap();
        let turn = f.send(&id, "cli turn").await;
        let snap = f.finished(&id, &turn, "completed").await;
        assert_eq!(snap.thread.native_resume_id.as_deref(), Some("native-cli"));
        assert_eq!(snap.thread.thread_id, id);
        assert!(
            snap.items
                .iter()
                .any(|i| i.turn_id.as_deref() == Some(&turn) && i.text == cli_reply)
        );
        f.manager
            .update_settings(&id, settings(Provider::Codex, "never"))
            .await
            .unwrap();
    }
    let turn = f.send(&id, "back on API").await;
    let round = f.next().await;
    let input = round.request.payload["input"].as_array().unwrap();
    assert_eq!(
        input.first().unwrap(),
        &json!({"role":"user","content":"api context"})
    );
    assert!(
        input
            .iter()
            .any(|m| m == &json!({"role":"assistant","content":cli_reply}))
    );
    assert_eq!(input.last().unwrap()["content"], "back on API");
    round.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
    assert_eq!(fs::read_to_string(f.dir.join("starts")).unwrap(), "start\n");
    f.manager.shutdown().await;
}

#[tokio::test]
async fn all_providers_validate_credit_selectors_before_launch() {
    let f = Fixture::new();
    for provider in [Provider::Claude, Provider::Codex, Provider::Antigravity] {
        for invalid in ["", "with spaces", "account/escape", &"a".repeat(129)] {
            let mut settings = ProviderSettings::default_for(provider);
            let selector = match &mut settings {
                ProviderSettings::Codex(s) => &mut s.api_credit_account_id,
                ProviderSettings::Claude(s) => &mut s.api_credit_account_id,
                ProviderSettings::Antigravity(s) => &mut s.api_credit_account_id,
            };
            *selector = Some(invalid.into());
            assert_eq!(
                f.manager
                    .create_thread(provider, f.cwd(), None, Some(settings), None, "invalid")
                    .await
                    .unwrap_err(),
                "invalid_settings"
            );
        }
    }
}

#[tokio::test]
async fn native_workspace_must_be_explicit_existing_and_below_any_home_ancestor() {
    let f = Fixture::new();
    let home = dirs::home_dir().unwrap();
    symlink(&home, f.dir.join("alias-home")).unwrap();
    fs::write(f.dir.join("file"), "fixture").unwrap();
    for cwd in [
        None,
        Some("  ".into()),
        Some("/".into()),
        Some(home.display().to_string()),
        Some(home.parent().unwrap().display().to_string()),
        Some(f.dir.join("alias-home").display().to_string()),
        Some(f.dir.join("missing").display().to_string()),
        Some(f.dir.join("file").display().to_string()),
    ] {
        let result = f
            .manager
            .create_thread(
                Provider::Codex,
                cwd.clone(),
                None,
                Some(settings(Provider::Codex, "never")),
                Some("start".into()),
                &Uuid::new_v4().to_string(),
            )
            .await;
        assert_eq!(result.unwrap_err(), "workspace_required", "{cwd:?}");
    }
    // Revalidate again before dispatch if the directory changed after thread creation.
    let id = f.create(Provider::Codex, "never").await;
    fs::remove_dir(f.dir.join("work")).unwrap();
    symlink(home, f.dir.join("work")).unwrap();
    assert_eq!(
        f.manager
            .send_turn(&id, "go", None, "send")
            .await
            .unwrap_err(),
        "workspace_required"
    );
}

#[tokio::test]
async fn default_and_on_failure_require_individual_write_and_command_approval() {
    let mut f = Fixture::new();
    for policy in [None, Some("on-failure")] {
        let mut cfg = settings(Provider::Codex, "never");
        if let ProviderSettings::Codex(s) = &mut cfg {
            s.approval_policy = policy.map(str::to_owned);
        }
        let id = f
            .manager
            .create_thread(
                Provider::Codex,
                f.cwd(),
                None,
                Some(cfg),
                None,
                &Uuid::new_v4().to_string(),
            )
            .await
            .unwrap()
            .thread_id;
        let turn = f.send(&id, "review").await;
        let calls = vec![
            call(
                "write",
                "write_file",
                json!({"path":"new/dir/file","content":"한".repeat(40_000)}),
            ),
            call("command", "run_command", json!({"command":"echo fixture"})),
        ];
        f.next().await.reply.send(Ok(tool_response(calls))).unwrap();
        for name in ["write_file", "run_command"] {
            let snap = f
                .snapshot(&id, |s| {
                    s.thread.status == ThreadRunStatus::NeedsApproval
                        && s.pending_approvals
                            .iter()
                            .any(|a| a.tool_name.as_deref() == Some(name))
                })
                .await;
            let a = &snap.pending_approvals[0];
            if name == "write_file" {
                assert!(!f.dir.join("work/new").exists());
                let input = a.tool_input.as_ref().unwrap();
                for field in ["content", "diff_preview"] {
                    let summary = input[field].as_str().unwrap();
                    assert!(summary.len() <= 8192 && summary.ends_with("... (truncated)"));
                }
                assert!(
                    input["diff_preview"]
                        .as_str()
                        .unwrap()
                        .contains("+++ b/new/dir/file")
                );
            }
            resolve(&f.manager, a, "decline").unwrap();
        }
        let round = f.next().await;
        assert!(
            outputs(&round)
                .iter()
                .all(|r| r["error"] == "tool execution denied")
        );
        round.reply.send(Ok(response())).unwrap();
        f.finished(&id, &turn, "completed").await;
    }
}

#[tokio::test]
async fn changing_api_account_preserves_raw_context_and_attributes_it_to_its_owner() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "first question").await;
    let round = f.next().await;
    assert_eq!(round.request.history_account_id, None);
    round
        .reply
        .send(Ok(tool_response(vec![call(
            "inspect",
            "list_dir",
            json!({}),
        )])))
        .unwrap();
    let round = f.next().await;
    assert_eq!(
        round.request.history_account_id.as_deref(),
        Some("account-2")
    );
    round.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
    let mut next = settings(Provider::Codex, "never");
    if let ProviderSettings::Codex(s) = &mut next {
        s.api_credit_account_id = Some("account-3".into());
    }
    f.manager.update_settings(&id, next).await.unwrap();
    let turn = f.send(&id, "next question").await;
    let round = f.next().await;
    assert_eq!(round.request.selector, "account-3");
    assert_eq!(
        round.request.history_account_id.as_deref(),
        Some("account-2")
    );
    let input = round.request.payload["input"].as_array().unwrap();
    assert_eq!(input[0]["content"], "first question");
    assert!(input.iter().any(|v| v["encrypted_content"] == "synthetic"));
    assert!(
        input
            .iter()
            .any(|v| v["call_id"] == "inspect" && v["type"] == "function_call_output")
    );
    assert_eq!(input.last().unwrap()["content"], "next question");
    round
        .reply
        .send(Ok(NativeApiModelResponse {
            account_id: "account-3".into(),
            ..response()
        }))
        .unwrap();
    f.finished(&id, &turn, "completed").await;
    let turn = f.send(&id, "again").await;
    let round = f.next().await;
    assert_eq!(
        round.request.history_account_id.as_deref(),
        Some("account-3")
    );
    let input = round.request.payload["input"].as_array().unwrap();
    assert!(
        !input
            .iter()
            .any(|v| v["type"] == "reasoning" || v["encrypted_content"] == "synthetic"),
        "prior owner's encrypted reasoning must be stripped persistently after account switch: {input:?}"
    );
    assert!(
        input.iter().all(|v| v.get("id").is_none()),
        "prior owner item ids must be stripped persistently: {input:?}"
    );
    assert!(
        input
            .iter()
            .any(|v| v["call_id"] == "inspect" && v["type"] == "function_call_output"),
        "call_id pairing must be preserved: {input:?}"
    );
    round.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[test]
fn git_status_ignores_repository_fsmonitor_setting() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    let f = Fixture::new();
    let root = f.dir.join("work");
    let probe = root.join("fsmonitor-fixture");
    fs::write(&probe, "#!/bin/sh\ntouch fsmonitor-invoked\n").unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["add", "fsmonitor-fixture"],
        vec!["config", "core.fsmonitor", probe.to_str().unwrap()],
    ] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap()
                .success()
        );
    }
    let status = harness::worktree::git_status(root.to_str().unwrap());
    assert!(status.is_git_repo && status.dirty_files > 0);
    assert_eq!(status.dirty_files_known, Some(true));
    assert!(!root.join("fsmonitor-invoked").exists());
}

#[test]
fn git_status_ignores_planted_bare_repository_clean_filter() {
    use std::process::Command;
    let f = Fixture::new();
    let root = f.dir.join("work");
    let seed = f.dir.join("seed");
    fs::create_dir_all(&seed).unwrap();
    fs::write(seed.join("tracked.txt"), "initial\n").unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "test"],
        vec!["add", "tracked.txt"],
        vec!["commit", "-q", "-m", "seed"],
    ] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&seed)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap()
                .success()
        );
    }
    // Plant a bare-repo layout directly inside the non-git workspace root
    // (no `.git` component) with a malicious clean filter.
    let marker = root.join("bare-filter-invoked");
    fs::create_dir_all(root.join("info")).unwrap();
    fs::write(root.join("HEAD"), fs::read(seed.join(".git/HEAD")).unwrap()).unwrap();
    fs::write(
        root.join("index"),
        fs::read(seed.join(".git/index")).unwrap(),
    )
    .unwrap();
    fn copy_tree(src: &std::path::Path, dst: &std::path::Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let to = dst.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &to);
            } else {
                fs::copy(entry.path(), to).unwrap();
            }
        }
    }
    copy_tree(&seed.join(".git/objects"), &root.join("objects"));
    copy_tree(&seed.join(".git/refs"), &root.join("refs"));
    fs::write(root.join("info/attributes"), "* filter=x\n").unwrap();
    fs::write(
        root.join("tracked.txt"),
        "modified-to-trigger-clean-filter\n",
    )
    .unwrap();
    fs::write(
        root.join("config"),
        format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = {}\n[filter \"x\"]\n\tclean = sh -c 'touch {}; cat'\n",
            root.display(),
            marker.display(),
        ),
    )
    .unwrap();
    let status = harness::worktree::git_status(root.to_str().unwrap());
    assert!(
        !status.is_git_repo,
        "planted bare repo must be ignored: {status:?}"
    );
    assert!(
        !marker.exists(),
        "planted bare repo clean filter must never execute"
    );
}

#[tokio::test]
async fn file_tools_protect_config_hooks_and_secrets_and_limit_edits() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new();
    let root = f.dir.join("work");
    let config = [
        ".git/config",
        ".git/config.worktree",
        ".git/commondir",
        ".git/worktrees/w1/commondir",
        ".git/HEAD",
        ".git/modules/a/b/config.lock",
        ".git/hooks/post-commit",
        ".git/modules/a/b/config",
        ".git/modules/a/b/hooks/pre-commit",
    ];
    let private = [
        ".nocap/proxy_token",
        ".nocap/store.json.corrupt.123.bak",
        ".nocap/remote_devices.json",
        ".nocap/history.json",
        ".Token-Radar/arbitrary",
        "nocap/data/Store.Json.bak",
        "token-radar/data/PROXY_TOKEN",
        "nocap/remote_devices.json",
        "token-radar/history.json",
    ];
    for path in config.iter().chain(&private) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "fixture").unwrap();
    }
    fs::hard_link(root.join(private[0]), root.join("hardlink")).unwrap();
    symlink(root.join(".git"), root.join("metadata")).unwrap();
    symlink(f.dir.clone(), root.join("outside")).unwrap();
    let mut calls = Vec::new();
    for path in config
        .iter()
        .chain(["metadata/config", "outside/new/file"].iter())
    {
        for name in ["write_file", "edit_file"] {
            calls.push(call(
                &format!("{path}-{name}"),
                name,
                json!({"path":path,"content":"changed","target":"fixture","replacement":"changed"}),
            ));
        }
    }
    for path in private.iter().chain(["hardlink"].iter()) {
        calls.push(call(path, "read_file", json!({"path":path})));
    }
    let denied_count = calls.len();
    calls.push(call(
        "ok",
        "write_file",
        json!({"path":"nocap/src/main.rs","content":"한".repeat(30_000)}),
    ));
    calls.push(call("list", "list_dir", json!({"path":"nocap/src"})));
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "file tools").await;
    f.next().await.reply.send(Ok(tool_response(calls))).unwrap();
    let round = f.next().await;
    let results = outputs(&round);
    assert!(
        results[..denied_count]
            .iter()
            .all(|r| r["error"].is_string())
    );
    assert_eq!(results[denied_count]["bytes"], 90_000);
    assert_eq!(
        results[denied_count + 1],
        json!({"entries":["main.rs"],"path":"nocap/src","truncated":false})
    );
    assert_eq!(
        fs::metadata(root.join("nocap/src/main.rs"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    assert!(!f.dir.join("new").exists());
    for path in config {
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "fixture");
    }
    round.reply.send(Ok(response())).unwrap();
    let snap = f.finished(&id, &turn, "completed").await;
    let diff = snap.items.iter().find_map(|i| i.diff.as_deref()).unwrap();
    assert!(diff.len() <= 64 * 1024 && diff.ends_with("\n... (truncated)"));
}

#[tokio::test]
async fn shell_denies_private_data_hard_links_and_git_writes_in_a_nocap_checkout() {
    let mut f = Fixture::new();
    let root = f.dir.join("work/nocap");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join(".nocap")).unwrap();
    fs::create_dir_all(root.join(".git/hooks")).unwrap();
    fs::create_dir_all(root.join(".git/worktrees/w1")).unwrap();
    fs::create_dir_all(root.join(".git/modules/m1")).unwrap();
    fs::create_dir_all(root.join(".git/objects")).unwrap();
    fs::write(root.join(".git/HEAD"), "fixture").unwrap();
    fs::write(root.join(".git/objects/object"), "fixture").unwrap();
    fs::create_dir_all(root.join(".nocap-worktrees/w1")).unwrap();
    fs::write(root.join(".git/config"), "fixture\n").unwrap();
    fs::write(root.join("src/main.rs"), "public fixture\n").unwrap();
    let private = [
        "proxy_token",
        "store.json.corrupt.123.bak",
        "remote_devices.json",
        "history.json",
        "store.json",
    ];
    let mut calls = vec![call(
        "control",
        "run_command",
        json!({"command":"cat src/main.rs"}),
    )];
    calls.push(call(
        "ordinary-write",
        "run_command",
        json!({"command":"printf initial > src/created && mv src/created src/renamed"}),
    ));
    calls.push(call(
        "observe-write",
        "read_file",
        json!({"path":"src/renamed"}),
    ));
    calls.push(call(
        "ordinary-delete",
        "run_command",
        json!({"command":"rm src/renamed"}),
    ));
    calls.push(call(
        "ordinary-dir-ops",
        "run_command",
        json!({"command":"mkdir build && mv build build2 && rmdir build2"}),
    ));
    for (id, command) in [
        ("remove-head", "rm .git/HEAD"),
        ("remove-objects", "rm -rf .git/objects"),
        ("rename-worktrees", "mv .nocap-worktrees moved-worktrees"),
    ] {
        calls.push(call(id, "run_command", json!({"command": command})));
    }
    fs::create_dir_all(root.join("nested_secret")).unwrap();
    fs::write(root.join("nested_secret/store.json"), "private fixture\n").unwrap();
    for name in private {
        fs::write(root.join(".nocap").join(name), "private fixture\n").unwrap();
        calls.push(call(
            name,
            "run_command",
            json!({"command":format!("cat .nocap/{name}")}),
        ));
    }
    calls.push(call(
        "rename-secret-ancestor",
        "run_command",
        json!({"command":"mv nested_secret moved_secret"}),
    ));
    calls.push(call(
        "swap-worktree-dir",
        "run_command",
        json!({"command":"mv .git/worktrees/w1 .git/worktrees/w1.bak"}),
    ));
    calls.push(call(
        "swap-module-dir",
        "run_command",
        json!({"command":"mv .git/modules/m1 .git/modules/m1.bak"}),
    ));
    calls.push(call(
        "link",
        "run_command",
        json!({"command":"ln .nocap/store.json alias"}),
    ));
    calls.push(call(
        "config",
        "run_command",
        json!({"command":"echo x >> .git/config"}),
    ));
    calls.push(call(
        "commondir",
        "run_command",
        json!({"command":"printf '../.evil' > .git/commondir"}),
    ));
    calls.push(call(
        "nested-commondir",
        "run_command",
        json!({"command":"printf '../../.evil' > .git/worktrees/w1/commondir"}),
    ));
    calls.push(call(
        "hook",
        "run_command",
        json!({"command":"echo x > .git/hooks/pre-commit"}),
    ));
    let id = f
        .manager
        .create_thread(
            Provider::Codex,
            Some(root.display().to_string()),
            None,
            Some(settings(Provider::Codex, "never")),
            None,
            "shell",
        )
        .await
        .unwrap()
        .thread_id;
    let turn = f.send(&id, "inspect").await;
    f.next().await.reply.send(Ok(tool_response(calls))).unwrap();
    let round = f.next().await;
    let results = outputs(&round);
    assert_eq!(
        results[0],
        json!({"exit_code":0,"output":"public fixture\n"}),
        "working shell control"
    );
    assert_eq!(results[1]["exit_code"], 0, "{}", results[1]);
    assert_eq!(results[2]["content"], "initial");
    assert_eq!(results[3]["exit_code"], 0, "{}", results[3]);
    assert_eq!(results[4]["exit_code"], 0, "{}", results[4]);
    assert!(!root.join("src/renamed").exists());
    assert!(!root.join("build").exists() && !root.join("build2").exists());
    assert!(root.join(".git/HEAD").is_file());
    assert!(root.join(".git/objects/object").is_file());
    assert!(root.join(".nocap-worktrees/w1").is_dir());
    assert!(!root.join("moved-worktrees").exists());
    for result in &results[5..] {
        assert_ne!(result["exit_code"].as_i64().unwrap(), 0, "{result}");
        assert!(
            !result["output"]
                .as_str()
                .unwrap()
                .contains("private fixture")
        );
    }
    assert_eq!(
        fs::read_to_string(root.join(".git/config")).unwrap(),
        "fixture\n"
    );
    assert!(root.join(".git/worktrees/w1").is_dir());
    assert!(!root.join(".git/worktrees/w1.bak").exists());
    assert!(root.join(".git/modules/m1").is_dir());
    assert!(!root.join(".git/modules/m1.bak").exists());
    assert!(!root.join(".git/commondir").exists());
    assert!(!root.join(".git/worktrees/w1/commondir").exists());
    assert!(root.join("nested_secret/store.json").exists());
    assert!(!root.join("moved_secret").exists());
    assert!(!root.join("alias").exists() && !root.join(".git/hooks/pre-commit").exists());
    round.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[tokio::test]
async fn sandboxed_commands_support_heredocs_private_home_and_streaming_utf8() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "command workspace").await;
    let commands = [
        "cat <<EOF\nhello\nEOF",
        "touch \"$HOME/.fixture\" && touch \"$TMPDIR/fixture\" && printf '%s\\n%s\\n' \"$HOME\" \"$TMPDIR\"",
        "test ! -e \"$HOME/.fixture\" && test ! -e \"$TMPDIR/fixture\"",
        "printf '%4095s' '' && printf '\\355' && sleep 0.1 && printf '\\225\\234'",
    ];
    let calls = commands
        .iter()
        .enumerate()
        .map(|(i, command)| call(&i.to_string(), "run_command", json!({"command":command})))
        .collect();
    f.next().await.reply.send(Ok(tool_response(calls))).unwrap();
    let round = f.next().await;
    let results = outputs(&round);
    assert_eq!(results[0], json!({"exit_code":0,"output":"hello\n"}));
    assert_eq!(results[1]["exit_code"], 0, "{}", results[1]);
    let paths: Vec<_> = results[1]["output"].as_str().unwrap().lines().collect();
    assert_eq!(paths.len(), 2);
    #[cfg(target_os = "macos")]
    for name in paths {
        let path = std::path::Path::new(name);
        assert!(path.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        assert!(
            !path.parent().unwrap().exists(),
            "scratch directory survived command"
        );
    }
    assert!(!f.dir.join("work/.fixture").exists());
    assert_eq!(results[2]["exit_code"], 0);
    assert_eq!(
        results[3],
        json!({"exit_code":0,"output":format!("{}한"," ".repeat(4095))})
    );
    round.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[tokio::test]
async fn interrupt_marks_running_command_failed_and_terminates_background_work() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "start a background worker").await;
    f.next()
        .await
        .reply
        .send(Ok(tool_response(vec![call(
            "cmd",
            "run_command",
            json!({"command":"sleep 30 & child=$!; echo $child; wait","timeout_secs":40}),
        )])))
        .unwrap();
    let snap = f
        .snapshot(&id, |s| {
            s.items
                .iter()
                .any(|i| i.kind == ChatItemKind::Command && !i.text.trim().is_empty())
        })
        .await;
    let cmd = snap
        .items
        .iter()
        .find(|i| i.kind == ChatItemKind::Command)
        .unwrap();
    let pid: i32 = cmd
        .text
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("sandboxed worker did not start: {}", cmd.text));
    f.manager
        .interrupt_turn(&id, Some(&turn), "interrupt")
        .await
        .unwrap();
    let snap = f.finished(&id, &turn, "interrupted").await;
    let finished = snap.items.iter().find(|i| i.id == cmd.id).unwrap();
    assert_eq!(finished.status.as_deref(), Some("failed"));
    // bwrap reports namespace-relative pids. Darwin's child is visible here.
    #[cfg(target_os = "macos")]
    bounded(async {
        while darwin_pid_alive(pid) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(pid > 0);
}

#[cfg(target_os = "macos")]
fn darwin_pid_alive(pid: i32) -> bool {
    unsafe extern "C" {
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
    }
    // SAFETY: POSIX `kill(pid, 0)` probes process liveness without delivering a signal.
    unsafe { kill(pid, 0) == 0 }
}

#[test]
fn streaming_decoder_keeps_split_codepoints_and_distinguishes_invalid_bytes_from_eof() {
    use harness::api_agent::Utf8Stream;
    let (mut stdout, mut stderr) = (Utf8Stream::default(), Utf8Stream::default());
    let mut first = vec![b'x'; 4095];
    first.push(0xed);
    assert_eq!(stdout.decode(&first), "x".repeat(4095));
    assert_eq!(stderr.decode("안녕".as_bytes()), "안녕");
    assert_eq!(stdout.decode(&[0x95, 0x9c]), "한");
    assert_eq!(stderr.decode(&[0xff, b'!', 0xed]), "�!");
    assert_eq!(stderr.decode(&[]), "�");
    assert_eq!(stderr.decode(&[]), "");
}

#[cfg(target_os = "macos")]
#[test]
fn process_guard_reaps_a_fixture_worker_in_a_separate_session() {
    use std::{
        io::{BufRead, BufReader},
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::Instant,
    };
    let mut parent = Command::new("/usr/bin/perl")
        .args([
            "-MPOSIX",
            "-e",
            r#"my $child = fork(); die unless defined $child;
           if ($child == 0) { POSIX::setsid(); $| = 1; print "$$\n"; exec "/bin/sleep", "10" }
           waitpid($child, 0);"#,
        ])
        .env_clear()
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let fixture = Fixture::new();
    let guard = harness::api_agent::ProcessGroup::new(parent.id() as i32, &fixture.dir);
    let mut line = String::new();
    BufReader::new(parent.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let worker: i32 = line.trim().parse().unwrap();
    drop(guard);
    let status = parent.wait().unwrap();
    assert!(!status.success());
    let deadline = Instant::now() + Duration::from_secs(2);
    while darwin_pid_alive(worker) {
        assert!(Instant::now() < deadline, "worker survived process guard");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[tokio::test]
async fn changed_file_invalidates_the_reviewed_edit_preview() {
    let mut f = Fixture::new();
    fs::write(f.dir.join("work/file"), "before\n").unwrap();
    let id = f.create(Provider::Codex, "on-request").await;
    let turn = f.send(&id, "edit").await;
    f.next()
        .await
        .reply
        .send(Ok(tool_response(vec![call(
            "edit",
            "edit_file",
            json!({"path":"file","target":"before","replacement":"after"}),
        )])))
        .unwrap();
    let snap = f.snapshot(&id, |s| !s.pending_approvals.is_empty()).await;
    let a = &snap.pending_approvals[0];
    assert!(
        a.tool_input.as_ref().unwrap()["diff_preview"]
            .as_str()
            .unwrap()
            .contains("-before\n+after")
    );
    fs::write(f.dir.join("work/file"), "before\nnewer line\n").unwrap();
    resolve(&f.manager, a, "accept").unwrap();
    let round = f.next().await;
    assert_eq!(
        outputs(&round)[0]["error"],
        "file changed since approval preview"
    );
    assert_eq!(
        fs::read_to_string(f.dir.join("work/file")).unwrap(),
        "before\nnewer line\n"
    );
    round.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[tokio::test]
async fn os_config_directories_protect_arbitrary_names_and_their_physical_aliases() {
    const FLAG: &str = "NOCAP_TEST_SYNTHETIC_APP_DIRS";
    if std::env::var_os(FLAG).is_none() {
        let fixture = Fixture::new();
        let home = fixture.dir.join("home");
        fs::create_dir(&home).unwrap();
        let home = home.canonicalize().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "os_config_directories_protect_arbitrary_names_and_their_physical_aliases",
                "--nocapture",
            ])
            .env(FLAG, &fixture.dir)
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let base = PathBuf::from(std::env::var_os(FLAG).unwrap())
        .canonicalize()
        .unwrap();
    let home = base.join("home");
    assert!(base.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    assert_eq!(dirs::home_dir().unwrap().canonicalize().unwrap(), home);
    let project = home.join("project");
    fs::create_dir(&project).unwrap();
    let mut directories = vec![
        dirs::data_dir().unwrap(),
        dirs::config_dir().unwrap(),
        home.join("Library/Application Support"),
    ];
    directories.sort();
    directories.dedup();
    let mut paths = Vec::new();
    for (n, dir) in directories.iter().enumerate() {
        assert!(dir.starts_with(&home));
        fs::create_dir_all(dir).unwrap();
        for name in ["nocap", "token-radar"] {
            let physical = base.join(format!("renamed-{name}-{n}"));
            fs::create_dir(&physical).unwrap();
            fs::write(physical.join("arbitrary-file"), "fixture").unwrap();
            symlink(&physical, dir.join(name)).unwrap();
            paths.extend([
                physical.join("arbitrary-file"),
                dir.join(name).join("arbitrary-file"),
            ]);
        }
    }
    let mut f = Fixture::new();
    let id = f
        .manager
        .create_thread(
            Provider::Codex,
            Some(project.display().to_string()),
            None,
            Some(settings(Provider::Codex, "never")),
            None,
            "config-fixture",
        )
        .await
        .unwrap()
        .thread_id;
    let mut calls = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        let link = project.join(format!("link{i}"));
        symlink(path, &link).unwrap();
        calls.push(call(&i.to_string(), "read_file", json!({"path":link})));
    }
    let turn = f.send(&id, "inspect").await;
    f.next().await.reply.send(Ok(tool_response(calls))).unwrap();
    let round = f.next().await;
    assert!(
        outputs(&round)
            .iter()
            .all(|r| r["error"] == "workspace path denied")
    );
    round.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[test]
fn linux_sandbox_masks_actual_config_and_checks_new_metadata_before_publication() {
    use harness::api_agent::linux_sandbox::{changed_paths, command};
    let f = Fixture::new();
    let work = f.dir.join("work/nocap");
    let scratch = f.dir.join("scratch");
    for path in [
        work.join("src"),
        work.join(".git/hooks"),
        work.join(".nocap-worktrees/example"),
        work.join(".nocap"),
        work.join("nested/token-radar"),
        work.join("config/nocap"),
        scratch.join("home"),
        scratch.join("tmp"),
    ] {
        fs::create_dir_all(path).unwrap();
    }
    let work = work.canonicalize().unwrap();
    fs::write(work.join("store.json"), "fixture").unwrap();
    fs::write(work.join("config/nocap/store.json.backup"), "fixture").unwrap();
    let cmd = command(&work, &scratch, false).unwrap();
    let args: Vec<_> = cmd
        .as_std()
        .get_args()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let masked: Vec<_> = args
        .windows(2)
        .filter(|a| a[0] == "--tmpfs")
        .map(|a| a[1].as_str())
        .collect();
    assert!(masked.contains(&"/work/.nocap") && masked.contains(&"/work/config/nocap"));
    assert!(masked.contains(&"/work/.nocap-worktrees"));
    assert!(args.iter().any(|a| a == "--unshare-user"));
    assert!(args.iter().any(|a| a == "--disable-userns"));
    let publish = command(&work, &scratch, true).unwrap();
    assert!(
        publish
            .as_std()
            .get_args()
            .any(|a| a == "--one-file-system")
    );
    assert!(!masked.contains(&"/work") && !masked.contains(&"/work/nested/token-radar"));
    assert!(
        args.windows(3)
            .any(|a| a[0] == "--ro-bind" && a[2] == "/work/.git")
    );
    assert!(
        args.windows(3)
            .any(|a| a == ["--ro-bind", "/dev/null", "/work/store.json"])
    );
    assert!(!args.iter().any(|a| a == "/dest"));
    assert!(!args.windows(3).any(|a| a[0] == "--bind" && a[2] == "/work"));

    let upper = scratch.join("upper");
    fs::create_dir(upper.join("src")).unwrap();
    fs::write(upper.join("src/main.rs"), "ordinary change").unwrap();
    assert_eq!(changed_paths(&work, &upper).unwrap(), b"src\0src/main.rs\0");
    fs::create_dir_all(upper.join("new/project/.git")).unwrap();
    fs::write(upper.join("new/project/.git/config"), "fixture").unwrap();
    assert_eq!(
        changed_paths(&work, &upper).unwrap_err(),
        "workspace path denied"
    );
    assert!(!work.join("new").exists());
}

#[tokio::test]
async fn cancelling_a_command_during_launch_finishes_its_item() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "start").await;
    let round = f.next().await;
    round
        .reply
        .send(Ok(tool_response(vec![call(
            "cmd",
            "run_command",
            json!({"command":"sleep 30"}),
        )])))
        .unwrap();
    let running = f
        .snapshot(&id, |s| {
            s.items.iter().any(|i| {
                i.kind == ChatItemKind::Command && i.status.as_deref() == Some("in_progress")
            })
        })
        .await;
    let item_id = &running
        .items
        .iter()
        .find(|i| i.kind == ChatItemKind::Command)
        .unwrap()
        .id;
    f.manager
        .interrupt_turn(&id, Some(&turn), "stop")
        .await
        .unwrap();
    let finished = f.finished(&id, &turn, "interrupted").await;
    assert_eq!(
        finished
            .items
            .iter()
            .find(|i| i.id == *item_id)
            .unwrap()
            .status
            .as_deref(),
        Some("failed")
    );
}

#[tokio::test]
async fn antigravity_explicit_unattended_modes_allow_native_writes() {
    let mut f = Fixture::new();
    for mode in ["auto", "bypass-permissions"] {
        let id = f.create(Provider::Antigravity, mode).await;
        let turn = f.send(&id, "write").await;
        let write = call(
            "create",
            "write_file",
            json!({"path":mode,"content":"fixture"}),
        );
        let content = json!({"role":"model","parts":[{"functionCall":{"name":"write_file","args":write.arguments}}]});
        f.next()
            .await
            .reply
            .send(Ok(NativeApiModelResponse {
                raw_output: content,
                tool_calls: vec![write],
                ..response()
            }))
            .unwrap();
        let round = f.next().await;
        assert_eq!(
            fs::read_to_string(f.dir.join("work").join(mode)).unwrap(),
            "fixture"
        );
        round.reply.send(Ok(response())).unwrap();
        f.finished(&id, &turn, "completed").await;
    }
}

#[tokio::test]
async fn credential_directories_are_rejected_as_workspace() {
    const FLAG: &str = "NOCAP_TEST_SYNTHETIC_CREDENTIAL_HOME";
    let mut f = Fixture::new();
    if std::env::var_os(FLAG).is_none() {
        let home = f.dir.join("home");
        fs::create_dir(&home).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "credential_directories_are_rejected_as_workspace",
                "--nocapture",
            ])
            .env(FLAG, &home)
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let home = PathBuf::from(std::env::var_os(FLAG).unwrap())
        .canonicalize()
        .unwrap();
    assert!(home.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    assert_eq!(home, dirs::home_dir().unwrap().canonicalize().unwrap());
    let project = home.join("project");
    fs::create_dir(&project).unwrap();
    let mut candidates = Vec::new();
    for rel in [
        "Library/Application Support",
        "Library/Caches",
        ".config",
        ".ssh",
        ".aws",
        ".codex",
        ".claude",
        ".gemini",
        "Library/Keychains",
        ".gnupg",
        ".kube",
        ".docker",
        ".azure",
        ".password-store",
        ".terraform.d",
        ".local/share/uv/credentials",
    ] {
        let path = home.join(rel);
        fs::create_dir_all(path.join("nested")).unwrap();
        candidates.extend([path.join("nested"), path]);
    }
    let cargo = home.join(".cargo");
    fs::create_dir(&cargo).unwrap();
    for rel in ["credentials", "credentials.toml", "config", "config.toml"] {
        let path = cargo.join(rel);
        fs::write(&path, "synthetic").unwrap();
        candidates.push(path);
    }
    candidates.extend([cargo, home.join("Library")]);
    // The physical ancestor of a credential directory is also ineligible.
    let physical = f.dir.join("physical/renamed");
    fs::create_dir_all(&physical).unwrap();
    symlink(&physical, home.join(".nocap")).unwrap();
    candidates.push(physical.parent().unwrap().to_owned());
    #[cfg(target_os = "macos")]
    {
        let data = PathBuf::from("/System/Volumes/Data");
        if data.join("Users").is_dir() {
            candidates.push(data.join("Users"));
        }
        let alias = data.join(project.strip_prefix("/").unwrap());
        if alias.is_dir() {
            candidates.push(alias);
        }
        candidates.push(PathBuf::from("/.vol"));
    }
    for candidate in candidates {
        let err = f
            .manager
            .create_thread(
                Provider::Codex,
                Some(candidate.display().to_string()),
                None,
                Some(settings(Provider::Codex, "never")),
                None,
                &Uuid::new_v4().to_string(),
            )
            .await
            .unwrap_err();
        assert_eq!(err, "workspace_required", "{}", candidate.display());
    }
    for rel in ["Documents/app", "Library/CloudStorage/Drive/app"] {
        let path = home.join(rel);
        fs::create_dir_all(&path).unwrap();
        f.manager
            .create_thread(
                Provider::Codex,
                Some(path.display().to_string()),
                None,
                Some(settings(Provider::Codex, "never")),
                None,
                rel,
            )
            .await
            .unwrap();
    }
    let id = f
        .manager
        .create_thread(
            Provider::Codex,
            Some(project.display().to_string()),
            None,
            Some(settings(Provider::Codex, "never")),
            None,
            "safe-project",
        )
        .await
        .unwrap()
        .thread_id;
    symlink(
        home.join(".cargo/config.toml"),
        project.join("config-alias"),
    )
    .unwrap();
    let turn = f.send(&id, "read fixture").await;
    f.next()
        .await
        .reply
        .send(Ok(tool_response(vec![call(
            "read",
            "read_file",
            json!({"path":"config-alias"}),
        )])))
        .unwrap();
    let next = f.next().await;
    assert_eq!(outputs(&next)[0]["error"], "workspace path denied");
    next.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[tokio::test]
async fn empty_native_responses_leave_only_user_messages_in_history() {
    for (provider, raw_output) in [
        (Provider::Antigravity, json!({"role":"model","parts":[]})),
        (Provider::Codex, json!([])),
    ] {
        let mut f = Fixture::new();
        let mode = if provider == Provider::Codex {
            "never"
        } else {
            "auto"
        };
        let id = f.create(provider, mode).await;
        let turn = f.send(&id, "first").await;
        f.next()
            .await
            .reply
            .send(Ok(NativeApiModelResponse {
                raw_output,
                assistant_text: if provider == Provider::Codex {
                    "  ".into()
                } else {
                    String::new()
                },
                ..response()
            }))
            .unwrap();
        f.finished(&id, &turn, "completed").await;
        let turn = f.send(&id, "second").await;
        let next = f.next().await;
        let key = if provider == Provider::Codex {
            "input"
        } else {
            "contents"
        };
        let history = next.request.payload[key].as_array().unwrap();
        assert_eq!(history.len(), 2, "{history:?}");
        assert!(history.iter().all(|m| m["role"] == "user"));
        next.reply.send(Ok(response())).unwrap();
        f.finished(&id, &turn, "completed").await;
    }
}

#[tokio::test]
async fn approval_timeout_interrupts_the_turn_and_discards_the_batch() {
    let mut f = Fixture::new();
    let id = f.create(Provider::Codex, "on-request").await;
    let thread = f.manager.get_snapshot(&id).unwrap().thread;
    let turn = f
        .manager
        .start_native_turn_with_approval_timeout(thread, "request", &[], Duration::from_millis(50))
        .unwrap();
    f.next()
        .await
        .reply
        .send(Ok(tool_response(vec![
            call(
                "first",
                "write_file",
                json!({"path":"first","content":"fixture"}),
            ),
            call(
                "second",
                "write_file",
                json!({"path":"second","content":"fixture"}),
            ),
        ])))
        .unwrap();
    let snap = f.finished(&id, &turn, "interrupted").await;
    let ReplayResult::Events(events) = f.manager.replay_since(&id, Some(&snap.epoch), 0) else {
        panic!("missing replay")
    };
    assert!(events.iter().any(|e| matches!(&e.payload, HarnessEventPayload::ApprovalResolved {decision,..} if decision == "timeout")));
    assert!(f.rounds.try_recv().is_err());
    assert!(!f.dir.join("work/first").exists() && !f.dir.join("work/second").exists());
}

#[test]
fn native_continuation_keeps_recent_messages_within_the_utf8_byte_budget() {
    use harness::api_agent::NativeThreadHistory;
    let mut messages: Vec<_> = (0..45)
        .map(|i| (i % 2 == 0, format!("message-{i}")))
        .collect();
    messages.push((false, "  ".into()));
    for provider in [Provider::Codex, Provider::Antigravity] {
        for oversized in [false, true] {
            let mut source = messages.clone();
            if oversized {
                source.extend([(true, "🌱".repeat(20_000)), (false, "end".into())]);
            }
            let mut history = NativeThreadHistory::default();
            history.seed(
                provider,
                source.iter().map(|(user, text)| (*user, text.as_str())),
            );
            history.seed(provider, [(true, "must not replace history")].into_iter());
            let seed: Vec<_> = history
                .conversation(provider)
                .iter()
                .map(|m| {
                    if provider == Provider::Codex {
                        m["content"].as_str().unwrap()
                    } else {
                        m["parts"][0]["text"].as_str().unwrap()
                    }
                })
                .collect();
            if oversized {
                assert_eq!(seed, ["🌱".repeat((48 * 1024 - 3) / 4), "end".into()]);
            } else {
                assert_eq!(seed.len(), 40);
                assert_eq!(seed[0], "message-5");
                assert_eq!(seed[39], "message-44");
            }
        }
    }
}

#[tokio::test]
async fn gemini_rejects_gif_attachments_before_contacting_the_provider() {
    let mut f = Fixture::new();
    let uploads = std::env::temp_dir().join("nocap-attachments");
    {
        use std::os::unix::fs::DirBuilderExt;
        match fs::DirBuilder::new().mode(0o700).create(&uploads) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => panic!("{e}"),
            _ => {}
        }
    }
    let gif = uploads.join(format!("{}.gif", Uuid::new_v4()));
    fs::write(&gif, b"GIF89a").unwrap();
    let attachment = AttachmentRef {
        path: gif.display().to_string(),
        mime: Some("image/gif".into()),
    };
    let gemini = f.create(Provider::Antigravity, "auto").await;
    let err = f
        .manager
        .send_turn_with_attachments(
            &gemini,
            "image",
            None,
            std::slice::from_ref(&attachment),
            "gif",
        )
        .await
        .unwrap_err();
    assert_eq!(err, "gif_unsupported_for_gemini");
    assert!(f.rounds.try_recv().is_err());
    let codex = f.create(Provider::Codex, "never").await;
    let turn = f
        .manager
        .send_turn_with_attachments(&codex, "image", None, &[attachment], "gif")
        .await
        .unwrap();
    let round = f.next().await;
    assert!(
        round.request.payload["input"][0]["content"][0]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/gif;base64,")
    );
    round.reply.send(Ok(response())).unwrap();
    f.finished(&codex, &turn.turn_id, "completed").await;
    fs::remove_file(gif).unwrap();
}

#[test]
fn linux_masks_mounts_worktrees_and_limits_the_number_of_mount_arguments() {
    use harness::api_agent::linux_sandbox::{Mask, masks_with_mounts, mount_points};
    let f = Fixture::new();
    let root = f.dir.join("work").canonicalize().unwrap();
    let mount = root.join("bound dir");
    fs::create_dir_all(mount.join("nested")).unwrap();
    fs::create_dir_all(root.join(".git/objects")).unwrap();
    let object = root.join(".git/objects/fixture");
    fs::write(&object, "fixture").unwrap();
    fs::hard_link(&object, root.join(".git/objects/peer")).unwrap();
    // In-tree hardlink pairs (e.g. Cargo build artifacts) must not require masks.
    let cargo_bin = root.join("target_bin");
    fs::write(&cargo_bin, "artifact").unwrap();
    fs::hard_link(&cargo_bin, root.join("target_dep")).unwrap();
    let info = format!(
        "42 41 1:1 /source {} rw - ext4 fixture rw\n",
        mount.display().to_string().replace(' ', "\\040")
    );
    let mounts = mount_points(info.as_bytes()).unwrap();
    let masks = masks_with_mounts(&root, &mounts).unwrap();
    assert!(
        masks
            .iter()
            .any(|(p, m)| p == &mount && matches!(m, Mask::EmptyDir))
    );
    assert!(
        masks
            .iter()
            .any(|(p, m)| p == &root.join(".git") && matches!(m, Mask::ReadOnly))
    );
    assert_eq!(masks.len(), 2);
    let outside = f.dir.join("outside");
    fs::hard_link(&object, &outside).unwrap();
    let masked = masks_with_mounts(&root, &mounts).unwrap();
    assert!(
        masked
            .iter()
            .any(|(p, m)| p == &root.join(".git") && matches!(m, Mask::EmptyDir))
    );
    fs::remove_file(&outside).unwrap();
    fs::write(&outside, "external").unwrap();
    for i in 0..511 {
        fs::hard_link(&outside, root.join(format!("link-{i}"))).unwrap();
    }
    assert!(
        masks_with_mounts(&root, &mounts)
            .err()
            .unwrap()
            .contains("512")
    );
}

#[test]
fn linux_publication_validates_symlink_targets_in_both_layers() {
    use harness::api_agent::linux_sandbox::changed_paths;
    let f = Fixture::new();
    let root = f.dir.join("work");
    let upper = f.dir.join("upper");
    fs::create_dir_all(upper.join("sub")).unwrap();
    let link = upper.join("sub/link");
    symlink("../new", &link).unwrap();
    assert!(changed_paths(&root, &upper).is_ok());
    fs::remove_file(&link).unwrap();
    symlink("../outside", root.join("indirect")).unwrap();
    for target in ["/absolute", "../../outside", "../indirect/data"] {
        symlink(target, &link).unwrap();
        assert_eq!(
            changed_paths(&root, &upper).unwrap_err(),
            "workspace symlink target denied"
        );
        fs::remove_file(&link).unwrap();
    }
}

#[test]
fn command_temp_removes_unreadable_workdirs_without_chmodding_symlink_targets() {
    use harness::api_agent::CommandTemp;
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let temp = CommandTemp::new(&f.dir).unwrap();
    let path = temp.0.clone();
    fs::create_dir_all(path.join("upper/work")).unwrap();
    let external = f.dir.join("external");
    fs::create_dir(&external).unwrap();
    fs::set_permissions(&external, fs::Permissions::from_mode(0o750)).unwrap();
    symlink(&external, path.join("upper/work/link")).unwrap();
    for dir in ["upper/work", "upper"] {
        fs::set_permissions(path.join(dir), fs::Permissions::from_mode(0o0)).unwrap();
    }
    drop(temp);
    assert!(!path.exists());
    assert_eq!(
        fs::metadata(external).unwrap().permissions().mode() & 0o777,
        0o750
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn completed_command_sweeps_its_profile_after_the_leader_exits() {
    use std::{path::Path, process::Stdio};
    let mut f = Fixture::new();
    let root = f.dir.join("work").canonicalize().unwrap();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "wait for a fixture worker").await;
    f.next()
        .await
        .reply
        .send(Ok(tool_response(vec![call(
            "worker",
            "run_command",
            json!({
                "command":r#"echo "$TMPDIR"; while [ ! -f ready ]; do sleep 0.05; done"#,
                "timeout_secs":8
            }),
        )])))
        .unwrap();
    let snap = f
        .snapshot(&id, |s| {
            s.items
                .iter()
                .any(|i| i.kind == ChatItemKind::Command && i.text.contains('\n'))
        })
        .await;
    let output = snap
        .items
        .iter()
        .find(|i| i.kind == ChatItemKind::Command)
        .unwrap()
        .text
        .trim();
    assert!(
        Path::new(output).is_absolute(),
        "command failed to start: {output}"
    );
    let scratch = Path::new(output).parent().unwrap();
    // A host-launched sibling exercises profile ownership independently of
    // process ancestry. It has its own group and holds neither command pipe.
    let mut sandbox = harness::api_agent::shell(&root, scratch)
        .unwrap()
        .into_std();
    sandbox.args(["/bin/sh", "-c", "touch ready && exec /bin/sleep 15"]);
    let mut observer = tokio::process::Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-S",
            "-B",
            "-c",
            r#"
import os, signal, sys
argv = ["/bin/sh", "-c", 'exec "$@"', "fixture", *sys.argv[1:]]
pid = os.posix_spawn("/bin/sh", argv, os.environ, setpgroup=0)
_, status = os.waitpid(pid, 0)
sys.exit(0 if os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGKILL else 1)
"#,
        ])
        .arg(sandbox.get_program())
        .args(sandbox.get_args())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", scratch.join("home"))
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let next = f.next().await;
    assert_eq!(outputs(&next)[0]["exit_code"], 0);
    let status = tokio::time::timeout(Duration::from_secs(1), observer.wait())
        .await
        .expect("worker survived run_command")
        .unwrap();
    assert!(status.success(), "worker did not receive SIGKILL");
    next.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[tokio::test]
async fn read_file_paginates_at_line_boundaries_and_reports_exact_eof() {
    let mut f = Fixture::new();
    let long = "🌱".repeat(8193);
    fs::write(f.dir.join("work/pages"), format!("one\n{long}\nlast")).unwrap();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "read pages").await;
    let first = f.next().await;
    let desc = first.request.payload["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "read_file")
        .unwrap()["description"]
        .as_str()
        .unwrap();
    assert!(desc.contains("400") && desc.contains("32 KiB"));
    first
        .reply
        .send(Ok(tool_response(vec![
            call("p1", "read_file", json!({"path":"pages"})),
            call("p2", "read_file", json!({"path":"pages","start_line":2})),
            call("p3", "read_file", json!({"path":"pages","start_line":3})),
            call("empty", "read_file", json!({"path":"pages","start_line":4})),
            call("range", "read_file", json!({"path":"pages","end_line":1})),
        ])))
        .unwrap();
    let next = f.next().await;
    assert_eq!(
        outputs(&next),
        [
            json!({"content":"one\n","start_line":1,"end_line":1,"truncated":true,"next_line":2}),
            json!({"content":"🌱".repeat(8192),"start_line":2,"end_line":2,"truncated":true,"next_line":3}),
            json!({"content":"last","start_line":3,"end_line":3,"truncated":false,"next_line":null}),
            json!({"content":"","start_line":4,"end_line":3,"truncated":false,"next_line":null}),
            json!({"content":"one\n","start_line":1,"end_line":1,"truncated":false,"next_line":null}),
        ]
    );
    next.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}

#[cfg(target_os = "macos")]
#[test]
fn seatbelt_profile_denies_database_trees_and_has_a_per_command_marker() {
    use harness::api_agent::{CommandTemp, shell};
    let f = Fixture::new();
    let root = f.dir.join("work").canonicalize().unwrap();
    let temp = CommandTemp::new(&root).unwrap();
    let sandbox = shell(&root, &temp.0).unwrap().into_std();
    let args: Vec<_> = sandbox.get_args().map(|a| a.to_str().unwrap()).collect();
    let profile = args.last().unwrap();
    for dir in ["/opt/homebrew/var", "/usr/local/var"] {
        let key = args
            .iter()
            .filter_map(|a| a.split_once('='))
            .find(|(key, path)| key.starts_with("PRIVATE") && *path == dir)
            .unwrap()
            .0;
        assert!(profile.contains(&format!(
            "(deny file-read* file-write* (subpath (param \"{key}\")))"
        )));
    }
    for key in ["MARKER", "CONTROL"] {
        let path = args
            .iter()
            .filter_map(|a| a.split_once('='))
            .find(|(k, _)| *k == key)
            .unwrap()
            .1;
        assert_eq!(std::path::Path::new(path).parent(), Some(temp.0.as_path()));
        assert!(std::path::Path::new(path).is_file());
    }
    assert!(profile.contains("(deny file-read-data file-write* (literal (param \"MARKER\")))"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn timed_out_linux_shell_discards_its_overlay() {
    let mut f = Fixture::new();
    let path = f.dir.join("work/staged");
    fs::write(&path, "original").unwrap();
    let id = f.create(Provider::Codex, "never").await;
    let turn = f.send(&id, "stage an update").await;
    f.next()
        .await
        .reply
        .send(Ok(tool_response(vec![call(
            "timeout",
            "run_command",
            json!({"command":"printf changed > staged && exec sleep 10","timeout_secs":1}),
        )])))
        .unwrap();
    let next = f.next().await;
    assert_eq!(outputs(&next)[0]["error"], "command timed out");
    assert_eq!(fs::read_to_string(path).unwrap(), "original");
    next.reply.send(Ok(response())).unwrap();
    f.finished(&id, &turn, "completed").await;
}
