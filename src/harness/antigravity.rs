use super::*;

/// How long a launch waits to learn whether the CLI came up. A healthy start ends
/// the wait with its `init` frame, a failed one by exiting.
const STARTUP_GRACE: Duration = Duration::from_secs(2);

pub(super) struct AntigravityManager {
    bin: PathBuf,
}
impl AntigravityManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self { bin }
    }
    pub(super) fn probe(&self) -> ProviderCapabilities {
        if cli_binary(&self.bin).is_some() {
            return capability(Provider::Antigravity, HarnessSurface::AgyStreamJson);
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
        if s.effort.is_some() || s.mode.is_some() {
            return Err("unsupported agy effort or mode".into());
        }
        cmd.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]);
        if resume.is_some_and(|id| !valid_resume_id(id)) {
            return Err("invalid_resume_id".into());
        }
        validate_settings(&ProviderSettings::Antigravity(s.clone()))?;
        // One `--flag=value` token each: a value can never be parsed as a flag of its own.
        if let Some(model) = &s.model {
            cmd.arg(format!("--model={model}"));
        }
        if let Some(resume) = resume {
            cmd.arg(format!("--conversation={resume}"));
        }
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let tid = id.to_owned();
        let (ready, started) = oneshot::channel();
        let mut ready = Some(ready);
        let pipe = Pipe::spawn(cmd, m, Some(id), move |m, p, v| {
            if v["event"] == "init"
                && let Some(ready) = ready.take()
            {
                let _ = ready.send(());
            }
            frame(m, p, &tid, &v)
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
            return Err(match pipe.stderr_tail() {
                Some(tail) => format!("agy exited during startup: {tail}"),
                None => "agy exited during startup".into(),
            });
        }
        Ok(())
    }
}
fn frame(m: &HarnessManager, p: &Pipe, id: &str, v: &Value) {
    let Ok(t) = m.summary(id) else { return };
    if v["event"] == "init" {
        m.bind(id, p, string(v, "conversation_id"));
        if let Some(model) = string(&v["init"], "model") {
            m.modify_summary(id, |s| s.model = Some(model));
        }
        let mut i = item(
            format!("session:{id}"),
            None,
            ChatItemKind::Artifact,
            v.clone(),
        );
        i.role = ChatRole::System;
        m.publish_event(id, None, Payload::ItemUpserted { item: i });
        return;
    }
    let Some(turn) = t.active_turn_id.as_deref() else {
        return;
    };
    let answer = format!("{turn}:answer");
    match v["event"].as_str() {
        Some("step_update") => {
            let step = &v["step_update"];
            if let Some(delta) = string(step, "text_delta") {
                m.publish_event(
                    id,
                    Some(turn),
                    Payload::TextDelta {
                        item_id: answer,
                        delta,
                    },
                );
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
                    m.publish_event(id, Some(turn), Payload::ItemUpserted { item: i });
                }
            }
        }
        Some("result") => {
            let result = &v["result"];
            if let Some(text) = string(result, "response") {
                let mut i = item(answer, Some(turn), ChatItemKind::Message, result.clone());
                i.text = text;
                i.status = string(result, "status");
                m.publish_event(id, Some(turn), Payload::ItemUpserted { item: i });
            }
            if result["usage"].is_object() {
                m.publish_event(
                    id,
                    Some(turn),
                    Payload::TokenUsageUpdated {
                        usage: usage(&result["usage"]),
                    },
                );
            }
            let status = match result["status"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "success" | "ok" | "completed" => "completed",
                "cancelled" | "interrupted" => "interrupted",
                _ => "failed",
            };
            m.finish(
                id,
                turn,
                status,
                result.get("error").filter(|e| !e.is_null()).map(|e| {
                    e.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| e.to_string())
                }),
            );
        }
        _ => {}
    }
}
