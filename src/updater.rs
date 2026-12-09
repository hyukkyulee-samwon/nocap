use crate::notifier;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{process::Command, sync::RwLock};

pub const GITHUB_REPO: &str = "hyukkyulee-samwon/nocap";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CURRENT_COMMIT: &str = env!("NOCAP_GIT_SHA");
const BUILD_REPO_DIR: &str = env!("NOCAP_BUILD_REPO_DIR");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdaterPrefs {
    #[serde(default = "default_true")]
    pub auto_check: bool,
    #[serde(default = "default_true")]
    pub auto_install_releases: bool,
}

fn default_true() -> bool {
    true
}

impl Default for UpdaterPrefs {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_install_releases: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatus {
    pub current_version: String,
    pub current_commit: String,
    pub latest_version: Option<String>,
    pub latest_commit: Option<String>,
    pub update_available: bool,
    pub update_kind: Option<String>, // "release" | "commit"
    pub release_notes: Option<String>,
    pub release_url: Option<String>,
    pub download_url: Option<String>,
    pub install_mode: String, // "app_bundle" | "git_repo" | "binary"
    pub can_self_update: bool,
    pub repo_dir: Option<String>,
    pub prefs: UpdaterPrefs,
    pub updating: bool,
    pub progress: Option<String>,
    pub last_error: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct UpdatePrefsReq {
    pub auto_check: Option<bool>,
    pub auto_install_releases: Option<bool>,
}

pub struct UpdateManager {
    inner: RwLock<UpdateStatus>,
}

fn prefs_path() -> Option<PathBuf> {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .map(|d| d.join("nocap/updater.json"))
}

fn load_prefs() -> UpdaterPrefs {
    let Some(p) = prefs_path() else {
        return UpdaterPrefs::default();
    };
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_prefs(prefs: &UpdaterPrefs) {
    let Some(p) = prefs_path() else {
        return;
    };
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(prefs) {
        let _ = std::fs::write(p, raw);
    }
}

fn detect_repo_dir() -> Option<PathBuf> {
    let source_repo = option_env!("NOCAP_UPDATE_SOURCE_REPO").unwrap_or(BUILD_REPO_DIR);
    if !source_repo.is_empty() {
        let p = PathBuf::from(source_repo);
        if p.join(".git").exists() && p.join("Cargo.toml").exists() {
            return Some(p);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join(".git").exists() && cwd.join("Cargo.toml").exists() {
            return Some(cwd);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join(".git").exists() && anc.join("Cargo.toml").exists() {
                return Some(anc.to_path_buf());
            }
        }
    }
    None
}

fn detect_app_bundle() -> Option<PathBuf> {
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
    }
    let apps = PathBuf::from("/Applications/nocap.app");
    if apps.is_dir() {
        return Some(apps);
    }
    None
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let core = clean.split('-').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn default_macos_asset_name() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "nocap-macos-arm64.zip"
    } else {
        "nocap-macos-x86_64.zip"
    }
}

fn parse_release_tag_from_url(location: &str) -> Option<String> {
    let (_, tail) = location.split_once("/releases/tag/")?;
    let tag = tail.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        return None;
    }
    Some(tag.to_owned())
}

/// Zero-rate-limit fallback: follows GitHub's web `/releases/latest` 302 redirect
/// (`Location: .../releases/tag/vX.Y.Z`) which is NOT subject to GitHub REST API's 60 req/hr IP cap.
async fn fetch_latest_release_via_redirect(ua: &str) -> Option<(String, String, String)> {
    let no_redirect = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .ok()?;
    let url = format!("https://github.com/{GITHUB_REPO}/releases/latest");
    let resp = no_redirect
        .head(&url)
        .header("User-Agent", ua)
        .send()
        .await
        .ok()?;
    let loc = resp.headers().get("location")?.to_str().ok()?;
    let tag = parse_release_tag_from_url(loc)?;
    let ver = tag.trim_start_matches(['v', 'V']).to_owned();
    if parse_semver(&ver).is_none() {
        return None;
    }
    let release_url = format!("https://github.com/{GITHUB_REPO}/releases/tag/{tag}");
    let download_url = format!(
        "https://github.com/{GITHUB_REPO}/releases/download/{tag}/{}",
        default_macos_asset_name()
    );
    Some((ver, release_url, download_url))
}

fn select_macos_asset_url(assets: &[Value]) -> Option<String> {
    let arch_pref = if cfg!(target_arch = "aarch64") {
        ["nocap-macos-arm64.zip", "nocap-macos-universal.zip", "nocap-macos.zip"]
    } else {
        ["nocap-macos-x86_64.zip", "nocap-macos-universal.zip", "nocap-macos.zip"]
    };
    for wanted in arch_pref {
        for asset in assets {
            let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
            if name.eq_ignore_ascii_case(wanted) {
                if let Some(url) = asset.get("browser_download_url").and_then(Value::as_str) {
                    return Some(url.to_owned());
                }
            }
        }
    }
    // Fallback: any macos .zip
    for asset in assets {
        let name = asset
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if name.contains("macos") && name.ends_with(".zip") {
            if let Some(url) = asset.get("browser_download_url").and_then(Value::as_str) {
                return Some(url.to_owned());
            }
        }
    }
    None
}

fn enriched_path() -> String {
    let mut parts = Vec::new();
    if let Some(home) = dirs::home_dir() {
        parts.push(home.join(".cargo/bin").display().to_string());
        parts.push(home.join(".bun/bin").display().to_string());
        parts.push(home.join(".local/bin").display().to_string());
    }
    parts.push("/opt/homebrew/bin".into());
    parts.push("/usr/local/bin".into());
    parts.push("/usr/bin".into());
    parts.push("/bin".into());
    if let Ok(existing) = std::env::var("PATH") {
        if !existing.is_empty() {
            parts.push(existing);
        }
    }
    parts.join(":")
}

impl UpdateManager {
    pub fn new() -> Self {
        let repo = detect_repo_dir();
        let app = detect_app_bundle();
        let install_mode = if app.is_some() {
            "app_bundle"
        } else if repo.is_some() {
            "git_repo"
        } else {
            "binary"
        };
        let can_self_update = cfg!(target_os = "macos") && (app.is_some() || repo.is_some());
        let prefs = load_prefs();

        Self {
            inner: RwLock::new(UpdateStatus {
                current_version: CURRENT_VERSION.to_owned(),
                current_commit: CURRENT_COMMIT.to_owned(),
                latest_version: None,
                latest_commit: None,
                update_available: false,
                update_kind: None,
                release_notes: None,
                release_url: Some(format!("https://github.com/{GITHUB_REPO}/releases")),
                download_url: None,
                install_mode: install_mode.to_owned(),
                can_self_update,
                repo_dir: repo.map(|p| p.display().to_string()),
                prefs,
                updating: false,
                progress: None,
                last_error: None,
                checked_at: None,
            }),
        }
    }

