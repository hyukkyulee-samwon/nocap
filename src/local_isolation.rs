use crate::providers;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::process::Command;

const REPORT_CACHE_TTL: Duration = Duration::from_secs(2);
static STALE_CLAUDE_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static REPORT_CACHE: Mutex<Option<(Instant, LocalIsolationReport)>> = Mutex::new(None);

fn invalidate_report_cache() { *REPORT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None; }

#[derive(Debug, Clone, Default, Serialize)]
pub struct ClaudeIsolationStatus {
    pub cli_locked: bool, pub desktop_configs_locked: bool, pub unlocked_config_count: usize,
    pub bridged_session_count: usize, pub active_remote_pids: Vec<u32>,
    pub desktop_app_running: bool, pub needs_desktop_restart: bool,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct CodexIsolationStatus {
    pub active_remote_pids: Vec<u32>, pub app_local_executor_pids: Vec<u32>,
    pub remote_projects_count: usize, pub cloud_env_registered: bool,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct AntigravityIsolationStatus { pub active_remote_pids: Vec<u32> }
#[derive(Debug, Clone, Default, Serialize)]
pub struct LocalIsolationReport {
    pub claude: ClaudeIsolationStatus, pub codex: CodexIsolationStatus,
    pub antigravity: AntigravityIsolationStatus, pub any_cloud_bridge_active: bool,
}
#[derive(Debug, Clone, Default)]
pub struct ClaudeLockdownOutcome { pub files_updated: usize, pub desktop_config_flipped: bool, pub errors: Vec<String> }
#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedRemotePids {
    claude_remote: Vec<u32>, claude_desktop_pids: Vec<u32>, codex_remote: Vec<u32>,
    codex_app_local_executor: Vec<u32>, antigravity_remote: Vec<u32>,
}

fn is_real_dir(p: &Path) -> bool { fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir()) }
fn read_json_value(p: &Path) -> Option<Value> { serde_json::from_slice(&fs::read(p).ok()?).ok() }

fn patch_json_object_if_needed(path: &Path, create_if_missing: bool, mutate: impl FnOnce(&mut Map<String, Value>) -> bool) -> Result<bool, String> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("Refusing to modify symlinked config: {}", path.display()));
    }
    let mut root = match fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Map::new(),
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(map)) => map,
            Ok(_) => return Err(format!("Expected JSON object in {} — leaving untouched", path.display())),
            Err(e) => return Err(format!("Malformed JSON in {} ({e}) — leaving untouched", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => if create_if_missing { Map::new() } else { return Ok(false); },
        Err(e) => return Err(format!("Failed reading {}: {e}", path.display())),
    };
    if !mutate(&mut root) { return Ok(false); }
    if let Some(parent) = path.parent() && !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }
    let bytes = serde_json::to_vec_pretty(&Value::Object(root)).map_err(|e| e.to_string())?;
    providers::atomic_write_private(path, &bytes).map_err(|e| format!("atomic write failed: {e}"))?;
    Ok(true)
}

pub fn enforce_claude_profile_dir_lockdown(profile_dir: &Path) -> Result<bool, String> {
    if !is_real_dir(profile_dir) { return Ok(false); }
    let mut changed = patch_json_object_if_needed(&profile_dir.join("claude_desktop_config.json"), true, |root| {
        let mut dirty = false;
        let prefs = root.entry("preferences".to_owned()).or_insert_with(|| Value::Object(Map::new()));
        if !prefs.is_object() { *prefs = Value::Object(Map::new()); dirty = true; }
        if let Some(map) = prefs.as_object_mut() && map.get("ccRemoteControlDefaultEnabled") != Some(&Value::Bool(false)) {
            map.insert("ccRemoteControlDefaultEnabled".into(), Value::Bool(false));
            dirty = true;
        }
        dirty
    })?;
    let rc_state = profile_dir.join("remote-control-state.json");
    if rc_state.exists() {
        changed |= patch_json_object_if_needed(&rc_state, false, |root| {
            let mut dirty = false;
            if let Some(Value::Object(ids)) = root.get_mut("identities") {
                for entry in ids.values_mut() {
                    if let Some(obj) = entry.as_object_mut() && obj.get("serve").and_then(Value::as_str) != Some("off") {
                        obj.insert("serve".into(), json!("off"));
                        dirty = true;
                    }
                }
            }
            dirty
        })?;
    }
    if changed { invalidate_report_cache(); }
    Ok(changed)
}

