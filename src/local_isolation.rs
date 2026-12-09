use serde::Serialize;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tokio::process::Command;

/// Tracks the exact `Claude.app` main-process PIDs that were ALREADY running when nocap
/// flipped `ccRemoteControlDefaultEnabled` from enabled -> disabled. As soon as all of
/// those pre-lockdown PIDs exit (even if the user immediately relaunches Claude.app between
/// polls), `needs_desktop_restart` clears automatically.
fn stale_claude_pids() -> &'static Mutex<Vec<u32>> {
    static PIDS: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();
    PIDS.get_or_init(|| Mutex::new(Vec::new()))
}

#[derive(Debug, Clone, Serialize)]
pub struct ClaudeIsolationStatus {
    pub cli_locked: bool,
    pub desktop_configs_locked: bool,
    pub unlocked_config_count: usize,
    pub bridged_session_count: usize,
    pub active_remote_pids: Vec<u32>,
    pub desktop_app_running: bool,
    pub needs_desktop_restart: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodexIsolationStatus {
    pub active_remote_pids: Vec<u32>,
    pub app_local_executor_pids: Vec<u32>,
    pub remote_projects_count: usize,
    pub cloud_env_registered: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AntigravityIsolationStatus {
    pub active_remote_pids: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalIsolationReport {
    pub claude: ClaudeIsolationStatus,
    pub codex: CodexIsolationStatus,
    pub antigravity: AntigravityIsolationStatus,
    pub any_cloud_bridge_active: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ClaudeLockdownOutcome {
    pub files_updated: usize,
    pub desktop_config_flipped: bool,
    pub errors: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedRemotePids {
    claude_remote: Vec<u32>,
    claude_desktop_pids: Vec<u32>,
    codex_remote: Vec<u32>,
    codex_app_local_executor: Vec<u32>,
    antigravity_remote: Vec<u32>,
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

fn ensure_not_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("Refusing to modify symlinked config: {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn atomic_write_json_private(path: &Path, value: &Value) -> Result<(), String> {
    ensure_not_symlink(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("Invalid config path: {}", path.display()))?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let tmp_name = format!(
        ".{}.nocap-lock-{}-{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config"),
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|e| format!("temp write open failed: {e}"))?;
        f.write_all(&bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                format!("temp write failed: {e}")
            })?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp_path, &bytes).map_err(|e| format!("temp write failed: {e}"))?;
    }
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("atomic rename failed: {e}")
    })
}

/// Reads an existing JSON object (or creates an empty one if missing), applies `mutate`,
/// and atomically writes back ONLY when `mutate` returns `true` (changed).
fn patch_json_object_if_needed<F>(path: &Path, create_if_missing: bool, mutate: F) -> Result<bool, String>
where
    F: FnOnce(&mut Map<String, Value>) -> bool,
{
    ensure_not_symlink(path)?;
    let mut root = match fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Map::new(),
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                return Err(format!(
                    "Expected JSON object in {} — leaving untouched",
                    path.display()
                ));
            }
            Err(e) => {
                return Err(format!(
                    "Malformed JSON in {} ({e}) — leaving untouched",
                    path.display()
                ));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !create_if_missing {
                return Ok(false);
            }
            Map::new()
        }
        Err(e) => return Err(format!("Failed reading {}: {e}", path.display())),
    };

    if !mutate(&mut root) {
        return Ok(false);
    }
    atomic_write_json_private(path, &Value::Object(root))?;
    Ok(true)
}