    pub async fn status(&self) -> UpdateStatus {
        self.inner.read().await.clone()
    }

    pub async fn set_prefs(&self, req: UpdatePrefsReq) -> UpdateStatus {
        let mut g = self.inner.write().await;
        if let Some(v) = req.auto_check {
            g.prefs.auto_check = v;
        }
        if let Some(v) = req.auto_install_releases {
            g.prefs.auto_install_releases = v;
        }
        save_prefs(&g.prefs);
        g.clone()
    }

    /// Check GitHub Releases (and latest `main` commit for git-cloned installs).
    pub async fn check_for_updates(&self, http: &Client, force: bool) -> UpdateStatus {
        {
            let cur = self.inner.read().await;
            if !force {
                if let Some(checked) = cur.checked_at {
                    if (Utc::now() - checked).num_minutes() < 30 {
                        return cur.clone();
                    }
                }
            }
        }

        let ua = format!("nocap/{CURRENT_VERSION}");
        let mut latest_version: Option<String> = None;
        let mut release_notes: Option<String> = None;
        let mut release_url: Option<String> =
            Some(format!("https://github.com/{GITHUB_REPO}/releases"));
        let mut download_url: Option<String> = None;
        let mut last_error: Option<String> = None;

        // 1. Check latest GitHub Release (with automatic zero-rate-limit redirect fallback on 403/429)
        let rel_api = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
        let mut api_rate_limited = false;
        match http
            .get(&rel_api)
            .header("User-Agent", &ua)
            .header("Accept", "application/vnd.github+json")
            .timeout(std::time::Duration::from_secs(8))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(val) = resp.json::<Value>().await {
                    latest_version = val
                        .get("tag_name")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().trim_start_matches(['v', 'V']).to_owned());
                    release_notes = val
                        .get("body")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    if let Some(url) = val.get("html_url").and_then(Value::as_str) {
                        release_url = Some(url.to_owned());
                    }
                    if let Some(assets) = val.get("assets").and_then(Value::as_array) {
                        download_url = select_macos_asset_url(assets);
                    }
                }
            }
            Ok(resp) if resp.status().as_u16() == 403 || resp.status().as_u16() == 429 => {
                api_rate_limited = true;
                if let Some((ver, r_url, d_url)) = fetch_latest_release_via_redirect(&ua).await {
                    latest_version = Some(ver);
                    release_url = Some(r_url);
                    download_url = Some(d_url);
                } else {
                    last_error = Some(format!("GitHub API HTTP {}", resp.status()));
                }
            }
            Ok(resp) => {
                if let Some((ver, r_url, d_url)) = fetch_latest_release_via_redirect(&ua).await {
                    latest_version = Some(ver);
                    release_url = Some(r_url);
                    download_url = Some(d_url);
                } else {
                    last_error = Some(format!("GitHub API HTTP {}", resp.status()));
                }
            }
            Err(e) => {
                if let Some((ver, r_url, d_url)) = fetch_latest_release_via_redirect(&ua).await {
                    latest_version = Some(ver);
                    release_url = Some(r_url);
                    download_url = Some(d_url);
                } else {
                    last_error = Some(format!("Update check failed: {e}"));
                }
            }
        }

        let has_release_update = latest_version
            .as_deref()
            .is_some_and(|lv| is_newer_version(lv, CURRENT_VERSION));

        // 2. For git-repo installs (no newer semver release yet), also check if `main` has new commits
        let repo_dir_opt = self.inner.read().await.repo_dir.clone();
        let mut latest_commit: Option<String> = None;
        let mut has_commit_update = false;
        if !api_rate_limited && !has_release_update && repo_dir_opt.is_some() && CURRENT_COMMIT != "unknown" {
            let commit_api = format!("https://api.github.com/repos/{GITHUB_REPO}/commits/main");
            if let Ok(resp) = http
                .get(&commit_api)
                .header("User-Agent", &ua)
                .header("Accept", "application/vnd.github+json")
                .timeout(std::time::Duration::from_secs(6))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(val) = resp.json::<Value>().await {
                        if let Some(sha) = val.get("sha").and_then(Value::as_str) {
                            let valid_sha =
                                sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit());
                            let short = sha.chars().take(7).collect::<String>();
                            if valid_sha && !short.is_empty() && short != CURRENT_COMMIT {
                                // Only treat remote `main` as an update if it is NOT already an ancestor
                                // of our local HEAD (prevents false "새 커밋 있음" when running local builds ahead of origin).
                                let already_included = if let Some(ref rd) = repo_dir_opt {
                                    Command::new("/usr/bin/git")
                                        .args([
                                            "-c",
                                            "core.fsmonitor=false",
                                            "-c",
                                            "core.hooksPath=/dev/null",
                                            "-c",
                                            "safe.bareRepository=explicit",
                                            "merge-base",
                                            "--is-ancestor",
                                            sha,
                                            CURRENT_COMMIT,
                                        ])
                                        .current_dir(rd)
                                        .status()
                                        .await
                                        .is_ok_and(|s| s.success())
                                } else {
                                    false
                                };
                                if !already_included {
                                    has_commit_update = true;
                                    release_notes = val
                                        .pointer("/commit/message")
                                        .and_then(Value::as_str)
                                        .map(|s| s.lines().next().unwrap_or(s).to_owned());
                                    release_url = val
                                        .get("html_url")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                        .or(release_url);
                                }
                            }
                            latest_commit = Some(short);
                        }
                    }
                }
            }
        }

        // Only mark release update available if we either have a downloadable binary zip OR a local git repo to build from
        let can_apply_release = download_url.is_some() || repo_dir_opt.is_some();
        let update_available =
            (has_release_update && can_apply_release) || has_commit_update;
        let update_kind = if has_release_update && can_apply_release {
            Some("release".into())
        } else if has_commit_update {
            Some("commit".into())
        } else {
            None
        };

        let mut g = self.inner.write().await;
        g.latest_version = latest_version;
        g.latest_commit = latest_commit;
        g.update_available = update_available;
        g.update_kind = update_kind;
        g.release_notes = release_notes;
        g.release_url = release_url;
        g.download_url = download_url;
        g.last_error = last_error;
        g.checked_at = Some(Utc::now());
        g.clone()
    }

    /// Background auto-update check (called after boot & periodically every 6h).
    /// - Always checks if `prefs.auto_check` is enabled.
    /// - If a newer official GitHub Release with a prebuilt `.zip` asset exists AND
    ///   `prefs.auto_install_releases` is ON AND the user isn't inside a dirty local dev repo,
    ///   automatically downloads, swaps `/Applications/nocap.app`, and relaunches!
    /// - Otherwise sends a friendly macOS notification banner so the user can update in 1 click.
    pub async fn run_background_check(self: &Arc<Self>, http: &Client, notify_enabled: bool) {
        if !self.inner.read().await.prefs.auto_check {
            return;
        }
        let st = self.check_for_updates(http, true).await;
        if !st.update_available {
            return;
        }

        let is_clean_release_zip = st.update_kind.as_deref() == Some("release")
            && st.download_url.is_some()
            && st.repo_dir.is_none();

        if st.prefs.auto_install_releases && is_clean_release_zip {
            tracing::info!(
                "Auto-installing new nocap release v{}...",
                st.latest_version.as_deref().unwrap_or("latest")
            );
            let _ = self.apply_update(http).await;
            return;
        }

        if notify_enabled {
            let ver = st
                .latest_version
                .as_deref()
                .map(|v| format!("v{v}"))
                .or_else(|| st.latest_commit.clone())
                .unwrap_or_else(|| "latest".into());
            notifier::enqueue_notification(
                &format!("nocap {ver} available"),
                "Click to open Settings and install the latest version.",
                "open_update",
            );
        }
    }

    /// Apply the latest update (prefers prebuilt GitHub Release `.zip`; falls back to `git pull` + `build-app.sh`).
    pub async fn apply_update(self: &Arc<Self>, http: &Client) -> Result<UpdateStatus, String> {
        // Atomically claim the `updating` lock BEFORE any network await to prevent concurrent updates
        {
            let mut g = self.inner.write().await;
            if g.updating {
                return Err("Update is already in progress".into());
            }
            g.updating = true;
            g.last_error = None;
            g.progress = Some("Checking latest version...".into());
        }

        // Ensure we have fresh metadata; release lock cleanly if already up to date
        let st = self.check_for_updates(http, true).await;
        if !st.update_available {
            let mut g = self.inner.write().await;
            g.updating = false;
            g.progress = None;
            return Err("Already up to date".into());
        }
        {
            let mut g = self.inner.write().await;
            g.progress = Some("Preparing update...".into());
        }

        let mgr = Arc::clone(self);
        let http_cloned = http.clone();
        let download_url = st.download_url.clone();
        let repo_dir = st.repo_dir.clone();
        let update_kind = st.update_kind.clone();

        tokio::spawn(async move {
            let res = if let (Some(url), Some("release")) = (download_url, update_kind.as_deref()) {
                mgr.install_from_release_zip(&http_cloned, &url).await
            } else if let Some(repo) = repo_dir {
                mgr.install_from_git_repo(&repo).await
            } else {
                Err("No downloadable release asset or local git repository found".into())
            };

            let mut g = mgr.inner.write().await;
            g.updating = false;
            match res {
                Ok(msg) => {
                    g.progress = Some(msg);
                    g.last_error = None;
                    g.update_available = false;
                }
                Err(e) => {
                    g.progress = None;
                    g.last_error = Some(e);
                }
            }
        });

        Ok(self.status().await)
    }

    async fn set_progress(&self, msg: &str) {
        let mut g = self.inner.write().await;
        g.progress = Some(msg.to_owned());
    }

    async fn install_from_release_zip(&self, http: &Client, url: &str) -> Result<String, String> {
        let expected_prefix = format!("https://github.com/{GITHUB_REPO}/releases/download/");
        if !url.starts_with(&expected_prefix) {
            return Err("Refusing update from untrusted URL".into());
        }

        self.set_progress("Downloading latest nocap.app...").await;
        let tmp_dir = std::env::temp_dir().join(format!("nocap-update-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
        let res = self.download_extract_and_schedule(http, url, &tmp_dir).await;
        if res.is_err() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
        }
        res
    }

    async fn download_extract_and_schedule(
        &self,
        http: &Client,
        url: &str,
        tmp_dir: &Path,
    ) -> Result<String, String> {
        const MAX_ZIP_BYTES: u64 = 150 * 1024 * 1024;
        let zip_path = tmp_dir.join("nocap.zip");

        let resp = http
            .get(url)
            .header("User-Agent", format!("nocap/{CURRENT_VERSION}"))
            .timeout(std::time::Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| format!("Download failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Download HTTP {}", resp.status()));
        }
        if resp.content_length().is_some_and(|len| len > MAX_ZIP_BYTES) {
            return Err("Release archive exceeds 150 MB safety limit".into());
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("Read download failed: {e}"))?;
        if bytes.len() as u64 > MAX_ZIP_BYTES {
            return Err("Release archive exceeds 150 MB safety limit".into());
        }
        std::fs::write(&zip_path, &bytes).map_err(|e| e.to_string())?;

        self.set_progress("Extracting & verifying update...").await;
        let extract_dir = tmp_dir.join("extracted");
        std::fs::create_dir_all(&extract_dir).map_err(|e| e.to_string())?;
        let unzip = Command::new("/usr/bin/ditto")
            .args([
                "-xk",
                &zip_path.display().to_string(),
                &extract_dir.display().to_string(),
            ])
            .status()
            .await
            .map_err(|e| format!("Extract failed: {e}"))?;
        if !unzip.success() {
            return Err("Failed to unzip release archive".into());
        }

        let new_app = extract_dir.join("nocap.app");
        if !new_app.join("Contents/MacOS/nocap").is_file()
            || !new_app.join("Contents/Resources/nocap-server").is_file()
        {
            return Err("Invalid release archive: nocap.app missing expected binaries".into());
        }

        // Verify bundle identifier matches nocap before stripping quarantine or swapping
        let plist_raw = std::fs::read_to_string(new_app.join("Contents/Info.plist"))
            .map_err(|_| "Invalid release archive: missing Info.plist".to_owned())?;
        if !plist_raw.contains("local.nocap.app") {
            return Err("Invalid release archive: bundle identifier mismatch".into());
        }
        let cs = Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict", &new_app.display().to_string()])
            .status()
            .await
            .map_err(|e| format!("codesign check failed: {e}"))?;
        if !cs.success() {
            return Err("Release bundle failed codesign verification".into());
        }

        // Remove quarantine attribute on verified archive so macOS relaunches smoothly
        let _ = Command::new("/usr/bin/xattr")
            .args(["-dr", "com.apple.quarantine", &new_app.display().to_string()])
            .status()
            .await;

        let target_app = detect_app_bundle().unwrap_or_else(|| PathBuf::from("/Applications/nocap.app"));
        self.set_progress("Restarting nocap to apply update...").await;
        schedule_swap_and_relaunch(Some(&new_app), Some(tmp_dir), &target_app)?;
        Ok("Update ready! Restarting nocap...".into())
    }

    async fn install_from_git_repo(&self, repo_dir: &str) -> Result<String, String> {
        let repo = Path::new(repo_dir);
        let path_env = enriched_path();

        ensure_clean_main(repo).await?;
        self.set_progress("Fetching latest changes from GitHub...")
            .await;
        run_git(repo, &["fetch", "origin", "main"]).await?;

        let tree = UpdateWorktree::checkout(repo).await?;
        let commit = run_git(&tree.path, &["rev-parse", "HEAD"]).await?;
        let commit = std::str::from_utf8(&commit)
            .map_err(|e| e.to_string())?
            .trim();

        self.set_progress("Installing locked web dependencies...")
            .await;
        let web = tree.path.join("web");
        let deps = Command::new("bun")
            .args(["install", "--frozen-lockfile"])
            .current_dir(&web)
            .env("PATH", &path_env)
            .output()
            .await;
        let deps = match deps {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Command::new("npm")
                    .arg("ci")
                    .current_dir(&web)
                    .env("PATH", &path_env)
                    .output()
                    .await
            }
            result => result,
        };
        checked_output("Installing locked web dependencies", deps)?;

        self.set_progress("Rebuilding nocap.app...").await;
        checked_output(
            "Building nocap.app",
            Command::new("/bin/bash")
                .arg(tree.path.join("macos/build-app.sh"))
                .env("PATH", &path_env)
                .env("CARGO_TARGET_DIR", tree.path.join("target"))
                .env("NOCAP_SKIP_APPLICATIONS_SYNC", "1")
                .env("NOCAP_UPDATE_SOURCE_REPO", repo)
                .current_dir(&tree.path)
                .output()
                .await,
        )?;

        let built_app = tree.path.join("nocap.app");
        if !built_app.join("Contents/MacOS/nocap").is_file()
            || !built_app.join("Contents/Resources/nocap-server").is_file()
        {
            return Err("Built app is missing its GUI or server binary".into());
        }
        checked_output(
            "Verifying built app",
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&built_app)
                .output()
                .await,
        )?;

        // The live checkout may have changed while we built. Advance only to the exact
        // commit we verified, preserving ignored files and refusing a local-ahead branch.
        ensure_clean_main(repo).await?;
        run_git(repo, &["merge-base", "--is-ancestor", "HEAD", commit])
            .await
            .map_err(|_| "Local main cannot fast-forward to the verified update".to_owned())?;
        run_git(
            repo,
            &["merge", "--ff-only", "--no-overwrite-ignore", commit],
        )
        .await?;

        let target = detect_app_bundle().unwrap_or_else(|| repo.join("nocap.app"));
        self.set_progress("Restarting nocap to apply update...")
            .await;
        // The detached helper needs the verified bundle after the worktree guard is gone.
        let staged = std::env::temp_dir().join(format!("nocap-built-{}.app", uuid::Uuid::new_v4()));
        std::fs::rename(&built_app, &staged).map_err(|e| format!("Staging verified app: {e}"))?;
        drop(tree);
        if let Err(error) = schedule_swap_and_relaunch(Some(&staged), Some(&staged), &target) {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(error);
        }
        Ok("Updated from GitHub! Restarting nocap...".into())
    }
}

