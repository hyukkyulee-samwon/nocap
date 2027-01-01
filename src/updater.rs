use crate::notifier;
use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{cmp::Ordering, collections::HashMap, mem::DropGuard, path::{Path, PathBuf}, process::Stdio, sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock}, time::Duration};
use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, process::Command};

const GIT_FETCH_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const DEPS_INSTALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const BUILD_APP_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const UPDATE_INTERRUPTED: &str = "The update was interrupted before it finished. Try again.";

pub const GITHUB_REPO: &str = "hyukkyulee-samwon/nocap";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CURRENT_COMMIT: &str = env!("NOCAP_GIT_SHA");
const BUILD_REPO_DIR: &str = env!("NOCAP_BUILD_REPO_DIR");

/// Where GitHub's API and website are. Only tests change it, to a loopback server: an attempt that reached
/// the real one could install a release over the app on the machine running the tests.
struct GithubOrigin { api: String, web: String }

impl Default for GithubOrigin {
    fn default() -> Self { Self { api: "https://api.github.com".into(), web: "https://github.com".into() } }
}

impl GithubOrigin {
    fn api_url(&self, path: &str) -> String { format!("{}/repos/{GITHUB_REPO}/{path}", self.api) }
    fn releases_url(&self) -> String { format!("{}/{GITHUB_REPO}/releases", self.web) }
    fn is_release_download(&self, url: &str) -> bool { url.starts_with(&format!("{}/download/", self.releases_url())) }
}

fn http() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(crate::providers::build_http_client)
}

fn no_redirect_http() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(6)).build().expect("http client")
    })
}

struct CachedGithub { etag: Option<String>, last_modified: Option<String>, body: Arc<Value> }

fn github_cache() -> &'static StdMutex<HashMap<String, CachedGithub>> {
    static CACHE: OnceLock<StdMutex<HashMap<String, CachedGithub>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// Conditional GET against GitHub REST API (`If-None-Match` / `If-Modified-Since`; 304 is free of rate-limit quota).
/// Err `(rate_limited, message)`.
async fn fetch_github_json_cached(client: &Client, url: &str, ua: &str, secs: u64) -> Result<Arc<Value>, (bool, String)> {
    let validators = github_cache().lock().unwrap_or_else(|e| e.into_inner()).get(url).map(|c| (c.etag.clone(), c.last_modified.clone()));
    let mut req = client.get(url).header(header::USER_AGENT, ua).header(header::ACCEPT, "application/vnd.github+json").timeout(Duration::from_secs(secs));
    if let Some((et, lm)) = validators {
        if let Some(v) = et { req = req.header(header::IF_NONE_MATCH, v); }
        if let Some(v) = lm { req = req.header(header::IF_MODIFIED_SINCE, v); }
    }
    let resp = req.send().await.map_err(|e| (false, format!("Update check failed: {e}")))?;
    let status = resp.status();
    if status == StatusCode::NOT_MODIFIED
        && let Some(c) = github_cache().lock().unwrap_or_else(|e| e.into_inner()).get(url)
    {
        return Ok(Arc::clone(&c.body));
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
        // GitHub also answers 403 at its hourly limit. The settings page shows its rate-limit text for these words.
        return Err((true, format!("GitHub API HTTP {} (too many requests)", status.as_u16())));
    }
    if !status.is_success() {
        return Err((false, format!("GitHub API HTTP {status}")));
    }
    let hdr = |name| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let (etag, last_modified) = (hdr(header::ETAG), hdr(header::LAST_MODIFIED));
    let val = Arc::new(resp.json::<Value>().await.map_err(|e| (false, format!("Update check failed: {e}")))?);
    github_cache().lock().unwrap_or_else(|e| e.into_inner())
        .insert(url.to_owned(), CachedGithub { etag, last_modified, body: Arc::clone(&val) });
    Ok(val)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdaterPrefs {
    #[serde(default = "default_true")]
    pub auto_check: bool,
    #[serde(default = "default_true")]
    pub auto_install_releases: bool,
}
fn default_true() -> bool { true }
impl Default for UpdaterPrefs {
    fn default() -> Self { Self { auto_check: true, auto_install_releases: true } }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatus {
    pub current_version: String,
    pub current_commit: String,
    pub latest_version: Option<String>,
    pub latest_commit: Option<String>,
    pub update_available: bool,
    pub update_kind: Option<String>,
    pub release_notes: Option<String>,
    pub release_url: Option<String>,
    pub download_url: Option<String>,
    /// The published SHA-256 of `download_url`. Kept beside it, so any copy of this status pairs a release's
    /// zip with its own checksum, whatever a later check finds.
    #[serde(skip)]
    checksums_url: Option<String>,
    pub install_mode: String,
    pub can_self_update: bool,
    pub repo_dir: Option<String>,
    pub prefs: UpdaterPrefs,
    pub updating: bool,
    pub progress: Option<String>,
    pub last_error: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
}

impl UpdateStatus {
    // A locally built app may retain the checkout path. Only a source install
    // tracks main or rebuilds from it when no matching archive is available.
    fn source_repo(&self) -> Option<&str> {
        self.repo_dir.as_deref().filter(|_| self.install_mode == "git_repo")
    }

    fn notification_version(&self) -> String {
        if self.update_kind.as_deref() == Some("commit") {
            self.latest_commit.clone().unwrap_or_else(|| "latest".into())
        } else {
            self.latest_version.as_ref().map_or_else(|| "latest".into(), |v| format!("v{v}"))
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdatePrefsReq {
    pub auto_check: Option<bool>,
    pub auto_install_releases: Option<bool>,
}

type BusyCheck = Arc<dyn Fn() -> bool + Send + Sync>;
/// A running update. Unless dismissed, dropping it reports the update as interrupted and clears `updating`.
type UpdateAttempt = DropGuard<Arc<UpdateManager>, fn(Arc<UpdateManager>)>;

pub struct UpdateManager {
    /// A std lock, because `UpdateAttempt` has to clear `updating` from `drop`, which cannot await.
    inner: StdMutex<UpdateStatus>,
    prefs_write: StdMutex<()>,
    busy_check: StdMutex<Option<BusyCheck>>,
    github: GithubOrigin,
}

fn prefs_path() -> Option<PathBuf> { dirs::data_local_dir().or_else(dirs::home_dir).map(|d| d.join("nocap/updater.json")) }

fn load_prefs() -> UpdaterPrefs {
    prefs_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn is_nocap_repo(p: &Path) -> bool {
    if !p.join(".git").exists() { return false; }
    let Ok(manifest) = std::fs::read_to_string(p.join("Cargo.toml")) else { return false };
    let mut package = false;
    for line in manifest.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.starts_with('[') { package = line == "[package]"; }
        else if package && let Some((key, value)) = line.split_once('=') && key.trim() == "name" {
            return matches!(value.trim(), "\"nocap\"" | "'nocap'");
        }
    }
    false
}

fn detect_repo_dir() -> Option<PathBuf> {
    let src = option_env!("NOCAP_UPDATE_SOURCE_REPO").unwrap_or(BUILD_REPO_DIR);
    if !src.is_empty() && is_nocap_repo(Path::new(src)) { return Some(PathBuf::from(src)); }
    std::env::current_exe().ok()?.ancestors().find(|a| is_nocap_repo(a)).map(Path::to_path_buf)
}

fn detect_app_bundle() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(app) = exe.ancestors().find(|a| a.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("app")))
    {
        return Some(app.to_path_buf());
    }
    let apps = PathBuf::from("/Applications/nocap.app");
    apps.is_dir().then_some(apps)
}

fn install_mode(exe: Option<&Path>, app: Option<&Path>, repo: Option<&Path>) -> &'static str {
    match (exe, app, repo) {
        // A separate /Applications install must not turn a checkout's CLI into a bundled app.
        (Some(exe), Some(app), Some(repo)) if exe.starts_with(repo) && !exe.starts_with(app) => "git_repo",
        (_, Some(_), _) => "app_bundle",
        (_, _, Some(_)) => "git_repo",
        _ => "binary",
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PreId { Num(u64), Str(String) }

impl Ord for PreId {
    #[optimize(size)]
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Str(_)) => Ordering::Less,
            (Self::Str(_), Self::Num(_)) => Ordering::Greater,
            (Self::Str(a), Self::Str(b)) => a.cmp(b),
        }
    }
}
impl PartialOrd for PreId { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }

#[derive(Debug, PartialEq, Eq)]
struct SemVer { major: u64, minor: u64, patch: u64, pre: Vec<PreId> }

impl Ord for SemVer {
    #[optimize(size)]
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            }
        })
    }
}
impl PartialOrd for SemVer { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }

#[optimize(size)]
fn parse_semver(raw: &str) -> Option<SemVer> {
    let clean = raw.trim().trim_prefix(['v', 'V']).split('+').next()?;
    let (core, pre_raw) = match clean.split_once('-') { Some((c, p)) => (c, Some(p)), None => (clean, None) };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() { return None; }
    let mut pre = Vec::new();
    if let Some(p) = pre_raw {
        for id in p.split('.') {
            if id.is_empty() { return None; }
            pre.push(if id.bytes().all(|b| b.is_ascii_digit()) { PreId::Num(id.parse().ok()?) } else { PreId::Str(id.to_owned()) });
        }
    }
    Some(SemVer { major, minor, patch, pre })
}

#[optimize(size)]
pub fn is_newer_version(latest: &str, current: &str) -> bool {
    matches!((parse_semver(latest), parse_semver(current)), (Some(l), Some(c)) if l > c)
}

fn beta_major(version: &SemVer) -> Option<u64> {
    matches!(version.pre.as_slice(), [PreId::Str(label), PreId::Num(_)] if label == "beta")
        .then_some(version.major)
}

// GitHub's latest endpoint excludes prereleases. The old 1.x series also sorts
// above every 0.x beta, so choose the channel before comparing versions.
fn select_release(response: &Value, beta: Option<u64>) -> Option<&Value> {
    let version = |release: &Value| parse_semver(release.get("tag_name")?.as_str()?);
    if beta.is_none() {
        return (response["draft"] != true && response["prerelease"] != true && version(response)?.pre.is_empty())
            .then_some(response);
    }
    response.as_array()?.iter()
        .filter(|release| release["draft"] != true && release["prerelease"] == true)
        .filter_map(|release| Some((version(release)?, release)))
        .filter(|(version, _)| beta_major(version) == beta)
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, release)| release)
}

#[optimize(size)]
fn select_checksums_asset_url(assets: &[Value]) -> Option<String> {
    let per_asset_sha = format!("{}.sha256", default_macos_asset_name());
    assets.iter().find_map(|a| {
        let name = a.get("name").and_then(Value::as_str)?;
        (name.eq_ignore_ascii_case("SHA256SUMS")
            || name.eq_ignore_ascii_case("SHA256SUMS.txt")
            || name.eq_ignore_ascii_case(&per_asset_sha))
            .then(|| a.get("browser_download_url").and_then(Value::as_str).map(str::to_owned))
            .flatten()
    })
}