/// Locks a single Claude Desktop user-data directory (`~/Library/Application Support/Claude`
/// or an isolated `nocap/claude-profiles/<account>` directory) so Remote Control defaults OFF.
pub fn enforce_claude_profile_dir_lockdown(profile_dir: &Path) -> Result<bool, String> {
    if !is_real_dir(profile_dir) {
        return Ok(false);
    }
    let mut changed = false;

    let desktop_cfg = profile_dir.join("claude_desktop_config.json");
    let cfg_changed = patch_json_object_if_needed(&desktop_cfg, true, |root| {
        let mut dirty = false;
        let prefs = root
            .entry("preferences".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !prefs.is_object() {
            *prefs = Value::Object(Map::new());
            dirty = true;
        }
        if let Some(prefs_map) = prefs.as_object_mut()
            && prefs_map.get("ccRemoteControlDefaultEnabled") != Some(&Value::Bool(false))
        {
            prefs_map.insert("ccRemoteControlDefaultEnabled".into(), Value::Bool(false));
            dirty = true;
        }
        dirty
    })?;
    changed |= cfg_changed;

    let rc_state = profile_dir.join("remote-control-state.json");
    if rc_state.exists() {
        let state_changed = patch_json_object_if_needed(&rc_state, false, |root| {
            let mut dirty = false;
            if let Some(Value::Object(identities)) = root.get_mut("identities") {
                for entry in identities.values_mut() {
                    if let Some(obj) = entry.as_object_mut()
                        && obj.get("serve").and_then(Value::as_str) != Some("off")
                    {
                        obj.insert("serve".into(), json!("off"));
                        dirty = true;
                    }
                }
            }
            dirty
        })?;
        changed |= state_changed;
    }

    Ok(changed)
}

fn claude_profile_dirs(support: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let default_claude = support.join("Claude");
    if is_real_dir(&default_claude) {
        dirs.push(default_claude);
    }
    let isolated_root = support.join("nocap").join("claude-profiles");
    if is_real_dir(&isolated_root)
        && let Ok(entries) = fs::read_dir(&isolated_root)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if is_real_dir(&p) {
                dirs.push(p);
            }
        }
    }
    dirs
}

/// Enforces machine-wide Claude Remote Control lockdown across:
/// 1. `<home>/.claude/settings.json` (`disableRemoteControl: true`, `remoteControlAtStartup: false`)
/// 2. `<support>/Claude/claude_desktop_config.json` & `remote-control-state.json`
/// 3. Every isolated `<support>/nocap/claude-profiles/*` profile
pub fn enforce_claude_local_only_lockdown_under(home: &Path, support: &Path) -> ClaudeLockdownOutcome {
    let mut outcome = ClaudeLockdownOutcome::default();

    let cli_settings = home.join(".claude").join("settings.json");
    match patch_json_object_if_needed(&cli_settings, true, |root| {
        let mut dirty = false;
        if root.get("disableRemoteControl") != Some(&Value::Bool(true)) {
            root.insert("disableRemoteControl".into(), Value::Bool(true));
            dirty = true;
        }
        if root.get("remoteControlAtStartup") != Some(&Value::Bool(false)) {
            root.insert("remoteControlAtStartup".into(), Value::Bool(false));
            dirty = true;
        }
        dirty
    }) {
        Ok(true) => outcome.files_updated += 1,
        Ok(false) => {}
        Err(e) => outcome.errors.push(e),
    }

    for dir in claude_profile_dirs(support) {
        match enforce_claude_profile_dir_lockdown(&dir) {
            Ok(true) => {
                outcome.files_updated += 1;
                outcome.desktop_config_flipped = true;
            }
            Ok(false) => {}
            Err(e) => outcome.errors.push(e),
        }
    }

    outcome
}

fn default_home_and_support() -> Option<(PathBuf, PathBuf)> {
    let home = dirs::home_dir()?;
    let support = dirs::data_local_dir().unwrap_or_else(|| home.join("Library/Application Support"));
    Some((home, support))
}

fn read_ps_output_sync() -> String {
    match std::process::Command::new("/bin/ps")
        .args(["-xww", "-o", "pid=,command="])
        .stdin(std::process::Stdio::null())
        .env_remove("COLUMNS")
        .output()
    {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    }
}

pub fn enforce_claude_local_only_lockdown() -> ClaudeLockdownOutcome {
    let Some((home, support)) = default_home_and_support() else {
        return ClaudeLockdownOutcome::default();
    };
    let outcome = enforce_claude_local_only_lockdown_under(&home, &support);
    if outcome.desktop_config_flipped {
        let running = parse_remote_pids_from_ps(&read_ps_output_sync()).claude_desktop_pids;
        if let Ok(mut guard) = stale_claude_pids().lock() {
            *guard = running;
        }
    }
    outcome
}