fn update_git(repo: &Path) -> std::process::Command {
    let mut git = std::process::Command::new("/usr/bin/git");
    git.current_dir(repo).args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "safe.bareRepository=explicit",
    ]);
    git
}

fn checked_output(
    operation: &str,
    result: std::io::Result<std::process::Output>,
) -> Result<Vec<u8>, String> {
    let output = result.map_err(|e| format!("{operation} failed: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<_> = stderr.lines().rev().take(4).collect();
        let detail = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
        return Err(format!("{operation} failed ({}): {detail}", output.status));
    }
    Ok(output.stdout)
}

async fn run_git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let result = Command::from(update_git(repo)).args(args).output().await;
    checked_output(&format!("git {}", args[0]), result)
}

async fn ensure_clean_main(repo: &Path) -> Result<(), String> {
    if run_git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).await? != b"main\n" {
        return Err("Switch the local checkout to main before updating".into());
    }
    let entries = run_git(repo, &["ls-files", "-v", "-z"]).await?;
    if entries
        .split(|b| *b == 0)
        .filter_map(|entry| entry.first())
        .any(|flag| flag.is_ascii_lowercase() || *flag == b'S')
    {
        return Err("Clear skip-worktree and assume-unchanged index flags before updating".into());
    }
    if !run_git(repo, &["status", "--porcelain", "--untracked-files=all"])
        .await?
        .is_empty()
    {
        return Err("Commit or stash local changes before updating".into());
    }
    Ok(())
}

