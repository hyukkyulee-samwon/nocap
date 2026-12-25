use crate::models::PersistedStore;
use serde::{Deserialize, Serialize};
use std::{path::{Path, PathBuf}, sync::atomic::{AtomicBool, Ordering}};

static PARENT_APP_AX_TRUSTED: AtomicBool = AtomicBool::new(false);
const EMBEDDED_SKILL_MD: &str = include_str!("../skills/nocap/SKILL.md");
const SKILL_TARGETS: &[(&str, &str, &str)] = &[
    ("Claude Code", ".claude", ".claude/skills/nocap/SKILL.md"),
    ("OpenAI Codex", ".codex", ".codex/skills/nocap/SKILL.md"),
    ("Antigravity", ".gemini/config/skills", ".gemini/config/skills/nocap/SKILL.md"),
];

pub fn set_parent_app_accessibility(trusted: bool) { PARENT_APP_AX_TRUSTED.store(trusted, Ordering::Relaxed); }

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" { fn AXIsProcessTrusted() -> u8; }

pub fn is_accessibility_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        PARENT_APP_AX_TRUSTED.load(Ordering::Relaxed)
            || std::env::var("NOCAP_PARENT_AX").as_deref() == Ok("1")
            || unsafe { AXIsProcessTrusted() != 0 }
    }
    #[cfg(not(target_os = "macos"))] { true }
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupStatus {
    pub is_macos: bool,
    pub accessibility_granted: bool,
    pub accounts_count: usize,
    pub cli_installed: bool,
    /// The CLI at `cli_path` is the binary answering this request. False also covers a CLI linked
    /// to another copy of the same version, such as a repo build beside the app bundle.
    pub cli_up_to_date: bool,
    pub cli_path: Option<String>,
    pub skills_installed: Vec<String>,
    pub notifications_enabled: bool,
    pub launch_at_login: bool,
    pub ready_count: usize,
    pub total_steps: usize,
}

#[derive(Debug, Deserialize)] pub struct OpenSettingsReq { pub pane: String }
#[derive(Debug, Deserialize)] pub struct LaunchAtLoginReq { pub enabled: bool }
#[derive(Debug, Deserialize)] pub struct ParentAxReq { pub trusted: bool }

const LAUNCH_AGENT_LABEL: &str = "local.nocap.app";
const LEGACY_LAUNCH_AGENT_LABEL: &str = "com.nocap.app";

fn launch_agent_plist_in(home: &Path, label: &str) -> PathBuf {
    home.join("Library/LaunchAgents").join(format!("{label}.plist"))
}

fn launch_agent_plist_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| launch_agent_plist_in(&h, LAUNCH_AGENT_LABEL))
}

fn legacy_launch_agent_plist_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| launch_agent_plist_in(&h, LEGACY_LAUNCH_AGENT_LABEL))
}

pub fn is_launch_at_login_enabled() -> bool {
    cfg!(target_os = "macos")
        && (launch_agent_plist_path().is_some_and(|p| p.exists())
            || legacy_launch_agent_plist_path().is_some_and(|p| p.exists()))
}