fn is_claude_cli_locked(home: &Path) -> bool {
    let path = home.join(".claude").join("settings.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    map.get("disableRemoteControl") == Some(&Value::Bool(true))
        && map.get("remoteControlAtStartup") == Some(&Value::Bool(false))
}

fn is_claude_desktop_dir_locked(dir: &Path) -> bool {
    let cfg = dir.join("claude_desktop_config.json");
    let Ok(raw) = fs::read_to_string(cfg) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    if v.pointer("/preferences/ccRemoteControlDefaultEnabled") != Some(&Value::Bool(false)) {
        return false;
    }
    let rc_state = dir.join("remote-control-state.json");
    if let Ok(state_raw) = fs::read_to_string(rc_state)
        && let Ok(Value::Object(state)) = serde_json::from_str::<Value>(&state_raw)
        && let Some(Value::Object(identities)) = state.get("identities")
    {
        for entry in identities.values() {
            if entry.get("serve").and_then(Value::as_str).is_some_and(|s| s != "off") {
                return false;
            }
        }
    }
    true
}

fn count_claude_bridged_sessions(support: &Path) -> usize {
    let mut count = 0usize;
    for dir in claude_profile_dirs(support) {
        let root = dir.join("claude-code-sessions");
        if !is_real_dir(&root) {
            continue;
        }
        let Ok(orgs) = fs::read_dir(&root) else { continue };
        for org in orgs.flatten() {
            let org_path = org.path();
            if !is_real_dir(&org_path) {
                continue;
            }
            let Ok(spaces) = fs::read_dir(&org_path) else { continue };
            for space in spaces.flatten() {
                let space_path = space.path();
                if !is_real_dir(&space_path) {
                    continue;
                }
                let Ok(files) = fs::read_dir(&space_path) else { continue };
                for file in files.flatten() {
                    let p = file.path();
                    if p.extension().and_then(|e| e.to_str()) != Some("json") {
                        continue;
                    }
                    if let Ok(raw) = fs::read_to_string(&p)
                        && let Ok(v) = serde_json::from_str::<Value>(&raw)
                        && v.get("bridgeSessionIds")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty())
                    {
                        count += 1;
                    }
                }
            }
        }
    }
    count
}