struct UpdateWorktree<'a> {
    repo: &'a Path,
    path: PathBuf,
}

impl<'a> UpdateWorktree<'a> {
    async fn checkout(repo: &'a Path) -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!("nocap-updater-{}", uuid::Uuid::new_v4()));
        let mut dir = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(&path)
            .map_err(|e| format!("Creating update worktree directory: {e}"))?;
        let tree = Self { repo, path };
        checked_output(
            "git worktree add",
            Command::from(update_git(repo))
                .args(["worktree", "add", "--detach"])
                .arg(&tree.path)
                .arg("FETCH_HEAD")
                .output()
                .await,
        )?;
        Ok(tree)
    }
}

impl Drop for UpdateWorktree<'_> {
    fn drop(&mut self) {
        let _ = update_git(self.repo)
            .args(["worktree", "remove", "--force"])
            .arg(&self.path)
            .output();
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn clean_update_worktree_excludes_ignored_files_and_refuses_hidden_index_changes() {
        let repo = std::env::temp_dir().join(format!("nocap-git-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]).await.unwrap();
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        run_git(&repo, &["add", ".gitignore"]).await.unwrap();
        run_git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "-m",
                "fixture",
            ],
        )
        .await
        .unwrap();
        std::fs::create_dir(repo.join("node_modules")).unwrap();
        std::fs::write(repo.join("node_modules/local-only"), "fixture").unwrap();
        for (set, clear) in [
            ("--assume-unchanged", "--no-assume-unchanged"),
            ("--skip-worktree", "--no-skip-worktree"),
        ] {
            run_git(&repo, &["update-index", set, ".gitignore"])
                .await
                .unwrap();
            assert!(
                ensure_clean_main(&repo)
                    .await
                    .unwrap_err()
                    .contains("index flags")
            );
            run_git(&repo, &["update-index", clear, ".gitignore"])
                .await
                .unwrap();
        }
        ensure_clean_main(&repo).await.unwrap();
        run_git(&repo, &["fetch", ".", "main"]).await.unwrap();
        let before = run_git(&repo, &["worktree", "list", "--porcelain"])
            .await
            .unwrap();
        let tree = UpdateWorktree::checkout(&repo).await.unwrap();
        let path = tree.path.clone();
        assert_eq!(
            run_git(&path, &["rev-parse", "--abbrev-ref", "HEAD"])
                .await
                .unwrap(),
            b"HEAD\n"
        );
        assert!(path.join(".gitignore").is_file());
        assert!(!path.join("node_modules").exists());
        drop(tree);
        assert!(!path.exists());
        assert_eq!(
            run_git(&repo, &["worktree", "list", "--porcelain"])
                .await
                .unwrap(),
            before
        );
        std::fs::remove_dir_all(repo).unwrap();
    }
}