#[optimize(size)]
fn verify_sha256sums(sums_text: &str, asset_name: &str, actual_hex: &str) -> Result<(), String> {
    let mut expected: Option<&str> = None;
    for line in sums_text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(raw_name)) = (parts.next(), parts.next()) else { continue };
        let clean = raw_name.trim_start_matches('*').trim_start_matches("./").rsplit('/').next().unwrap_or(raw_name);
        if clean.eq_ignore_ascii_case(asset_name) {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("Invalid SHA256SUMS entry for {asset_name}"));
            }
            expected = Some(hash);
            break;
        }
    }
    let Some(exp) = expected else {
        return Err(format!("SHA256SUMS does not contain an entry for {asset_name}"));
    };
    if !exp.eq_ignore_ascii_case(actual_hex) {
        return Err(format!("SHA-256 mismatch for {asset_name} (expected {exp}, got {actual_hex})"));
    }
    Ok(())
}

async fn fetch_and_verify_checksums(http: &Client, sums_url: &str, zip_url: &str, actual_hex: &str) -> Result<(), String> {
    // One release's files share a directory, so anything outside the zip's (already vetted) one is another release's.
    let (zip_dir, asset_name) = zip_url.rsplit_once('/').ok_or("Release download URL has no file name")?;
    if sums_url.rsplit_once('/').is_none_or(|(dir, _)| dir != zip_dir) {
        return Err("Refusing SHA256SUMS from untrusted URL".into());
    }
    let resp = http.get(sums_url).header(header::USER_AGENT, format!("nocap/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(15)).send().await.map_err(|e| format!("SHA256SUMS download failed: {e}"))?;
    if !resp.status().is_success() { return Err(format!("SHA256SUMS HTTP {}", resp.status())); }
    let bytes = resp.bytes().await.map_err(|e| format!("SHA256SUMS read failed: {e}"))?;
    if bytes.len() > 64 * 1024 { return Err("SHA256SUMS exceeds 64 KiB safety limit".into()); }
    let text = std::str::from_utf8(&bytes).map_err(|_| "SHA256SUMS is not valid UTF-8".to_owned())?;
    verify_sha256sums(text, asset_name, actual_hex)
}

fn default_macos_asset_name() -> &'static str {
    if cfg!(target_arch = "aarch64") { "nocap-macos-arm64.zip" } else { "nocap-macos-x86_64.zip" }
}

#[optimize(size)]
fn parse_release_tag_from_url(location: &str) -> Option<String> {
    let tag = location.split_once("/releases/tag/")?.1.split(['?', '#', '/']).next()?.trim();
    (!tag.is_empty()).then(|| tag.to_owned())
}

#[optimize(size)]
fn release_from_redirect(github: &GithubOrigin, location: &str) -> Option<(String, String, String, String)> {
    let releases = github.releases_url();
    let tag = parse_release_tag_from_url(location)?;
    let ver = tag.trim_prefix(['v', 'V']).to_owned();
    if !parse_semver(&ver)?.pre.is_empty() { return None; }
    let base = format!("{releases}/download/{tag}");
    Some((ver, format!("{releases}/tag/{tag}"), format!("{base}/{}", default_macos_asset_name()), format!("{base}/SHA256SUMS")))
}

async fn fetch_latest_release_via_redirect(github: &GithubOrigin, ua: &str) -> Option<(String, String, String, String)> {
    let releases = github.releases_url();
    let resp = no_redirect_http().head(format!("{releases}/latest")).header(header::USER_AGENT, ua).send().await.ok()?;
    release_from_redirect(github, resp.headers().get(header::LOCATION)?.to_str().ok()?)
}

#[optimize(size)]
fn select_macos_asset_url(assets: &[Value]) -> Option<String> {
    for wanted in [default_macos_asset_name(), "nocap-macos-universal.zip", "nocap-macos.zip"] {
        if let Some(url) = assets.iter().find_map(|a| {
            a.get("name").and_then(Value::as_str).filter(|n| n.eq_ignore_ascii_case(wanted))?;
            a.get("browser_download_url").and_then(Value::as_str).map(str::to_owned)
        }) {
            return Some(url);
        }
    }
    let wrong_arch = if cfg!(target_arch = "aarch64") { "x86_64" } else { "arm64" };
    assets.iter().find_map(|a| {
        let name = a.get("name").and_then(Value::as_str)?.to_ascii_lowercase();
        (name.contains("macos") && !name.contains(wrong_arch) && name.ends_with(".zip")).then(|| a.get("browser_download_url").and_then(Value::as_str).map(str::to_owned)).flatten()
    })
}

async fn check_release_target(target: &Path) -> Result<(), String> {
    // Replace the contents of an existing bundle, or create it in the parent directory.
    let dir = if target.try_exists().map_err(|e| format!("Checking update target: {e}"))? {
        target
    } else {
        target.parent().ok_or("Missing update target directory")?
    };
    if !dir.is_dir() || !Command::new("/bin/test").arg("-w").arg(dir).status().await.is_ok_and(|s| s.success()) {
        return Err(format!("Update target is not writable: {}", dir.display()));
    }
    Ok(())
}

#[optimize(size)]
fn enriched_path() -> String {
    let mut parts: Vec<String> = dirs::home_dir()
        .map(|h| [".cargo/bin", ".bun/bin", ".local/bin"].into_iter().map(|r| h.join(r).display().to_string()).collect())
        .unwrap_or_default();
    parts.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(str::to_owned));
    if let Ok(existing) = std::env::var("PATH") && !existing.is_empty() { parts.push(existing); }
    parts.join(":")
}

async fn verify_app_bundle(app: &Path, check_plist: bool) -> Result<(), String> {
    if !app.join("Contents/MacOS/nocap").is_file() || !app.join("Contents/Resources/nocap-server").is_file() {
        return Err("Invalid release archive: nocap.app missing expected binaries".into());
    }
    if check_plist {
        let plist = tokio::fs::read_to_string(app.join("Contents/Info.plist")).await
            .map_err(|_| "Invalid release archive: missing Info.plist".to_owned())?;
        if !plist.contains("local.nocap.app") {
            return Err("Invalid release archive: bundle identifier mismatch".into());
        }
    }
    checked_output("Verifying app codesign", Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(app).output().await)?;
    Ok(())
}

fn updater_target_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("nocap")
        .join("updater-target")
}

struct ProcessGroupGuard {
    pid: Option<u32>,
    armed: bool,
}