fn claude_profile_dirs(support: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<_> = [support.join("Claude")].into_iter().filter(|p| is_real_dir(p)).collect();
    let iso = support.join("nocap/claude-profiles");
    if is_real_dir(&iso) && let Ok(entries) = fs::read_dir(&iso) {
        dirs.extend(entries.flatten().map(|e| e.path()).filter(|p| is_real_dir(p)));
    }
    dirs
}

pub fn enforce_claude_local_only_lockdown_under(home: &Path, support: &Path) -> ClaudeLockdownOutcome {
    let mut out = ClaudeLockdownOutcome::default();
    match patch_json_object_if_needed(&home.join(".claude/settings.json"), true, |root| {
        let mut dirty = false;
        for (k, v) in [("disableRemoteControl", true), ("remoteControlAtStartup", false)] {
            if root.get(k) != Some(&Value::Bool(v)) { root.insert(k.into(), Value::Bool(v)); dirty = true; }
        }
        dirty
    }) {
        Ok(true) => out.files_updated += 1,
        Ok(false) => {}
        Err(e) => out.errors.push(e),
    }
    for dir in claude_profile_dirs(support) {
        match enforce_claude_profile_dir_lockdown(&dir) {
            Ok(true) => { out.files_updated += 1; out.desktop_config_flipped = true; }
            Ok(false) => {}
            Err(e) => out.errors.push(e),
        }
    }
    if out.files_updated > 0 { invalidate_report_cache(); }
    out
}

fn default_home_and_support() -> Option<(PathBuf, PathBuf)> {
    let home = dirs::home_dir()?;
    let support = dirs::data_local_dir().unwrap_or_else(|| home.join("Library/Application Support"));
    Some((home, support))
}

pub fn enforce_claude_local_only_lockdown() -> ClaudeLockdownOutcome {
    let Some((home, support)) = default_home_and_support() else { return ClaudeLockdownOutcome::default() };
    let out = enforce_claude_local_only_lockdown_under(&home, &support);
    if out.desktop_config_flipped {
        let ps = providers::ps_output_sync(Duration::from_secs(1)).unwrap_or_default();
        *STALE_CLAUDE_PIDS.lock().unwrap_or_else(|e| e.into_inner()) = parse_remote_pids_from_ps(&ps).claude_desktop_pids;
    }
    out
}

fn is_claude_cli_locked(home: &Path) -> bool {
    read_json_value(&home.join(".claude/settings.json")).is_some_and(|v| {
        v.get("disableRemoteControl") == Some(&Value::Bool(true)) && v.get("remoteControlAtStartup") == Some(&Value::Bool(false))
    })
}

fn is_claude_desktop_dir_locked(dir: &Path) -> bool {
    if read_json_value(&dir.join("claude_desktop_config.json"))
        .is_none_or(|v| v.pointer("/preferences/ccRemoteControlDefaultEnabled") != Some(&Value::Bool(false)))
    {
        return false;
    }
    !read_json_value(&dir.join("remote-control-state.json"))
        .and_then(|s| s.get("identities").and_then(Value::as_object).cloned())
        .is_some_and(|ids| ids.values().any(|e| e.get("serve").and_then(Value::as_str).is_some_and(|s| s != "off")))
}

