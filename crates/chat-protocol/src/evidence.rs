//! Evidence from native events only. Never execute a command, inspect a user's files,
//! or accept the assistant's description of a result as proof.
use crate::{ChatItem, ChatItemKind, ChatRole, ThreadRunStatus, ThreadSnapshot};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn category(cmd: &str) -> Option<&'static str> {
    let cmd = cmd.trim();
    let command = [
        "/bin/zsh -lc ",
        "/bin/bash -lc ",
        "bash -lc ",
        "sh -c ",
        "/bin/sh -c ",
    ]
    .iter()
    .find_map(|prefix| cmd.strip_prefix(prefix))
    .unwrap_or(cmd);
    let command = command
        .strip_prefix('\'')
        .and_then(|v| v.strip_suffix('\''))
        .unwrap_or(command);
    // Don't infer a successful test from the status of a compound shell expression.
    if command.contains(['\'', '"'])
        || command.contains([
            '|', '&', ';', '\n', '\r', '>', '<', '`', '$', '#', '(', ')', '\\',
        ])
    {
        return None;
    }
    let mut words = command.split_whitespace();
    let exe = words.next()?;
    let sub = words.next().unwrap_or_default();
    let rest = words.collect::<Vec<_>>();
    if command.split_whitespace().any(|w| {
        matches!(
            w,
            "--if-present"
                | "--passWithNoTests"
                | "--dryRun"
                | "-h"
                | "--help"
                | "--version"
                | "--dry-run"
                | "--no-run"
                | "--list"
                | "--collect-only"
                | "--showConfig"
                | "--listTests"
        )
    }) {
        return None;
    }
    let script = if sub == "run" {
        rest.first().copied().unwrap_or_default()
    } else {
        sub
    };
    match (exe, sub) {
        ("cargo" | "go" | "swift" | "dotnet", "test")
        | ("pytest" | "vitest" | "jest", _)
        | ("python" | "python3", "-m")
            if !matches!(exe, "python" | "python3")
                || matches!(rest.first(), Some(&"pytest" | &"unittest")) =>
        {
            Some("test")
        }
        ("cargo" | "go" | "swift" | "dotnet", "build") => Some("build"),
        ("cargo", "check" | "clippy") | ("eslint", _) | ("ruff", "check") | ("tsc", "--noEmit") => {
            Some("check")
        }
        ("gradle" | "./gradlew", task) => match task.split(':').next_back()? {
            "test" | "testDebugUnitTest" | "testReleaseUnitTest" => Some("test"),
            "assembleDebug" | "assembleRelease" | "build" => Some("build"),
            "lint" | "check" => Some("check"),
            _ => None,
        },
        ("npm" | "pnpm" | "yarn" | "bun", _) => match script {
            "test" | "test:unit" | "test:e2e" => Some("test"),
            "build" => Some("build"),
            "lint" | "typecheck" | "check" => Some("check"),
            _ => None,
        },
        _ => None,
    }
}

fn outcome(it: &ChatItem) -> &'static str {
    let code = ["exitCode", "exit_code"]
        .iter()
        .find_map(|key| it.metadata.get(key)?.as_i64())
        .or_else(|| it.metadata.pointer("/tool_use_result/exitCode")?.as_i64());
    if it.metadata["tool_result"]["is_error"] == true {
        return "failed";
    }
    if it.metadata["input"]["run_in_background"] == true
        || it.metadata["tool_info"]["parameters"]["Blocking"] == false
    {
        return "unknown";
    }
    match (it.status.as_deref(), code) {
        (Some("failed" | "error" | "rejected" | "interrupted" | "cancelled"), _) => "failed",
        (_, Some(c)) if c != 0 => "failed",
        (Some("completed" | "DONE" | "success" | "succeeded"), _) => "passed",
        _ => "unknown",
    }
}

fn checks(items: &[ChatItem], turn: &str) -> Value {
    let mut results = BTreeMap::new();
    let mut revision = 0;
    for it in items {
        if it.turn_id.as_deref() != Some(turn)
            || it.parent_tool_use_id.is_some()
            || it.id.starts_with("hist:")
            || it.id.starts_with("local:")
        {
            continue;
        }
        if it.kind == ChatItemKind::FileChange
            || it.kind == ChatItemKind::ToolCall
                && matches!(
                    it.tool_name.as_deref(),
                    Some("Write" | "Edit" | "MultiEdit" | "apply_patch" | "NotebookEdit")
                )
        {
            revision += 1;
            continue;
        }
        // Claude and Antigravity report native invocations on the assistant lane.
        let claude = it.kind == ChatItemKind::ToolCall
            && it.tool_name.as_deref() == Some("Bash")
            && it.metadata["type"] == "tool_use"
            && it.metadata["tool_result"]["type"] == "tool_result"
            && it.metadata["tool_result"]["tool_use_id"].as_str() == Some(it.id.as_str());
        let ag = it.kind == ChatItemKind::Command
            && it.tool_name.as_deref() == Some("run_command")
            && it.metadata["tool_info"]["name"] == "run_command";
        if !(it.role == ChatRole::Tool || it.role == ChatRole::Assistant && (claude || ag)) {
            continue;
        }
        let cmd = match it.kind {
            ChatItemKind::Command => it.command.as_deref(),
            ChatItemKind::ToolCall
                if matches!(
                    it.tool_name.as_deref(),
                    Some("Bash" | "exec_command" | "run_command")
                ) =>
            {
                it.command
                    .as_deref()
                    .or_else(|| it.metadata.pointer("/input/command")?.as_str())
            }
            _ => None,
        };
        if let Some(cmd) = cmd
            && let Some(kind) = category(cmd)
        {
            results.insert(
                (kind, it.cwd.as_deref(), cmd.trim()),
                (revision, outcome(it)),
            );
        }
    }
    let mut summary = json!({});
    for key in ["test", "build", "check"] {
        let mut states = Vec::new();
        for ((kind, _, _), (rev, state)) in &results {
            if *kind == key {
                states.push(if *rev == revision { *state } else { "stale" });
            }
        }
        let status = ["failed", "unknown", "stale", "passed"]
            .into_iter()
            .find(|s| states.contains(s))
            .unwrap_or("missing");
        summary[key] = json!({"status":status, "count":states.len()});
    }
    summary
}