fn inspect_codex_global_state(home: &Path) -> (usize, bool) {
    let path = home.join(".codex").join(".codex-global-state.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return (0, false);
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return (0, false);
    };
    let remote_projects = map
        .get("remote-projects")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let cloud_env = map
        .get("electron-local-remote-control-environment-id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    (remote_projects, cloud_env)
}

fn parse_remote_pids_from_ps(ps_out: &str) -> ParsedRemotePids {
    let mut parsed = ParsedRemotePids::default();
    for line in ps_out.lines() {
        let trimmed = line.trim();
        let Some((pid_str, cmd)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let cmd = cmd.trim();
        if cmd.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = cmd.split_whitespace().collect();
        let Some(first) = tokens.first().copied() else {
            continue;
        };
        let exe_name = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(first);

        // Claude.app main Electron process
        if cmd.contains("Claude.app/Contents/MacOS/Claude")
            && !tokens.iter().any(|t| t.starts_with("--type=") || *t == "Helper")
        {
            parsed.claude_desktop_pids.push(pid);
            continue;
        }

        // Standalone Claude CLI remote-control
        if exe_name.eq_ignore_ascii_case("claude") {
            let has_rc = tokens
                .iter()
                .skip(1)
                .any(|t| *t == "remote-control" || *t == "--remote-control" || t.starts_with("--remote-control="));
            if has_rc {
                parsed.claude_remote.push(pid);
            }
            continue;
        }

        // Codex CLI remote-control daemon or standalone remote exec-server.
        // ChatGPT.app's bundled local executor (`ChatGPT.app/.../codex ... exec-server --remote`)
        // runs automatically whenever ChatGPT.app is open (even with Remote Control OFF) and
        // respawns on SIGTERM, so track it separately as informational instead of a false alarm.
        if exe_name.eq_ignore_ascii_case("codex") {
            let has_remote_sub = tokens.iter().skip(1).any(|t| *t == "remote-control");
            let has_exec_remote = tokens.iter().skip(1).any(|t| *t == "exec-server")
                && tokens
                    .iter()
                    .skip(1)
                    .any(|t| *t == "--remote" || t.starts_with("--remote="));
            if has_remote_sub {
                parsed.codex_remote.push(pid);
            } else if has_exec_remote {
                if first.contains("ChatGPT.app/") {
                    parsed.codex_app_local_executor.push(pid);
                } else {
                    parsed.codex_remote.push(pid);
                }
            }
            continue;
        }

        // Antigravity CLI remote-control daemon or remote-agent session
        if exe_name.eq_ignore_ascii_case("agy") {
            let has_rc = tokens.iter().skip(1).any(|t| {
                *t == "remote-control"
                    || *t == "--remote-control"
                    || *t == "--remote-agent"
                    || t.starts_with("--remote-control=")
            });
            if has_rc {
                parsed.antigravity_remote.push(pid);
            }
        }
    }
    parsed
}

fn inspect_under(home: &Path, support: &Path, ps_out: &str) -> LocalIsolationReport {
    let pids = parse_remote_pids_from_ps(ps_out);
    let cli_locked = is_claude_cli_locked(home);
    let profile_dirs = claude_profile_dirs(support);
    let unlocked_config_count = profile_dirs
        .iter()
        .filter(|d| !is_claude_desktop_dir_locked(d))
        .count();
    let desktop_configs_locked = unlocked_config_count == 0;
    let bridged_session_count = count_claude_bridged_sessions(support);
    let claude_desktop_running = !pids.claude_desktop_pids.is_empty();
    let needs_desktop_restart = if let Ok(mut guard) = stale_claude_pids().lock() {
        guard.retain(|pid| pids.claude_desktop_pids.contains(pid));
        !guard.is_empty()
    } else {
        false
    };

    let (remote_projects_count, cloud_env_registered) = inspect_codex_global_state(home);

    let any_cloud_bridge_active = !cli_locked
        || !desktop_configs_locked
        || needs_desktop_restart
        || !pids.claude_remote.is_empty()
        || !pids.codex_remote.is_empty()
        || !pids.antigravity_remote.is_empty();

    LocalIsolationReport {
        claude: ClaudeIsolationStatus {
            cli_locked,
            desktop_configs_locked,
            unlocked_config_count,
            bridged_session_count,
            active_remote_pids: pids.claude_remote,
            desktop_app_running: claude_desktop_running,
            needs_desktop_restart,
        },
        codex: CodexIsolationStatus {
            active_remote_pids: pids.codex_remote,
            app_local_executor_pids: pids.codex_app_local_executor,
            remote_projects_count,
            cloud_env_registered,
        },
        antigravity: AntigravityIsolationStatus {
            active_remote_pids: pids.antigravity_remote,
        },
        any_cloud_bridge_active,
    }
}

async fn read_ps_output() -> String {
    match Command::new("/bin/ps")
        .args(["-xww", "-o", "pid=,command="])
        .stdin(std::process::Stdio::null())
        .env_remove("COLUMNS")
        .output()
        .await
    {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    }
}

pub async fn inspect_local_isolation() -> LocalIsolationReport {
    let ps_out = read_ps_output().await;
    let Some((home, support)) = default_home_and_support() else {
        return LocalIsolationReport {
            claude: ClaudeIsolationStatus {
                cli_locked: false,
                desktop_configs_locked: false,
                unlocked_config_count: 0,
                bridged_session_count: 0,
                active_remote_pids: vec![],
                desktop_app_running: false,
                needs_desktop_restart: false,
            },
            codex: CodexIsolationStatus {
                active_remote_pids: vec![],
                app_local_executor_pids: vec![],
                remote_projects_count: 0,
                cloud_env_registered: false,
            },
            antigravity: AntigravityIsolationStatus {
                active_remote_pids: vec![],
            },
            any_cloud_bridge_active: false,
        };
    };
    inspect_under(&home, &support, &ps_out)
}

async fn terminate_pids(pids: &[u32]) {
    for &pid in pids {
        if pid <= 1 {
            continue;
        }
        let _ = Command::new("/bin/kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
    }
}

/// Applies local-only protection or stops active cloud remote-control processes for a provider.
/// Strictly bound to local Mac desktop API requests (never exposed on the remote mobile gateway).
pub async fn stop_provider_remote(provider: &str) -> Result<LocalIsolationReport, String> {
    let before = inspect_local_isolation().await;
    match provider {
        "claude" => {
            let outcome = enforce_claude_local_only_lockdown();
            if !outcome.errors.is_empty() {
                return Err(outcome.errors.join("; "));
            }
            if !before.claude.active_remote_pids.is_empty() {
                terminate_pids(&before.claude.active_remote_pids).await;
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
        "codex" => {
            if !before.codex.active_remote_pids.is_empty() {
                terminate_pids(&before.codex.active_remote_pids).await;
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        }
        "antigravity" => {
            let _ = Command::new("agy")
                .args(["remote-control", "stop"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
            if !before.antigravity.active_remote_pids.is_empty() {
                terminate_pids(&before.antigravity.active_remote_pids).await;
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
        other => return Err(format!("Unsupported provider: {other}")),
    }
    Ok(inspect_local_isolation().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nocap-isolation-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn enforces_claude_lockdown_across_cli_default_and_isolated_profiles_preserving_keys() {
        let root = temp_root("lockdown");
        let home = root.join("home");
        let support = root.join("support");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(support.join("Claude")).unwrap();
        let iso = support.join("nocap/claude-profiles/shared-1234");
        fs::create_dir_all(&iso).unwrap();

        fs::write(
            home.join(".claude/settings.json"),
            r#"{"model":"opus[1m]","effortLevel":"xhigh","remoteControlAtStartup":true}"#,
        )
        .unwrap();
        fs::write(
            support.join("Claude/claude_desktop_config.json"),
            r#"{"preferences":{"ccRemoteControlDefaultEnabled":true,"menuBarEnabled":false}}"#,
        )
        .unwrap();
        fs::write(
            support.join("Claude/remote-control-state.json"),
            r#"{"version":1,"identities":{"acct-1":{"serve":"on","folders":{}}}}"#,
        )
        .unwrap();
        fs::write(
            iso.join("claude_desktop_config.json"),
            r#"{"preferences":{"remoteToolsDeviceName":"shared-dev"}}"#,
        )
        .unwrap();

        let first = enforce_claude_local_only_lockdown_under(&home, &support);
        assert!(first.errors.is_empty(), "errors: {:?}", first.errors);
        assert_eq!(first.files_updated, 3);
        assert!(first.desktop_config_flipped);

        // Verify all existing keys were preserved and lockdown flags written
        let cli_v: Value =
            serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(cli_v["model"], "opus[1m]");
        assert_eq!(cli_v["effortLevel"], "xhigh");
        assert_eq!(cli_v["disableRemoteControl"], true);
        assert_eq!(cli_v["remoteControlAtStartup"], false);

        let desk_v: Value = serde_json::from_str(
            &fs::read_to_string(support.join("Claude/claude_desktop_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(desk_v["preferences"]["menuBarEnabled"], false);
        assert_eq!(desk_v["preferences"]["ccRemoteControlDefaultEnabled"], false);

        let rc_v: Value = serde_json::from_str(
            &fs::read_to_string(support.join("Claude/remote-control-state.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(rc_v["identities"]["acct-1"]["serve"], "off");

        let iso_v: Value = serde_json::from_str(
            &fs::read_to_string(iso.join("claude_desktop_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(iso_v["preferences"]["remoteToolsDeviceName"], "shared-dev");
        assert_eq!(iso_v["preferences"]["ccRemoteControlDefaultEnabled"], false);

        // Second run must be a strict idempotent no-op
        let second = enforce_claude_local_only_lockdown_under(&home, &support);
        assert!(second.errors.is_empty());
        assert_eq!(second.files_updated, 0);
        assert!(!second.desktop_config_flipped);

        let report = inspect_under(&home, &support, "");
        assert!(report.claude.cli_locked);
        assert!(report.claude.desktop_configs_locked);
        assert_eq!(report.claude.unlocked_config_count, 0);
        assert!(!report.any_cloud_bridge_active);

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_settings_file() {
        use std::os::unix::fs::symlink;
        let root = temp_root("symlink");
        let home = root.join("home");
        let support = root.join("support");
        fs::create_dir_all(home.join(".claude")).unwrap();
        let target = root.join("outside.json");
        fs::write(&target, r#"{"untouched":true}"#).unwrap();
        symlink(&target, home.join(".claude/settings.json")).unwrap();

        let outcome = enforce_claude_local_only_lockdown_under(&home, &support);
        assert!(!outcome.errors.is_empty());
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            r#"{"untouched":true}"#
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_cloud_remote_pids_without_matching_local_nocap_processes() {
        let ps = "\
  79895 /Applications/Claude.app/Contents/MacOS/Claude\n\
  79941 /Applications/Claude.app/Contents/Frameworks/Claude Helper (Renderer).app/Contents/MacOS/Claude Helper --type=renderer\n\
  94140 /Users/example/.local/bin/claude -p --verbose --input-format stream-json --output-format stream-json --settings={\"disableRemoteControl\":true}\n\
  95001 /Users/example/.local/bin/claude remote-control --name work\n\
  95002 /Users/example/.local/bin/claude --remote-control\n\
  94084 /Users/example/.bun/bin/codex app-server --listen stdio://\n\
  90951 /Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex -c forced_login_method=\"chatgpt\" exec-server --concurrent-requests 32 --remote https://codex-cloud-environments.chatgpt.com/api\n\
  90952 /Users/example/.bun/bin/codex remote-control start\n\
  90953 /Users/example/.bun/bin/codex exec-server --remote https://example.com\n\
  96001 /usr/local/bin/agy --input-format stream-json --output-format stream-json\n\
  96002 /usr/local/bin/agy remote-control start\n\
";
        let parsed = parse_remote_pids_from_ps(ps);
        assert_eq!(parsed.claude_desktop_pids, vec![79895]);
        assert_eq!(parsed.claude_remote, vec![95001, 95002]);
        assert_eq!(parsed.codex_app_local_executor, vec![90951]);
        assert_eq!(parsed.codex_remote, vec![90952, 90953]);
        assert_eq!(parsed.antigravity_remote, vec![96002]);
    }

    #[test]
    fn restart_needed_clears_as_soon_as_pre_lockdown_claude_pids_are_replaced() {
        let root = temp_root("restart-pids");
        let home = root.join("home");
        let support = root.join("support");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(support.join("Claude")).unwrap();
        enforce_claude_local_only_lockdown_under(&home, &support);

        {
            let mut guard = stale_claude_pids().lock().unwrap();
            *guard = vec![79895];
        }
        let still_old = inspect_under(
            &home,
            &support,
            "  79895 /Applications/Claude.app/Contents/MacOS/Claude\n",
        );
        assert!(still_old.claude.needs_desktop_restart);

        // User restarts Claude.app -> new PID 99999 appears, old PID 79895 gone -> immediately cleared!
        let restarted = inspect_under(
            &home,
            &support,
            "  99999 /Applications/Claude.app/Contents/MacOS/Claude\n",
        );
        assert!(restarted.claude.desktop_app_running);
        assert!(!restarted.claude.needs_desktop_restart);

        let _ = fs::remove_dir_all(&root);
    }
}
