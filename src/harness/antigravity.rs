use super::*;

/// How long a launch waits to learn whether the CLI came up. A healthy start ends
/// the wait with its `init` frame, a failed one by exiting.
const STARTUP_GRACE: Duration = Duration::from_secs(2);

pub(super) const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub(super) const MODES: [&str; 4] = ["default", "plan", "accept-edits", "auto"];

/// Model IDs such as `gemini-4-neon-high` already fix their effort. Offering or
/// passing a second one would let "Neon (High)" run with "low".
fn encodes_effort(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    ["-minimal", "-low", "-medium", "-high", "-xhigh", "-max"]
        .iter()
        .any(|suffix| model.ends_with(suffix))
}

/// A conversation the Antigravity desktop app owns and `agy --conversation` cannot open.
pub(crate) fn is_desktop_only_conversation(resume_id: &str) -> bool {
    dirs::home_dir().is_some_and(|home| desktop_only_under(&home, resume_id))
}
fn desktop_only_under(home: &Path, resume_id: &str) -> bool {
    // The ID becomes a file name, so it must not be able to leave the directory.
    if !valid_resume_id(resume_id) {
        return false;
    }
    let db = |root: &str| {
        home.join(root)
            .join("conversations")
            .join(format!("{resume_id}.db"))
    };
    !db(".gemini/antigravity-cli").is_file() && db(".gemini/antigravity").is_file()
}

/// Everything after the stream-json pair. One `--flag=value` token each: a value can
/// never be parsed as a flag of its own.
fn setting_args(s: &AntigravitySettings, resume: Option<&str>) -> Vec<String> {
    let mut args = vec![];
    if let Some(model) = &s.model {
        args.push(format!("--model={model}"));
    }
    let fixed = s.model.as_deref().is_some_and(encodes_effort);
    if let Some(effort) = s.effort.as_deref().filter(|_| !fixed) {
        args.push(format!("--effort={effort}"));
    }
    if let Some(mode) = s
        .mode
        .as_deref()
        .filter(|m| !m.is_empty() && *m != "default")
    {
        args.push(format!("--mode={mode}"));
    }
    if let Some(resume) = resume {
        args.push(format!("--conversation={resume}"));
    }
    args
}

/// Whether what the CLI printed before exiting says it has no usable credentials.
/// agy 1.5 prints `Auth: unauthenticated (...; run agy login)`.
fn login_required(stderr: &str) -> bool {
    let text = stderr.to_ascii_lowercase();
    [
        "not logged in",
        "log in",
        "logged out",
        "sign in",
        "signed out",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
        || text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| matches!(word, "login" | "unauthenticated" | "unauthorized"))
}

/// A stable code for the one startup failure the user can fix, so clients can
/// localize it. Anything else keeps what the CLI printed.
fn startup_error(stderr: Option<String>) -> String {
    match stderr {
        Some(tail) if login_required(&tail) => "agy_login_required".into(),
        Some(tail) => format!("agy exited during startup: {tail}"),
        None => "agy exited during startup".into(),
    }
}

fn parse_agy_models(output: &str) -> Vec<ModelOption> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.rsplit('\r').next()?.trim();
            // The spinner can leave CSI cursor/erase sequences in front of the first ID.
            let mut row = line;
            while let Some(csi) = row.strip_prefix("\x1b[") {
                let end = csi.find(|c: char| ('@'..='~').contains(&c))?;
                row = csi[end + 1..].trim_start();
            }
            let (id, name) = row.split_once(char::is_whitespace).unwrap_or((row, ""));
            let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
            if !id.bytes().next().is_some_and(alnum)
                || !id.bytes().all(|b| alnum(b) || b"._-".contains(&b))
            {
                return None;
            }
            let name = name.trim();
            Some(ModelOption {
                id: id.into(),
                display_name: if name.is_empty() { id } else { name }.into(),
                description: None,
                default_effort: None,
                supported_efforts: if encodes_effort(id) {
                    vec![]
                } else {
                    EFFORTS.map(String::from).into()
                },
                service_tiers: vec![],
                is_default: false,
            })
        })
        .collect()
}