fn shell_escape_single(path: &Path) -> String {
    path.display().to_string().replace('\'', "'\\''")
}

/// Detaches a self-cleaning shell script that:
/// 1. Cleanly terminates the running `nocap` GUI & `nocap-server` FIRST (zero UI/font glitches!)
/// 2. In-place syncs the staged `nocap.app` into `/Applications/nocap.app` via `rsync -a --delete`
///    (preserving the APFS directory inode so macOS Dock never creates duplicate icons!)
/// 3. Refreshes the CLI symlink, removes temp staging files, and relaunches the updated app.
fn schedule_swap_and_relaunch(
    staged_app: Option<&Path>,
    cleanup_path: Option<&Path>,
    target_app: &Path,
) -> Result<(), String> {
    if target_app.extension().and_then(|e| e.to_str()) != Some("app") {
        return Err("Refusing swap on non-.app target path".into());
    }
    let app_escaped = shell_escape_single(target_app);
    let staged_escaped = staged_app.map(shell_escape_single).unwrap_or_default();
    let cleanup_escaped = cleanup_path.map(shell_escape_single).unwrap_or_default();
    let script_path =
        std::env::temp_dir().join(format!("nocap-relaunch-{}.sh", uuid::Uuid::new_v4()));
    let log_dir = dirs::home_dir()
        .map(|h| h.join("Library/Logs/nocap"))
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("relaunch.log");
    let log_escaped = shell_escape_single(&log_path);

    let script = format!(
        r#"#!/bin/sh
exec >'{log}' 2>&1
set -x
APP='{app}'
STAGED='{staged}'
CLEANUP='{cleanup}'
UID_NUM="$(/usr/bin/id -u)"
sleep 0.35

# 0. Sanity-check writeability before killing running app
PARENT_DIR="$(/usr/bin/dirname "$APP")"
if [ -n "$STAGED" ] && [ ! -w "$PARENT_DIR" ] && [ ! -w "$APP" ]; then
  echo "Target directory $PARENT_DIR is not writable; aborting swap."
  exit 1
fi

# 1. Gracefully terminate existing nocap GUI & backend (scoped to current UID)
/usr/bin/pkill -u "$UID_NUM" -x nocap 2>/dev/null || true
/usr/bin/pkill -u "$UID_NUM" -x nocap-server 2>/dev/null || true

# 2. Wait up to 3s for both to fully exit
i=0
while [ $i -lt 15 ]; do
  if ! /usr/bin/pgrep -u "$UID_NUM" -x nocap >/dev/null 2>&1 && ! /usr/bin/pgrep -u "$UID_NUM" -x nocap-server >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
  i=$((i + 1))
done

# 3. Force kill any stubborn leftover before swapping files
/usr/bin/pkill -u "$UID_NUM" -9 -x nocap 2>/dev/null || true
/usr/bin/pkill -u "$UID_NUM" -9 -x nocap-server 2>/dev/null || true
sleep 0.25

# 4. Safe in-place rsync swap with APFS zero-copy clone backup + automatic rollback
if [ -n "$STAGED" ] && [ -d "$STAGED" ] && [ "$STAGED" != "$APP" ]; then
  BACKUP="${{APP}}.prev.$$"
  if [ -d "$APP" ]; then
    /bin/cp -cR "$APP" "$BACKUP" 2>/dev/null || /bin/cp -a "$APP" "$BACKUP" 2>/dev/null || true
  fi
  mkdir -p "$APP"
  if /usr/bin/rsync -a --delete "$STAGED/" "$APP/" && [ -x "$APP/Contents/MacOS/nocap" ]; then
    rm -rf "$BACKUP" 2>/dev/null || true
  else
    echo "rsync swap failed; restoring backup..."
    if [ -d "$BACKUP" ]; then
      /usr/bin/rsync -a --delete "$BACKUP/" "$APP/" || true
      rm -rf "$BACKUP" 2>/dev/null || true
    fi
  fi
  /usr/bin/touch "$APP"
fi

# 5. Keep CLI symlink pointing to the updated binary inside the bundle
if [ -x "$APP/Contents/Resources/nocap-server" ]; then
  mkdir -p "$HOME/.local/bin"
  ln -sf "$APP/Contents/Resources/nocap-server" "$HOME/.local/bin/nocap" 2>/dev/null || true
  if [ -w /opt/homebrew/bin ]; then
    ln -sf "$APP/Contents/Resources/nocap-server" /opt/homebrew/bin/nocap 2>/dev/null || true
  fi
fi

# 6. Clean up staging artifacts
if [ -n "$CLEANUP" ] && [ -e "$CLEANUP" ] && [ "$CLEANUP" != "$APP" ]; then
  rm -rf "$CLEANUP"
fi

# 7. Launch fresh updated bundle via LaunchServices (-n guarantees a new instance)
/usr/bin/open -n "$APP"
sleep 1.2
if ! /usr/bin/pgrep -u "$UID_NUM" -x nocap >/dev/null 2>&1; then
  /usr/bin/open "$APP"
fi

rm -f "$0"
"#,
        app = app_escaped,
        staged = staged_escaped,
        cleanup = cleanup_escaped,
        log = log_escaped,
    );

    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o700);
        }
        let mut f = opts
            .open(&script_path)
            .map_err(|e| format!("Failed to create relaunch script: {e}"))?;
        f.write_all(script.as_bytes())
            .map_err(|e| format!("Failed to write relaunch script: {e}"))?;
    }

    let mut cmd = std::process::Command::new("/usr/bin/nohup");
    cmd.args(["/bin/sh", &script_path.display().to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Put the relaunch helper in its own process group so terminating nocap-server
        // or its parent process group can never signal the relaunch helper.
        cmd.process_group(0);
    }

    cmd.spawn()
        .map_err(|e| format!("Failed to schedule relaunch: {e}"))?;
    Ok(())
}