impl ProcessGroupGuard {
    fn new(pid: Option<u32>) -> Self { Self { pid, armed: true } }
    fn disarm(&mut self) { self.armed = false; }
    fn terminate_now(&mut self) {
        self.armed = false;
        #[cfg(unix)]
        if let Some(pid) = self.pid.filter(|&p| p > 1) {
            let pg = format!("-{pid}");
            let _ = std::process::Command::new("/bin/kill").args(["-TERM", "--", &pg]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            let _ = std::process::Command::new("/bin/kill").args(["-KILL", "--", &pg]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.armed { self.terminate_now(); }
    }
}

async fn run_bounded_output(op: &str, mut cmd: Command, limit: Duration) -> Result<Vec<u8>, String> {
    #[cfg(unix)] cmd.process_group(0);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| format!("{op} failed: {e}"))?;
    let mut guard = ProcessGroupGuard::new(child.id());
    match tokio::time::timeout(limit, child.wait_with_output()).await {
        Ok(res) => { guard.disarm(); checked_output(op, res) }
        Err(_) => {
            guard.terminate_now();
            Err(format!("{op} timed out after {}s", limit.as_secs()))
        }
    }
}

#[optimize(size)]
fn summarize_stderr(bytes: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(bytes);
    stderr.lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ")
}

async fn prune_stale_updater_worktrees(repo: &Path) {
    let Ok(out) = Command::from(update_git(repo)).args(["rev-parse", "--git-common-dir"]).output().await else { return };
    if !out.status.success() { return; }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() { return; }
    let common_dir = if Path::new(&raw).is_absolute() { PathBuf::from(raw) } else { repo.join(raw) };
    let worktrees_dir = common_dir.join("worktrees");
    let Ok(mut rd) = tokio::fs::read_dir(&worktrees_dir).await else { return };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("nocap-updater-") { continue; }
        let meta_dir = entry.path();
        let target_exists = tokio::fs::read_to_string(meta_dir.join("gitdir")).await
            .ok()
            .and_then(|s| Path::new(s.trim()).parent().map(Path::exists))
            .unwrap_or(false);
        if !target_exists {
            let _ = tokio::fs::remove_dir_all(&meta_dir).await;
        }
    }
}

impl UpdateManager {
    pub fn new() -> Self { Self::with_prefs(load_prefs()) }

    fn with_prefs(prefs: UpdaterPrefs) -> Self {
        let (repo, app) = (detect_repo_dir(), detect_app_bundle());
        let install_mode = install_mode(std::env::current_exe().ok().as_deref(), app.as_deref(), repo.as_deref());
        let github = GithubOrigin::default();
        Self {
            inner: StdMutex::new(UpdateStatus {
                current_version: CURRENT_VERSION.to_owned(), current_commit: CURRENT_COMMIT.to_owned(),
                latest_version: None, latest_commit: None, update_available: false, update_kind: None,
                release_notes: None, release_url: Some(github.releases_url()),
                download_url: None, checksums_url: None, install_mode: install_mode.to_owned(),
                can_self_update: cfg!(target_os = "macos") && (app.is_some() || repo.is_some()),
                repo_dir: repo.map(|p| p.display().to_string()), prefs,
                updating: false, progress: None, last_error: None, checked_at: None,
            }),
            prefs_write: StdMutex::new(()),
            busy_check: StdMutex::new(None),
            github,
        }
    }

    fn state(&self) -> MutexGuard<'_, UpdateStatus> { self.inner.lock().unwrap_or_else(|e| e.into_inner()) }

    #[allow(dead_code)]
    pub fn set_busy_check(&self, check: Arc<dyn Fn() -> bool + Send + Sync>) {
        *self.busy_check.lock().unwrap_or_else(|e| e.into_inner()) = Some(check);
    }

    fn is_busy(&self) -> bool {
        self.busy_check.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|f| f())
    }

    fn should_auto_install(&self, st: &UpdateStatus) -> bool {
        st.update_available
            && st.prefs.auto_check
            && st.prefs.auto_install_releases
            && st.update_kind.as_deref() == Some("release")
            && st.download_url.is_some()
            && st.repo_dir.is_none()
            && !self.is_busy()
    }

    #[inline]
    pub async fn status(&self) -> UpdateStatus { self.state().clone() }

    pub async fn set_prefs(self: &Arc<Self>, req: UpdatePrefsReq) -> std::io::Result<UpdateStatus> {
        self.save_prefs_async(req, prefs_path()).await
    }

    async fn save_prefs_async(self: &Arc<Self>, req: UpdatePrefsReq, path: Option<PathBuf>) -> std::io::Result<UpdateStatus> {
        let path = path.ok_or(std::io::ErrorKind::NotFound)?;
        let manager = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            // Serialize partial writes without blocking status reads or exposing uncommitted preferences.
            let _writer = manager.prefs_write.lock().unwrap_or_else(|e| e.into_inner());
            let mut prefs = manager.state().prefs.clone();
            if let Some(v) = req.auto_check { prefs.auto_check = v; }
            if let Some(v) = req.auto_install_releases { prefs.auto_install_releases = v; }
            if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
            crate::providers::atomic_write_private(&path, &serde_json::to_vec_pretty(&prefs)?)?;
            let mut state = manager.state();
            state.prefs = prefs;
            Ok(state.clone())
        }).await?
    }

    pub async fn check_for_updates(&self, http: &Client, force: bool) -> UpdateStatus {
        let (current_version, repo_dir) = {
            let cur = self.state();
            if !force && cur.checked_at.is_some_and(|t| (Utc::now() - t).num_minutes() < 30) {
                return cur.clone();
            }
            (cur.current_version.clone(), cur.source_repo().map(str::to_owned))
        };
        let beta = parse_semver(&current_version).as_ref().and_then(beta_major);
        let endpoint = if beta.is_some() { "releases?per_page=100" } else { "releases/latest" };
        let ua = format!("nocap/{current_version}");
        let (mut latest_version, mut release_notes, mut download_url, mut checksums_url, mut last_error, mut rate_limited) = (None, None, None, None, None, false);
        let mut release_url = Some(self.github.releases_url());
        let mut commit_error = None;

        match fetch_github_json_cached(http, &self.github.api_url(endpoint), &ua, 8).await {
            Ok(response) => {
                if let Some(val) = select_release(&response, beta) {
                    latest_version = val.get("tag_name").and_then(Value::as_str).map(|s| s.trim().trim_prefix(['v', 'V']).to_owned());
                    release_notes = val.get("body").and_then(Value::as_str).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
                    if let Some(u) = val.get("html_url").and_then(Value::as_str) { release_url = Some(u.to_owned()); }
                    if let Some(a) = val.get("assets").and_then(Value::as_array) {
                        download_url = select_macos_asset_url(a);
                        checksums_url = select_checksums_asset_url(a);
                    }
                }
            }
            Err((rl, err_msg)) => {
                rate_limited = rl;
                if beta.is_none() && let Some((v, r, d, sums)) = fetch_latest_release_via_redirect(&self.github, &ua).await {
                    (latest_version, release_url, download_url, checksums_url) = (Some(v), Some(r), Some(d), Some(sums));
                    commit_error = Some(err_msg);
                } else {
                    last_error = Some(err_msg);
                }
            }
        }
        // The redirect gives no asset list to find the checksum in, but every release publishes `<zip>.sha256`.
        // Falling back to it means a zip is never installed unverified: without that file, the update fails.
        let checksums_url = checksums_url.or_else(|| download_url.as_ref().map(|zip| format!("{zip}.sha256")));

        let has_rel = latest_version.as_deref().is_some_and(|lv| is_newer_version(lv, &current_version));
        let (mut latest_commit, mut has_commit) = (None, false);
        if !rate_limited && !has_rel && let Some(ref rd) = repo_dir && CURRENT_COMMIT != "unknown"
            && let Ok(val) = fetch_github_json_cached(http, &self.github.api_url("commits/main"), &ua, 6).await
                .inspect_err(|(_, e)| commit_error = Some(e.clone()))
            && let Some(sha) = val.get("sha").and_then(Value::as_str)
        {
            let short: String = sha.chars().take(7).collect();
            if sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()) && !short.is_empty() && short != CURRENT_COMMIT {
                let ancestor = Command::from(update_git(Path::new(rd)))
                    .args(["merge-base", "--is-ancestor", sha, CURRENT_COMMIT])
                    .status().await.is_ok_and(|s| s.success());
                if !ancestor {
                    has_commit = true;
                    release_notes = val.pointer("/commit/message").and_then(Value::as_str).map(|s| s.lines().next().unwrap_or(s).to_owned());
                    release_url = val.get("html_url").and_then(Value::as_str).map(str::to_owned).or(release_url);
                }
            }
            latest_commit = Some(short);
        }
        // A repository install is up to date only once its newest commit is known.
        if !has_rel && latest_commit.is_none() && repo_dir.is_some() && CURRENT_COMMIT != "unknown" {
            last_error = last_error.or(commit_error);
        }

        let can_apply_rel = download_url.is_some() || repo_dir.is_some();
        if has_rel && !can_apply_rel {
            last_error = Some("No compatible download for this Mac. / 이 Mac과 호환되는 다운로드 파일이 없습니다.".into());
        }
        let update_available = (has_rel && can_apply_rel) || has_commit;
        let update_kind = if has_rel && can_apply_rel { Some("release".into()) } else if has_commit { Some("commit".into()) } else { None };
        let mut g = self.state();
        (g.latest_version, g.latest_commit, g.update_available, g.update_kind) = (latest_version, latest_commit, update_available, update_kind);
        (g.release_notes, g.release_url, g.last_error, g.checked_at) = (release_notes, release_url, last_error, Some(Utc::now()));
        (g.download_url, g.checksums_url) = (download_url, checksums_url);
        g.clone()
    }

    pub async fn run_background_check(self: &Arc<Self>, http: &Client, notify_enabled: bool) {
        if !self.state().prefs.auto_check { return; }
        let st = self.check_for_updates(http, true).await;
        if !st.prefs.auto_check || !st.update_available { return; }
        let wants_auto = st.prefs.auto_install_releases && st.update_kind.as_deref() == Some("release") && st.download_url.is_some() && st.repo_dir.is_none();
        if wants_auto {
            if !self.should_auto_install(&st) {
                tracing::info!("Deferring auto-update v{} while work or login is in progress", st.latest_version.as_deref().unwrap_or("latest"));
                return;
            }
            tracing::info!("Auto-installing new nocap release v{}...", st.latest_version.as_deref().unwrap_or("latest"));
            let _ = self.start_update(http, true).await;
            return;
        }
        if notify_enabled {
            let ver = st.notification_version();
            notifier::enqueue_notification(&format!("nocap {ver} available"), "Click to open Settings and install the latest version.", "open_update");
        }
    }

    #[inline]
    pub async fn apply_update(self: &Arc<Self>, http: &Client) -> Result<UpdateStatus, String> {
        self.start_update(http, false).await
    }

    fn begin_update(self: &Arc<Self>) -> Result<UpdateAttempt, String> {
        let mut g = self.state();
        if g.updating { return Err("Update is already in progress".into()); }
        (g.updating, g.last_error, g.progress) = (true, None, Some("Checking latest version...".into()));
        drop(g);
        Ok(DropGuard::new(Arc::clone(self), |mgr| mgr.finish_update(Err(UPDATE_INTERRUPTED.into()))))
    }

    /// Returns once the check has found something to install; the install goes on in the background.
    async fn start_update(self: &Arc<Self>, http: &Client, automatic: bool) -> Result<UpdateStatus, String> {
        let (attempt, http) = (self.begin_update()?, http.clone());
        // In its own task, so a client that disconnects during the check does not cancel the update it asked for.
        let check = tokio::spawn(async move {
            let st = attempt.check_for_updates(&http, true).await;
            if !st.update_available {
                let reason = st.last_error.clone().unwrap_or_else(|| "Already up to date".into());
                DropGuard::dismiss(attempt).finish_update(st.last_error.map_or(Ok(None), Err));
                return Err(reason);
            }
            attempt.set_progress("Preparing update...").await;
            let started = attempt.status().await;
            tokio::spawn(async move {
                let res = attempt.install_selected(&http, st, automatic).await;
                DropGuard::dismiss(attempt).finish_update(res);
            });
            Ok(started)
        });
        check.await.unwrap_or_else(|_| Err(UPDATE_INTERRUPTED.into()))
    }

    fn finish_update(&self, res: Result<Option<String>, String>) {
        let mut g = self.state();
        g.updating = false;
        match res {
            Ok(msg) => {
                if msg.is_some() { g.update_available = false; }
                g.progress = msg;
                g.last_error = None;
            }
            Err(e) => { g.progress = None; g.last_error = Some(e); }
        }
    }

    async fn install_selected(&self, http: &Client, st: UpdateStatus, automatic: bool) -> Result<Option<String>, String> {
        if let (Some(url), Some("release")) = (st.download_url.as_deref(), st.update_kind.as_deref()) {
            let sums_url = st.checksums_url.as_deref().ok_or("Refusing update without SHA256SUMS checksum manifest")?;
            self.install_from_release_zip(http, url, sums_url, automatic).await
        } else if let Some(repo) = st.source_repo() {
            self.install_from_git_repo(repo).await.map(Some)
        } else {
            Err("No downloadable release asset or local git repository found".into())
        }
    }

    #[inline]
    async fn set_progress(&self, msg: &str) { self.state().progress = Some(msg.to_owned()); }

    async fn install_from_release_zip(&self, http: &Client, url: &str, sums_url: &str, automatic: bool) -> Result<Option<String>, String> {
        if !self.github.is_release_download(url) {
            return Err("Refusing update from untrusted URL".into());
        }
        let target = detect_app_bundle().unwrap_or_else(|| PathBuf::from("/Applications/nocap.app"));
        check_release_target(&target).await?;
        self.set_progress("Downloading latest nocap.app...").await;
        let tmp_dir = std::env::temp_dir().join(format!("nocap-update-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&tmp_dir).await.map_err(|e| e.to_string())?;
        let res = self.download_extract_and_schedule(http, url, sums_url, &tmp_dir, target, automatic).await;
        if !matches!(res, Ok(Some(_))) { let _ = tokio::fs::remove_dir_all(&tmp_dir).await; }
        res
    }

    async fn download_extract_and_schedule(&self, http: &Client, url: &str, sums_url: &str, tmp_dir: &Path, target: PathBuf, automatic: bool) -> Result<Option<String>, String> {
        const MAX_ZIP_BYTES: u64 = 150 * 1024 * 1024;
        let zip_path = tmp_dir.join("nocap.zip");
        let mut resp = http.get(url).header(header::USER_AGENT, format!("nocap/{CURRENT_VERSION}")).timeout(Duration::from_secs(120))
            .send().await.map_err(|e| format!("Download failed: {e}"))?;
        if !resp.status().is_success() { return Err(format!("Download HTTP {}", resp.status())); }
        if resp.content_length().is_some_and(|n| n > MAX_ZIP_BYTES) { return Err("Release archive exceeds 150 MB safety limit".into()); }
        let (mut file, mut total, mut hasher) = (tokio::fs::File::create(&zip_path).await.map_err(|e| e.to_string())?, 0u64, Sha256::new());
        while let Some(chunk) = resp.chunk().await.map_err(|e| format!("Read download failed: {e}"))? {
            total += chunk.len() as u64;
            if total > MAX_ZIP_BYTES { return Err("Release archive exceeds 150 MB safety limit".into()); }
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);

        self.set_progress("Verifying release SHA-256 checksum...").await;
        fetch_and_verify_checksums(http, sums_url, url, &format!("{:x}", hasher.finalize())).await?;

        self.set_progress("Extracting & verifying update...").await;
        let extract_dir = tmp_dir.join("extracted");
        tokio::fs::create_dir_all(&extract_dir).await.map_err(|e| e.to_string())?;
        checked_output("Extracting release archive", Command::new("/usr/bin/ditto").arg("-xk").arg(&zip_path).arg(&extract_dir).output().await)?;
        let new_app = extract_dir.join("nocap.app");
        verify_app_bundle(&new_app, true).await?;
        let _ = Command::new("/usr/bin/xattr").args(["-dr", "com.apple.quarantine"]).arg(&new_app).status().await;

        self.stage_and_schedule(new_app, tmp_dir.to_path_buf(), target, automatic).await
    }

    async fn stage_and_schedule(&self, staged: PathBuf, cleanup: PathBuf, target: PathBuf, automatic: bool) -> Result<Option<String>, String> {
        // Staging on another volume can take time. Recheck activity and preferences
        // only once all copying and verification have finished.
        let dir = stage_on_target_volume(&staged, &target).await?;
        let ready = dir.join("nocap.app");
        let swap = async move {
            tokio::task::spawn_blocking(move || schedule_swap_and_relaunch(Some(&ready), Some(&cleanup), &target))
                .await.map_err(|e| format!("Failed to schedule relaunch: {e}"))?
        };
        let result = self.schedule_release(automatic, swap).await;
        if !matches!(result, Ok(Some(_))) { let _ = tokio::fs::remove_dir_all(dir).await; }
        result
    }

    async fn schedule_release(&self, automatic: bool, swap: impl Future<Output = Result<(), String>>) -> Result<Option<String>, String> {
        // Work may have started during download or verification.
        let st = self.status().await;
        if automatic && !self.should_auto_install(&st) {
            tracing::info!("Deferring auto-update v{} after download", st.latest_version.as_deref().unwrap_or("latest"));
            return Ok(None);
        }
        self.set_progress("Restarting nocap to apply update...").await;
        swap.await?;
        Ok(Some("Update ready! Restarting nocap...".into()))
    }

    #[optimize(size)]
    async fn install_from_git_repo(&self, repo_dir: &str) -> Result<String, String> {
        let (repo, path_env) = (Path::new(repo_dir), enriched_path());
        ensure_clean_main(repo).await?;
        self.set_progress("Fetching latest changes from GitHub...").await;
        // Git waits on a stalled connection for as long as it lasts, and `updating` stays set meanwhile.
        let fetch = Command::from(update_git(repo)).args(["fetch", "origin", "main"]).kill_on_drop(true).output();
        let fetched = tokio::time::timeout(GIT_FETCH_TIMEOUT, fetch).await
            .map_err(|_| format!("git fetch timed out after {}s", GIT_FETCH_TIMEOUT.as_secs()))?;
        checked_output("git fetch", fetched)?;

        let tree = UpdateWorktree::checkout(repo).await?;
        let commit = String::from_utf8(run_git(&tree.path, &["rev-parse", "HEAD"]).await?).map_err(|e| e.to_string())?;
        let commit = commit.trim();

        self.set_progress("Installing locked web dependencies...").await;
        let web = tree.path.join("web");
        let mut bun_cmd = Command::new("bun");
        bun_cmd.args(["install", "--frozen-lockfile"]).current_dir(&web).env("PATH", &path_env);
        let deps_res = run_bounded_output("Installing locked web dependencies", bun_cmd, DEPS_INSTALL_TIMEOUT).await;
        match deps_res {
            Ok(_) => {}
            Err(err) if err.contains("No such file or directory") => {
                let mut npm_cmd = Command::new("npm");
                npm_cmd.arg("ci").current_dir(&web).env("PATH", &path_env);
                run_bounded_output("Installing locked web dependencies", npm_cmd, DEPS_INSTALL_TIMEOUT).await?;
            }
            Err(err) => return Err(err),
        }

        self.set_progress("Rebuilding nocap.app...").await;
        let target_dir = updater_target_dir();
        tokio::fs::create_dir_all(&target_dir).await.map_err(|e| format!("Creating updater cache directory: {e}"))?;
        let mut build_cmd = Command::new("/bin/bash");
        build_cmd.arg(tree.path.join("macos/build-app.sh"))
            .env("PATH", &path_env).env("CARGO_TARGET_DIR", &target_dir)
            .env("NOCAP_SKIP_QUIT", "1")
            .env("NOCAP_SKIP_APPLICATIONS_SYNC", "1").env("NOCAP_UPDATE_SOURCE_REPO", repo)
            .current_dir(&tree.path);
        self.run_build_with_progress(build_cmd, BUILD_APP_TIMEOUT).await?;
        let built_app = tree.path.join("nocap.app");
        verify_app_bundle(&built_app, false).await?;

        ensure_clean_main(repo).await?;
        run_git(repo, &["merge-base", "--is-ancestor", "HEAD", commit]).await.map_err(|_| "Local main cannot fast-forward to the verified update".to_owned())?;
        run_git(repo, &["merge", "--ff-only", "--no-overwrite-ignore", commit]).await?;

        let target = detect_app_bundle().unwrap_or_else(|| repo.join("nocap.app"));
        let staged = std::env::temp_dir().join(format!("nocap-built-{}.app", uuid::Uuid::new_v4()));
        tokio::fs::rename(&built_app, &staged).await.map_err(|e| format!("Staging verified app: {e}"))?;
        tree.cleanup().await;
        if let Err(err) = self.stage_and_schedule(staged.clone(), staged.clone(), target, false).await {
            let _ = tokio::fs::remove_dir_all(&staged).await;
            return Err(err);
        }
        Ok("Updated from GitHub! Restarting nocap...".into())
    }

    async fn run_build_with_progress(&self, mut cmd: Command, limit: Duration) -> Result<(), String> {
        #[cfg(unix)] cmd.process_group(0);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| format!("Building nocap.app failed: {e}"))?;
        let mut guard = ProcessGroupGuard::new(child.id());
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut stderr = child.stderr.take().expect("piped stderr");

        let work = async {
            let err_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                let _ = stderr.read_to_end(&mut buf).await;
                buf
            });
            let mut raw = Vec::new();
            loop {
                raw.clear();
                match stdout.read_until(b'\n', &mut raw).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&raw);
                        let trimmed = line.trim();
                        if trimmed.starts_with('[') && trimmed.contains("/3]") {
                            self.set_progress(&format!("Rebuilding nocap.app — {trimmed}")).await;
                        }
                    }
                }
            }
            let status = child.wait().await.map_err(|e| format!("Building nocap.app failed: {e}"))?;
            let err_bytes = err_task.await.unwrap_or_default();
            if !status.success() {
                return Err(format!("Building nocap.app failed ({status}): {}", summarize_stderr(&err_bytes)));
            }
            Ok(())
        };

        match tokio::time::timeout(limit, work).await {
            Ok(res) => { guard.disarm(); res }
            Err(_) => {
                guard.terminate_now();
                let _ = child.wait().await;
                Err(format!("Building nocap.app timed out after {}s", limit.as_secs()))
            }
        }
    }
}