fn count_claude_bridged_sessions(profile_dirs: &[PathBuf]) -> usize {
    #[derive(Deserialize)]
    struct BridgeProbe { #[serde(rename = "bridgeSessionIds")] ids: Option<Vec<serde::de::IgnoredAny>> }
    let mut count = 0usize;
    for dir in profile_dirs {
        let Ok(orgs) = fs::read_dir(dir.join("claude-code-sessions")) else { continue };
        for org in orgs.flatten().map(|e| e.path()).filter(|p| is_real_dir(p)) {
            let Ok(spaces) = fs::read_dir(&org) else { continue };
            for sp in spaces.flatten().map(|e| e.path()).filter(|p| is_real_dir(p)) {
                let Ok(files) = fs::read_dir(&sp) else { continue };
                for p in files.flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json")) {
                    if let Ok(raw) = fs::read_to_string(&p)
                        && raw.contains("\"bridgeSessionIds\"")
                        && serde_json::from_str::<BridgeProbe>(&raw).ok().and_then(|b| b.ids).is_some_and(|v| !v.is_empty())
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
    let Some(v) = read_json_value(&home.join(".codex/.codex-global-state.json")) else { return (0, false) };
    (
        v.get("remote-projects").and_then(Value::as_array).map_or(0, Vec::len),
        v.get("electron-local-remote-control-environment-id").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()),
    )
}

fn parse_remote_pids_from_ps(ps_out: &str) -> ParsedRemotePids {
    let mut parsed = ParsedRemotePids::default();
    for line in ps_out.lines() {
        let Some((pid_str, cmd)) = line.trim().split_once(char::is_whitespace) else { continue };
        let Ok(pid) = pid_str.parse::<u32>() else { continue };
        let cmd = cmd.trim();
        let mut tokens = cmd.split_whitespace();
        let Some(first) = tokens.next() else { continue };
        let exe = Path::new(first).file_name().and_then(|n| n.to_str()).unwrap_or(first);

        if cmd.contains("Claude.app/Contents/MacOS/Claude") && !tokens.clone().any(|t| t.starts_with("--type=") || t == "Helper") {
            parsed.claude_desktop_pids.push(pid);
        } else if exe.eq_ignore_ascii_case("claude") {
            if tokens.any(|t| matches!(t, "remote-control" | "--remote-control") || t.starts_with("--remote-control=")) {
                parsed.claude_remote.push(pid);
            }
        } else if exe.eq_ignore_ascii_case("codex") {
            let (mut rc, mut exec_srv, mut rem) = (false, false, false);
            for t in tokens { rc |= t == "remote-control"; exec_srv |= t == "exec-server"; rem |= t == "--remote" || t.starts_with("--remote="); }
            if rc { parsed.codex_remote.push(pid); }
            else if exec_srv && rem {
                if first.contains("ChatGPT.app/") { parsed.codex_app_local_executor.push(pid); }
                else { parsed.codex_remote.push(pid); }
            }
        } else if exe.eq_ignore_ascii_case("agy")
            && tokens.any(|t| matches!(t, "remote-control" | "--remote-control" | "--remote-agent") || t.starts_with("--remote-control="))
        {
            parsed.antigravity_remote.push(pid);
        }
    }
    parsed
}

fn inspect_under(home: &Path, support: &Path, ps_out: &str) -> LocalIsolationReport {
    let pids = parse_remote_pids_from_ps(ps_out);
    let cli_locked = is_claude_cli_locked(home);
    let profile_dirs = claude_profile_dirs(support);
    let unlocked = profile_dirs.iter().filter(|d| !is_claude_desktop_dir_locked(d)).count();
    let desktop_configs_locked = unlocked == 0;
    let bridged = count_claude_bridged_sessions(&profile_dirs);
    let desktop_app_running = !pids.claude_desktop_pids.is_empty();
    let needs_desktop_restart = STALE_CLAUDE_PIDS.lock().map(|mut g| { g.retain(|p| pids.claude_desktop_pids.contains(p)); !g.is_empty() }).unwrap_or(false);
    let (remote_projects_count, cloud_env_registered) = inspect_codex_global_state(home);
    let any_cloud_bridge_active = !cli_locked || !desktop_configs_locked || needs_desktop_restart
        || !pids.claude_remote.is_empty() || !pids.codex_remote.is_empty() || !pids.antigravity_remote.is_empty();
    LocalIsolationReport {
        claude: ClaudeIsolationStatus { cli_locked, desktop_configs_locked, unlocked_config_count: unlocked, bridged_session_count: bridged, active_remote_pids: pids.claude_remote, desktop_app_running, needs_desktop_restart },
        codex: CodexIsolationStatus { active_remote_pids: pids.codex_remote, app_local_executor_pids: pids.codex_app_local_executor, remote_projects_count, cloud_env_registered },
        antigravity: AntigravityIsolationStatus { active_remote_pids: pids.antigravity_remote },
        any_cloud_bridge_active,
    }
}

fn cached_report() -> Option<LocalIsolationReport> {
    let g = REPORT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().filter(|(at, _)| at.elapsed() <= REPORT_CACHE_TTL).map(|(_, r)| r.clone())
}

pub async fn inspect_local_isolation() -> LocalIsolationReport {
    static FLIGHT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    if let Some(hit) = cached_report() { return hit; }
    let _flight = FLIGHT.lock().await;
    if let Some(hit) = cached_report() { return hit; }
    let Some((home, support)) = default_home_and_support() else { return LocalIsolationReport::default() };
    let ps_out = providers::ps_output(REPORT_CACHE_TTL).await.unwrap_or_default();
    let report = tokio::task::spawn_blocking(move || inspect_under(&home, &support, &ps_out)).await.unwrap_or_default();
    *REPORT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), report.clone()));
    report
}