pub fn completion_evidence(snap: &ThreadSnapshot) -> Value {
    let t = &snap.thread;
    let latest = t.active_turn_id.as_deref().or_else(|| {
        snap.items
            .iter()
            .rev()
            .find(|i| {
                i.parent_tool_use_id.is_none()
                    && !i.id.starts_with("hist:")
                    && !i.id.starts_with("local:")
                    && i.turn_id.is_some()
            })
            .and_then(|i| i.turn_id.as_deref())
    });
    let ready = t.status == ThreadRunStatus::Idle
        && t.active_turn_id.is_none()
        && t.last_completed_seq.is_some()
        && t.last_error.is_none()
        && t.interrupted_reason.is_none()
        && t.pending_approval_count == 0
        && snap.pending_approvals.is_empty()
        && latest.is_some();
    json!({"ready": ready, "seq":snap.seq, "epoch":t.epoch, "checks":checks(&snap.items,latest.unwrap_or_default())})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(cmd: &str, status: &str) -> ChatItem {
        serde_json::from_value(json!({"id":"a","turn_id":"t","kind":"command","role":"tool","text":"private output","timestamp":"now","status":status,"command":cmd})).unwrap()
    }
    #[test]
    fn only_native_completed_events_count() {
        let mut fake = event("cargo test", "completed");
        fake.role = ChatRole::Assistant;
        let mut old = event("cargo test", "completed");
        old.turn_id = Some("old".into());
        let mut child = event("cargo test", "completed");
        child.parent_tool_use_id = Some("sub".into());
        let mut fail = event("cargo check", "completed");
        fail.metadata = json!({"exitCode":2});
        let r = checks(
            &[fake, old, child, fail, event("bun run build", "running")],
            "t",
        );
        assert_eq!(r["test"]["status"], "missing");
        assert_eq!(r["check"]["status"], "failed");
        assert_eq!(r["build"]["status"], "unknown");
        assert!(!r.to_string().contains("private"));
    }
    #[test]
    fn edits_invalidate_checks_and_retries_replace_only_the_same_command() {
        let mut edit = event("", "completed");
        edit.kind = ChatItemKind::FileChange;
        let r = checks(
            &[
                event("npm test", "completed"),
                edit,
                event("cargo build", "failed"),
                event("cargo build", "completed"),
                event("cargo clippy", "failed"),
                event("cargo check", "completed"),
            ],
            "t",
        );
        assert_eq!(r["test"]["status"], "stale");
        assert_eq!(r["build"]["status"], "passed");
        assert_eq!(r["check"]["status"], "failed");
    }
    #[test]
    fn provider_specific_results_require_native_metadata() {
        let mut c = event("", "completed");
        c.role = ChatRole::Assistant;
        c.command = None;
        c.kind = ChatItemKind::ToolCall;
        c.tool_name = Some("Bash".into());
        c.metadata = json!({"type":"tool_use","input":{"command":"bun test"}});
        assert_eq!(checks(&[c.clone()], "t")["test"]["status"], "missing");
        c.metadata["tool_result"] = json!({"type":"tool_result","tool_use_id":"a"});
        let mut a = event("cargo build", "DONE");
        a.role = ChatRole::Assistant;
        a.tool_name = Some("run_command".into());
        a.metadata = json!({"tool_info":{"name":"run_command","parameters":{"Blocking":true}}});
        let r = checks(&[c, a], "t");
        assert_eq!(r["test"]["status"], "passed");
        assert_eq!(r["build"]["status"], "passed");
    }
    #[test]
    fn never_count_echoes_and_masked_failures() {
        for cmd in [
            "echo cargo test",
            "bun test || true",
            "pytest | tail",
            "cargo test --no-run",
            "npm test ; true",
            "npm run build --if-present",
            "bun test --help",
            "bun test '--help'",
            "cargo test -- --list",
        ] {
            assert_eq!(category(cmd), None);
        }
        assert_eq!(category("/bin/zsh -lc 'cargo test -p nocap'"), Some("test"));
        assert_eq!(category("./gradlew :app:testDebugUnitTest"), Some("test"));
    }
}