fn update_git(repo: &Path) -> std::process::Command {
    let mut git = std::process::Command::new("/usr/bin/git");
    git.current_dir(repo).args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-c", "safe.bareRepository=explicit"]);
    git
}

#[optimize(size)]
fn checked_output(op: &str, result: std::io::Result<std::process::Output>) -> Result<Vec<u8>, String> {
    let out = result.map_err(|e| format!("{op} failed: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr.lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
        return Err(format!("{op} failed ({}): {detail}", out.status));
    }
    Ok(out.stdout)
}

#[inline]
async fn run_git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    checked_output(&format!("git {}", args[0]), Command::from(update_git(repo)).args(args).output().await)
}

async fn ensure_clean_main(repo: &Path) -> Result<(), String> {
    if run_git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).await? != b"main\n" {
        return Err("Switch the local checkout to main before updating".into());
    }
    if run_git(repo, &["ls-files", "-v", "-z"]).await?.split(|b| *b == 0).filter_map(|e| e.first()).any(|f| f.is_ascii_lowercase() || *f == b'S') {
        return Err("Clear skip-worktree and assume-unchanged index flags before updating".into());
    }
    if !run_git(repo, &["status", "--porcelain", "--untracked-files=all"]).await?.is_empty() {
        return Err("Commit or stash local changes before updating".into());
    }
    Ok(())
}

struct UpdateWorktree<'a> { repo: &'a Path, path: PathBuf, cleaned: bool }

impl<'a> UpdateWorktree<'a> {
    async fn checkout(repo: &'a Path) -> Result<Self, String> {
        prune_stale_updater_worktrees(repo).await;
        let path = std::env::temp_dir().join(format!("nocap-updater-{}", uuid::Uuid::new_v4()));
        let pc = path.clone();
        tokio::task::spawn_blocking(move || {
            let mut dir = std::fs::DirBuilder::new();
            #[cfg(unix)] { use std::os::unix::fs::DirBuilderExt; dir.mode(0o700); }
            dir.create(&pc)
        }).await.map_err(|e| format!("Creating update worktree directory: {e}"))?.map_err(|e| format!("Creating update worktree directory: {e}"))?;
        let tree = Self { repo, path, cleaned: false };
        checked_output("git worktree add", Command::from(update_git(repo)).args(["worktree", "add", "--detach"]).arg(&tree.path).arg("FETCH_HEAD").output().await)?;
        Ok(tree)
    }

    async fn cleanup(mut self) {
        self.cleaned = true;
        let _ = Command::from(update_git(self.repo)).args(["worktree", "remove", "--force"]).arg(&self.path).output().await;
        let _ = tokio::fs::remove_dir_all(&self.path).await;
    }
}

impl Drop for UpdateWorktree<'_> {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = update_git(self.repo).args(["worktree", "remove", "--force"]).arg(&self.path).output();
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

fn shell_escape_single(path: &Path) -> String { path.display().to_string().replace('\'', "'\\''") }

async fn stage_on_target_volume(staged: &Path, target: &Path) -> Result<PathBuf, String> {
    // Finish all copying before quitting. The relauncher only renames directories
    // on the destination volume, so even rollback doesn't need a second copy.
    let parent = target.parent().ok_or("Missing update target directory. / 업데이트 대상 폴더가 없습니다.")?;
    let temp = format!(".nocap-update-{}", uuid::Uuid::new_v4());
    let mut dir = parent.join(&temp);
    let mut builder = tokio::fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    if let Err(e) = builder.create(&dir).await {
        if e.kind() != std::io::ErrorKind::PermissionDenied { return Err(e.to_string()); }
        // Some installations allow replacing Contents but not the enclosing app.
        dir = target.join(temp);
        builder.create(&dir).await.map_err(|e| e.to_string())?;
    }
    let ready = dir.join("nocap.app");
    let result = async {
        if let Err(e) = tokio::fs::rename(staged, &ready).await {
            if e.kind() != std::io::ErrorKind::CrossesDevices { return Err(e.to_string()); }
            checked_output("Staging verified app / 검증된 앱 준비", Command::new("/usr/bin/ditto").arg(staged).arg(&ready).output().await)?;
            verify_app_bundle(&ready, false).await?;
        }
        for executable in ["Contents/MacOS/nocap", "Contents/Resources/nocap-server"] {
            let path = ready.join(executable);
            if !path.is_file() || !Command::new("/bin/test").arg("-x").arg(path).status().await.is_ok_and(|s| s.success()) {
                return Err("Missing or non-executable update binary. / 업데이트 실행 파일이 없거나 실행할 수 없습니다.".into());
            }
        }
        Ok(())
    }.await;
    if result.is_err() { let _ = tokio::fs::remove_dir_all(&dir).await; }
    result.map(|()| dir)
}