async fn terminate_pids(pids: &[u32], wait_ms: u64) {
    if pids.is_empty() { return; }
    for &pid in pids.iter().filter(|&&p| p > 1) {
        let _ = Command::new("/bin/kill").args(["-TERM", &pid.to_string()])
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .status().await;
    }
    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
}

pub async fn stop_provider_remote(provider: &str) -> Result<LocalIsolationReport, String> {
    invalidate_report_cache();
    providers::invalidate_ps_cache();
    let before = inspect_local_isolation().await;
    match provider {
        "claude" => {
            let outcome = tokio::task::spawn_blocking(enforce_claude_local_only_lockdown).await.map_err(|e| e.to_string())?;
            if !outcome.errors.is_empty() { return Err(outcome.errors.join("; ")); }
            terminate_pids(&before.claude.active_remote_pids, 250).await;
        }
        "codex" => terminate_pids(&before.codex.active_remote_pids, 300).await,
        "antigravity" => {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
            let path = format!("{}/.local/bin:{}/.bun/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin", home.display(), home.display());
            let _ = Command::new("agy").args(["remote-control", "stop"]).env("PATH", path)
                .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
                .kill_on_drop(true).status().await;
            terminate_pids(&before.antigravity.active_remote_pids, 250).await;
        }
        other => return Err(format!("Unsupported provider: {other}")),
    }
    invalidate_report_cache();
    providers::invalidate_ps_cache();
    Ok(inspect_local_isolation().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nocap-iso-{tag}-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn enforces_claude_lockdown_across_cli_default_and_isolated_profiles_preserving_keys() {
        let root = temp_root("lockdown");
        let (home, support) = (root.join("home"), root.join("support"));
        let iso = support.join("nocap/claude-profiles/shared-1234");
        for d in [home.join(".claude"), support.join("Claude"), iso.clone()] { fs::create_dir_all(&d).unwrap(); }
        fs::write(home.join(".claude/settings.json"), r#"{"model":"opus[1m]","effortLevel":"xhigh","remoteControlAtStartup":true}"#).unwrap();
        fs::write(support.join("Claude/claude_desktop_config.json"), r#"{"preferences":{"ccRemoteControlDefaultEnabled":true,"menuBarEnabled":false}}"#).unwrap();
        fs::write(support.join("Claude/remote-control-state.json"), r#"{"version":1,"identities":{"acct-1":{"serve":"on","folders":{}}}}"#).unwrap();
        fs::write(iso.join("claude_desktop_config.json"), r#"{"preferences":{"remoteToolsDeviceName":"shared-dev"}}"#).unwrap();

        let first = enforce_claude_local_only_lockdown_under(&home, &support);
        assert!(first.errors.is_empty() && first.files_updated == 3 && first.desktop_config_flipped);
        let cli = read_json_value(&home.join(".claude/settings.json")).unwrap();
        assert_eq!((&cli["model"], &cli["effortLevel"], &cli["disableRemoteControl"], &cli["remoteControlAtStartup"]), (&json!("opus[1m]"), &json!("xhigh"), &json!(true), &json!(false)));
        let desk = read_json_value(&support.join("Claude/claude_desktop_config.json")).unwrap();
        assert_eq!((&desk["preferences"]["menuBarEnabled"], &desk["preferences"]["ccRemoteControlDefaultEnabled"]), (&json!(false), &json!(false)));
        assert_eq!(read_json_value(&support.join("Claude/remote-control-state.json")).unwrap()["identities"]["acct-1"]["serve"], "off");
        let iv = read_json_value(&iso.join("claude_desktop_config.json")).unwrap();
        assert_eq!((&iv["preferences"]["remoteToolsDeviceName"], &iv["preferences"]["ccRemoteControlDefaultEnabled"]), (&json!("shared-dev"), &json!(false)));

        let second = enforce_claude_local_only_lockdown_under(&home, &support);
        assert!(second.errors.is_empty() && second.files_updated == 0 && !second.desktop_config_flipped);
        let r = inspect_under(&home, &support, "");
        assert!(r.claude.cli_locked && r.claude.desktop_configs_locked && r.claude.unlocked_config_count == 0 && !r.any_cloud_bridge_active);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_settings_file() {
        let root = temp_root("symlink");
        let (home, support, target) = (root.join("home"), root.join("support"), root.join("outside.json"));
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::write(&target, r#"{"untouched":true}"#).unwrap();
        std::os::unix::fs::symlink(&target, home.join(".claude/settings.json")).unwrap();
        assert!(!enforce_claude_local_only_lockdown_under(&home, &support).errors.is_empty());
        assert_eq!(fs::read_to_string(&target).unwrap(), r#"{"untouched":true}"#);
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
  96002 /usr/local/bin/agy remote-control start\n";
        let p = parse_remote_pids_from_ps(ps);
        assert_eq!((p.claude_desktop_pids, p.claude_remote, p.codex_app_local_executor, p.codex_remote, p.antigravity_remote), (vec![79895], vec![95001, 95002], vec![90951], vec![90952, 90953], vec![96002]));
    }

    #[test]
    fn restart_needed_clears_as_soon_as_pre_lockdown_claude_pids_are_replaced() {
        let root = temp_root("restart-pids");
        let (home, support) = (root.join("home"), root.join("support"));
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(support.join("Claude")).unwrap();
        enforce_claude_local_only_lockdown_under(&home, &support);
        *STALE_CLAUDE_PIDS.lock().unwrap() = vec![79895];
        assert!(inspect_under(&home, &support, "  79895 /Applications/Claude.app/Contents/MacOS/Claude\n").claude.needs_desktop_restart);
        let r = inspect_under(&home, &support, "  99999 /Applications/Claude.app/Contents/MacOS/Claude\n");
        assert!(r.claude.desktop_app_running && !r.claude.needs_desktop_restart);
        let _ = fs::remove_dir_all(&root);
    }
}
