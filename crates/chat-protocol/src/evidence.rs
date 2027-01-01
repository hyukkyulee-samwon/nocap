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
                | "--list-tests"
                | "-list"
                | "--co"
                | "--collectonly"
                | "--collect-only"
                | "--showConfig"
                | "--listTests"
        ) || w.starts_with("-list=")
    }) {
        return None;
    }
    let script = if sub == "run" {
        rest.first().copied().unwrap_or_default()
    } else {
        sub
    };
    match (exe, sub) {
        ("vitest", "list") => None,
        ("swift", "test") if rest.first() == Some(&"list") => None,
        ("go", "test") if rest.contains(&"-c") => None,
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
            && it.metadata["type"] == "tool_use";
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
        if let Some(cmd) = cmd {
            // Compound commands and child runs can modify files even when
            // their exit status cannot prove a successful check.
            if cmd
                .split(|c: char| {
                    c.is_whitespace() || matches!(c, '|' | '&' | ';' | '>' | '<' | '(' | ')')
                })
                .any(|w| w.trim_matches(['\'', '"']) == "--fix")
            {
                revision += 1;
            }
            if it.parent_tool_use_id.is_some() {
                continue;
            }
            let Some(kind) = category(cmd) else { continue };
            // The turn reducer can mark unfinished tool calls completed. A
            // Claude rerun needs its own native result to replace an old pass.
            let state = if claude
                && (it.metadata["tool_result"]["type"] != "tool_result"
                    || it.metadata["tool_result"]["tool_use_id"].as_str() != Some(it.id.as_str()))
            {
                "unknown"
            } else {
                outcome(it)
            };
            results.insert((kind, it.cwd.as_deref(), cmd.trim()), (revision, state));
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
    // A local receipt identifies the turn without proving a check ran. If the
    // last successful turn and the visible turn differ (e.g. after an interrupt
    // or a completion with no items), neither can prove the current result.
    let latest = t.active_turn_id.as_deref().or_else(|| {
        snap.items
            .iter()
            .rev()
            .find(|i| i.parent_tool_use_id.is_none() && i.turn_id.is_some())
            .and_then(|i| i.turn_id.as_deref())
            .filter(|id| {
                t.last_completed_turn_id
                    .as_deref()
                    .is_none_or(|done| done == *id)
            })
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
    fn child_edits_invalidate_checks_but_child_checks_do_not_replace_them() {
        let mut edit = event("", "completed");
        edit.parent_tool_use_id = Some("sub".into());
        edit.kind = ChatItemKind::FileChange;
        let mut child = event("cargo test", "completed");
        child.parent_tool_use_id = edit.parent_tool_use_id.clone();
        let mut tool_edit = edit.clone();
        tool_edit.kind = ChatItemKind::ToolCall;
        tool_edit.tool_name = Some("Edit".into());
        for change in [edit, tool_edit] {
            let r = checks(
                &[event("cargo test", "completed"), change, child.clone()],
                "t",
            );
            assert_eq!(r["test"]["status"], "stale");
        }
    }
    #[test]
    fn fixers_invalidate_earlier_results_including_when_run_by_children() {
        for cmd in [
            "eslint . --fix",
            "ruff check --fix",
            "/bin/zsh -lc 'cargo clippy --fix'",
        ] {
            let mut fix = event(cmd, "completed");
            let r = checks(&[event("npm test", "completed"), fix.clone()], "t");
            assert_eq!(r["test"]["status"], "stale", "{cmd}");
            assert_eq!(r["check"]["status"], "passed", "{cmd}");
            fix.parent_tool_use_id = Some("sub".into());
            let r = checks(&[event("npm test", "completed"), fix], "t");
            assert_eq!(r["test"]["status"], "stale", "{cmd}");
            assert_eq!(r["check"]["status"], "missing", "{cmd}");
        }
    }
    #[test]
    fn compound_fixers_invalidate_results_without_proving_a_check() {
        for cmd in [
            "cd web && eslint . --fix",
            "/bin/zsh -lc 'cd web && eslint . --fix'",
            "ruff check --fix; echo done",
            "cargo clippy --fix&&cargo test",
        ] {
            let r = checks(
                &[
                    event("npm test", "completed"),
                    event("npm run build", "completed"),
                    event(cmd, "completed"),
                ],
                "t",
            );
            assert_eq!(r["test"]["status"], "stale", "{cmd}");
            assert_eq!(r["build"]["status"], "stale", "{cmd}");
            assert_eq!(r["check"]["status"], "missing", "{cmd}");
        }
        let r = checks(
            &[
                event("npm test", "completed"),
                event("cd web && eslint --fix-dry-run", "completed"),
            ],
            "t",
        );
        assert_eq!(r["test"]["status"], "passed");
    }
    #[test]
    fn provider_specific_results_require_native_metadata() {
        let mut c = event("", "completed");
        c.role = ChatRole::Assistant;
        c.command = None;
        c.kind = ChatItemKind::ToolCall;
        c.tool_name = Some("Bash".into());
        c.metadata = json!({"type":"tool_use","input":{"command":"bun test"}});
        assert_eq!(
            checks(std::slice::from_ref(&c), "t")["test"]["status"],
            "unknown"
        );
        let mut rerun = c.clone();
        rerun.id = "b".into();
        c.metadata["tool_result"] = json!({"type":"tool_result","tool_use_id":"a"});
        let r = checks(&[c.clone(), rerun.clone()], "t");
        assert_eq!(r["test"]["status"], "unknown");
        assert_eq!(r["test"]["count"], 1);
        rerun.metadata["tool_result"] = c.metadata["tool_result"].clone();
        assert_eq!(
            checks(&[c.clone(), rerun], "t")["test"]["status"],
            "unknown"
        );
        let mut a = event("cargo build", "DONE");
        a.role = ChatRole::Assistant;
        a.tool_name = Some("run_command".into());
        a.metadata = json!({"tool_info":{"name":"run_command","parameters":{"Blocking":true}}});
        let r = checks(&[c, a], "t");
        assert_eq!(r["test"]["status"], "passed");
        assert_eq!(r["build"]["status"], "passed");
    }
    #[test]
    fn empty_or_local_turn_never_reuses_previous_turn_results() {
        let mut snap: ThreadSnapshot = serde_json::from_value(json!({
            "thread": {
                "thread_id": "thread", "provider": "codex", "title": "Test",
                "status": "idle", "settings": {"provider": "codex"},
                "epoch": "ep", "last_seq": 7, "last_completed_seq": 7, "updated_at": "now"
            },
            "items": [event("cargo test", "completed")], "pending_approvals": [],
            "epoch": "ep", "seq": 7
        }))
        .unwrap();
        assert_eq!(
            completion_evidence(&snap)["checks"]["test"]["status"],
            "passed"
        );
        for id in ["local:1", "hist:1"] {
            let mut item = event("cargo test", "completed");
            item.id = id.into();
            item.turn_id = Some("new".into());
            snap.items.push(item);
            let r = completion_evidence(&snap);
            assert_eq!(r["ready"], true);
            assert_eq!(r["checks"]["test"]["status"], "missing");
            snap.thread.last_completed_turn_id = Some("t".into());
            let interrupted = completion_evidence(&snap);
            assert_eq!(interrupted["ready"], false);
            assert_eq!(interrupted["checks"]["test"]["status"], "missing");
            snap.thread.last_completed_turn_id = None;
            snap.items.pop();
        }
        snap.thread.last_completed_turn_id = Some("new".into());
        assert_eq!(
            completion_evidence(&snap)["checks"]["test"]["status"],
            "missing"
        );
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
            "dotnet test --list-tests",
            "go test -list .",
            "go test -list=.",
            "go test -c",
            "swift test list",
            "pytest --co",
            "python -m pytest --collectonly",
            "vitest list",
        ] {
            assert_eq!(category(cmd), None, "{cmd}");
        }
        assert_eq!(category("/bin/zsh -lc 'cargo test -p nocap'"), Some("test"));
        assert_eq!(category("./gradlew :app:testDebugUnitTest"), Some("test"));
    }
}