pub(super) struct AntigravityManager {
    bin: PathBuf,
    models: RwLock<Vec<ModelOption>>,
}
impl AntigravityManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self {
            bin,
            models: RwLock::new(parse_agy_models(
                "gemini-4-neon-high    Gemini 4 Neon (High)\ngemini-4-neon-xhigh    Gemini 4 Neon (XHigh)\ngemini-4-carbon-high    Gemini 4 Carbon (High)\ngemini-4-hydrogen-high    Gemini 4 Hydrogen (High)",
            )),
        }
    }
    pub(super) async fn probe(&self) -> ProviderCapabilities {
        if let Some(bin) = cli_binary(&self.bin) {
            let mut cmd = cli_command(&bin);
            cmd.arg("models")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Ok(Ok(out)) = timeout(Duration::from_secs(5), cmd.output()).await
                && out.status.success()
            {
                let models = parse_agy_models(&String::from_utf8_lossy(&out.stdout));
                if !models.is_empty() {
                    *self.models.write().unwrap() = models;
                }
            }
            let mut cap = capability(Provider::Antigravity, HarnessSurface::AgyStreamJson);
            cap.models = self.models.read().unwrap().clone();
            cap.permission_modes = MODES.map(String::from).into();
            cap.supports_live_settings = true;
            return cap;
        }
        let mut c = unavailable(
            capability(Provider::Antigravity, HarnessSurface::NativeFocusOnly),
            "cli_missing".into(),
        );
        c.install_hint =
            Some("Install Antigravity CLI (`agy`) or use Focus Antigravity App.".into());
        c
    }
    pub(super) async fn launch(
        &self,
        m: &HarnessManager,
        id: &str,
        cwd: Option<&str>,
        resume: Option<&str>,
        s: &AntigravitySettings,
    ) -> Result<()> {
        let mut cmd = cli_command(&cli_binary(&self.bin).ok_or("cli_missing")?);
        cmd.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]);
        if let Some(resume) = resume {
            if !valid_resume_id(resume) {
                return Err("invalid_resume_id".into());
            }
            if is_desktop_only_conversation(resume) {
                return Err("antigravity_desktop_only".into());
            }
        }
        let settings = ProviderSettings::Antigravity(s.clone());
        validate_settings(&settings)?;
        m.authorize_settings(None, &settings)?;
        cmd.args(setting_args(s, resume));
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let tid = id.to_owned();
        let (ready, started) = oneshot::channel();
        let mut ready = Some(ready);
        let pipe = Pipe::spawn(cmd, m, Some(id), move |m, p, v| {
            frame(m, p, &tid, &v);
            if v["event"] == "init"
                && let Some(ready) = ready.take()
            {
                let _ = ready.send(());
            }
        })?;
        // agy has no handshake. A process that exits at once (not logged in, unknown
        // flag) would otherwise look like a healthy thread until its first turn.
        let mut stopped = pipe.stop.subscribe();
        let came_up = timeout(STARTUP_GRACE, async {
            tokio::select! {
                biased;
                _ = stopped.wait_for(|stop| *stop) => false,
                init = started => init.is_ok(),
            }
        })
        .await;
        if came_up == Ok(false) {
            pipe.close().await;
            return Err(startup_error(pipe.stderr_tail()));
        }
        Ok(())
    }
}
fn frame(m: &HarnessManager, p: &Pipe, id: &str, v: &Value) {
    let Ok(t) = m.summary(id) else { return };
    if v["event"] == "init" {
        // The frame is bookkeeping, not chat content: `bind` keeps the conversation ID
        // on the thread summary as `native_resume_id`, so nothing is published here.
        if m.bind(id, p, string(v, "conversation_id"))
            && let Some(model) = string(&v["init"], "model")
        {
            m.modify_summary(id, |s| s.model = Some(model));
        }
        return;
    }
    let Some(turn) = t.active_turn_id.as_deref() else {
        return;
    };
    for payload in payloads(turn, v) {
        m.publish_event(id, Some(turn), payload);
    }
}