fn standalone_executable(exe: &Path) -> bool {
    exe.file_name().is_some_and(|n| n == "nocap")
        && !exe.ancestors().any(|a| a.extension().and_then(|e| e.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("app")))
}

fn standalone_server_pid(exe: &Path, arg_count: usize) -> Option<u32> {
    // start.sh execs nocap without arguments. Never target a CLI invocation such as `nocap update`.
    (arg_count == 1 && standalone_executable(exe)).then(std::process::id)
}

#[optimize(size)]
fn render_relaunch_script(staged_app: Option<&Path>, cleanup_path: Option<&Path>, target_app: &Path, log_path: &Path, standalone_pid: Option<u32>) -> String {
    format!(
        r#"#!/bin/sh
exec >'{log}' 2>&1
set -x
APP='{app}'; STAGED='{staged}'; CLEANUP='{cleanup}'; UID_NUM="$(/usr/bin/id -u)"
STANDALONE_PID={standalone_pid}
sleep 0.35
install_swap() {{
  SWAP="$(/usr/bin/dirname "$STAGED")" || return 1
  DEST="$APP"
  NEW="$STAGED"
  case "$SWAP" in
    "$APP"/.nocap-update-*) DEST="$APP/Contents"; NEW="$STAGED/Contents" ;;
    */.nocap-update-*) ;;
    *) return 1 ;;
  esac
  [ -x "$STAGED/Contents/MacOS/nocap" ] && [ -x "$STAGED/Contents/Resources/nocap-server" ] || return 1
  if [ -d "$DEST" ] && ! /bin/mv "$DEST" "$SWAP/previous"; then
    [ -d "$SWAP/previous" ] || rm -rf "$SWAP"
    return 1
  fi
  if ! /bin/mv "$NEW" "$DEST"; then
    [ -d "$SWAP/previous" ] && /bin/mv "$SWAP/previous" "$DEST" || return 1
  fi
  rm -rf "$SWAP"
}}
stop_app_guis() {{
  sig="$1"
  for p in $(/usr/bin/pgrep -u "$UID_NUM" -x nocap 2>/dev/null || true); do
    cmd="$(/bin/ps -ww -p "$p" -o command= 2>/dev/null || true)"
    case "$cmd" in */Contents/MacOS/nocap*) /bin/kill "$sig" "$p" 2>/dev/null || true ;; esac
  done
}}
has_app_gui() {{
  for p in $(/usr/bin/pgrep -u "$UID_NUM" -x nocap 2>/dev/null || true); do
    cmd="$(/bin/ps -ww -p "$p" -o command= 2>/dev/null || true)"
    case "$cmd" in */Contents/MacOS/nocap*) return 0 ;; esac
  done
  return 1
}}
main_server_pids() {{
  /usr/bin/pgrep -u "$UID_NUM" -x nocap-server 2>/dev/null || true
  # Only the server that spawned this script, and only while it is still our parent.
  if [ "$STANDALONE_PID" -gt 1 ] && [ "$(/bin/ps -p "$$" -o ppid=)" -eq "$STANDALONE_PID" ]; then
    echo "$STANDALONE_PID"
  fi
}}
stop_main_servers() {{
  sig="$1"
  for p in $(main_server_pids); do
    cmd="$(/bin/ps -ww -p "$p" -o command= 2>/dev/null || true)"
    case "$cmd" in *--tunnel-sidecar*) continue ;; esac
    /bin/kill "$sig" "$p" 2>/dev/null || true
  done
}}
has_main_server() {{
  for p in $(main_server_pids); do
    cmd="$(/bin/ps -ww -p "$p" -o command= 2>/dev/null || true)"
    case "$cmd" in *--tunnel-sidecar*) continue ;; esac
    return 0
  done
  return 1
}}
stop_app_guis -TERM
stop_main_servers -TERM
i=0
while [ $i -lt 15 ]; do
  ! has_app_gui && ! has_main_server && break
  sleep 0.2; i=$((i + 1))
done
stop_app_guis -9
stop_main_servers -9
sleep 0.25
if [ -n "$STAGED" ] && [ "$STAGED" != "$APP" ]; then
  install_swap || [ -d "$APP/Contents" ] || exit 1
  /usr/bin/touch "$APP"
fi
if [ -x "$APP/Contents/Resources/nocap-server" ]; then
  mkdir -p "$HOME/.local/bin"
  ln -sf "$APP/Contents/Resources/nocap-server" "$HOME/.local/bin/nocap" 2>/dev/null || true
  [ -w /opt/homebrew/bin ] && ln -sf "$APP/Contents/Resources/nocap-server" /opt/homebrew/bin/nocap 2>/dev/null || true
fi
[ -n "$CLEANUP" ] && [ -e "$CLEANUP" ] && [ "$CLEANUP" != "$APP" ] && rm -rf "$CLEANUP"
/usr/bin/open -n "$APP"; sleep 1.2
/usr/bin/pgrep -u "$UID_NUM" -x nocap >/dev/null 2>&1 || /usr/bin/open "$APP"
rm -f "$0"
"#,
        app = shell_escape_single(target_app),
        staged = staged_app.map(shell_escape_single).unwrap_or_default(),
        cleanup = cleanup_path.map(shell_escape_single).unwrap_or_default(),
        log = shell_escape_single(log_path),
        standalone_pid = standalone_pid.unwrap_or_default(),
    )
}

#[optimize(size)]
fn schedule_swap_and_relaunch(staged_app: Option<&Path>, cleanup_path: Option<&Path>, target_app: &Path) -> Result<(), String> {
    if target_app.extension().and_then(|e| e.to_str()) != Some("app") {
        return Err("Refusing swap on non-.app target path".into());
    }
    let script_path = std::env::temp_dir().join(format!("nocap-relaunch-{}.sh", uuid::Uuid::new_v4()));
    let log_dir = dirs::home_dir().map(|h| h.join("Library/Logs/nocap")).unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&log_dir);
    let standalone = std::env::current_exe().ok().and_then(|exe| standalone_server_pid(&exe, std::env::args_os().len()));
    let script = render_relaunch_script(staged_app, cleanup_path, target_app, &log_dir.join("relaunch.log"), standalone);
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o700); }
        opts.open(&script_path).map_err(|e| format!("Failed to create relaunch script: {e}"))?
            .write_all(script.as_bytes()).map_err(|e| format!("Failed to write relaunch script: {e}"))?;
    }
    let mut cmd = std::process::Command::new("/usr/bin/nohup");
    cmd.args(["/bin/sh", &script_path.display().to_string()])
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(unix)] { use std::os::unix::process::CommandExt; cmd.process_group(0); }
    cmd.spawn().map_err(|e| format!("Failed to schedule relaunch: {e}"))?;
    Ok(())
}

async fn server_executable(pid: u32) -> Option<PathBuf> {
    let out = Command::new("/bin/ps").args(["-ww", "-p", &pid.to_string(), "-o", "comm="]).output().await.ok()?;
    out.status.success().then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// `latest` is the installed commit, or the version after a release install.
async fn standalone_restart_notice(port: u16, latest: Option<String>, executable: impl AsyncFnOnce(u32) -> Option<PathBuf>) -> Option<String> {
    // Health identifies a local process for a warning, but does not authenticate an install destination.
    #[derive(Deserialize)]
    struct Health { ok: bool, app: String, version: String, commit: String, pid: u32 }
    let client = Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5)).build().ok()?;
    let resp = client.get(format!("http://127.0.0.1:{port}/api/health")).send().await.ok()?;
    if resp.status() != StatusCode::OK { return None; }
    let h: Health = resp.json().await.ok()?;
    if !h.ok || h.app != "nocap" || h.pid <= 1 || latest.is_some_and(|l| l == h.commit || l == h.version)
        || !standalone_executable(&executable(h.pid).await?) { return None; }
    // A release install leaves the checkout alone, so start.sh needs the pull to build the new version.
    let notice = |lang| crate::tr(lang,
        "The server started with start.sh is still running the old version. Stop it, run git pull, then run ./start.sh again.",
        "start.sh로 실행한 서버는 아직 이전 버전입니다. 서버를 중지하고 git pull을 실행한 뒤 ./start.sh를 다시 실행해 주세요.");
    Some(format!("{} / {}", notice("ko"), notice("en")))
}

