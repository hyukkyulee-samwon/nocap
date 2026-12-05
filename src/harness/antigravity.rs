use super::*;

/// How long a launch waits to learn whether the CLI came up. A healthy start ends
/// the wait with its `init` frame, a failed one by exiting.
const STARTUP_GRACE: Duration = Duration::from_secs(2);

pub(super) const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub(super) const MODES: [&str; 4] = ["default", "plan", "accept-edits", "auto"];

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
                supported_efforts: EFFORTS.map(String::from).into(),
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
            if let Some(home) = dirs::home_dir() {
                let cli_db = home
                    .join(".gemini/antigravity-cli/conversations")
                    .join(format!("{resume}.db"));
                let desktop_db = home
                    .join(".gemini/antigravity/conversations")
                    .join(format!("{resume}.db"));
                if !cli_db.is_file() && desktop_db.is_file() {
                    return Err("antigravity_desktop_only".into());
                }
            }
        }
        let settings = ProviderSettings::Antigravity(s.clone());
        validate_settings(&settings)?;
        m.authorize_settings(None, &settings)?;
        // One `--flag=value` token each: a value can never be parsed as a flag of its own.
        if let Some(model) = &s.model {
            cmd.arg(format!("--model={model}"));
        }
        if let Some(effort) = &s.effort {
            cmd.arg(format!("--effort={effort}"));
        }
        if let Some(mode) = s
            .mode
            .as_deref()
            .filter(|m| !m.is_empty() && *m != "default")
        {
            cmd.arg(format!("--mode={mode}"));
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
        if !m.bind(id, p, string(v, "conversation_id")) {
            return;
        }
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
                "canceled" | "cancelled" | "interrupted" => "interrupted",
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
        assert!(models.iter().all(|m| m.supported_efforts == EFFORTS));
    }
}