/// What one stream-json frame adds to the turn it arrived in, in publication order.
fn payloads(turn: &str, v: &Value) -> Vec<Payload> {
    let answer = format!("{turn}:answer");
    let mut out = vec![];
    match v["event"].as_str() {
        Some("step_update") => {
            let step = &v["step_update"];
            let thinking = format!("{turn}:{}:thinking", step["step_index"]);
            let delta = |key| string(step, key).filter(|delta| !delta.is_empty());
            if let Some(delta) = delta("thinking_delta") {
                out.push(Payload::ReasoningDelta {
                    item_id: thinking.clone(),
                    delta,
                });
            }
            if let Some(delta) = delta("text_delta") {
                // Text of a thinking step is reasoning too, not part of the answer.
                let reasoning = step["step_type"].as_str().is_some_and(|kind| {
                    let kind = kind.to_ascii_lowercase();
                    kind.contains("thinking") || kind.contains("reasoning")
                });
                out.push(if reasoning {
                    Payload::ReasoningDelta {
                        item_id: thinking,
                        delta,
                    }
                } else {
                    Payload::TextDelta {
                        item_id: answer,
                        delta,
                    }
                });
            }
            for (key, kind) in [
                ("tool_info", ChatItemKind::ToolCall),
                ("subagent_info", ChatItemKind::Subagent),
            ] {
                if step[key].is_object() {
                    let mut i = item(
                        format!("{turn}:{}:{key}", step["step_index"]),
                        Some(turn),
                        kind,
                        step.clone(),
                    );
                    i.tool_name = string(&step[key], "name").or_else(|| string(step, "tool_name"));
                    i.status = string(step, "state");
                    out.push(Payload::ItemUpserted { item: i });
                }
            }
        }
        Some("result") => {
            let result = &v["result"];
            if let Some(text) = string(result, "response") {
                let mut i = item(answer, Some(turn), ChatItemKind::Message, result.clone());
                i.text = text;
                i.status = string(result, "status");
                out.push(Payload::ItemUpserted { item: i });
            }
            if result["usage"].is_object() {
                out.push(Payload::TokenUsageUpdated {
                    usage: usage(&result["usage"]),
                });
            }
            let status = match result["status"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "success" | "ok" | "completed" => "completed",
                "canceled" | "cancelled" | "interrupted" => "interrupted",
                _ => "failed",
            };
            out.push(Payload::TurnCompleted {
                turn_id: turn.into(),
                status: status.into(),
                error: result.get("error").filter(|e| !e.is_null()).map(|e| {
                    e.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| e.to_string())
                }),
            });
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_models_discards_spinner_and_accepts_bare_ids() {
        let models = parse_agy_models(
            "Fetching available models...\r\n\x1b[2K⠏ Fetching...\r\x1b[2Kgemini-4-neon-high     Gemini 4 Neon (High)  \r\nClaude Header\ninvalid/id   Invalid\nclaude-opus-5-5-high  Claude Opus 5.5 (High)\nv1.2_test",
        );
        let rows: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.display_name.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
                ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
                ("v1.2_test", "v1.2_test"),
            ]
        );
        // Only the bare ID leaves the effort open.
        let efforts: Vec<_> = models.iter().map(|m| m.supported_efforts.len()).collect();
        assert_eq!(efforts, [0, 0, EFFORTS.len()]);
    }

    fn turn_frames() -> Vec<Value> {
        let step = |fields: Value| json!({"event": "step_update", "step_update": fields});
        vec![
            json!({"event": "init", "conversation_id": "agy-native", "init": {"model": "gemini-4-neon-high"}}),
            step(json!({"state": "ACTIVE", "step_index": 1, "thinking_delta": "Weighing "})),
            step(json!({"state": "ACTIVE", "step_index": 1, "thinking_delta": "options"})),
            step(json!({"state": "ACTIVE", "step_index": 1, "thinking_delta": ""})),
            step(
                json!({"state": "ACTIVE", "step_index": 2, "step_type": "THINKING", "text_delta": "Plan first"}),
            ),
            step(
                json!({"state": "ACTIVE", "step_index": 3, "step_type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE", "text_delta": "Done"}),
            ),
            step(json!({"state": "DONE", "step_index": 4, "tool_info": {"name": "Read"}})),
            json!({"event": "result", "result": {"status": "success", "response": "Done"}}),
        ]
    }

    /// Reduces a turn's payloads the way the daemon and both clients do.
    fn replay(frames: &[Value]) -> ThreadSnapshot {
        let snapshot = json!({
            "thread": {
                "thread_id": "t",
                "provider": Provider::Antigravity,
                "title": "",
                "status": ThreadRunStatus::Running,
                "active_turn_id": "turn",
                "settings": ProviderSettings::Antigravity(Default::default()),
                "epoch": "e",
                "last_seq": 0,
                "updated_at": now(),
            },
            "items": [],
            "pending_approvals": [],
            "epoch": "e",
            "seq": 0,
        });
        let mut state =
            OrderedThreadState::from_snapshot(serde_json::from_value(snapshot).unwrap());
        let payloads = frames.iter().flat_map(|frame| payloads("turn", frame));
        for (seq, payload) in payloads.enumerate() {
            let outcome = state.apply_event(HarnessEvent {
                v: PROTOCOL_VERSION,
                epoch: "e".into(),
                seq: seq as u64 + 1,
                thread_id: "t".into(),
                provider: Provider::Antigravity,
                turn_id: Some("turn".into()),
                item_id: None,
                timestamp: now(),
                payload,
            });
            assert_eq!(outcome, ApplyOutcome::Applied(1));
        }
        state.snapshot
    }

    #[test]
    fn init_frame_publishes_no_item_and_a_turn_has_no_artifact() {
        let frames = turn_frames();
        assert!(payloads("turn", &frames[0]).is_empty());
        let items = replay(&frames).items;
        assert!(items.iter().all(|i| i.kind != ChatItemKind::Artifact));
        assert!(items.iter().all(|i| !i.id.starts_with("session:")));
        // Every card has something to show.
        assert!(
            items
                .iter()
                .all(|i| !i.text.is_empty() || i.tool_name.is_some())
        );
    }

    #[test]
    fn thinking_frames_stream_as_reasoning_and_stay_out_of_the_answer() {
        let items = replay(&turn_frames()).items;
        let rows: Vec<_> = items
            .iter()
            .map(|i| (i.id.as_str(), i.kind, i.text.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (
                    "turn:1:thinking",
                    ChatItemKind::Reasoning,
                    "Weighing options"
                ),
                ("turn:2:thinking", ChatItemKind::Reasoning, "Plan first"),
                ("turn:answer", ChatItemKind::Message, "Done"),
                ("turn:4:tool_info", ChatItemKind::ToolCall, ""),
            ]
        );
        // An empty delta opens no card of its own.
        let empty = json!({"event": "step_update", "step_update": {"step_index": 9, "thinking_delta": "", "text_delta": ""}});
        assert!(payloads("turn", &empty).is_empty());
    }

    #[test]
    fn a_model_that_encodes_its_effort_gets_no_effort_flag() {
        for model in [
            "gemini-4-neon-minimal",
            "gemini-4-neon-low",
            "gemini-4-neon-medium",
            "gemini-4-neon-high",
            "gemini-4-neon-xhigh",
            "claude-opus-5-5-max",
        ] {
            assert!(encodes_effort(model), "{model}");
        }
        for model in [
            "gemini-4-neon",
            "fixture-v2",
            "highlander",
            "gemini-4-high-preview",
        ] {
            assert!(!encodes_effort(model), "{model}");
        }
        let args = |model: Option<&str>| {
            setting_args(
                &AntigravitySettings {
                    model: model.map(String::from),
                    effort: Some("low".into()),
                    mode: Some("plan".into()),
                },
                Some("resume"),
            )
        };
        assert_eq!(
            args(Some("gemini-4-neon-high")),
            [
                "--model=gemini-4-neon-high",
                "--mode=plan",
                "--conversation=resume"
            ]
        );
        assert_eq!(
            args(Some("gemini-4-neon")),
            [
                "--model=gemini-4-neon",
                "--effort=low",
                "--mode=plan",
                "--conversation=resume"
            ]
        );
        // The default model is not known here, so the chosen effort still applies.
        assert_eq!(
            args(None),
            ["--effort=low", "--mode=plan", "--conversation=resume"]
        );
        // The built-in list is all suffixed models.
        let fallback = AntigravityManager::new("agy".into());
        assert!(
            fallback
                .models
                .read()
                .unwrap()
                .iter()
                .all(|m| m.supported_efforts.is_empty())
        );
    }

    #[test]
    fn startup_stderr_about_credentials_maps_to_agy_login_required() {
        for stderr in [
            "agy: not logged in, run `agy login`",
            "Auth: unauthenticated (no credentials; run agy login)",
            "Error: UNAUTHENTICATED (401)",
            "Please log in to continue",
            "You are signed out. Sign in with Google first.",
        ] {
            assert_eq!(startup_error(Some(stderr.into())), "agy_login_required");
        }
        // Other failures keep what the CLI printed. A path is not a login prompt.
        for stderr in [
            "unknown flag: --effort",
            "chdir /Users/loginov/blogin: no such file or directory",
        ] {
            assert_eq!(
                startup_error(Some(stderr.into())),
                format!("agy exited during startup: {stderr}")
            );
        }
        assert_eq!(startup_error(None), "agy exited during startup");
    }

    #[test]
    fn desktop_only_means_a_desktop_db_without_a_cli_db() {
        let home = std::env::temp_dir().join(format!("nocap-agy-home-{}", uid()));
        let touch = |root: &str, id: &str| {
            let dir = home.join(root).join("conversations");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{id}.db")), []).unwrap();
        };
        touch(".gemini/antigravity", "desktop");
        touch(".gemini/antigravity", "both");
        touch(".gemini/antigravity-cli", "both");
        touch(".gemini/antigravity-cli", "cli");
        let verdicts = ["desktop", "both", "cli", "unknown", "../desktop"]
            .map(|id| desktop_only_under(&home, id));
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(verdicts, [true, false, false, false, false]);
    }
}
