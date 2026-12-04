use super::*;
use std::{env, os::unix::fs::PermissionsExt, path::Path};

pub(super) struct AntigravityManager {
    bin: PathBuf,
}
impl AntigravityManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self { bin }
    }
    fn binary(&self) -> Option<PathBuf> {
        fn executable(p: &Path) -> bool {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        }
        if self.bin.components().count() > 1 {
            return executable(&self.bin).then(|| self.bin.clone());
        }
        let path = env::var_os("PATH").unwrap_or_default();
        env::split_paths(&path)
            .chain(dirs::home_dir().map(|p| p.join(".local/bin")))
            .chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()])
            .map(|d| d.join(&self.bin))
            .find(|p| executable(p))
    }
    pub(super) fn probe(&self) -> ProviderCapabilities {
        if self.binary().is_some() {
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
    pub(super) fn launch(
        &self,
        m: &HarnessManager,
        id: &str,
        cwd: Option<&str>,
        resume: Option<&str>,
        s: &AntigravitySettings,
    ) -> Result<()> {
        let mut cmd = Command::new(self.binary().ok_or("cli_missing")?);
        if s.effort.is_some() || s.mode.is_some() {
            return Err("unsupported agy effort or mode".into());
        }
        cmd.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]);
        if let Some(model) = &s.model {
            cmd.arg("--model").arg(model);
        }
        if let Some(resume) = resume {
            cmd.arg("--conversation").arg(resume);
        }
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let tid = id.to_owned();
        Pipe::spawn(cmd, m, Some(id), move |m, p, v| frame(m, p, &tid, &v))?;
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