#[optimize(size)]
pub async fn run_cli_update(check_only: bool) {
    let (client, mgr) = (http(), Arc::new(UpdateManager::new()));
    let st = mgr.check_for_updates(client, true).await;
    cli_println!("nocap v{} ({}) — latest: {} ({})", st.current_version, st.current_commit, st.latest_version.as_deref().unwrap_or("unknown"), st.latest_commit.as_deref().unwrap_or("—"));
    if !st.update_available {
        if let Some(e) = st.last_error { cli_eprintln!("{e}"); std::process::exit(1); }
        cli_println!("Already up to date!");
        return;
    }
    if let Some(notes) = &st.release_notes { cli_println!("\nRelease notes:\n{}", notes.lines().take(8).collect::<Vec<_>>().join("\n")); }
    if check_only { cli_println!("\nRun `nocap update` to install the latest version."); return; }
    cli_println!("\nInstalling update...");
    let latest = st.latest_commit.clone().or_else(|| st.latest_version.clone());
    match mgr.install_selected(client, st, false).await {
        Ok(Some(msg)) => {
            cli_println!("{msg}");
            if let Some(notice) = standalone_restart_notice(crate::server_port(), latest, server_executable).await {
                cli_eprintln!("{notice}");
            }
        }
        Ok(None) => {}
        Err(e) => { cli_eprintln!("Update failed: {e}"); std::process::exit(1); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::{IntoResponse, Response};
    use tokio::{io::{AsyncReadExt, AsyncWriteExt}, sync::Notify};

    #[test]
    fn update_repo_requires_the_nocap_package_name() {
        let dir = std::env::temp_dir().join(format!("nocap-repo-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        for (manifest, expected) in [
            ("[package]\nname = \"other\"", false),
            ("[package]\nname = \"other\"\n[dependencies.nocap]\nname = \"nocap\"", false),
            ("[workspace]\n[dependencies.nocap]\nname = \"nocap\"", false),
            ("[package]\nname = \"nocap\"", true),
            ("[workspace]\n[package] # main\n name=\"nocap\" # local", true),
        ] {
            std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
            assert_eq!(is_nocap_repo(&dir), expected, "{manifest}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn preferences_only_change_after_a_successful_save() {
        let mgr = Arc::new(UpdateManager::with_prefs(UpdaterPrefs::default()));
        let dir = std::env::temp_dir().join(format!("nocap-prefs-{}", uuid::Uuid::new_v4()));
        let path = dir.join("updater.json");
        let disable = || UpdatePrefsReq { auto_check: Some(false), auto_install_releases: None };
        std::fs::create_dir_all(&path).unwrap();
        for (target, lang, prefix) in [(None, "en", "Could not save update preferences."), (Some(path.clone()), "ko", "업데이트 설정을 저장하지 못했습니다.")] {
            let failed = mgr.save_prefs_async(disable(), target).await;
            assert!(failed.is_err() && mgr.status().await.prefs.auto_check);
            let reason = failed.as_ref().unwrap_err().to_string();
            let reply = crate::update_prefs_response(failed, lang);
            assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let body = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), serde_json::json!({"error":format!("{prefix} {reason}")}));
        }
        std::fs::remove_dir(&path).unwrap();
        let saved = mgr.save_prefs_async(disable(), Some(path.clone())).await;
        let reply = crate::update_prefs_response(saved, "en");
        assert_eq!(reply.status(), StatusCode::OK);
        let json: Value = serde_json::from_slice(&axum::body::to_bytes(reply.into_body(), 16384).await.unwrap()).unwrap();
        assert_eq!(json["prefs"]["auto_check"], false);
        assert_eq!(json["prefs"]["auto_install_releases"], true);
        assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap(), json["prefs"]);
        let bad = mgr.save_prefs_async(UpdatePrefsReq { auto_check: None, auto_install_releases: Some(false) }, Some(path.join("bad"))).await;
        assert!(bad.is_err() && mgr.status().await.prefs.auto_install_releases);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn clean_update_worktree_excludes_ignored_files_and_refuses_hidden_index_changes() {
        let repo = std::env::temp_dir().join(format!("nocap-git-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]).await.unwrap();
        // Import fixed test history independently of the user's Git identity and signing setup.
        let mut import = Command::from(update_git(&repo)).args(["fast-import", "--quiet"])
            .stdin(Stdio::piped()).spawn().unwrap();
        import.stdin.take().unwrap().write_all(
            b"commit refs/heads/main\ncommitter Test <test@example.invalid> 1700000000 +0000\ndata 7\nfixture\nM 100644 inline .gitignore\ndata 14\nnode_modules/\n\ndone\n"
        ).await.unwrap();
        assert!(import.wait().await.unwrap().success());
        run_git(&repo, &["checkout", "HEAD", "--", ".gitignore"]).await.unwrap();
        std::fs::create_dir(repo.join("node_modules")).unwrap();
        std::fs::write(repo.join("node_modules/local-only"), "fixture").unwrap();
        for (set, clear) in [("--assume-unchanged", "--no-assume-unchanged"), ("--skip-worktree", "--no-skip-worktree")] {
            run_git(&repo, &["update-index", set, ".gitignore"]).await.unwrap();
            assert!(ensure_clean_main(&repo).await.unwrap_err().contains("index flags"));
            run_git(&repo, &["update-index", clear, ".gitignore"]).await.unwrap();
        }
        ensure_clean_main(&repo).await.unwrap();
        run_git(&repo, &["fetch", ".", "main"]).await.unwrap();
        let before = run_git(&repo, &["worktree", "list", "--porcelain"]).await.unwrap();
        let tree = UpdateWorktree::checkout(&repo).await.unwrap();
        let path = tree.path.clone();
        assert_eq!(run_git(&path, &["rev-parse", "--abbrev-ref", "HEAD"]).await.unwrap(), b"HEAD\n");
        assert!(path.join(".gitignore").is_file() && !path.join("node_modules").exists());
        drop(tree);
        assert!(!path.exists() && run_git(&repo, &["worktree", "list", "--porcelain"]).await.unwrap() == before);
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn semver_assets_and_github_etag_304_work() {
        assert!(is_newer_version("v1.8.0", "1.7.0") && !is_newer_version("1.7.0", "1.7.0"));
        assert_eq!(parse_release_tag_from_url("https://github.com/a/b/releases/tag/v1.8.2?x=1").as_deref(), Some("v1.8.2"));
        let assets = vec![serde_json::json!({"name": "nocap-macos-universal.zip", "browser_download_url": "https://ex/u.zip"})];
        assert_eq!(select_macos_asset_url(&assets).as_deref(), Some("https://ex/u.zip"));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let resp = if String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase().contains("if-none-match: \"r1\"") {
                    "HTTP/1.1 304 Not Modified\r\nETag: \"r1\"\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nETag: \"r1\"\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 19\r\n\r\n{\"tag_name\":\"v9.0\"}"
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let (url, client) = (format!("http://{addr}/rel"), Client::new());
        assert_eq!(fetch_github_json_cached(&client, &url, "nocap/test", 5).await.unwrap()["tag_name"], "v9.0");
        assert_eq!(fetch_github_json_cached(&client, &url, "nocap/test", 5).await.unwrap()["tag_name"], "v9.0");
    }

    #[test]
    fn release_fallback_skips_the_opposite_arch_and_pins_checksums_to_the_redirect_tag() {
        let wrong = if cfg!(target_arch = "aarch64") { "X86_64" } else { "ARM64" };
        let assets = [
            serde_json::json!({"name": format!("nocap-9-macOS-{wrong}.zip"), "browser_download_url": "wrong"}),
            serde_json::json!({"name": "nocap-9-macos-universal.zip", "browser_download_url": "universal"}),
        ];
        assert_eq!(select_macos_asset_url(&assets[..1]), None);
        assert_eq!(select_macos_asset_url(&assets).as_deref(), Some("universal"));
        let (version, _, zip, sums) = release_from_redirect(&GithubOrigin::default(), "/releases/tag/v9.0.0?source=latest").unwrap();
        assert!(release_from_redirect(&GithubOrigin::default(), "/releases/tag/v9.0.0-beta.1").is_none());
        let base = format!("https://github.com/{GITHUB_REPO}/releases/download/v9.0.0");
        assert_eq!(version, "9.0.0");
        assert_eq!(zip, format!("{base}/{}", default_macos_asset_name()));
        assert_eq!(sums, format!("{base}/SHA256SUMS"));
    }

    #[tokio::test]
    async fn missing_checksums_cannot_be_supplied_by_a_later_update_check() {
        let mgr = release_manager();
        let selected = mgr.status().await;
        mgr.state().checksums_url = Some("https://example.invalid/other/SHA256SUMS".into());
        let err = mgr.install_selected(&Client::new(), selected, false).await.unwrap_err();
        assert!(err.contains("SHA256SUMS"));
        assert!(mgr.status().await.progress.is_none());
    }

    #[tokio::test]
    async fn release_preflight_checks_the_bundle_or_its_parent_before_download() {
        let target = std::env::temp_dir().join(format!("nocap-test-{}.app", uuid::Uuid::new_v4()));
        assert!(check_release_target(&target.join("missing.app")).await.is_err());
        check_release_target(&target).await.unwrap();
        std::fs::create_dir(&target).unwrap();
        check_release_target(&target).await.unwrap();
        std::fs::remove_dir(target).unwrap();
    }

    #[test]
    fn semver_prerelease_ordering_and_sha256sums_verification_work() {
        let ordered = ["1.7.0-alpha", "1.7.0-alpha.1", "1.7.0-alpha.2", "1.7.0-alpha.10", "1.7.0-beta.1", "1.7.0-rc.1", "1.7.0", "1.7.1"];
        for pair in ordered.windows(2) {
            assert!(is_newer_version(pair[1], pair[0]), "expected {} > {}", pair[1], pair[0]);
            assert!(!is_newer_version(pair[0], pair[1]), "expected !({} > {})", pair[0], pair[1]);
        }
        assert!(!is_newer_version("1.7.0+build.2", "1.7.0+build.1"));
        assert!(parse_semver("1.7.0-").is_none() && parse_semver("1.7.0-rc..1").is_none());

        let assets = vec![
            serde_json::json!({"name": "nocap-macos-arm64.zip", "browser_download_url": "https://ex/a.zip"}),
            serde_json::json!({"name": "SHA256SUMS", "browser_download_url": "https://ex/SHA256SUMS"}),
        ];
        assert_eq!(select_checksums_asset_url(&assets).as_deref(), Some("https://ex/SHA256SUMS"));

        let good = format!("{:x}", Sha256::digest(b"release-zip-bytes"));
        let sums = format!("# comment\n{}  ./nocap-macos-arm64.zip\n{} *nocap-macos-x86_64.zip\n", good.to_uppercase(), "0".repeat(64));
        assert!(verify_sha256sums(&sums, "nocap-macos-arm64.zip", &good).is_ok());
        assert!(verify_sha256sums(&sums, "nocap-macos-arm64.zip", &"f".repeat(64)).unwrap_err().contains("mismatch"));
        assert!(verify_sha256sums(&sums, "missing.zip", &good).unwrap_err().contains("does not contain"));
        assert!(verify_sha256sums("nothex  nocap-macos-arm64.zip\n", "nocap-macos-arm64.zip", &good).unwrap_err().contains("Invalid"));
    }

    fn release_manager() -> UpdateManager {
        let mgr = UpdateManager::with_prefs(UpdaterPrefs::default());
        let mut st = mgr.state();
        st.update_available = true;
        st.update_kind = Some("release".into());
        st.download_url = Some(format!("https://github.com/{GITHUB_REPO}/releases/download/v9.0.0/nocap-macos-arm64.zip"));
        st.repo_dir = None;
        drop(st);
        mgr
    }

    #[tokio::test]
    async fn busy_check_defers_auto_install_until_idle() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mgr = release_manager();
        let st = mgr.status().await;

        // Default (no busy hook): allowed.
        assert!(!mgr.is_busy() && mgr.should_auto_install(&st));

        // Active Harness turn / proxy stream: deferred cleanly.
        let busy = Arc::new(AtomicBool::new(true));
        let b2 = Arc::clone(&busy);
        mgr.set_busy_check(Arc::new(move || b2.load(Ordering::Relaxed)));
        assert!(mgr.is_busy() && !mgr.should_auto_install(&st));

        // Once idle: allowed again.
        busy.store(false, Ordering::Relaxed);
        assert!(!mgr.is_busy() && mgr.should_auto_install(&st));
    }

    #[tokio::test]
    async fn update_notice_names_the_available_commit() {
        let mut st = release_manager().status().await;
        st.latest_version = Some("1.9.32".into());
        st.latest_commit = Some("abcdef1".into());
        assert_eq!(st.notification_version(), "v1.9.32");
        st.update_kind = Some("commit".into());
        assert_eq!(st.notification_version(), "abcdef1");
    }

    #[tokio::test]
    async fn pausing_checks_also_stops_a_pending_automatic_restart() {
        let mgr = release_manager();
        assert!(mgr.should_auto_install(&mgr.status().await));
        mgr.state().prefs.auto_check = false;
        assert!(mgr.schedule_release(true, async { panic!("checks paused") }).await.unwrap().is_none());
        assert!(mgr.schedule_release(false, async { Ok(()) }).await.unwrap().is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staging_checks_executables_and_rechecks_busy_before_relaunch() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("nocap-staging-{}", uuid::Uuid::new_v4()));
        // A non-app target prevents launching the real script even on a regression.
        let target = root.join("installed");
        let staged = root.join("new.app");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("original"), "old").unwrap();
        for executable in [false, true] {
            for path in ["Contents/MacOS/nocap", "Contents/Resources/nocap-server"] {
                let file = staged.join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, "fixture").unwrap();
                let mode = if executable { 0o700 } else { 0o600 };
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
            }
            let mgr = release_manager();
            let source = staged.clone();
            mgr.set_busy_check(Arc::new(move || !source.exists()));
            let result = mgr.stage_and_schedule(staged.clone(), staged.clone(), target.clone(), true).await;
            if executable {
                assert_eq!(result.unwrap(), None);
            } else {
                assert!(result.unwrap_err().contains("non-executable"));
            }
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
            assert_eq!(std::fs::read_to_string(target.join("original")).unwrap(), "old");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn busy_check_after_download_defers_only_automatic_swap() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mgr = release_manager();
        let busy = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&busy);
        mgr.set_busy_check(Arc::new(move || flag.load(Ordering::Relaxed)));
        assert!(mgr.should_auto_install(&mgr.status().await));
        mgr.state().updating = true;
        mgr.set_progress("Extracting & verifying update...").await;
        busy.store(true, Ordering::Relaxed);

        let res = mgr.schedule_release(true, async { panic!("automatic swap while busy") }).await;
        mgr.finish_update(res);
        let st = mgr.status().await;
        assert!(!st.updating && st.progress.is_none() && st.last_error.is_none() && st.update_available);
        assert!(mgr.schedule_release(false, async { Ok(()) }).await.unwrap().is_some());
        busy.store(false, Ordering::Relaxed);
        assert!(mgr.should_auto_install(&st));
    }

    /// A manager whose GitHub is a loopback server. `answer` gets the server's base URL and the requested path.
    /// Installs in these tests must fail before the app swap, so no fake release may contain a real archive.
    async fn manager_on_fake_github<F, Fut>(answer: F) -> Arc<UpdateManager>
    where
        F: Fn(String, String) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web = format!("http://{}", listener.local_addr().unwrap());
        let base = web.clone();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| answer(base.clone(), uri.path().to_owned()));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut mgr = release_manager();
        // Existing fixtures exercise stable releases independently of the build's channel.
        mgr.state().current_version = "1.9.34".into();
        mgr.github = GithubOrigin { api: format!("{web}/api"), web };
        Arc::new(mgr)
    }

    #[tokio::test]
    async fn beta_uses_only_published_betas_in_the_same_major_and_orders_them_numerically() {
        for major in [0, 1] {
            let mgr = manager_on_fake_github(move |web, path| async move {
                assert!(path.ends_with("/releases"));
                let tag = format!("v{major}.9.35-beta.10");
                let file = |name: &str| serde_json::json!({
                    "name": name, "browser_download_url": format!("{web}/{GITHUB_REPO}/releases/download/{tag}/{name}")
                });
                axum::Json(serde_json::json!([
                    {"tag_name": "v1.9.34", "prerelease": false},
                    {"tag_name": "v2.0.0-beta.1", "prerelease": true},
                    {"tag_name": format!("v{major}.9.35-beta.11"), "prerelease": true, "draft": true},
                    {"tag_name": format!("v{major}.9.35-beta.12"), "prerelease": false},
                    {"tag_name": format!("v{major}.9.35-rc.1"), "prerelease": true},
                    {"tag_name": format!("v{major}.9.35-beta.2"), "prerelease": true},
                    {"tag_name": tag, "prerelease": true, "assets": [file(default_macos_asset_name()), file("SHA256SUMS")]},
                    {"tag_name": format!("v{major}.9.35-beta.3"), "prerelease": true}
                ])).into_response()
            }).await;
            mgr.state().current_version = format!("{major}.9.35-beta.2");
            let client = Client::new();
            let st = mgr.check_for_updates(&client, true).await;
            let latest = format!("{major}.9.35-beta.10");
            assert_eq!(st.latest_version.as_deref(), Some(latest.as_str()));
            assert!(mgr.should_auto_install(&st));
            let base = format!("{}/download/v{latest}", mgr.github.releases_url());
            assert_eq!(st.download_url, Some(format!("{base}/{}", default_macos_asset_name())));
            assert_eq!(st.checksums_url, Some(format!("{base}/SHA256SUMS")));
            mgr.state().current_version = latest;
            assert!(!mgr.check_for_updates(&client, true).await.update_available);
        }
    }

    #[tokio::test]
    async fn beta_never_falls_back_to_the_old_stable_release() {
        for limited in [false, true] {
            let mgr = manager_on_fake_github(move |_, path| async move {
                if path.ends_with("/releases") {
                    if limited { return StatusCode::FORBIDDEN.into_response(); }
                    return axum::Json(serde_json::json!([{"tag_name": "v1.9.34", "prerelease": false}])).into_response();
                }
                (StatusCode::FOUND, [(header::LOCATION, "/releases/tag/v1.9.34")]).into_response()
            }).await;
            mgr.state().current_version = "0.9.35-beta.1".into();
            let st = mgr.check_for_updates(&Client::new(), true).await;
            assert_eq!(st.last_error.is_some(), limited);
            assert!(!st.update_available && st.latest_version.is_none() && st.download_url.is_none());
        }
    }

    #[tokio::test]
    async fn stable_never_switches_to_a_beta_tag_even_if_marked_latest() {
        let mgr = manager_on_fake_github(|_, path| async move {
            assert!(path.ends_with("/releases/latest"));
            axum::Json(serde_json::json!({"tag_name": "v1.9.35-beta.1", "prerelease": false})).into_response()
        }).await;
        let st = mgr.check_for_updates(&Client::new(), true).await;
        assert!(!st.update_available && st.latest_version.is_none() && st.last_error.is_none());
    }

    #[test]
    fn local_bundle_and_checkout_cli_have_distinct_update_modes() {
        let repo = Some(Path::new("/repo"));
        let installed = Some(Path::new("/Applications/nocap.app"));
        let local = Some(Path::new("/repo/nocap.app"));
        assert_eq!(install_mode(Some(Path::new("/repo/nocap.app/Contents/Resources/nocap-server")), local, repo), "app_bundle");
        assert_eq!(install_mode(Some(Path::new("/Applications/nocap.app/Contents/Resources/nocap-server")), installed, repo), "app_bundle");
        assert_eq!(install_mode(Some(Path::new("/repo/target/release/nocap")), installed, repo), "git_repo");
    }

    #[tokio::test]
    async fn local_app_never_advertises_a_main_commit_as_a_product_update() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let requested = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&requested);
        let mgr = manager_on_fake_github(move |_, path| {
            let observed = Arc::clone(&observed);
            async move {
                if path.ends_with("/commits/main") {
                    observed.store(true, Ordering::Relaxed);
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                if path.ends_with("/releases/latest") {
                    return axum::Json(serde_json::json!({"tag_name": "v1.9.34"})).into_response();
                }
                axum::Json(serde_json::json!([{"tag_name": "v1.9.35-beta.1", "prerelease": true}])).into_response()
            }
        }).await;
        mgr.state().install_mode = "app_bundle".into();
        mgr.state().repo_dir = Some("/repo".into());
        for current in ["1.9.34", "1.9.35-beta.1"] {
            mgr.state().current_version = current.into();
            let st = mgr.check_for_updates(&Client::new(), true).await;
            assert_eq!(st.latest_version.as_deref(), Some(current));
            assert!(!st.update_available && st.update_kind.is_none() && st.latest_commit.is_none());
            assert!(st.last_error.is_none() && !requested.load(Ordering::Relaxed));
        }
    }

    #[tokio::test]
    async fn newer_release_without_a_mac_download_is_not_reported_as_current() {
        let mgr = manager_on_fake_github(|_, _| async {
            axum::Json(serde_json::json!({ "tag_name": "v9.0.0", "assets": [] })).into_response()
        }).await;
        let err = mgr.apply_update(&Client::new()).await.unwrap_err();
        let st = mgr.status().await;
        assert!(err.contains("No compatible download") && err.contains("호환"));
        assert_eq!(st.last_error, Some(err));
        assert_eq!(st.latest_version.as_deref(), Some("9.0.0"));
        assert!(!st.updating && !st.update_available);
    }

    #[tokio::test]
    async fn failed_apply_check_returns_the_lookup_error_and_allows_retry() {
        let mgr = manager_on_fake_github(|_, _| async { StatusCode::SERVICE_UNAVAILABLE.into_response() }).await;
        let client = Client::new();
        for _ in 0..2 {
            let err = mgr.apply_update(&client).await.unwrap_err();
            let st = mgr.status().await;
            assert_eq!(err, "GitHub API HTTP 503 Service Unavailable");
            assert_eq!(st.last_error.as_ref(), Some(&err));
            assert!(!st.updating && !st.update_available && st.progress.is_none());
        }
    }

    #[tokio::test]
    async fn repository_install_is_up_to_date_only_after_its_commit_check() {
        if CURRENT_COMMIT == "unknown" { return; }
        for (release, commit, expected) in [
            (StatusCode::OK, StatusCode::OK, "Already up to date"),
            (StatusCode::OK, StatusCode::SERVICE_UNAVAILABLE, "GitHub API HTTP 503 Service Unavailable"),
            // The redirect still finds the release, but nobody asks for the commit.
            (StatusCode::FORBIDDEN, StatusCode::OK, "GitHub API HTTP 403 (too many requests)"),
        ] {
            let mgr = manager_on_fake_github(move |_, path| async move {
                let (status, body) = match path.as_str() {
                    p if p.ends_with("/commits/main") => (commit, serde_json::json!({ "sha": format!("{CURRENT_COMMIT:0<40}") })),
                    p if p.starts_with("/api/") => (release, serde_json::json!({ "tag_name": "v0.0.1" })),
                    _ => return (StatusCode::FOUND, [(header::LOCATION, format!("https://github.com/{GITHUB_REPO}/releases/tag/v0.0.1"))]).into_response(),
                };
                (status, axum::Json(body)).into_response()
            }).await;
            mgr.state().install_mode = "git_repo".into();
            mgr.state().repo_dir = Some("/nonexistent".into());
            assert_eq!(mgr.apply_update(&Client::new()).await.unwrap_err(), expected);
            assert_eq!(mgr.status().await.last_error.as_deref(), Some(expected).filter(|e| e.starts_with("GitHub")));
        }
    }

    #[tokio::test]
    async fn dropped_apply_update_never_leaves_updating_set() {
        let (asked, reply) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let shared = (Arc::clone(&asked), Arc::clone(&reply));
        let mgr = manager_on_fake_github(move |_, _| {
            let (asked, reply) = shared.clone();
            async move {
                asked.notify_one();
                reply.notified().await;
                axum::Json(serde_json::json!({ "tag_name": "v0.0.1" })).into_response()
            }
        }).await;
        let client = Client::new();

        let mut call = Box::pin(mgr.apply_update(&client));
        tokio::select! {
            () = asked.notified() => {}
            res = &mut call => panic!("answered before GitHub did: {res:?}"),
        }
        assert_eq!(mgr.apply_update(&client).await.unwrap_err(), "Update is already in progress");
        drop(call); // axum does this when the HTTP client disconnects.

        reply.notify_one();
        let st = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = mgr.status().await;
                if !st.updating { return st; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("`updating` stayed set after the caller went away");
        // The check ran to its end instead of dying with the caller.
        assert!(st.checked_at.is_some() && st.progress.is_none() && st.last_error.is_none());

        reply.notify_one();
        assert_eq!(mgr.apply_update(&client).await.unwrap_err(), "Already up to date");
        assert!(!mgr.status().await.updating);
    }

    #[tokio::test]
    async fn dropped_cancelled_or_panicking_attempt_clears_updating() {
        let mgr = Arc::new(release_manager());
        let assert_released = |how: &str| {
            let st = mgr.state().clone();
            assert!(!st.updating && st.progress.is_none(), "{how}");
            assert_eq!(st.last_error.as_deref(), Some(UPDATE_INTERRUPTED), "{how}");
        };

        let attempt = mgr.begin_update().unwrap();
        assert!(mgr.status().await.updating);
        assert!(mgr.begin_update().is_err());
        drop(attempt);
        assert_released("dropped");

        let attempt = mgr.begin_update().unwrap();
        let task = tokio::spawn(async move { std::future::pending::<()>().await; drop(attempt) });
        tokio::task::yield_now().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_released("cancelled");

        let attempt = mgr.begin_update().unwrap();
        let task = tokio::spawn(async move { let _attempt = attempt; panic!("installer bug") });
        assert!(task.await.unwrap_err().is_panic());
        assert_released("panicked");
    }

    #[tokio::test]
    async fn rate_limited_release_is_installed_only_with_a_matching_checksum() {
        for (published, refusal) in [(Some("0".repeat(64)), "SHA-256 mismatch"), (None, "SHA256SUMS HTTP 404")] {
            let mgr = manager_on_fake_github(move |_, path| {
                let published = published.clone();
                async move {
                    let asset = default_macos_asset_name();
                    if path.starts_with("/api/") { return StatusCode::FORBIDDEN.into_response(); }
                    if path.ends_with("/releases/latest") {
                        let location = format!("https://github.com/{GITHUB_REPO}/releases/tag/v9.0.0");
                        return (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
                    }
                    if path.ends_with(".zip") { return "not the published zip".into_response(); }
                    assert_eq!(path, format!("/{GITHUB_REPO}/releases/download/v9.0.0/SHA256SUMS"));
                    published.map_or(StatusCode::NOT_FOUND.into_response(), |digest| format!("{digest}  {asset}\n").into_response())
                }
            }).await;
            let client = Client::new();

            let st = mgr.check_for_updates(&client, true).await;
            assert!(st.update_available);
            assert_eq!(st.checksums_url, st.download_url.as_ref().and_then(|zip| zip.rsplit_once('/').map(|(base, _)| format!("{base}/SHA256SUMS"))));
            assert!(serde_json::to_value(&st).unwrap().get("checksums_url").is_none(), "the status API keeps its shape");
            let err = mgr.install_selected(&client, st, false).await.unwrap_err();
            assert!(err.contains(refusal), "{err}");
        }
    }

    #[tokio::test]
    async fn check_during_a_download_cannot_swap_in_another_release_checksum() {
        use std::sync::atomic::{AtomicBool, Ordering};
        const ZIP: &str = "matches the 9.0.0 checksum but is no archive";
        let (newer, downloading, finish) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()), Arc::new(Notify::new()));
        let shared = (Arc::clone(&newer), Arc::clone(&downloading), Arc::clone(&finish));
        let mgr = manager_on_fake_github(move |web, path| {
            let (newer, downloading, finish) = shared.clone();
            async move {
                let asset = default_macos_asset_name();
                if path.starts_with("/api/") {
                    let tag = if newer.load(Ordering::Relaxed) { "v9.1.0" } else { "v9.0.0" };
                    let file = |name: &str| serde_json::json!({ "name": name, "browser_download_url": format!("{web}/{GITHUB_REPO}/releases/download/{tag}/{name}") });
                    return axum::Json(serde_json::json!({ "tag_name": tag, "assets": [file(asset), file("SHA256SUMS")] })).into_response();
                }
                if path.ends_with(".zip") {
                    downloading.notify_one();
                    finish.notified().await;
                    return ZIP.into_response();
                }
                let digest = if path.contains("/v9.0.0/") { format!("{:x}", Sha256::digest(ZIP)) } else { "0".repeat(64) };
                format!("{digest}  {asset}\n").into_response()
            }
        }).await;
        let client = Client::new();

        let st = mgr.check_for_updates(&client, true).await;
        let old_zip = st.download_url.clone().unwrap();
        let mut install = Box::pin(mgr.install_selected(&client, st, false));
        tokio::select! {
            () = downloading.notified() => {}
            res = &mut install => panic!("finished without downloading: {res:?}"),
        }
        newer.store(true, Ordering::Relaxed);
        let st = mgr.check_for_updates(&client, true).await;
        assert_eq!(st.latest_version.as_deref(), Some("9.1.0"));
        finish.notify_one();
        // Reaching extraction means the zip was held to its own release's checksum.
        let err = install.await.unwrap_err();
        assert!(err.starts_with("Extracting release archive failed"), "{err}");

        let err = fetch_and_verify_checksums(&client, &st.checksums_url.unwrap(), &old_zip, "").await.unwrap_err();
        assert!(err.contains("untrusted URL"), "{err}");
    }

    #[tokio::test]
    async fn cli_warns_only_for_a_healthy_standalone_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new().route("/api/health", axum::routing::get(|| async {
            axum::Json(serde_json::json!({"ok":true, "app":"nocap", "pid":123, "version":"1.0.0", "commit":"aaaaaaa"}))
        }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let notice = async |latest: &str, exe: &str| standalone_restart_notice(port, Some(latest.into()), async |pid| {
            assert_eq!(pid, 123);
            Some(exe.into())
        }).await;
        let server = "/repo/target/release/nocap";
        for latest in ["bbbbbbb", "1.0.1"] {
            let text = notice(latest, server).await.unwrap();
            assert_eq!(text.lines().count(), 1);
            for part in ["이전 버전", "old version", "git pull", "./start.sh"] { assert!(text.contains(part), "{text}"); }
        }
        for (latest, exe) in [
            ("aaaaaaa", server), ("1.0.0", server), ("bbbbbbb", "other"),
            ("bbbbbbb", "/Applications/nocap.app/Contents/Resources/nocap-server"), ("bbbbbbb", "/Applications/nocap.app/Contents/MacOS/nocap"),
        ] {
            assert!(notice(latest, exe).await.is_none(), "{latest} {exe}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn relaunch_targets_only_the_standalone_server_that_scheduled_it() {
        let exe = Path::new("/repo/target/release/nocap");
        assert_eq!(standalone_server_pid(exe, 1), Some(std::process::id()));
        assert_eq!(standalone_server_pid(exe, 2), None);
        assert_eq!(standalone_server_pid(Path::new("/nocap.app/Contents/Resources/nocap-server"), 1), None);
        let script = render_relaunch_script(None, None, Path::new("/nocap.app"), Path::new("/log"), Some(123));
        assert!(std::process::Command::new("/bin/sh").args(["-n", "-c", &script]).status().unwrap().success());
        let selection = &script[script.find("main_server_pids()").unwrap()..script.find("stop_main_servers()").unwrap()];
        let selection = selection.replace("/usr/bin/pgrep", "false").replace("/bin/ps", "mock_parent");
        for (parent, expected) in [(123, "123\n"), (1, "")] {
            let cmd = format!("STANDALONE_PID=123\nmock_parent() {{ echo {parent}; }}\n{selection}\nmain_server_pids");
            let out = std::process::Command::new("/bin/sh").args(["-c", &cmd]).output().unwrap();
            assert!(out.status.success());
            assert_eq!(out.stdout, expected.as_bytes());
        }
        assert_eq!(script.matches("for p in $(main_server_pids)").count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn relaunch_keeps_the_complete_old_bundle_if_install_or_rollback_fails() {
        use std::os::unix::fs::PermissionsExt;
        let script = render_relaunch_script(None, None, Path::new("/nocap.app"), Path::new("/log"), None);
        let swap = &script[script.find("install_swap()").unwrap()..script.find("stop_app_guis()").unwrap()];
        let swap = swap.replace("/bin/mv", "move_bundle");
        for inside in [false, true] {
            for failure in ["none", "backup", "install", "rollback"] {
                let dir = std::env::temp_dir().join(format!("nocap swap '{}'", uuid::Uuid::new_v4()));
                let app = dir.join("nocap.app");
                let stage = (if inside { &app } else { &dir }).join(".nocap-update-test");
                let new = stage.join("nocap.app");
                for (path, version) in [(&app, "old"), (&new, "new")] {
                    for file in ["MacOS/nocap", "Resources/nocap-server"] {
                        let bin = path.join("Contents").join(file);
                        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
                        std::fs::write(&bin, version).unwrap();
                        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o700)).unwrap();
                    }
                }
                // Exercise only the rename function, never the process or application controls.
                let command = format!(r#"
move_bundle() {{
  if [ "$1" = "$DEST" ] && [ "$FAIL" = backup ]; then return 1; fi
  if [ "$1" = "$NEW" ] && [ "$FAIL" != none ]; then return 1; fi
  if [ "$1" = "$SWAP/previous" ] && [ "$FAIL" = rollback ]; then return 1; fi
  /bin/mv "$@"
}}
{swap}
install_swap"#);
                let status = std::process::Command::new("/bin/sh").args(["-c", &command])
                    .env("APP", &app).env("STAGED", &new).env("FAIL", failure).status().unwrap();
                assert_eq!(status.success(), !matches!(failure, "backup" | "rollback"));
                assert_eq!(stage.exists(), failure == "rollback");
                let mut kept = if failure == "rollback" { stage.join("previous") } else { app.clone() };
                if !inside || failure != "rollback" { kept.push("Contents"); }
                for file in ["MacOS/nocap", "Resources/nocap-server"] {
                    assert_eq!(std::fs::read_to_string(kept.join(file)).unwrap(), if failure == "none" { "new" } else { "old" });
                }
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[test]
    fn relaunch_script_preserves_tunnel_sidecar_while_stopping_main_server() {
        let script = render_relaunch_script(
            Some(Path::new("/tmp/staged.app")),
            Some(Path::new("/tmp/cleanup")),
            Path::new("/Applications/nocap.app"),
            Path::new("/tmp/relaunch.log"),
            None,
        );
        assert!(script.contains("STANDALONE_PID=0\n"));
        assert!(!script.contains("pkill -u \"$UID_NUM\" -x nocap"));
        assert!(!script.contains("pkill -u \"$UID_NUM\" -9 -x nocap"));
        assert!(script.contains("*/Contents/MacOS/nocap*)"));
        assert!(script.contains("*--tunnel-sidecar*) continue ;;"));
        assert!(script.contains("stop_app_guis -TERM"));
        assert!(script.contains("stop_main_servers -TERM"));
        assert!(script.contains("stop_main_servers -9"));
    }
}