/// CLI helper: `nocap update [--check]`
pub async fn run_cli_update(check_only: bool) {
    let http = crate::providers::build_http_client();
    let mgr = Arc::new(UpdateManager::new());
    let st = mgr.check_for_updates(&http, true).await;

    println!(
        "nocap v{} ({}) — latest: {} ({})",
        st.current_version,
        st.current_commit,
        st.latest_version.as_deref().unwrap_or("unknown"),
        st.latest_commit.as_deref().unwrap_or("—")
    );
    if !st.update_available {
        println!("Already up to date!");
        return;
    }
    if let Some(notes) = &st.release_notes {
        println!("\nRelease notes:\n{}", notes.lines().take(8).collect::<Vec<_>>().join("\n"));
    }
    if check_only {
        println!("\nRun `nocap update` to install the latest version.");
        return;
    }

    println!("\nInstalling update...");
    let res = if let (Some(url), Some("release")) = (st.download_url, st.update_kind.as_deref()) {
        mgr.install_from_release_zip(&http, &url).await
    } else if let Some(repo) = st.repo_dir {
        mgr.install_from_git_repo(&repo).await
    } else {
        Err("No downloadable release asset or local git repository found".into())
    };

    match res {
        Ok(msg) => println!("{msg}"),
        Err(e) => {
            eprintln!("Update failed: {e}");
            std::process::exit(1);
        }
    }
}