#[cfg(target_os = "macos")]
fn is_app_bundle(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

#[cfg(target_os = "macos")]
fn xml_escape(p: &Path) -> String {
    p.display().to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(target_os = "macos")]
#[optimize(size)]
fn build_launch_agent_plist(target: &Path) -> String {
    let args = if is_app_bundle(target) {
        format!("        <string>{}</string>\n        <string>--background</string>", xml_escape(&target.join("Contents/MacOS/nocap")))
    } else {
        format!("        <string>{}</string>", xml_escape(target))
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n    <key>Label</key>\n    <string>{LAUNCH_AGENT_LABEL}</string>\n\
             <key>ProgramArguments</key>\n    <array>\n{args}\n    </array>\n\
             <key>RunAtLoad</key>\n    <true/>\n    <key>KeepAlive</key>\n    <false/>\n</dict>\n</plist>\n"
    )
}

#[cfg(all(target_os = "macos", not(test)))]
fn launchctl_gui_domain() -> String {
    unsafe extern "C" { fn getuid() -> u32; }
    format!("gui/{}", unsafe { getuid() })
}

#[cfg(all(target_os = "macos", not(test)))]
fn launchctl_bootout(domain: &str, label: &str) {
    let _ = std::process::Command::new("/bin/launchctl")
        .args(["bootout", &format!("{domain}/{label}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(all(target_os = "macos", not(test)))]
fn launchctl_bootstrap(domain: &str, plist_path: &Path) {
    match std::process::Command::new("/bin/launchctl")
        .arg("bootstrap")
        .arg(domain)
        .arg(plist_path)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) if !out.status.success() => {
            tracing::warn!(
                "launchctl bootstrap {} failed (status={}): {}",
                plist_path.display(),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Err(e) => tracing::warn!("launchctl bootstrap error: {e}"),
        _ => {}
    }
}

#[cfg(target_os = "macos")]
fn resolve_app_bundle_for_autostart() -> Option<PathBuf> {
    let apps = PathBuf::from("/Applications/nocap.app");
    if apps.is_dir() { return Some(apps); }
    let exe = std::env::current_exe().ok()?;
    exe.ancestors().find(|a| is_app_bundle(a)).map(Path::to_path_buf)
        .or_else(|| exe.ancestors().nth(3).map(|r| r.join("nocap.app")).filter(|p| p.is_dir()))
        .or(Some(exe))
}

#[cfg(target_os = "macos")]
#[optimize(size)]
fn write_or_remove_launch_agent_in(home: &Path, target: Option<&Path>, enabled: bool) -> Result<(PathBuf, bool), String> {
    let plist_path = launch_agent_plist_in(home, LAUNCH_AGENT_LABEL);
    let legacy_path = launch_agent_plist_in(home, LEGACY_LAUNCH_AGENT_LABEL);
    if legacy_path.exists() { let _ = std::fs::remove_file(&legacy_path); }
    if !enabled {
        if plist_path.exists() { std::fs::remove_file(&plist_path).map_err(|e| e.to_string())?; }
        return Ok((plist_path, false));
    }
    let target = target.ok_or("cannot resolve nocap.app path")?;
    let plist = build_launch_agent_plist(target);
    if let Some(p) = plist_path.parent() { std::fs::create_dir_all(p).map_err(|e| e.to_string())?; }
    std::fs::write(&plist_path, plist).map_err(|e| e.to_string())?;
    Ok((plist_path, true))
}

#[optimize(size)]
pub fn set_launch_at_login(enabled: bool) -> Result<bool, String> {
    #[cfg(not(target_os = "macos"))] { let _ = enabled; return Ok(false); }
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().ok_or("cannot resolve home directory")?;
        #[cfg(not(test))]
        let domain = launchctl_gui_domain();
        #[cfg(not(test))]
        {
            launchctl_bootout(&domain, LEGACY_LAUNCH_AGENT_LABEL);
            launchctl_bootout(&domain, LAUNCH_AGENT_LABEL);
        }
        let target = enabled.then(resolve_app_bundle_for_autostart).flatten();
        let (plist_path, active) = write_or_remove_launch_agent_in(&home, target.as_deref(), enabled)?;
        #[cfg(not(test))]
        if active {
            launchctl_bootstrap(&domain, &plist_path);
        }
        let _ = &plist_path;
        Ok(active)
    }
}

/// `metadata` follows symlinks, so a dangling link is rejected too.
fn is_executable_cli_binary(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    true
}

/// Whether the CLI link resolves to the binary that is running now.
fn cli_matches_executable(cli_path: &Path, current_exe: Option<&Path>) -> bool {
    let canonical = |p: &Path| std::fs::canonicalize(p).ok();
    current_exe.and_then(canonical).is_some_and(|exe| canonical(cli_path) == Some(exe))
}

fn detect_cli_status_from_candidates(
    candidates: &[PathBuf],
    current_exe: Option<&Path>,
) -> (Option<String>, bool) {
    let Some(found) = candidates.iter().find(|p| is_executable_cli_binary(p)) else {
        return (None, false);
    };
    let up_to_date = cli_matches_executable(found, current_exe);
    (Some(found.display().to_string()), up_to_date)
}

fn detect_cli_status() -> (Option<String>, bool) {
    let candidates: Vec<PathBuf> = [
        Some(PathBuf::from("/opt/homebrew/bin/nocap")),
        dirs::home_dir().map(|h| h.join(".local/bin/nocap")),
        Some(PathBuf::from("/usr/local/bin/nocap")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let current_exe = std::env::current_exe().ok();
    detect_cli_status_from_candidates(&candidates, current_exe.as_deref())
}

fn detect_installed_skills() -> Vec<String> {
    let Some(home) = dirs::home_dir() else { return Vec::new() };
    SKILL_TARGETS.iter().filter(|(_, _, s)| home.join(s).exists()).map(|(n, _, _)| (*n).to_owned()).collect()
}

#[optimize(size)]
pub fn build_setup_status(store: &PersistedStore) -> SetupStatus {
    let (accessibility_granted, accounts_count) = (is_accessibility_trusted(), store.accounts.iter().filter(|a| a.enabled).count());
    let ((cli_path, cli_up_to_date), skills_installed, notifications_enabled) = (detect_cli_status(), detect_installed_skills(), store.notifications.enabled);
    let cli_installed = cli_path.is_some();
    let ready_count = [accounts_count > 0, accessibility_granted, cli_installed && !skills_installed.is_empty(), notifications_enabled]
        .into_iter().filter(|&b| b).count();
    SetupStatus {
        is_macos: cfg!(target_os = "macos"), accessibility_granted, accounts_count, cli_installed, cli_up_to_date, cli_path,
        skills_installed, notifications_enabled, launch_at_login: is_launch_at_login_enabled(), ready_count, total_steps: 4,
    }
}

#[optimize(size)]
pub async fn open_macos_settings(pane: &str) -> Result<(), String> {
    #[cfg(not(target_os = "macos"))] { let _ = pane; return Ok(()); }
    #[cfg(target_os = "macos")]
    {
        let url = match pane {
            "accessibility" => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
            "notifications" => "x-apple.systempreferences:com.apple.preference.notifications",
            _ => "x-apple.systempreferences:com.apple.preference.security",
        };
        let st = tokio::process::Command::new("/usr/bin/open").arg(url).status().await.map_err(|e| e.to_string())?;
        st.success().then_some(()).ok_or_else(|| "Failed to open System Settings".into())
    }
}

#[optimize(size)]
pub fn install_cli_and_skills() -> Result<(String, Vec<String>), String> {
    let exe = std::env::current_exe()
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        .map_err(|e| format!("cannot resolve executable: {e}"))?;
    let home = dirs::home_dir().ok_or("cannot resolve home directory")?;
    let local_bin = home.join(".local/bin");
    std::fs::create_dir_all(&local_bin).map_err(|e| e.to_string())?;
    let local_link = local_bin.join("nocap");
    replace_symlink(&exe, &local_link)?;
    let mut primary_link = local_link.display().to_string();
    let brew = Path::new("/opt/homebrew/bin");
    if brew.is_dir() && replace_symlink(&exe, &brew.join("nocap")).is_ok() {
        primary_link = brew.join("nocap").display().to_string();
    }
    let mut installed = Vec::new();
    for (name, root, dest) in SKILL_TARGETS {
        let dest = home.join(dest);
        if home.join(root).exists() && dest.parent().is_some_and(|p| std::fs::create_dir_all(p).is_ok()) && std::fs::write(&dest, EMBEDDED_SKILL_MD).is_ok() {
            installed.push((*name).to_owned());
        }
    }
    #[cfg(all(target_os = "macos", not(test)))]
    if legacy_launch_agent_plist_path().is_some_and(|p| p.exists()) {
        let _ = set_launch_at_login(true);
    }
    Ok((primary_link, installed))
}

fn replace_symlink(target: &Path, link: &Path) -> Result<(), String> {
    if link == target || std::fs::canonicalize(link).ok().as_deref() == Some(target) {
        return Ok(());
    }
    if link.exists() || link.symlink_metadata().is_ok() { let _ = std::fs::remove_file(link); }
    #[cfg(unix)] { std::os::unix::fs::symlink(target, link).map_err(|e| e.to_string()) }
    #[cfg(not(unix))] { std::fs::copy(target, link).map(|_| ()).map_err(|e| e.to_string()) }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn launch_agent_uses_local_label_and_removes_legacy_plist() {
        let tmp = std::env::temp_dir().join(format!("nocap-setup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let agents_dir = tmp.join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let legacy = launch_agent_plist_in(&tmp, LEGACY_LAUNCH_AGENT_LABEL);
        std::fs::write(&legacy, "legacy").unwrap();

        let (plist, active) = write_or_remove_launch_agent_in(&tmp, Some(Path::new("/Applications/nocap.app")), true).unwrap();
        assert!(active);
        assert_eq!(plist.file_name().and_then(|n| n.to_str()), Some("local.nocap.app.plist"));
        assert!(!legacy.exists(), "legacy com.nocap.app.plist must be removed");
        let content = std::fs::read_to_string(&plist).unwrap();
        assert!(content.contains("<string>local.nocap.app</string>"));
        assert!(!content.contains("com.nocap.app"));
        assert!(content.contains("/Applications/nocap.app/Contents/MacOS/nocap"));

        let (_, active_off) = write_or_remove_launch_agent_in(&tmp, None, false).unwrap();
        assert!(!active_off && !plist.exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn detect_cli_rejects_broken_symlinks_non_executables_and_flags_target_drift() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("nocap-cli-detect-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let running_exe = tmp.join("nocap-running");
        std::fs::write(&running_exe, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&running_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let stale_exe = tmp.join("nocap-stale");
        std::fs::write(&stale_exe, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&stale_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let non_exec = tmp.join("nocap-nonexec");
        std::fs::write(&non_exec, b"not executable").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();

        let dir_candidate = tmp.join("nocap-dir");
        std::fs::create_dir_all(&dir_candidate).unwrap();

        let dangling_link = tmp.join("nocap-dangling");
        std::os::unix::fs::symlink(tmp.join("does-not-exist"), &dangling_link).unwrap();

        assert_eq!(
            detect_cli_status_from_candidates(
                &[dangling_link.clone(), non_exec.clone(), dir_candidate.clone()],
                Some(&running_exe),
            ),
            (None, false)
        );

        let valid_link = tmp.join("nocap-link");
        replace_symlink(&running_exe, &valid_link).unwrap();
        assert_eq!(
            detect_cli_status_from_candidates(
                &[dangling_link.clone(), non_exec.clone(), valid_link.clone()],
                Some(&running_exe),
            ),
            (Some(valid_link.display().to_string()), true)
        );

        // Re-pointing the symlink to a different binary keeps cli_path populated while reporting cli_up_to_date = false.
        replace_symlink(&stale_exe, &valid_link).unwrap();
        assert_eq!(
            detect_cli_status_from_candidates(std::slice::from_ref(&valid_link), Some(&running_exe)),
            (Some(valid_link.display().to_string()), false)
        );

        let status = build_setup_status(&PersistedStore::default());
        let wire = serde_json::to_value(&status).unwrap();
        for required_key in [
            "is_macos",
            "accessibility_granted",
            "accounts_count",
            "cli_installed",
            "cli_up_to_date",
            "cli_path",
            "skills_installed",
            "notifications_enabled",
            "launch_at_login",
            "ready_count",
            "total_steps",
        ] {
            assert!(wire.get(required_key).is_some(), "missing SetupStatus wire key: {required_key}");
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
