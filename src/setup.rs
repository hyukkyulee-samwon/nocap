use crate::models::PersistedStore;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::process::Command;

static PARENT_APP_AX_TRUSTED: AtomicBool = AtomicBool::new(false);

pub fn set_parent_app_accessibility(trusted: bool) {
    PARENT_APP_AX_TRUSTED.store(trusted, Ordering::Relaxed);
}

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

pub fn is_accessibility_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        if PARENT_APP_AX_TRUSTED.load(Ordering::Relaxed) {
            return true;
        }
        if std::env::var("NOCAP_PARENT_AX").as_deref() == Ok("1") {
            return true;
        }
        unsafe { AXIsProcessTrusted() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupStatus {
    pub is_macos: bool,
    pub accessibility_granted: bool,
    pub accounts_count: usize,
    pub cli_installed: bool,
    pub cli_path: Option<String>,
    pub skills_installed: Vec<String>,
    pub notifications_enabled: bool,
    pub launch_at_login: bool,
    pub ready_count: usize,
    pub total_steps: usize,
}

#[derive(Debug, Deserialize)]
pub struct OpenSettingsReq {
    pub pane: String, // "accessibility" | "notifications"
}

#[derive(Debug, Deserialize)]
pub struct LaunchAtLoginReq {
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct ParentAxReq {
    pub trusted: bool,
}

fn launch_agent_plist_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("Library/LaunchAgents/com.nocap.app.plist"))
}

pub fn is_launch_at_login_enabled() -> bool {
    #[cfg(target_os = "macos")]
    {
        launch_agent_plist_path().is_some_and(|p| p.exists())
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

fn resolve_app_bundle_for_autostart() -> Option<PathBuf> {
    let applications = PathBuf::from("/Applications/nocap.app");
    if applications.is_dir() {
        return Some(applications);
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("app"))
            {
                return Some(anc.to_path_buf());
            }
        }
        // Fallback: check sibling nocap.app next to target/release/nocap
        if let Some(root) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            let local_app = root.join("nocap.app");
            if local_app.is_dir() {
                return Some(local_app);
            }
        }
        return Some(exe);
    }
    None
}

pub fn set_launch_at_login(enabled: bool) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        let plist_path = launch_agent_plist_path()
            .ok_or_else(|| "cannot resolve home directory".to_owned())?;
        if !enabled {
            if plist_path.exists() {
                std::fs::remove_file(&plist_path).map_err(|e| e.to_string())?;
            }
            return Ok(false);
        }

        let target = resolve_app_bundle_for_autostart()
            .ok_or_else(|| "cannot resolve nocap.app path".to_owned())?;
        let target_str = target
            .display()
            .to_string()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");

        let program_args = if target
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            let bin = target.join("Contents/MacOS/nocap");
            let bin_str = bin
                .display()
                .to_string()
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!(
                "        <string>{bin_str}</string>\n        <string>--background</string>"
            )
        } else {
            format!("        <string>{target_str}</string>")
        };

        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.nocap.app</string>
    <key>ProgramArguments</key>
    <array>
{program_args}
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
</dict>
</plist>
"#
        );

        if let Some(parent) = plist_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&plist_path, plist).map_err(|e| e.to_string())?;
        Ok(true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = enabled;
        Ok(false)
    }
}

const EMBEDDED_SKILL_MD: &str = include_str!("../skills/nocap/SKILL.md");

fn detect_cli_path() -> Option<String> {
    let mut candidates = vec![PathBuf::from("/opt/homebrew/bin/nocap")];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".local/bin/nocap"));
    }
    candidates.push(PathBuf::from("/usr/local/bin/nocap"));

    for p in candidates {
        if p.exists() {
            return Some(p.display().to_string());
        }
    }
    None
}

fn detect_installed_skills() -> Vec<String> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let checks = [
        ("Claude Code", home.join(".claude/skills/nocap/SKILL.md")),
        ("OpenAI Codex", home.join(".codex/skills/nocap/SKILL.md")),
        ("Antigravity", home.join(".gemini/config/skills/nocap/SKILL.md")),
    ];
    checks
        .into_iter()
        .filter(|(_, p)| p.exists())
        .map(|(name, _)| name.to_owned())
        .collect()
}

pub fn build_setup_status(store: &PersistedStore) -> SetupStatus {
    let accessibility_granted = is_accessibility_trusted();
    let accounts_count = store.accounts.iter().filter(|a| a.enabled).count();
    let cli_path = detect_cli_path();
    let cli_installed = cli_path.is_some();
    let skills_installed = detect_installed_skills();
    let notifications_enabled = store.notifications.enabled;

    let mut ready_count = 0usize;
    if accounts_count > 0 {
        ready_count += 1;
    }
    if accessibility_granted {
        ready_count += 1;
    }
    if cli_installed && !skills_installed.is_empty() {
        ready_count += 1;
    }
    if notifications_enabled {
        ready_count += 1;
    }

    SetupStatus {
        is_macos: cfg!(target_os = "macos"),
        accessibility_granted,
        accounts_count,
        cli_installed,
        cli_path,
        skills_installed,
        notifications_enabled,
        launch_at_login: is_launch_at_login_enabled(),
        ready_count,
        total_steps: 4,
    }
}

pub async fn open_macos_settings(pane: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let url = match pane {
            "accessibility" => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            "notifications" => "x-apple.systempreferences:com.apple.preference.notifications",
            _ => "x-apple.systempreferences:com.apple.preference.security",
        };
        let status = Command::new("/usr/bin/open")
            .arg(url)
            .status()
            .await
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err("Failed to open System Settings".into())
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pane;
        Ok(())
    }
}

pub fn install_cli_and_skills() -> Result<(String, Vec<String>), String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot resolve executable: {e}"))?;
    let home = dirs::home_dir().ok_or_else(|| "cannot resolve home directory".to_owned())?;

    // 1. Symlink CLI to ~/.local/bin/nocap and /opt/homebrew/bin/nocap (if writable)
    let local_bin = home.join(".local/bin");
    std::fs::create_dir_all(&local_bin).map_err(|e| e.to_string())?;
    let local_link = local_bin.join("nocap");
    replace_symlink(&exe, &local_link)?;

    let mut primary_link = local_link.display().to_string();
    let brew_bin = Path::new("/opt/homebrew/bin");
    if brew_bin.is_dir() {
        let brew_link = brew_bin.join("nocap");
        if replace_symlink(&exe, &brew_link).is_ok() {
            primary_link = brew_link.display().to_string();
        }
    }

    // 2. Install thin SKILL.md for detected coding agents
    let targets = [
        ("Claude Code", home.join(".claude"), home.join(".claude/skills/nocap/SKILL.md")),
        ("OpenAI Codex", home.join(".codex"), home.join(".codex/skills/nocap/SKILL.md")),
        (
            "Antigravity",
            home.join(".gemini/config/skills"),
            home.join(".gemini/config/skills/nocap/SKILL.md"),
        ),
    ];

    let mut installed = Vec::new();
    for (name, root, dest) in targets {
        if root.exists() {
            if let Some(parent) = dest.parent() {
                if std::fs::create_dir_all(parent).is_ok()
                    && std::fs::write(&dest, EMBEDDED_SKILL_MD).is_ok()
                {
                    installed.push(name.to_owned());
                }
            }
        }
    }

    Ok((primary_link, installed))
}

fn replace_symlink(target: &Path, link: &Path) -> Result<(), String> {
    if link.exists() || link.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(link);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        std::fs::copy(target, link)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
