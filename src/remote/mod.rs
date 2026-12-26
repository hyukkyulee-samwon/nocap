//! Opt-in mobile listener. The local administration router is never nested here.
pub mod auth;
pub mod router;

pub use auth::{AuthenticatedDevice, RemoteAuthStore};
pub use router::{BridgeFuture, RemoteBridge};
#[cfg(test)]
#[allow(unused_imports)]
pub use router::build_remote_router;

use axum::Extension;
use chat_protocol::RemoteStatus;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, AtomicU32, Ordering}},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::{Child, Command},
    sync::{Mutex as AsyncMutex, Notify, watch},
    task::JoinHandle,
    time::timeout,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailscaleInfo {
    pub ipv4: Ipv4Addr,
    pub dns_name: Option<String>,
    pub https_enabled: bool,
}

#[derive(Clone, Default)]
struct TailscaleCache {
    checked: Option<SystemTime>,
    last_good: Option<(SystemTime, TailscaleInfo)>,
}

impl TailscaleCache {
    fn expired(&self) -> bool {
        self.last_good.as_ref().is_some_and(|(at, _)| !at.elapsed().is_ok_and(|age| age < TAILSCALE_GRACE))
    }

    fn due(&self) -> bool {
        self.expired() || self.checked.is_none_or(|at| !at.elapsed().is_ok_and(|age| age < TAILSCALE_STATUS_TTL))
    }
}

const TAILSCALE_STATUS_TTL: Duration = Duration::from_secs(45);
const TAILSCALE_GRACE: Duration = Duration::from_secs(300);
const TAILSCALE_TIMEOUT: Duration = Duration::from_secs(5);
const SUPERVISE_INTERVAL: Duration = Duration::from_secs(15);
const SERVE_HEALTH_INTERVAL: Duration = Duration::from_secs(30);
const SERVE_HEALTH_MAX_UNANSWERED: u32 = 3;
const CF_READY_WAIT: Duration = Duration::from_secs(25);
const CF_REPROBE_WAIT: Duration = Duration::from_secs(10);
const CF_POLL: Duration = Duration::from_millis(500);
const CF_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const CF_EDGE_INTERVAL: Duration = Duration::from_secs(30);
const CF_EDGE_FAILURES: u32 = 3;
const CF_EDGE_RECYCLE_SPAN: Duration = Duration::from_secs(180);
const CF_EDGE_FAILURE_WINDOW: Duration = Duration::from_secs(300);
const CF_TUNNEL_REVOKED_NEEDLE: &str = "Unauthorized: Tunnel not found";
const CF_REVOKED_THRESHOLD: u32 = 3;
const CF_REVOKED_MIN_SPAN: Duration = Duration::from_secs(5);
const CF_MISSING_GRACE: Duration = Duration::from_secs(15);

pub const REMOTE_CONFIG_FILE: &str = "remote_config.json";
pub const TUNNEL_NOT_READY: &str = "Cloudflare tunnel has not reached the remote listener";
const CF_RATE_LIMITED: &str = "Cloudflare quick tunnel rate-limited (try again in a few seconds or use Tailscale HTTPS)";
const TAILSCALE_NOT_INSTALLED: &str = "Tailscale is not installed on this Mac";
const TAILSCALE_NOT_RUNNING: &str = "Tailscale is not running or not signed in on this Mac. Open Tailscale and connect.";
const MAGICDNS_DISABLED: &str = "Tailscale MagicDNS is off for this tailnet. Turn on MagicDNS in the Tailscale admin console (DNS page).";
const SERVE_HTTPS_DISABLED: &str = "Tailscale HTTPS is off for this tailnet. Turn on HTTPS Certificates (and Serve) in the Tailscale admin console (DNS page), then enable again.";
const SERVE_PORT_IN_USE: &str = "Tailscale Serve port 443 is already in use by another service on this Mac. Check `tailscale serve status`, or choose another connection mode.";
const SERVE_FUNNEL_ON: &str = "Tailscale Funnel is publishing port 443 to the internet. Turn it off with `tailscale funnel reset` before using the tailnet-only connection.";
const SERVE_FAILED: &str = "Tailscale Serve failed. Check tailnet HTTPS and Serve permissions.";
const SERVE_UNREACHABLE: &str = "Tailscale stopped answering, so the Tailscale HTTPS route could not be verified";
const QUICK_TUNNEL_SIDECAR: &str = "quick_tunnel.json";
const QUICK_TUNNEL_LAST_URL: &str = "quick_tunnel_last_url.txt";
const QUICK_TUNNEL_ERR: &str = "quick_tunnel.err";
const QUICK_TUNNEL_LOG: &str = "quick_tunnel.log";
const QUICK_TUNNEL_LOG_LIMIT: u64 = 256 * 1024;
#[cfg(unix)]
const REMOTE_UNIX_SOCKET_NAME: &str = "remote.sock";

fn probe_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .expect("probe reqwest client")
    })
}

async fn detect_tailscale(binary: Option<PathBuf>) -> Option<TailscaleInfo> {
    let bin = binary?;
    let run = |args: &'static [&'static str]| {
        let bin = bin.clone();
        async move {
            let out = Command::new(bin).args(args).stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).output().await.ok()?;
            out.status.success().then_some(out.stdout)
        }
    };
    timeout(TAILSCALE_TIMEOUT, async {
        let (ip, status) = tokio::join!(run(&["ip", "-4"]), run(&["status", "--json", "--peers=false"]));
        parse_tailscale(&ip?, &status?)
    }).await.ok().flatten()
}

pub(super) fn parse_tailscale(ip: &[u8], status: &[u8]) -> Option<TailscaleInfo> {
    #[derive(Deserialize)]
    struct Node { #[serde(rename = "DNSName", default)] dns_name: String }
    #[derive(Deserialize)]
    struct Status {
        #[serde(rename = "Self")] node: Node,
        // `tailscale status --json` emits `null` while HTTPS Certificates are off for the tailnet.
        // Keep as `Value` so any future non-string schema addition never breaks IP/DNS detection.
        #[serde(rename = "CertDomains", default)] cert_domains: Option<serde_json::Value>,
    }
    let ipv4 = std::str::from_utf8(ip).ok()?.trim().parse::<Ipv4Addr>().ok()?;
    if ipv4.is_unspecified() { return None; }
    let parsed = serde_json::from_slice::<Status>(status).ok()?;
    let dns = parsed.node.dns_name.trim_end_matches('.');
    let valid = !dns.is_empty() && dns.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    let dns_name = valid.then(|| dns.to_owned());
    let https_enabled = dns_name.as_deref().is_some_and(|dns| {
        parsed.cert_domains.as_ref()
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .any(|d| d.trim_end_matches('.').eq_ignore_ascii_case(dns))
    });
    Some(TailscaleInfo { ipv4, dns_name, https_enabled })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TunnelMode { None, Cloudflare, TailscaleServe }

impl TunnelMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "none" => Ok(Self::None),
            "cloudflare" => Ok(Self::Cloudflare),
            "tailscale_serve" => Ok(Self::TailscaleServe),
            _ => Err("unknown remote tunnel mode".into()),
        }
    }
    pub fn name(self) -> &'static str {
        match self { Self::None => "none", Self::Cloudflare => "cloudflare", Self::TailscaleServe => "tailscale_serve" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub enabled: bool,
    #[serde(default = "RemoteConfig::default_bind_addr")] pub bind_addr: String,
    #[serde(default = "RemoteConfig::default_port")] pub port: u16,
    #[serde(default = "RemoteConfig::default_tunnel")] pub tunnel: String,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self { enabled: false, bind_addr: Self::default_bind_addr(), port: Self::default_port(), tunnel: Self::default_tunnel() }
    }
}

impl RemoteConfig {
    fn default_bind_addr() -> String { Ipv4Addr::LOCALHOST.to_string() }
    fn default_port() -> u16 { 4748 }
    fn default_tunnel() -> String { TunnelMode::None.name().to_owned() }
    pub fn load(path: &Path) -> Option<Self> { serde_json::from_slice(&std::fs::read(path).ok()?).ok() }
    async fn load_async(path: &Path) -> Option<Self> { serde_json::from_slice(&tokio::fs::read(path).await.ok()?).ok() }
    pub fn tunnel_mode(&self) -> Result<TunnelMode, String> { TunnelMode::parse(&self.tunnel) }
}

pub fn restore_backoff(failures: u32) -> Duration {
    const STEPS: [u64; 7] = [2, 4, 8, 15, 30, 60, 120];
    Duration::from_secs(STEPS[(failures.max(1) as usize - 1).min(STEPS.len() - 1)])
}

pub async fn supervise<F>(gateway: Arc<RemoteGateway>, config_path: PathBuf, bridge: F)
where
    F: Fn() -> Option<Arc<dyn RemoteBridge>> + Send + 'static,
{
    let mut failures = 0u32;
    loop {
        if let Some(cfg) = RemoteConfig::load_async(&config_path).await.filter(|c| c.enabled && gateway.needs_attention()) {
            let Some(bridge) = bridge() else { return };
            let ok = match gateway.ensure(&cfg, bridge).await {
                Ok(_) => { failures = 0; true }
                Err(err) => {
                    failures = failures.saturating_add(1);
                    if failures <= 7 { tracing::warn!("remote gateway restore attempt {failures} failed: {err}"); }
                    false
                }
            };
            if !RemoteConfig::load_async(&config_path).await.is_some_and(|s| s.enabled) {
                gateway.stop().await;
            } else if ok {
                tracing::info!("remote gateway restored from saved settings");
            }
        } else {
            failures = 0;
            // A wake may only produce one ensure request. Keep checking the
            // published edge until it recovers or the listener signals a recycle.
            if gateway.edge_probe_due() {
                let _ = gateway.reprobe_running_cloudflare(CF_REPROBE_WAIT).await;
            }
        }
        let wait = if failures == 0 { SUPERVISE_INTERVAL } else { restore_backoff(failures) };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = gateway.signals.stopped.notified() => {}
        }
    }
}

fn find_binary(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    [PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")].into_iter()
        .chain(std::env::split_paths(&path).filter(|p| p.is_absolute()))
        .map(|d| d.join(name))
        .find(|p| {
            let Ok(m) = p.metadata() else { return false };
            #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; m.is_file() && m.permissions().mode() & 0o111 != 0 }
            #[cfg(not(unix))] { m.is_file() }
        })
}

fn cloudflared_installed_cached() -> bool {
    static CACHE: OnceLock<Mutex<Option<(std::time::Instant, bool)>>> = OnceLock::new();
    let mut g = CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap();
    if let Some((at, installed)) = *g && at.elapsed() < Duration::from_secs(30) { return installed; }
    let installed = find_binary("cloudflared").is_some();
    *g = Some((std::time::Instant::now(), installed));
    installed
}

fn quick_tunnel_url(line: &str) -> Option<String> {
    line.split_whitespace().find_map(|w| {
        let slug = w.strip_prefix("https://")?.strip_suffix(".trycloudflare.com")?;
        (!slug.is_empty() && slug.len() <= 63 && !slug.starts_with('-') && !slug.ends_with('-')
            && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
            .then(|| w.to_owned())
    })
}

fn open_tunnel_log(path: &Path) -> std::io::Result<(std::fs::File, u64)> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)] std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(path)?;
    let len = file.metadata()?.len();
    if len > QUICK_TUNNEL_LOG_LIMIT {
        file.set_len(0)?;
        return Ok((file, 0));
    }
    Ok((file, len))
}

struct TunnelLog { file: tokio::fs::File, len: u64 }

impl TunnelLog {
    fn open(path: &Path) -> std::io::Result<Self> {
        let (file, len) = open_tunnel_log(path)?;
        Ok(Self { file: tokio::fs::File::from_std(file), len })
    }

    async fn append(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt;
        if self.len > QUICK_TUNNEL_LOG_LIMIT {
            self.file.set_len(0).await?;
            self.len = 0;
        }
        self.file.write_all(bytes).await?;
        self.file.flush().await?;
        self.len += bytes.len() as u64;
        Ok(())
    }
}

async fn read_tunnel_line(
    stderr: &mut (impl tokio::io::AsyncBufRead + Unpin), raw: &mut Vec<u8>, log: &mut Option<TunnelLog>,
) -> std::io::Result<usize> {
    raw.clear();
    let n = stderr.read_until(b'\n', raw).await?;
    if n > 0 && let Some(file) = log && let Err(err) = file.append(raw).await {
        eprintln!("could not append cloudflared diagnostics: {err}");
        *log = None;
    }
    Ok(n)
}

async fn read_cloudflare_url(stderr: &mut (impl tokio::io::AsyncBufRead + Unpin), startup_timeout: Duration, log: &mut Option<TunnelLog>) -> Result<String, (String, bool)> {
    let (mut found_url, mut transient, mut raw) = (None, false, Vec::new());
    let deadline = tokio::time::Instant::now() + startup_timeout;
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        let wait = if found_url.is_some() { rem.min(Duration::from_secs(5)) } else { rem };
        if wait.is_zero() { break; }
        let Ok(read) = timeout(wait, read_tunnel_line(stderr, &mut raw, log)).await else { break };
        if read.map_err(|_| ("could not read cloudflared output".to_owned(), false))? == 0 {
            let msg = if transient { CF_RATE_LIMITED } else { "cloudflared exited before publishing a URL" };
            return found_url.ok_or_else(|| (msg.to_owned(), transient));
        }
        let line = String::from_utf8_lossy(&raw);
        transient |= line.contains("failed to parse quick Tunnel ID");
        if found_url.is_none() { found_url = quick_tunnel_url(&line); }
        if found_url.is_some() && line.contains("Registered tunnel connection") { break; }
    }
    found_url.ok_or_else(|| ("cloudflared did not publish a URL within 15 seconds".to_owned(), false))
}

async fn watch_cloudflared_stderr_with_span(
    mut stderr: impl tokio::io::AsyncBufRead + Unpin,
    revoked: Arc<Notify>,
    min_span: Duration,
    mut log: Option<TunnelLog>,
) {
    let (mut raw, mut revoked_hits, mut first_hit, mut notified) = (Vec::<u8>::new(), 0u32, None::<tokio::time::Instant>, false);
    loop {
        match read_tunnel_line(&mut stderr, &mut raw, &mut log).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if notified { continue; }
                let line = String::from_utf8_lossy(&raw);
                if line.contains(CF_TUNNEL_REVOKED_NEEDLE) {
                    revoked_hits = revoked_hits.saturating_add(1);
                    let first = *first_hit.get_or_insert_with(tokio::time::Instant::now);
                    if revoked_hits >= CF_REVOKED_THRESHOLD && first.elapsed() >= min_span {
                        notified = true;
                        revoked.notify_one();
                    }
                } else if line.contains("Registered tunnel connection") {
                    revoked_hits = 0;
                    first_hit = None;
                }
            }
        }
    }
}

struct CloudflaredProcess {
    child: Child,
    url: String,
    revoked: Arc<Notify>,
    stderr: JoinHandle<()>,
}

async fn spawn_cloudflared_once(binary: &Path, origin: &str, metrics_addr: Option<&str>, log_path: Option<&Path>) -> Result<CloudflaredProcess, (String, bool)> {
    let mut cmd = Command::new(binary);
    cmd.arg("tunnel");
    #[cfg(unix)] cmd.args(["--config", "/dev/null"]);
    if let Some(addr) = metrics_addr { cmd.args(["--protocol", "http2", "--metrics", addr]); }
    let mut child = cmd.args(["--url", origin, "--no-autoupdate"])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true)
        .spawn().map_err(|_| ("could not start cloudflared".to_owned(), false))?;
    let mut stderr = BufReader::new(child.stderr.take().expect("piped stderr"));
    let mut log = log_path.and_then(|path| TunnelLog::open(path).inspect_err(|err| eprintln!("could not open cloudflared diagnostics: {err}")).ok());
    let url = read_cloudflare_url(&mut stderr, Duration::from_secs(15), &mut log).await?;
    let revoked = Arc::new(Notify::new());
    let stderr = tokio::spawn(watch_cloudflared_stderr_with_span(stderr, revoked.clone(), CF_REVOKED_MIN_SPAN, log));
    Ok(CloudflaredProcess { child, url, revoked, stderr })
}

async fn spawn_cloudflared(binary: &Path, origin: &str, metrics_addr: Option<&str>, log_path: Option<&Path>) -> Result<CloudflaredProcess, String> {
    match spawn_cloudflared_once(binary, origin, metrics_addr, log_path).await {
        Ok(ok) => Ok(ok),
        Err((_, true)) => {
            tokio::time::sleep(Duration::from_secs(2)).await;
            spawn_cloudflared_once(binary, origin, metrics_addr, log_path).await.map_err(|(e, _)| e)
        }
        Err((e, false)) => Err(e),
    }
}

fn is_tunnel_origin_ready(status: reqwest::StatusCode) -> bool { status == reqwest::StatusCode::UNAUTHORIZED }

fn parse_doh_ipv4s(body: &serde_json::Value) -> Vec<Ipv4Addr> {
    if body.get("Status").and_then(|v| v.as_u64()) != Some(0) { return Vec::new(); }
    let mut ips = Vec::new();
    for e in body.get("Answer").and_then(|v| v.as_array()).into_iter().flatten() {
        if e.get("type").and_then(|v| v.as_u64()) == Some(1)
            && let Some(ip) = e.get("data").and_then(|v| v.as_str()).and_then(|s| s.parse().ok())
            && !ips.contains(&ip)
        { ips.push(ip); }
    }
    ips
}

enum DohLookup {
    Resolved(Vec<Ipv4Addr>),
    Empty,
    Unreachable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeProbeOutcome {
    Healthy,
    Failed,
    Inconclusive,
}

async fn resolve_doh_ipv4s_checked(client: &reqwest::Client, host: &str) -> DohLookup {
    let mut answered = false;
    for ep in ["https://cloudflare-dns.com/dns-query", "https://dns.google/resolve"] {
        let Ok(mut url) = url::Url::parse(ep) else { continue };
        url.query_pairs_mut().append_pair("name", host).append_pair("type", "A");
        if let Ok(resp) = client.get(url).timeout(CF_PROBE_TIMEOUT).header(reqwest::header::ACCEPT, "application/dns-json").send().await
            && resp.status().is_success()
            && let Ok(body) = resp.json::<serde_json::Value>().await
        {
            answered = true;
            let ips = parse_doh_ipv4s(&body);
            if !ips.is_empty() { return DohLookup::Resolved(ips); }
        }
    }
    if answered { DohLookup::Empty } else { DohLookup::Unreachable }
}

async fn resolve_doh_ipv4s(client: &reqwest::Client, host: &str) -> Vec<Ipv4Addr> {
    match resolve_doh_ipv4s_checked(client, host).await {
        DohLookup::Resolved(ips) => ips,
        DohLookup::Empty | DohLookup::Unreachable => Vec::new(),
    }
}

async fn wait_for_tunnel_ready(base_url: &str, max_wait: Duration, poll_interval: Duration) -> bool {
    poll_tunnel(probe_http(), base_url, max_wait, poll_interval).await
}

async fn probe_tunnel(client: &reqwest::Client, base_url: &str) -> bool {
    let url = format!("{}/api/remote/bootstrap", base_url.trim_end_matches('/'));
    client.get(url).timeout(CF_PROBE_TIMEOUT).send().await.is_ok_and(|r| is_tunnel_origin_ready(r.status()))
}

/// Reuses the TLS setup across periodic probes; idle pooling stays off so every probe opens a fresh connection.
fn pinned_edge_client(host: &str, addr: SocketAddr) -> Option<reqwest::Client> {
    const MAX_CLIENTS: usize = 4;
    static CLIENTS: Mutex<Vec<(String, SocketAddr, reqwest::Client)>> = Mutex::new(Vec::new());
    let mut clients = CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, client)) = clients.iter().find(|(h, a, _)| h == host && *a == addr) { return Some(client.clone()); }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(CF_PROBE_TIMEOUT)
        .pool_max_idle_per_host(0)
        .resolve(host, addr)
        .build()
        .ok()?;
    if clients.len() >= MAX_CLIENTS { drop(clients.try_remove(0)); }
    clients.push((host.to_owned(), addr, client.clone()));
    Some(client)
}

async fn probe_tunnel_edge(base_client: &reqwest::Client, base_url: &str) -> EdgeProbeOutcome {
    let Ok(parsed) = url::Url::parse(base_url) else { return EdgeProbeOutcome::Failed };
    let host = parsed.host_str().map(str::to_owned);
    let is_cf = parsed.scheme() == "https" && host.as_deref().is_some_and(|h| h.ends_with(".trycloudflare.com"));
    if !is_cf {
        return if probe_tunnel(base_client, base_url).await { EdgeProbeOutcome::Healthy } else { EdgeProbeOutcome::Failed };
    }
    let Some(host) = host else { return EdgeProbeOutcome::Failed };
    let port = parsed.port_or_known_default().unwrap_or(443);
    match resolve_doh_ipv4s_checked(base_client, &host).await {
        DohLookup::Unreachable => EdgeProbeOutcome::Inconclusive,
        DohLookup::Empty => EdgeProbeOutcome::Failed,
        DohLookup::Resolved(ips) => {
            for ip in ips.into_iter().take(2) {
                let Some(pinned) = pinned_edge_client(&host, SocketAddr::new(IpAddr::V4(ip), port)) else { continue };
                if probe_tunnel(&pinned, base_url).await { return EdgeProbeOutcome::Healthy; }
            }
            EdgeProbeOutcome::Failed
        }
    }
}

async fn poll_tunnel(base_client: &reqwest::Client, base_url: &str, max_wait: Duration, poll_interval: Duration) -> bool {
    let Ok(parsed) = url::Url::parse(base_url) else { return false };
    let host = parsed.host_str().map(str::to_owned);
    let is_cf = parsed.scheme() == "https" && host.as_deref().is_some_and(|h| h.ends_with(".trycloudflare.com"));
    let deadline = tokio::time::Instant::now() + max_wait;
    let doh_deadline = deadline - Duration::from_secs(6);
    let (mut ips, mut clients, mut cursor, mut empty_rounds) =
        (Vec::<Ipv4Addr>::new(), HashMap::<Ipv4Addr, reqwest::Client>::new(), 0usize, 0u32);
    loop {
        if is_cf {
            if let Some(ref h) = host {
                if ips.is_empty() || cursor >= ips.len() {
                    let fresh = tokio::time::timeout_at(doh_deadline, resolve_doh_ipv4s(base_client, h)).await.unwrap_or_default();
                    if !fresh.is_empty() { ips = fresh; empty_rounds = 0; } else { empty_rounds = empty_rounds.saturating_add(1); }
                    cursor = 0;
                }
                if let Some(&ip) = ips.get(cursor) {
                    cursor += 1;
                    let c = clients.entry(ip).or_insert_with(|| {
                        reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
                            .timeout(CF_PROBE_TIMEOUT).resolve(h, SocketAddr::new(IpAddr::V4(ip), 443))
                            .build().unwrap_or_else(|_| base_client.clone())
                    });
                    if probe_tunnel(c, base_url).await { tokio::time::sleep(Duration::from_secs(2)).await; return true; }
                }
                if (empty_rounds >= 2 || tokio::time::Instant::now() >= doh_deadline) && probe_tunnel(base_client, base_url).await { return true; }
            }
        } else if probe_tunnel(base_client, base_url).await { return true; }
        let now = tokio::time::Instant::now();
        if now >= deadline { return false; }
        tokio::time::sleep(poll_interval.min(deadline - now)).await;
    }
}

struct CliRun { success: bool, output: Vec<u8> }

fn run_cli(binary: &Path, args: &[&str], limit: Duration, with_stderr: bool) -> Option<CliRun> {
    use std::{io::{ErrorKind, Read}, os::{fd::OwnedFd, unix::net::UnixStream}, time::Instant};
    let deadline = Instant::now() + limit;
    let (mut stdout, writer) = UnixStream::pair().ok()?;
    if !limit.is_zero() {
        stdout.set_read_timeout(Some(limit)).ok()?;
    }
    let stderr = if with_stderr { Stdio::from(OwnedFd::from(writer.try_clone().ok()?)) } else { Stdio::null() };
    let mut child = std::process::Command::new(binary)
        .args(args).stdin(Stdio::null()).stdout(Stdio::from(OwnedFd::from(writer))).stderr(stderr).spawn().ok()?;
    let (mut output, mut buf) = (Vec::new(), [0u8; 8192]);
    let drained = loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero()
            || stdout
                .set_read_timeout(Some(rem))
                .is_err_and(|e| !matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::NotConnected))
        {
            break false;
        }
        match stdout.read(&mut buf) {
            Ok(0) => break true,
            Ok(n) => output.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break false,
        }
    };
    if drained {
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(st)) => return Some(CliRun { success: st.success(), output }),
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Some(CliRun { success: false, output })
}

fn run_bounded(binary: &Path, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    run_cli(binary, args, limit, false).filter(|r| r.success).map(|r| r.output)
}

fn serve_failure(output: &[u8]) -> &'static str {
    let text = String::from_utf8_lossy(output).to_ascii_lowercase();
    let says = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    if says(&["not enabled on your tailnet", "https cert", "enable https"]) { SERVE_HTTPS_DISABLED }
    else if says(&["already exists", "already in use", "already serving"]) { SERVE_PORT_IN_USE }
    else if says(&["logged out", "not logged in", "needslogin", "tailscale is stopped", "not running", "failed to connect to local tailscale"]) { TAILSCALE_NOT_RUNNING }
    else { SERVE_FAILED }
}

enum ServeHealth { Healthy, Unanswered, Lost(String) }
static SERVE_GENERATION: Mutex<u64> = Mutex::new(0);
#[cfg(all(test, unix))]
pub(crate) static SERVE_ROUTES: AsyncMutex<()> = AsyncMutex::const_new(());

struct ServeRoute { binary: PathBuf, host: String, origin: String, armed: bool, generation: u64 }

impl ServeRoute {
    async fn start(binary: PathBuf, dns: &str, origin: String) -> Result<Self, String> {
        let mut r = Self { binary, host: format!("{dns}:443"), origin, armed: false, generation: 0 };
        tokio::task::spawn_blocking(move || {
            let mut generation = SERVE_GENERATION.lock().unwrap();
            let cfg = r.config()?;
            if let Some(c) = r.conflict(&cfg) { return Err(c.to_owned()); }
            let adopted = r.owns_proxy(&cfg);
            *generation += 1;
            r.generation = *generation;
            r.armed = true;
            if !adopted { r.publish()?; }
            Ok(r)
        }).await.map_err(|_| "Tailscale Serve status check failed")?
    }
    fn stop(mut self) -> Result<(), String> { self.remove()?; self.armed = false; Ok(()) }
    fn config(&self) -> Result<serde_json::Value, String> {
        let out = run_bounded(&self.binary, &["serve", "status", "--json"], TAILSCALE_TIMEOUT)
            .ok_or("could not inspect Tailscale Serve configuration")?;
        serde_json::from_slice(&out).map_err(|_| "invalid Tailscale Serve configuration".into())
    }
    fn owns_proxy(&self, cfg: &serde_json::Value) -> bool {
        cfg["Web"][&self.host]["Handlers"]["/"]["Proxy"].as_str().map(|s| s.trim_end_matches('/')) == Some(self.origin.as_str())
    }
    fn conflict(&self, cfg: &serde_json::Value) -> Option<&'static str> {
        if cfg["AllowFunnel"][&self.host].as_bool() == Some(true) { Some(SERVE_FUNNEL_ON) }
        else if !self.owns_proxy(cfg) && (!cfg["TCP"]["443"].is_null() || !cfg["Web"][&self.host].is_null()) { Some(SERVE_PORT_IN_USE) }
        else { None }
    }
    fn publish(&self) -> Result<(), String> {
        let run = run_cli(&self.binary, &["serve", "--bg", &self.origin], Duration::from_secs(15), true).ok_or(SERVE_FAILED)?;
        if !run.success { return Err(serve_failure(&run.output).to_owned()); }
        let cfg = self.config()?;
        if let Some(c) = self.conflict(&cfg) { return Err(c.to_owned()); }
        if !self.owns_proxy(&cfg) { return Err("Tailscale did not publish the requested tailnet-only route".into()); }
        Ok(())
    }
    fn probe(&self) -> Self {
        Self { binary: self.binary.clone(), host: self.host.clone(), origin: self.origin.clone(), armed: false, generation: self.generation }
    }
    fn heal(&self) -> ServeHealth {
        if self.generation != *SERVE_GENERATION.lock().unwrap() { return ServeHealth::Lost("the Tailscale HTTPS route was replaced".into()); }
        let Ok(cfg) = self.config() else { return ServeHealth::Unanswered };
        if let Some(c) = self.conflict(&cfg) { return ServeHealth::Lost(c.to_owned()); }
        if self.owns_proxy(&cfg) { return ServeHealth::Healthy; }
        match self.publish() { Ok(()) => ServeHealth::Healthy, Err(e) => ServeHealth::Lost(e) }
    }
    fn remove(&self) -> Result<(), String> {
        let generation = SERVE_GENERATION.lock().unwrap();
        if self.generation != *generation || !self.owns_proxy(&self.config()?) { return Ok(()); }
        run_bounded(&self.binary, &["serve", "--https=443", "--set-path=/", "off"], TAILSCALE_TIMEOUT)
            .map(drop).ok_or_else(|| "could not stop Tailscale Serve".into())
    }
}

impl Drop for ServeRoute {
    fn drop(&mut self) {
        if !self.armed { return; }
        let r = Self {
            binary: std::mem::take(&mut self.binary), host: std::mem::take(&mut self.host),
            origin: std::mem::take(&mut self.origin), generation: self.generation, armed: false,
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(move || r.remove())),
            Err(_) => drop(r.remove()),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct QuickTunnelSidecar { pid: u32, #[serde(default)] cloudflared_pid: u32, url: String, origin: String, metrics_addr: String }

#[cfg(unix)]
fn open_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(path)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        let tmp = path.with_file_name(format!(".{}.tmp.{}", path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp"), std::process::id()));
        open_private_file(&tmp).and_then(|mut f| f.write_all(bytes)).and_then(|()| std::fs::rename(&tmp, path))
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

#[cfg(unix)]
fn ensure_private_socket_dir(dir: &Path) -> std::io::Result<u32> {
    use std::{io::Write, os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt}};
    let denied = |m| std::io::Error::new(std::io::ErrorKind::PermissionDenied, m);
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() { return Err(denied("remote socket directory must not be a symlink")); }
    if meta.mode() & 0o077 != 0 { std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?; }
    let verified = std::fs::symlink_metadata(dir)?;
    if verified.file_type().is_symlink() || !verified.is_dir() || verified.mode() & 0o077 != 0 {
        return Err(denied("remote socket directory is not private (0700)"));
    }
    let probe_path = dir.join(format!(".uid-probe-{}", uuid::Uuid::new_v4().simple()));
    let mut probe = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&probe_path)?;
    let _ = probe.write_all(b"");
    let uid = probe.metadata().map(|m| m.uid());
    drop(probe);
    let _ = std::fs::remove_file(&probe_path);
    let uid = uid?;
    if verified.uid() != uid { return Err(denied("remote socket directory owned by another user")); }
    Ok(uid)
}

#[cfg(unix)]
pub(crate) fn resolve_private_socket_path(sidecar_path: &Path) -> std::io::Result<(PathBuf, u32)> {
    let primary_dir = sidecar_path.with_file_name("run");
    let primary_sock = primary_dir.join(REMOTE_UNIX_SOCKET_NAME);
    if primary_sock.as_os_str().as_encoded_bytes().len() < 100 {
        return Ok((primary_sock, ensure_private_socket_dir(&primary_dir)?));
    }
    use sha2::{Digest, Sha256};
    let tag: String = Sha256::digest(sidecar_path.as_os_str().as_encoded_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect();
    let fallback_dir = PathBuf::from(format!("/tmp/nocap-s-{tag}"));
    Ok((fallback_dir.join(REMOTE_UNIX_SOCKET_NAME), ensure_private_socket_dir(&fallback_dir)?))
}

#[cfg(unix)]
struct UnixSocketCleanupGuard { path: PathBuf, dev: u64, ino: u64 }
#[cfg(unix)]
impl Drop for UnixSocketCleanupGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = std::fs::symlink_metadata(&self.path) && (m.dev(), m.ino()) == (self.dev, self.ino) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
struct PrivateUnixListener { inner: tokio::net::UnixListener, owner_uid: u32, _guard: UnixSocketCleanupGuard }
#[cfg(unix)]
impl PrivateUnixListener {
    fn bind(sock_path: &Path, owner_uid: u32) -> Result<Self, String> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if let Ok(existing) = std::fs::symlink_metadata(sock_path) {
            if existing.is_dir() { return Err("remote unix socket path is a directory".into()); }
            let _ = std::fs::remove_file(sock_path);
        }
        let inner = tokio::net::UnixListener::bind(sock_path).map_err(|_| "remote listener bind failed".to_owned())?;
        if std::fs::set_permissions(sock_path, std::fs::Permissions::from_mode(0o600)).is_err() {
            let _ = std::fs::remove_file(sock_path);
            return Err("remote unix socket permission setup failed".into());
        }
        let Ok(m) = std::fs::symlink_metadata(sock_path) else {
            let _ = std::fs::remove_file(sock_path);
            return Err("remote unix socket ownership verification failed".into());
        };
        if m.uid() != owner_uid || m.mode() & 0o777 != 0o600 {
            let _ = std::fs::remove_file(sock_path);
            return Err("remote unix socket ownership verification failed".into());
        }
        Ok(Self { inner, owner_uid, _guard: UnixSocketCleanupGuard { path: sock_path.to_path_buf(), dev: m.dev(), ino: m.ino() } })
    }
}

#[cfg(unix)]
impl axum::serve::Listener for PrivateUnixListener {
    type Io = tokio::net::UnixStream;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((s, _)) if s.peer_cred().is_ok_and(|c| c.uid() == self.owner_uid) => return (s, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    }
    fn local_addr(&self) -> std::io::Result<Self::Addr> { Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)) }
}

async fn probe_local_quicktunnel_metrics(metrics_addr: &str, expected_url: &str) -> bool {
    #[derive(Deserialize)]
    struct Info { hostname: String }
    let Ok(resp) = probe_http().get(format!("http://{metrics_addr}/quicktunnel")).timeout(Duration::from_millis(800)).send().await else { return false };
    let Ok(resp) = resp.error_for_status() else { return false };
    let Ok(info) = resp.json::<Info>().await else { return false };
    let host = info.hostname.trim_prefix("https://").trim_end_matches('/');
    !host.is_empty() && format!("https://{host}") == expected_url
}

#[cfg(unix)]
async fn is_pid_gone(pid: u32) -> bool {
    if pid <= 1 { return true; }
    let pid_s = pid.to_string();
    matches!(
        timeout(Duration::from_millis(500), Command::new("/bin/kill").args(["-0", &pid_s]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()).await,
        Ok(Ok(st)) if !st.success()
    )
}

async fn ps_matches(pid: u32, extra: &[&str], field: &str, pred: impl FnOnce(&str) -> bool) -> bool {
    #[cfg(unix)]
    {
        if pid <= 1 { return false; }
        let pid_s = pid.to_string();
        let Ok(Ok(out)) = timeout(
            Duration::from_millis(500),
            Command::new("/bin/ps").args(extra).args(["-p", &pid_s, "-o", field]).stdin(Stdio::null()).stderr(Stdio::null()).output(),
        ).await else { return false };
        out.status.success() && pred(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(unix))] { let _ = (pid, extra, field, pred); false }
}

async fn is_cloudflared_pid(pid: u32) -> bool { ps_matches(pid, &[], "comm=", |s| s.trim().rsplit('/').next() == Some("cloudflared")).await }
async fn is_tunnel_sidecar_pid(pid: u32) -> bool { ps_matches(pid, &["-ww"], "command=", |s| s.contains("--tunnel-sidecar")).await }

#[cfg(unix)]
async fn terminate_verified_pid(pid: u32) {
    let pid_s = pid.to_string();
    let kill = |sig: &str| Command::new("/bin/kill").args([sig, &pid_s]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let _ = kill("-TERM").await;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(450);
    while tokio::time::Instant::now() < deadline && kill("-0").await.is_ok_and(|s| s.success()) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn read_sidecar(path: &Path) -> Option<QuickTunnelSidecar> {
    serde_json::from_str(&tokio::fs::read_to_string(path).await.ok()?).ok()
}

async fn kill_persisted_cloudflare(sidecar_path: Option<&Path>) {
    let Some(path) = sidecar_path else { return };
    let saved = read_sidecar(path).await;
    let _ = tokio::fs::remove_file(path).await;
    #[cfg(unix)]
    if let Some(s) = saved {
        if s.pid > 1 && (is_tunnel_sidecar_pid(s.pid).await || is_cloudflared_pid(s.pid).await) { terminate_verified_pid(s.pid).await; }
        if s.cloudflared_pid > 1 && s.cloudflared_pid != s.pid && is_cloudflared_pid(s.cloudflared_pid).await { terminate_verified_pid(s.cloudflared_pid).await; }
    }
}

#[optimize(speed)]
fn is_http_101_upgrade(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"HTTP/1.1 101 ") { return false; }
    let head_len = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(bytes.len().min(2048));
    std::str::from_utf8(&bytes[..head_len])
        .is_ok_and(|h| h.to_ascii_lowercase().contains("upgrade:"))
}

#[optimize(speed)]
fn detect_101_upgrade(head: &mut Vec<u8>, chunk: &[u8]) -> bool {
    if is_http_101_upgrade(chunk) { return true; }
    const MAX_HEAD: usize = 512;
    if head.len() < MAX_HEAD {
        let take = (MAX_HEAD - head.len()).min(chunk.len());
        head.extend_from_slice(&chunk[..take]);
        if is_http_101_upgrade(head) { return true; }
    }
    false
}

#[cfg(unix)]
async fn forward_tcp_to_private_unix(tcp: &mut tokio::net::TcpStream, sock_path: &Path, expected_uid: u32) {
    use std::os::unix::fs::MetadataExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut buf, mut pending, mut upgraded) = (vec![0u8; 16 * 1024], 0usize, false);
    // Keep the TCP socket open across app-side EOF so pooled HTTP/1.1 keep-alive requests are
    // replayed on a fresh unix connection or answered with a clean `503 Connection: close`.
    // Never keep an upgraded WebSocket connection open or inject HTTP bytes into it after EOF.
    loop {
        let app = async {
            if !tokio::fs::symlink_metadata(sock_path).await.is_ok_and(|m| !m.file_type().is_symlink() && m.uid() == expected_uid) { return None; }
            let unix = timeout(Duration::from_secs(2), tokio::net::UnixStream::connect(sock_path)).await.ok()?.ok()?;
            unix.peer_cred().is_ok_and(|c| c.uid() == expected_uid).then_some(unix)
        };
        let Some(mut unix) = app.await else { break };
        if pending > 0 && unix.write_all(&buf[..pending]).await.is_err() { break; }
        let next = {
            let ((mut tr, mut tw), (mut ur, mut uw)) = (tcp.split(), unix.split());
            let down_upgraded = &mut upgraded;
            let mut down = std::pin::pin!(async {
                let (mut down_buf, mut head) = ([0u8; 16 * 1024], Vec::with_capacity(256));
                loop {
                    match ur.read(&mut down_buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if !*down_upgraded && detect_101_upgrade(&mut head, &down_buf[..n]) {
                                *down_upgraded = true;
                            }
                            if tw.write_all(&down_buf[..n]).await.is_err() { break; }
                        }
                    }
                }
            });
            let mut up = std::pin::pin!(async {
                loop {
                    match tr.read(&mut buf).await {
                        Ok(0) | Err(_) => { let _ = uw.shutdown().await; return None; }
                        Ok(n) => if uw.write_all(&buf[..n]).await.is_err() { return Some(n); },
                    }
                }
            });
            tokio::select! {
                r = &mut up => { if r.is_none() { let _ = down.await; } r.map(Some) }
                _ = &mut down => Some(None),
            }
        };
        if upgraded {
            let _ = tcp.shutdown().await;
            return;
        }
        match next {
            None => { let _ = tcp.shutdown().await; return; }
            Some(Some(n)) => pending = n,
            Some(None) => match timeout(Duration::from_secs(60), tcp.read(&mut buf)).await {
                Ok(Ok(n)) if n > 0 => pending = n,
                _ => { let _ = tcp.shutdown().await; return; }
            },
        }
    }
    if pending == 0 { let _ = timeout(Duration::from_millis(100), tcp.read(&mut buf)).await; }
    let _ = tcp.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 31\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{\"error\":\"nocap_app_is_closed\"}").await;
    let _ = tcp.shutdown().await;
}

#[cfg(unix)]
async fn run_tunnel_sidecar_inner(cloudflared_bin: &Path, sock_path: &Path, sidecar_path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let parent = sock_path.parent().ok_or("invalid remote socket path")?;
    let expected_uid = std::fs::symlink_metadata(parent).map_err(|_| "remote socket parent directory unavailable")?.uid();
    let bridge = TcpListener::bind("127.0.0.1:0").await.map_err(|_| "could not allocate sidecar bridge port")?;
    let bridge_port = bridge.local_addr().map_err(|_| "could not read sidecar bridge port")?.port();
    let metrics_port = TcpListener::bind("127.0.0.1:0").await.and_then(|l| l.local_addr()).map_err(|_| "could not allocate metrics port")?.port();
    let metrics_addr = format!("127.0.0.1:{metrics_port}");
    let log_path = sidecar_path.with_file_name(QUICK_TUNNEL_LOG);
    let CloudflaredProcess { mut child, url, revoked, stderr } =
        spawn_cloudflared(cloudflared_bin, &format!("http://127.0.0.1:{bridge_port}"), Some(&metrics_addr), Some(&log_path)).await?;

    let sidecar_pid = std::process::id();
    let record = QuickTunnelSidecar { pid: sidecar_pid, cloudflared_pid: child.id().unwrap_or(0), url, origin: format!("unix://{}", sock_path.display()), metrics_addr };
    let json = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
    let tmp = sidecar_path.with_file_name(format!(".{QUICK_TUNNEL_SIDECAR}.tmp.{sidecar_pid}"));
    if open_private_file(&tmp).and_then(|mut f| std::io::Write::write_all(&mut f, &json)).and_then(|()| std::fs::rename(&tmp, sidecar_path)).is_err() {
        let _ = std::fs::remove_file(&tmp);
        let _ = child.kill().await;
        return Err("could not persist quick tunnel metadata".into());
    }
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|_| "could not install SIGTERM handler")?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).map_err(|_| "could not install SIGINT handler")?;
    let sock_target = sock_path.to_path_buf();
    loop {
        tokio::select! {
            accepted = bridge.accept() => match accepted {
                Ok((mut tcp, _)) => {
                    let _ = tcp.set_nodelay(true);
                    let target = sock_target.clone();
                    tokio::spawn(async move { forward_tcp_to_private_unix(&mut tcp, &target, expected_uid).await; });
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            },
            _ = child.wait() => break,
            _ = revoked.notified() => {
                eprintln!("cloudflared quick tunnel revoked by edge ({CF_TUNNEL_REVOKED_NEEDLE}); recycling sidecar");
                let _ = child.kill().await;
                let _ = child.wait().await;
                break;
            }
            _ = async { tokio::select! { _ = sigterm.recv() => {}, _ = sigint.recv() => {} } } => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                break;
            }
        }
    }
    // Drain the child's final diagnostics before the sidecar runtime exits.
    let _ = timeout(Duration::from_millis(250), stderr).await;
    if read_sidecar(sidecar_path).await.is_some_and(|s| s.pid == sidecar_pid) { let _ = tokio::fs::remove_file(sidecar_path).await; }
    Ok(())
}

#[allow(dead_code)]
pub async fn run_tunnel_sidecar_cli(args: &[String]) {
    #[cfg(unix)]
    {
        if args.len() < 3 { eprintln!("expected: --tunnel-sidecar <cloudflared> <socket> <sidecar>"); std::process::exit(2); }
        if let Err(err) = run_tunnel_sidecar_inner(Path::new(&args[0]), Path::new(&args[1]), Path::new(&args[2])).await {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
    #[cfg(not(unix))] { let _ = args; std::process::exit(2); }
}

#[cfg(unix)]
async fn start_or_adopt_cloudflare_unix(
    cloudflared_bin: &Path, sock_path: &Path, sidecar_path: &Path, sidecar_exe_override: Option<&Path>,
) -> Result<(CloudflareTunnel, String, bool), String> {
    let detached = |s: QuickTunnelSidecar, adopted: bool| {
        let url = s.url.clone();
        (CloudflareTunnel::Detached { pid: s.pid, url: s.url, metrics_addr: s.metrics_addr, sidecar: sidecar_path.to_path_buf() }, url, adopted)
    };
    let origin = format!("unix://{}", sock_path.display());
    if let Some(s) = read_sidecar(sidecar_path).await
        && s.pid > 1 && s.origin == origin && quick_tunnel_url(&s.url).is_some()
        && is_tunnel_sidecar_pid(s.pid).await && probe_local_quicktunnel_metrics(&s.metrics_addr, &s.url).await
    {
        tracing::info!("adopted running cloudflared unix-socket quick tunnel ({})", s.url);
        return Ok(detached(s, true));
    }
    kill_persisted_cloudflare(Some(sidecar_path)).await;
    let exe = match sidecar_exe_override {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().map_err(|_| "could not locate nocap executable for tunnel sidecar")?,
    };
    let err_path = sidecar_path.with_file_name(QUICK_TUNNEL_ERR);
    let (err_file, offset) = open_tunnel_log(&err_path).map_err(|_| "could not open tunnel sidecar log")?;
    let mut child = Command::new(&exe)
        .arg("--tunnel-sidecar").arg(cloudflared_bin).arg(sock_path).arg(sidecar_path)
        .process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(err_file))
        .kill_on_drop(false).spawn().map_err(|_| "could not start cloudflared")?;
    let sidecar_pid = child.id().unwrap_or(0);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(22);
    loop {
        if let Some(s) = read_sidecar(sidecar_path).await && s.pid == sidecar_pid && quick_tunnel_url(&s.url).is_some() {
            return Ok(detached(s, false));
        }
        if let Ok(Some(_)) = child.try_wait() {
            // Classify only this attempt, even when an earlier launch was rate-limited.
            let errors = tokio::fs::read(&err_path).await.unwrap_or_default();
            let err_text = String::from_utf8_lossy(errors.get(offset as usize..).unwrap_or_default());
            return Err(if err_text.contains("rate-limited") || err_text.contains("failed to parse quick Tunnel ID") { CF_RATE_LIMITED }
                else if err_text.contains("did not publish a URL within 15 seconds") { "cloudflared did not publish a URL within 15 seconds" }
                else if err_text.contains("could not start cloudflared") { "could not start cloudflared" }
                else { "cloudflared exited before publishing a URL" }.into());
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill().await;
            kill_persisted_cloudflare(Some(sidecar_path)).await;
            return Err("cloudflared did not publish a URL within 15 seconds".into());
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

enum CloudflareTunnel {
    Ephemeral { child: Child, revoked: Arc<Notify> },
    #[cfg(unix)] Detached { pid: u32, url: String, metrics_addr: String, sidecar: PathBuf },
}

#[derive(Default)]
enum ManagedTunnel { #[default] None, Cloudflare(CloudflareTunnel), Serve(ServeRoute) }

impl ManagedTunnel {
    async fn start_tcp(mode: TunnelMode, port: u16, ts: Option<&TailscaleInfo>, sidecar_path: Option<&Path>, cf_bin: Option<PathBuf>, ts_bin: Option<PathBuf>) -> Result<(Self, Option<String>, bool), String> {
        let origin = format!("http://127.0.0.1:{port}");
        if mode != TunnelMode::Cloudflare && sidecar_path.is_some() { kill_persisted_cloudflare(sidecar_path).await; }
        match mode {
            TunnelMode::None => Ok((Self::None, None, false)),
            TunnelMode::Cloudflare => {
                let bin = cf_bin.or_else(|| find_binary("cloudflared")).ok_or("cloudflared is not installed")?;
                let CloudflaredProcess { child, url, revoked, .. } = spawn_cloudflared(&bin, &origin, None, None).await?;
                Ok((Self::Cloudflare(CloudflareTunnel::Ephemeral { child, revoked }), Some(url), false))
            }
            TunnelMode::TailscaleServe => {
                let bin = ts_bin.ok_or(TAILSCALE_NOT_INSTALLED)?;
                let dns = ts.ok_or(TAILSCALE_NOT_RUNNING)?.dns_name.as_deref().ok_or(MAGICDNS_DISABLED)?;
                Ok((Self::Serve(ServeRoute::start(bin, dns, origin).await?), Some(format!("https://{dns}")), false))
            }
        }
    }

    async fn exited(&mut self, check_now: &Notify) -> String {
        match self {
            Self::None => std::future::pending().await,
            Self::Cloudflare(CloudflareTunnel::Ephemeral { child, revoked }) => {
                tokio::select! {
                    _ = child.wait() => "cloudflared stopped unexpectedly".into(),
                    _ = revoked.notified() => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        "Cloudflare quick tunnel expired on edge".into()
                    }
                }
            }
            #[cfg(unix)]
            Self::Cloudflare(CloudflareTunnel::Detached { pid, url, metrics_addr, sidecar }) => {
                let (mut misses, mut missing_since) = (0u32, None::<tokio::time::Instant>);
                loop {
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(5)) => {}
                        () = check_now.notified() => {}
                    }
                    if is_tunnel_sidecar_pid(*pid).await && probe_local_quicktunnel_metrics(metrics_addr, url).await {
                        misses = 0;
                        missing_since = None;
                    } else if is_pid_gone(*pid).await && read_sidecar(sidecar).await.is_none_or(|s| s.pid != *pid) {
                        kill_persisted_cloudflare(Some(sidecar)).await;
                        return "cloudflared stopped unexpectedly".into();
                    } else {
                        misses += 1;
                        let since = *missing_since.get_or_insert_with(tokio::time::Instant::now);
                        if misses >= 3 && since.elapsed() >= CF_MISSING_GRACE {
                            kill_persisted_cloudflare(Some(sidecar)).await;
                            return "cloudflared stopped unexpectedly".into();
                        }
                    }
                }
            }
            Self::Serve(route) => {
                let mut unanswered = 0;
                loop {
                    tokio::select! { () = tokio::time::sleep(SERVE_HEALTH_INTERVAL) => {}, () = check_now.notified() => {} }
                    let probe = route.probe();
                    match tokio::task::spawn_blocking(move || probe.heal()).await {
                        Ok(ServeHealth::Healthy) => unanswered = 0,
                        Ok(ServeHealth::Lost(reason)) => return reason,
                        Ok(ServeHealth::Unanswered) | Err(_) => {
                            unanswered += 1;
                            if unanswered >= SERVE_HEALTH_MAX_UNANSWERED { return SERVE_UNREACHABLE.into(); }
                        }
                    }
                }
            }
        }
    }

    async fn stop(&mut self) -> Result<(), String> {
        match std::mem::take(self) {
            Self::None => Ok(()),
            Self::Cloudflare(CloudflareTunnel::Ephemeral { child: mut c, .. }) => {
                if c.id().is_some() { c.kill().await.map_err(|_| "could not stop cloudflared")?; }
                Ok(())
            }
            #[cfg(unix)] Self::Cloudflare(CloudflareTunnel::Detached { .. }) => Ok(()),
            Self::Serve(r) => tokio::task::spawn_blocking(move || r.stop()).await.map_err(|_| "Tailscale Serve cleanup failed")?,
        }
    }
}

#[derive(Default)]
struct Signals { check_tunnel: Notify, stopped: Notify }

async fn serve_tcp(listener: TcpListener, router: axum::Router, mut stopped: watch::Receiver<bool>) -> std::io::Result<()> {
    axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move { let _ = stopped.wait_for(|v| *v).await; }).await
}

#[derive(Default)]
struct EdgeState {
    last_verified: Option<SystemTime>,
    first_failure: Option<SystemTime>,
    last_failure: Option<SystemTime>,
}

struct EdgeHealth {
    // The lock also prevents concurrent wake and supervisor checks from counting
    // one network outage multiple times. Wall time includes macOS sleep.
    state: AsyncMutex<EdgeState>,
    failures: AtomicU32,
    recycle_triggered: AtomicBool,
    recycle_span: Duration,
}

impl Default for EdgeHealth {
    fn default() -> Self {
        Self {
            state: AsyncMutex::default(),
            failures: AtomicU32::new(0),
            recycle_triggered: AtomicBool::new(false),
            recycle_span: CF_EDGE_RECYCLE_SPAN,
        }
    }
}

impl EdgeHealth {
    fn due(last: Option<SystemTime>) -> bool {
        last.is_none_or(|at| !at.elapsed().is_ok_and(|age| age < CF_EDGE_INTERVAL))
    }

    async fn check(&self, shutdown: &watch::Sender<bool>, probe: impl Future<Output = EdgeProbeOutcome>) -> Result<(), String> {
        let Ok(mut state) = self.state.try_lock() else { return Ok(()); };
        if !Self::due(state.last_verified) { return Ok(()); }
        let mut stopped = shutdown.subscribe();
        let outcome = tokio::select! {
            biased;
            _ = stopped.wait_for(|v| *v) => return Err("remote listener is disabled".into()),
            outcome = probe => outcome,
        };
        let now = SystemTime::now();
        match outcome {
            EdgeProbeOutcome::Healthy => {
                state.last_verified = Some(now);
                state.first_failure = None;
                state.last_failure = None;
                self.failures.store(0, Ordering::Release);
            }
            EdgeProbeOutcome::Inconclusive => {}
            EdgeProbeOutcome::Failed => {
                if state.last_failure.is_some_and(|prev| !now.duration_since(prev).is_ok_and(|age| age <= CF_EDGE_FAILURE_WINDOW)) {
                    self.failures.store(0, Ordering::Release);
                    state.first_failure = None;
                }
                let first = *state.first_failure.get_or_insert(now);
                state.last_failure = Some(now);
                let count = self.failures.fetch_add(1, Ordering::AcqRel) + 1;
                let span_ok = self.recycle_span.is_zero() || now.duration_since(first).is_ok_and(|age| age >= self.recycle_span);
                if count >= CF_EDGE_FAILURES && span_ok {
                    tracing::warn!("Cloudflare edge failed {count} consecutive checks over {:?}, recycling tunnel", now.duration_since(first).unwrap_or_default());
                    self.recycle_triggered.store(true, Ordering::Release);
                    shutdown.send_replace(true);
                    return Err(TUNNEL_NOT_READY.into());
                }
            }
        }
        Ok(())
    }
}

struct Running {
    cloudflare_url: Option<String>,
    edge: Arc<EdgeHealth>,
    shutdown: watch::Sender<bool>,
    server: JoinHandle<()>,
}

impl Running {
    fn spawn(
        server: impl Future<Output = std::io::Result<()>> + Send + 'static,
        shutdown: watch::Sender<bool>, mut tunnel: ManagedTunnel,
        status: Arc<Mutex<RemoteStatus>>, auth: RemoteAuthStore, signals: Arc<Signals>,
    ) -> Self {
        let (signal, mut stop_rx) = (shutdown.clone(), shutdown.subscribe());
        let edge = Arc::new(EdgeHealth::default());
        let health = edge.clone();
        let server = tokio::spawn(async move {
            tokio::pin!(server);
            let (finished, error) = tokio::select! {
                res = &mut server => (true, res.err().map(|_| "remote listener stopped unexpectedly".to_owned())),
                reason = tunnel.exited(&signals.check_tunnel) => (false, Some(reason)),
                _ = stop_rx.wait_for(|v| *v) => (false, None),
            };
            drop(stop_rx);
            signal.send_replace(true);
            auth.clear_invites();
            if !finished { let _ = server.await; }
            signal.closed().await;
            let cleanup_err = tunnel.stop().await.err();
            let recycle = health.recycle_triggered.load(Ordering::Acquire);
            if recycle {
                // Local metrics can still be green. Do not adopt this sidecar again.
                kill_persisted_cloudflare(auth.sidecar_path(QUICK_TUNNEL_SIDECAR).as_deref()).await;
            }
            {
                let mut s = status.lock().unwrap();
                s.enabled = false; s.listening = false;
                if s.bind_address.starts_with("unix:") { s.bind_address = Ipv4Addr::LOCALHOST.to_string(); }
                s.suggested_endpoint = None; s.tunnel_mode = None; s.tunnel_url = None;
                s.alternate_endpoints.clear();
                s.last_error = cleanup_err.or(error).or_else(|| recycle.then(|| TUNNEL_NOT_READY.into()));
            }
            signals.stopped.notify_one();
        });
        Self { shutdown, server, cloudflare_url: None, edge }
    }
}

type TunnelRotated = Arc<dyn Fn(&str, usize, bool) + Send + Sync>;

pub struct RemoteGateway {
    pub auth: RemoteAuthStore,
    // Detached queue requests can finish after their listener shuts down.
    queue_receipts: Arc<router::QueueReceipts>,
    pub(crate) disable_generation: AsyncMutex<u64>,
    status: Arc<Mutex<RemoteStatus>>,
    tailscale: Arc<AsyncMutex<TailscaleCache>>,
    last_published_cf_url: Mutex<Option<String>>,
    on_tunnel_rotated: Mutex<Option<TunnelRotated>>,
    #[cfg(test)] pub(crate) tailscale_binary: Option<PathBuf>,
    #[cfg(test)] pub(crate) sidecar_binary: Option<PathBuf>,
    #[cfg(test)] pub(crate) cloudflared_binary: Option<PathBuf>,
    #[cfg(test)] pub(crate) skip_external_cloudflare_probe: bool,
    storage_error: Mutex<Option<String>>,
    running: AsyncMutex<Option<Running>>,
    signals: Arc<Signals>,
}

impl Default for RemoteGateway { fn default() -> Self { Self::new(RemoteAuthStore::new()) } }

impl RemoteGateway {
    pub fn new(auth: RemoteAuthStore) -> Self {
        let persisted_cf_url = auth.sidecar_path(QUICK_TUNNEL_LAST_URL)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| quick_tunnel_url(s.trim()));
        Self {
            auth, queue_receipts: Arc::default(), disable_generation: AsyncMutex::new(0),
            status: Arc::new(Mutex::new(RemoteStatus {
                enabled: false, listening: false, port: 4748, bind_address: Ipv4Addr::LOCALHOST.to_string(),
                tailscale_ip: None, tailscale_dns: None, tailscale_https_enabled: false, suggested_endpoint: None, tunnel_url: None,
                tunnel_mode: None, alternate_endpoints: Vec::new(), desired_enabled: false,
                cloudflared_installed: false, devices: Vec::new(), last_error: None,
            })),
            tailscale: Arc::default(),
            last_published_cf_url: Mutex::new(persisted_cf_url), on_tunnel_rotated: Mutex::new(None),
            #[cfg(test)] tailscale_binary: None, #[cfg(test)] sidecar_binary: None,
            #[cfg(test)] cloudflared_binary: None, #[cfg(test)] skip_external_cloudflare_probe: false,
            storage_error: Mutex::new(None), running: AsyncMutex::new(None), signals: Arc::default(),
        }
    }

    pub(crate) fn build_router(&self, bridge: Arc<dyn RemoteBridge>) -> axum::Router {
        router::build_remote_router_with_receipts(self.auth.clone(), bridge, self.queue_receipts.clone())
    }

    pub fn is_enabled(&self) -> bool { self.status.lock().unwrap().enabled }

    pub fn set_desired_enabled(&self, enabled: bool) { self.status.lock().unwrap().desired_enabled = enabled; }

    pub fn advertised_endpoints(&self) -> Vec<String> {
        let s = self.status.lock().unwrap();
        let primary = s.suggested_endpoint.as_ref().or(s.tunnel_url.as_ref());
        let mut endpoints = Vec::new();
        for url in primary.into_iter().chain(&s.alternate_endpoints) {
            if !endpoints.contains(url) { endpoints.push(url.clone()); }
        }
        endpoints
    }

    pub fn set_on_tunnel_rotated(&self, callback: TunnelRotated) {
        *self.on_tunnel_rotated.lock().unwrap() = Some(callback);
    }

    fn forget_cloudflare_url(&self) {
        *self.last_published_cf_url.lock().unwrap() = None;
        if let Some(p) = self.auth.sidecar_path(QUICK_TUNNEL_LAST_URL) { let _ = std::fs::remove_file(p); }
    }

    fn published_cloudflare_url(&self, url: &str) {
        let previous = self.last_published_cf_url.lock().unwrap().replace(url.to_owned());
        if let Some(path) = self.auth.sidecar_path(QUICK_TUNNEL_LAST_URL) {
            let _ = write_private_file(&path, url.as_bytes());
        }
        if previous.as_deref().is_none_or(|old| old == url) { return; }
        let count = self.auth.devices().len();
        if count == 0 { return; }
        let has_tailscale = !self.status.lock().unwrap().alternate_endpoints.is_empty();
        let callback = self.on_tunnel_rotated.lock().unwrap().clone();
        if let Some(notify) = callback { notify(url, count, has_tailscale); }
    }

    pub fn needs_attention(&self) -> bool {
        let s = self.status.lock().unwrap();
        !s.enabled || (s.tunnel_mode.as_deref() == Some("cloudflare") && s.tunnel_url.is_none())
    }

    fn edge_probe_due(&self) -> bool {
        #[cfg(test)] if self.skip_external_cloudflare_probe { return false; }
        if self.status.lock().unwrap().tunnel_url.is_none() { return false; }
        let Ok(running) = self.running.try_lock() else { return false; };
        running.as_ref().is_some_and(|r| r.cloudflare_url.is_some() && !*r.shutdown.borrow()
            && r.edge.state.try_lock().is_ok_and(|st| EdgeHealth::due(st.last_verified)))
    }

    async fn reprobe_running_cloudflare(&self, max_wait: Duration) -> Result<Option<RemoteStatus>, String> {
        let probe = {
            let running = self.running.lock().await;
            let Some(active) = running.as_ref().filter(|r| !*r.shutdown.borrow()) else { return Ok(None); };
            active.cloudflare_url.clone().map(|url| (url, active.shutdown.clone(), active.edge.clone()))
        };
        if let Some((url, shutdown, edge)) = probe { self.probe_cloudflare_cancellable(&url, max_wait, shutdown, edge).await?; }
        Ok(Some(self.status()))
    }

    pub async fn ensure_tunnel_ready(&self) -> Result<RemoteStatus, String> {
        self.reprobe_running_cloudflare(CF_REPROBE_WAIT).await?.ok_or_else(|| "remote listener is disabled".into())
    }

    pub async fn ensure(&self, config: &RemoteConfig, bridge: Arc<dyn RemoteBridge>) -> Result<RemoteStatus, String> {
        self.set_desired_enabled(config.enabled);
        if !config.enabled { return Ok(self.status()); }
        self.signals.check_tunnel.notify_one();
        if let Some(status) = self.reprobe_running_cloudflare(CF_READY_WAIT).await? { return Ok(status); }
        let mode = config.tunnel_mode()?;
        match self.start_with_tunnel(config.bind_addr.clone(), config.port, bridge, mode).await {
            Err(e) if e == "remote listener already running" => self.reprobe_running_cloudflare(CF_READY_WAIT).await?.ok_or(e),
            Ok(s) if mode == TunnelMode::Cloudflare && s.tunnel_url.is_none() => Err(s.last_error.unwrap_or_else(|| TUNNEL_NOT_READY.into())),
            res => res,
        }
    }

    pub fn set_storage_error(&self, message: String) { *self.storage_error.lock().unwrap() = Some(message); }

    fn tailscale_binary(&self) -> Option<PathBuf> {
        #[cfg(not(test))] { find_binary("tailscale") }
        #[cfg(test)] { self.tailscale_binary.clone() }
    }

    async fn probe_tailscale(cache: &mut TailscaleCache, binary: Option<PathBuf>) -> (bool, Option<TailscaleInfo>) {
        let detected = detect_tailscale(binary).await;
        let fresh = detected.is_some();
        let now = SystemTime::now();
        cache.checked = Some(now);
        if let Some(info) = detected {
            cache.last_good = Some((now, info));
        } else if cache.expired() {
            cache.last_good = None;
        }
        (fresh, cache.last_good.as_ref().map(|(_, ts)| ts.clone()))
    }

    fn publish_tailscale(status: &Mutex<RemoteStatus>, info: Option<&TailscaleInfo>) {
        let mut s = status.lock().unwrap();
        s.tailscale_ip = info.map(|ts| ts.ipv4.to_string());
        s.tailscale_dns = info.and_then(|ts| ts.dns_name.clone());
        s.tailscale_https_enabled = info.is_some_and(|ts| ts.https_enabled);
    }

    async fn refresh_tailscale(status: &Mutex<RemoteStatus>, cache: &mut TailscaleCache, binary: Option<PathBuf>) -> (bool, Option<TailscaleInfo>) {
        let result = Self::probe_tailscale(cache, binary).await;
        Self::publish_tailscale(status, result.1.as_ref());
        result
    }

    /// Bypasses the status TTL so a just-changed tailnet setting (e.g. HTTPS Certificates) shows up immediately.
    pub async fn refresh_tailscale_now(&self) -> RemoteStatus {
        let binary = self.tailscale_binary();
        let has_binary = binary.is_some();
        let fresh = {
            let mut cache = self.tailscale.lock().await;
            Self::refresh_tailscale(&self.status, &mut cache, binary).await.0
        };
        let mut status = self.status();
        if has_binary && !fresh && status.tailscale_ip.is_some() && status.last_error.is_none() {
            status.last_error = Some("Could not re-check Tailscale status".into());
        }
        status
    }

    pub fn status(&self) -> RemoteStatus {
        if let Ok(mut cache) = self.tailscale.clone().try_lock_owned()
            && cache.due()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let (status, binary) = (self.status.clone(), self.tailscale_binary());
            rt.spawn(async move { Self::refresh_tailscale(&status, &mut cache, binary).await; });
        }
        let mut s = self.status.lock().unwrap().clone();
        if !s.enabled && s.suggested_endpoint.is_none() {
            s.suggested_endpoint = s.tailscale_dns.as_ref().filter(|_| s.tailscale_https_enabled).map(|d| format!("https://{d}"))
                .or_else(|| s.tailscale_ip.as_ref().map(|ip| format!("http://{ip}:{}", s.port)));
        }
        s.cloudflared_installed = cloudflared_installed_cached();
        s.devices = self.auth.devices();
        if s.last_error.is_none() { s.last_error = self.storage_error.lock().unwrap().clone(); }
        s
    }

    pub async fn start(&self, bind_addr: String, port: u16, bridge: Arc<dyn RemoteBridge>) -> Result<RemoteStatus, String> {
        self.start_with_tunnel(bind_addr, port, bridge, TunnelMode::None).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_start(
        &self, mut running: tokio::sync::MutexGuard<'_, Option<Running>>,
        server: impl Future<Output = std::io::Result<()>> + Send + 'static,
        shutdown: watch::Sender<bool>, tunnel: ManagedTunnel, mode: TunnelMode, port: u16,
        bind_address: String, tunnel_url: Option<String>, direct_endpoint: Option<String>, already_ready: bool,
    ) -> Result<RemoteStatus, String> {
        let cf_url = (mode == TunnelMode::Cloudflare).then(|| tunnel_url.clone()).flatten();
        let ready = mode != TunnelMode::Cloudflare || already_ready;
        self.set_desired_enabled(true);
        {
            let mut s = self.status.lock().unwrap();
            s.enabled = true; s.listening = true; s.port = port; s.bind_address = bind_address;
            s.tunnel_url = tunnel_url.filter(|_| ready);
            s.tunnel_mode = Some(mode.name().into());
            s.suggested_endpoint = s.tunnel_url.clone();
            s.alternate_endpoints.clear();
            if mode == TunnelMode::None { s.suggested_endpoint = direct_endpoint; }
            else { s.alternate_endpoints.extend(direct_endpoint); }
            s.last_error = cf_url.as_ref().filter(|_| !ready).map(|_| TUNNEL_NOT_READY.to_owned());
        }
        let mut active = Running::spawn(server, shutdown, tunnel, self.status.clone(), self.auth.clone(), self.signals.clone());
        let (probe_stop, edge) = (active.shutdown.clone(), active.edge.clone());
        active.cloudflare_url = cf_url.clone();
        *running = Some(active);
        drop(running);
        if let Some(url) = cf_url {
            if ready { self.published_cloudflare_url(&url); }
            else { let _ = self.probe_cloudflare_cancellable(&url, CF_READY_WAIT, probe_stop, edge).await; }
        }
        Ok(self.status())
    }

    pub async fn start_with_tunnel(&self, bind_addr: String, port: u16, bridge: Arc<dyn RemoteBridge>, mode: TunnelMode) -> Result<RemoteStatus, String> {
        let mut running = self.running.lock().await;
        if let Some(active) = running.as_mut() {
            if active.server.is_finished() || *active.shutdown.borrow() {
                let _ = (&mut active.server).await;
                *running = None;
            } else if mode != TunnelMode::TailscaleServe || active.cloudflare_url.is_none() || !self.status.lock().unwrap().bind_address.starts_with("unix:") {
                return Err("remote listener already running".into());
            }
        }
        let switching = running.is_some();
        let fail = |m: &str| {
            if !switching { self.status.lock().unwrap().last_error = Some(m.to_owned()); }
            m.to_owned()
        };
        let ip: IpAddr = bind_addr.parse().map_err(|_| fail("expected a bind IP address"))?;
        if ip.is_unspecified() || port == 4747 { return Err(fail("unsupported remote listener address or port")); }
        if mode != TunnelMode::None && ip != IpAddr::V4(Ipv4Addr::LOCALHOST) { return Err(fail("managed tunnels require a 127.0.0.1 listener")); }
        let ts_bin = self.tailscale_binary();
        let mut staged_cache = None;
        let tailscale = {
            let mut cache = self.tailscale.lock().await;
            if switching {
                Self::probe_tailscale(staged_cache.insert(cache.clone()), ts_bin.clone()).await.1
            } else {
                Self::refresh_tailscale(&self.status, &mut cache, ts_bin.clone()).await.1
            }
        };
        if !ip.is_loopback() && !tailscale.as_ref().is_some_and(|ts| ip == IpAddr::V4(ts.ipv4)) {
            return Err(fail("bind to loopback or the local Tailscale address"));
        }
        let sidecar = self.auth.sidecar_path(QUICK_TUNNEL_SIDECAR);
        let (shutdown, mut stopped) = watch::channel(false);
        let proxied = match mode { TunnelMode::None => router::ProxiedBy::Direct, TunnelMode::Cloudflare => router::ProxiedBy::Cloudflare, TunnelMode::TailscaleServe => router::ProxiedBy::TailscaleServe };
        let router = self.build_router(bridge).layer(Extension(stopped.clone())).layer(Extension(proxied));
        #[cfg(test)]
        let (sidecar_exe, cf_bin, skip_probe) = (self.sidecar_binary.as_deref(), self.cloudflared_binary.clone(), self.skip_external_cloudflare_probe);
        #[cfg(not(test))]
        let (sidecar_exe, cf_bin, skip_probe): (Option<&Path>, Option<PathBuf>, bool) = (None, None, false);

        #[cfg(unix)]
        if mode == TunnelMode::Cloudflare && let Some(ref sidecar_path) = sidecar {
            let (sock_path, uid) = resolve_private_socket_path(sidecar_path).map_err(|_| fail("remote unix socket directory unavailable"))?;
            let unix = PrivateUnixListener::bind(&sock_path, uid).map_err(|e| fail(&e))?;
            let bin = cf_bin.or_else(|| find_binary("cloudflared")).ok_or_else(|| fail("cloudflared is not installed"))?;
            let (h, url, adopted) = start_or_adopt_cloudflare_unix(&bin, &sock_path, sidecar_path, sidecar_exe).await.map_err(|e| fail(&e))?;
            let unix_router = router.layer(Extension(axum::extract::ConnectInfo(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))));
            let server = std::future::IntoFuture::into_future(axum::serve(unix, unix_router).with_graceful_shutdown(async move { let _ = stopped.wait_for(|v| *v).await; }));
            return self.finish_start(running, server, shutdown, ManagedTunnel::Cloudflare(h), mode, port, format!("unix:{REMOTE_UNIX_SOCKET_NAME}"), Some(url), None, adopted || skip_probe).await;
        }
        let listener = TcpListener::bind(SocketAddr::new(ip, port)).await.map_err(|_| fail("remote listener bind failed"))?;
        let addr = listener.local_addr().map_err(|_| fail("remote listener address unavailable"))?;
        // The Unix listener and its sidecar keep serving phones until Serve has verified the new route.
        let stale_sidecar = if switching { None } else { sidecar.as_deref() };
        let (tunnel, url, adopted) = ManagedTunnel::start_tcp(mode, addr.port(), tailscale.as_ref(), stale_sidecar, cf_bin, ts_bin).await.map_err(|e| fail(&e))?;
        if let Some(active) = running.as_mut() {
            active.shutdown.send_replace(true);
            let _ = (&mut active.server).await;
            *running = None;
            kill_persisted_cloudflare(sidecar.as_deref()).await;
            self.forget_cloudflare_url();
        }
        if let Some(staged) = staged_cache {
            let mut cache = self.tailscale.lock().await;
            if cache.checked <= staged.checked {
                *cache = staged;
                Self::publish_tailscale(&self.status, tailscale.as_ref());
            }
        }
        let server = serve_tcp(listener, router, stopped);
        // Plain HTTP only where the user chose the Tailscale address. As an automatic alternate, a phone that is
        // off the tailnet would send its token unencrypted to whoever has that address on its own network.
        let direct_endpoint = (!ip.is_loopback()).then(|| format!("http://{addr}"));
        self.finish_start(running, server, shutdown, tunnel, mode, addr.port(), ip.to_string(), url, direct_endpoint, adopted || skip_probe).await
    }

    async fn probe_cloudflare_cancellable(&self, url: &str, max_wait: Duration, shutdown: watch::Sender<bool>, edge: Arc<EdgeHealth>) -> Result<(), String> {
        #[cfg(test)] if self.skip_external_cloudflare_probe { return Ok(()); }
        if self.status.lock().unwrap().tunnel_url.is_some() {
            return edge.check(&shutdown, probe_tunnel_edge(probe_http(), url)).await;
        }
        let mut stopped = shutdown.subscribe();
        let mut state = edge.state.lock().await;
        if *stopped.borrow() { return Err("remote listener is disabled".into()); }
        if state.last_verified.is_some() { return Ok(()); }
        let ready = tokio::select! {
            biased;
            _ = stopped.wait_for(|v| *v) => return Err("remote listener is disabled".into()),
            ready = wait_for_tunnel_ready(url, max_wait, CF_POLL) => ready,
        };
        if ready {
            state.last_verified = Some(SystemTime::now());
            state.first_failure = None;
            state.last_failure = None;
            edge.failures.store(0, Ordering::Release);
        }
        self.record_cloudflare_readiness(url, ready)
    }

    fn record_cloudflare_readiness(&self, url: &str, ready: bool) -> Result<(), String> {
        let mut s = self.status.lock().unwrap();
        if !s.enabled { return Err("remote listener is disabled".into()); }
        s.tunnel_url = ready.then(|| url.to_owned());
        s.suggested_endpoint = s.tunnel_url.clone();
        s.last_error = (!ready).then(|| TUNNEL_NOT_READY.to_owned());
        drop(s);
        if ready { self.published_cloudflare_url(url); Ok(()) } else { Err(TUNNEL_NOT_READY.into()) }
    }

    #[allow(dead_code)]
    pub async fn create_pairing(&self, endpoint: &str, allow_loopback: bool, ttl: u64, write: bool, approvals: bool) -> Result<chat_protocol::RemotePairingInvite, String> {
        self.create_pairing_with(endpoint, allow_loopback, ttl, write, approvals, false).await
    }

    /// `keep_existing` leaves earlier unexpired invites redeemable so several devices can pair concurrently.
    pub async fn create_pairing_with(&self, endpoint: &str, allow_loopback: bool, ttl: u64, write: bool, approvals: bool, keep_existing: bool) -> Result<chat_protocol::RemotePairingInvite, String> {
        let running = self.running.lock().await;
        if !running.as_ref().is_some_and(|r| !r.server.is_finished() && !*r.shutdown.borrow()) {
            return Err("remote listener is disabled".into());
        }
        let url = url::Url::parse(endpoint).map_err(|_| "invalid pairing endpoint")?;
        if !matches!(url.scheme(), "https" | "http") || url.host().is_none()
            || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some()
        { return Err("invalid pairing endpoint".into()); }
        let loopback = match url.host() {
            Some(url::Host::Domain(h)) => h.trim_end_matches('.') == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback()),
            None => false,
        };
        if loopback && !allow_loopback { return Err("loopback pairing requires allow_loopback".into()); }
        let mut alternates = self.status.lock().unwrap().alternate_endpoints.clone();
        alternates.retain(|alt| alt != endpoint);
        Ok(self.auth.create_invite_with_alternates(endpoint, ttl, write, approvals, keep_existing, &alternates))
    }

    pub async fn stop(&self) -> RemoteStatus { self.stop_after(|| {}).await }
    pub async fn shutdown_for_process_exit(&self) -> RemoteStatus { self.stop_with_options(|| {}, false).await }
    pub(crate) async fn stop_after(&self, before_stop: impl FnOnce()) -> RemoteStatus { self.stop_with_options(before_stop, true).await }

    async fn stop_with_options(&self, before_stop: impl FnOnce(), kill_sidecar: bool) -> RemoteStatus {
        let mut generation = self.disable_generation.lock().await;
        *generation += 1;
        before_stop();
        let mut running = self.running.lock().await;
        if kill_sidecar {
            self.set_desired_enabled(false);
            self.forget_cloudflare_url();
        }
        self.auth.clear_invites();
        if let Some(active) = running.as_mut() { active.shutdown.send_replace(true); let _ = (&mut active.server).await; }
        *running = None;
        if kill_sidecar { kill_persisted_cloudflare(self.auth.sidecar_path(QUICK_TUNNEL_SIDECAR).as_deref()).await; }
        self.status()
    }
}

impl Drop for RemoteGateway {
    fn drop(&mut self) {
        if let Some(active) = self.running.get_mut().take() { active.shutdown.send_replace(true); active.server.abort(); }
    }
}

#[cfg(test)]
mod tunnel_tests {
    use super::*;

    #[test]
    fn advertised_endpoints_preserve_primary_and_first_seen_order() {
        let gw = RemoteGateway::default();
        let primary = "https://fixture.trycloudflare.com";
        let direct = "http://100.64.1.2:4748";
        let other = "https://mac.test";
        {
            let mut s = gw.status.lock().unwrap();
            s.tunnel_url = Some(primary.into());
            s.alternate_endpoints = [direct, primary, other, direct].map(String::from).into();
        }
        assert_eq!(gw.advertised_endpoints(), [primary, direct, other]);
        gw.status.lock().unwrap().suggested_endpoint = Some(other.into());
        assert_eq!(gw.advertised_endpoints(), [other, direct, primary]);
    }

    #[test]
    fn pairing_v1_appends_only_one_encoded_alt_parameter() {
        let auth = RemoteAuthStore::new();
        let primary = "https://fixture.trycloudflare.com";
        let alternates = ["http://100.64.1.2:4748".into(), "https://mac.test".into()];
        let prefix = "nocap://pair?v=1&endpoint=https%3A%2F%2Ffixture.trycloudflare.com&code=";
        let old = auth.create_invite_with(primary, 60, false, false, false);
        assert_eq!(old.pair_uri, format!("{prefix}{}", old.code));
        let new = auth.create_invite_with_alternates(primary, 60, false, false, true, &alternates);
        assert_eq!(new.pair_uri, format!("{prefix}{}&alt=http%3A%2F%2F100.64.1.2%3A4748%2Chttps%3A%2F%2Fmac.test", new.code));
        let uri = url::Url::parse(&new.pair_uri).unwrap();
        assert_eq!(uri.query_pairs().last().unwrap().1, alternates.join(","));
        assert!(auth.redeem_invite(&old.code, "Older phone").is_ok());
    }

    #[test]
    fn rotation_notifies_paired_devices_only_for_newly_published_urls() {
        let gw = RemoteGateway::default();
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        gw.set_on_tunnel_rotated(Arc::new(move |url, n, fallback| {
            captured.lock().unwrap().push((url.to_owned(), n, fallback));
        }));
        gw.status.lock().unwrap().enabled = true;
        let first = "https://one.trycloudflare.com";
        let second = "https://two.trycloudflare.com";
        gw.record_cloudflare_readiness(first, true).unwrap();
        gw.record_cloudflare_readiness(second, true).unwrap();
        let invite = gw.auth.create_invite(second, 60, false, false);
        gw.auth.redeem_invite(&invite.code, "Phone").unwrap();
        gw.record_cloudflare_readiness(second, true).unwrap();
        assert!(gw.record_cloudflare_readiness(first, false).is_err());
        assert!(events.lock().unwrap().is_empty());
        gw.record_cloudflare_readiness(first, true).unwrap();
        gw.status.lock().unwrap().alternate_endpoints.push("http://100.64.1.2:4748".into());
        gw.record_cloudflare_readiness(second, true).unwrap();
        gw.record_cloudflare_readiness(second, true).unwrap();
        assert_eq!(*events.lock().unwrap(), [(first.to_owned(), 1, false), (second.to_owned(), 1, true)]);
    }

    #[tokio::test]
    async fn proxy_only_listeners_do_not_advertise_an_unbound_tailscale_address() {
        let mut gw = RemoteGateway::default();
        gw.skip_external_cloudflare_probe = true;
        for (mode, url) in [(TunnelMode::TailscaleServe, "https://mac.test"), (TunnelMode::Cloudflare, "https://fixture.trycloudflare.com")] {
            let (shutdown, mut stopped) = watch::channel(false);
            let server = async move { let _ = stopped.wait_for(|v| *v).await; Ok(()) };
            let status = gw.finish_start(gw.running.lock().await, server, shutdown, ManagedTunnel::None, mode,
                4748, "127.0.0.1".into(), Some(url.into()), None, true).await.unwrap();
            assert!(status.alternate_endpoints.is_empty());
            assert_eq!(gw.advertised_endpoints(), [url]);
            assert!(!gw.edge_probe_due());
            assert_eq!(gw.ensure_tunnel_ready().await.unwrap().tunnel_url.as_deref(), Some(url));
            assert!(!gw.stop().await.desired_enabled);
        }
    }

    #[tokio::test]
    async fn edge_recycle_drains_the_listener_and_preserves_desired_enabled() {
        let gw = RemoteGateway::default();
        let (shutdown, stopped) = watch::channel(false);
        let drained = Arc::new(AtomicU32::new(0));
        let (mut rx, count) = (stopped, drained.clone());
        let server = async move {
            drop(rx.wait_for(|v| *v).await.unwrap());
            count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        let url = "https://fixture.trycloudflare.com";
        let direct = "http://100.64.1.2:4748";
        let s = gw.finish_start(gw.running.lock().await, server, shutdown.clone(), ManagedTunnel::None,
            TunnelMode::Cloudflare, 4748, "unix:remote.sock".into(), Some(url.into()), Some(direct.into()), true).await.unwrap();
        assert!(s.desired_enabled && s.listening);
        assert_eq!(s.alternate_endpoints, [direct]);
        assert_eq!(gw.advertised_endpoints(), [url, direct]);
        let invite = gw.create_pairing(url, false, 60, false, false).await.unwrap();
        assert_eq!(url::Url::parse(&invite.pair_uri).unwrap().query_pairs().last().unwrap().1, direct);

        let edge = gw.running.lock().await.as_ref().unwrap().edge.clone();
        for outcome in [EdgeProbeOutcome::Failed, EdgeProbeOutcome::Inconclusive, EdgeProbeOutcome::Failed, EdgeProbeOutcome::Healthy] {
            edge.check(&shutdown, std::future::ready(outcome)).await.unwrap();
        }
        assert!(!gw.edge_probe_due());
        edge.check(&shutdown, async { panic!("probed within 30 seconds of success") }).await.unwrap();
        edge.state.lock().await.last_verified = Some(SystemTime::now() - CF_EDGE_INTERVAL);
        assert!(gw.edge_probe_due());
        // Short burst under CF_EDGE_RECYCLE_SPAN must NOT recycle (guards brief Wi-Fi drops & cloudflared reconnects).
        for _ in 0..3 { edge.check(&shutdown, std::future::ready(EdgeProbeOutcome::Failed)).await.unwrap(); }
        assert!(gw.is_enabled() && !*shutdown.borrow());
        // Inconclusive (Mac offline / DoH unreachable) must NOT recycle even after the span elapses.
        edge.state.lock().await.first_failure = Some(SystemTime::now() - CF_EDGE_RECYCLE_SPAN);
        edge.check(&shutdown, std::future::ready(EdgeProbeOutcome::Inconclusive)).await.unwrap();
        assert!(gw.is_enabled() && !*shutdown.borrow());
        // Stale gap > CF_EDGE_FAILURE_WINDOW (e.g. 1 failure before overnight sleep) resets the streak.
        edge.state.lock().await.last_failure = Some(SystemTime::now() - CF_EDGE_FAILURE_WINDOW - Duration::from_secs(5));
        edge.check(&shutdown, std::future::ready(EdgeProbeOutcome::Failed)).await.unwrap();
        assert_eq!(edge.failures.load(Ordering::Acquire), 1);
        assert!(gw.is_enabled() && !*shutdown.borrow());
        // Once >= 3 consecutive online failures span >= CF_EDGE_RECYCLE_SPAN, recycle triggers cleanly.
        edge.state.lock().await.first_failure = Some(SystemTime::now() - CF_EDGE_RECYCLE_SPAN);
        edge.check(&shutdown, std::future::ready(EdgeProbeOutcome::Failed)).await.unwrap();
        assert!(gw.is_enabled() && !*shutdown.borrow());
        assert_eq!(edge.check(&shutdown, std::future::ready(EdgeProbeOutcome::Failed)).await.unwrap_err(), TUNNEL_NOT_READY);
        timeout(Duration::from_secs(1), gw.signals.stopped.notified()).await.expect("recycle hung");
        assert_eq!(drained.load(Ordering::Relaxed), 1);
        let s = gw.status();
        assert!(s.desired_enabled && !s.enabled && !s.listening);
        assert!(s.alternate_endpoints.is_empty() && gw.advertised_endpoints().is_empty());
        assert!(!gw.stop().await.desired_enabled);
    }

    #[tokio::test]
    async fn shutdown_cancels_a_single_edge_probe_without_counting_a_failure() {
        let (shutdown, _) = watch::channel(false);
        let edge = EdgeHealth::default();
        let probe = edge.check(&shutdown, async {
            shutdown.send_replace(true);
            std::future::pending().await
        });
        assert_eq!(timeout(Duration::from_secs(1), probe).await.unwrap().unwrap_err(), "remote listener is disabled");
        assert_eq!(edge.failures.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn tunnel_modes_and_quick_urls() {
        for m in ["none", "cloudflare", "tailscale_serve"] { assert_eq!(TunnelMode::parse(m).unwrap().name(), m); }
        assert!(TunnelMode::parse("public").is_err());
        let url = "https://a-1-test.trycloudflare.com";
        assert_eq!(quick_tunnel_url(&format!("INF | {url} |")).as_deref(), Some(url));
        for bad in ["http://abc.trycloudflare.com", "https://.trycloudflare.com", "https://-abc.trycloudflare.com", "https://abc.trycloudflare.com.evil", "https://user@abc.trycloudflare.com", "https://x.y.trycloudflare.com"] {
            assert!(quick_tunnel_url(bad).is_none());
        }
    }

    #[tokio::test]
    async fn blocked_doh_reaches_system_dns_within_the_probe_budget() {
        use reqwest::dns::{Name, Resolve, Resolving};
        use tokio::sync::mpsc;
        struct BlockedDns { lookups: mpsc::UnboundedSender<String>, hang: bool }
        impl Resolve for BlockedDns {
            fn resolve(&self, name: Name) -> Resolving {
                let _ = self.lookups.send(name.as_str().to_owned());
                if self.hang { Box::pin(std::future::pending()) } else { Box::pin(async { Err("synthetic DNS failure".into()) }) }
            }
        }
        for hang in [false, true] {
            let (lookups, mut rx) = mpsc::unbounded_channel();
            let client = reqwest::Client::builder().no_proxy().dns_resolver(Arc::new(BlockedDns { lookups, hang })).build().unwrap();
            let budget = if hang { Duration::from_millis(6100) } else { Duration::from_secs(25) };
            let probe = poll_tunnel(&client, "https://fixture.trycloudflare.com", budget, Duration::from_millis(5));
            let observed = async { let mut s = Vec::new(); while let Some(n) = rx.recv().await { if n == "fixture.trycloudflare.com" { break; } s.push(n); } s };
            tokio::select! {
                res = timeout(Duration::from_secs(2), observed) => assert_eq!(res.expect("OS resolver never tried"), if hang { vec!["cloudflare-dns.com"] } else { vec!["cloudflare-dns.com", "dns.google", "cloudflare-dns.com", "dns.google"] }),
                _ = probe => panic!("probe ended before DNS fallback"),
            }
        }
    }

    #[tokio::test]
    async fn cloudflare_startup_deadline_preserves_the_published_url() {
        use tokio::io::AsyncWriteExt;
        let (mut w, r) = tokio::io::duplex(128);
        let (mut log, budget) = (BufReader::new(r), Duration::from_millis(30));
        assert!(read_cloudflare_url(&mut log, budget, &mut None).await.is_err());
        w.write_all(b"INF https://fixture.trycloudflare.com\n").await.unwrap();
        assert_eq!(read_cloudflare_url(&mut log, budget, &mut None).await.unwrap(), "https://fixture.trycloudflare.com");
    }

    #[test]
    fn cloudflare_readiness_tracks_origin_recovery_and_loss() {
        let gw = RemoteGateway::default();
        let url = "https://fixture.invalid";
        gw.status.lock().unwrap().enabled = true;
        for ready in [false, true, false] {
            assert_eq!(gw.record_cloudflare_readiness(url, ready).is_ok(), ready);
            let s = gw.status();
            assert_eq!((s.tunnel_url.as_deref(), s.suggested_endpoint.as_deref(), s.last_error.as_deref()), (ready.then_some(url), ready.then_some(url), (!ready).then_some(TUNNEL_NOT_READY)));
        }
        assert!(!is_tunnel_origin_ready(reqwest::StatusCode::NOT_FOUND) && is_tunnel_origin_ready(reqwest::StatusCode::UNAUTHORIZED));
    }

    #[cfg(unix)]
    mod lifecycle {
        use super::*;
        use std::{fs, os::unix::fs::PermissionsExt};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        struct FakeCli(PathBuf);
        impl FakeCli {
            fn new(script: &str) -> Self {
                let dir = std::env::temp_dir().join(format!("nocap-tunnel-{}", uuid::Uuid::new_v4()));
                fs::create_dir(&dir).unwrap();
                let path = dir.join("cli");
                let mut w = std::process::Command::new("/bin/sh").args(["-c", r#"cat > "$0""#]).arg(&path).stdin(Stdio::piped()).spawn().unwrap();
                std::io::Write::write_all(&mut w.stdin.take().unwrap(), format!("#!/bin/sh\nset -eu\n{script}\n").as_bytes()).unwrap();
                assert!(w.wait().unwrap().success());
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                Self(path)
            }
        }
        impl Drop for FakeCli { fn drop(&mut self) { fs::remove_dir_all(self.0.parent().unwrap()).unwrap(); } }

        const SERVE_FAKE: &str = "cd \"${0%/*}\"; echo \"$*\" >> calls\ncase \"$*\" in\n  'serve status --json') if test -f config; then cat config; else echo '{}'; fi ;;\n  'serve --bg http://127.0.0.1:54321') echo '{\"TCP\":{\"443\":{\"HTTPS\":true}},\"Web\":{\"host.test:443\":{\"Handlers\":{\"/\":{\"Proxy\":\"http://127.0.0.1:54321\"}}}}}' > config ;;\n  'serve --https=443 --set-path=/ off') rm config ;;\n  *) exit 2 ;;\nesac";

        async fn wait_until(msg: &str, mut cond: impl FnMut() -> bool) {
            timeout(Duration::from_secs(3), async { while !cond() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.expect(msg);
        }
        async fn spawn_530_server() -> (SocketAddr, JoinHandle<()>) {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            let h = tokio::spawn(async move {
                while let Ok((mut s, _)) = l.accept().await {
                    let _ = s.read(&mut [0u8; 512]).await;
                    let _ = s.write_all(b"HTTP/1.1 530 Origin DNS Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                }
            });
            (addr, h)
        }

        #[tokio::test]
        async fn status_caches_tailscale_misses_and_refreshes_magicdns_after_expiry() {
            let cli = FakeCli::new(r#"cd "${0%/*}"; case "$1" in ip) echo probe >> calls; cat ip ;; status) cat status ;; esac"#);
            let dir = cli.0.parent().unwrap();
            let mut gw = RemoteGateway::default();
            gw.tailscale_binary = Some(cli.0.clone());
            let poll = async || { gw.status(); drop(gw.tailscale.lock().await); gw.status() };
            let expire = async || { gw.tailscale.lock().await.checked = None; };
            assert!(poll().await.tailscale_ip.is_none());
            fs::write(dir.join("ip"), "100.64.1.2").unwrap();
            fs::write(dir.join("status"), r#"{"Self":{}}"#).unwrap();
            assert!(poll().await.tailscale_ip.is_none() && fs::read_to_string(dir.join("calls")).unwrap() == "probe\n");
            expire().await;
            let s = poll().await;
            assert_eq!((s.tailscale_ip.as_deref(), s.tailscale_dns.as_deref()), (Some("100.64.1.2"), None));
            fs::write(dir.join("status"), r#"{"Self":{"DNSName":"mac.test."}}"#).unwrap();
            expire().await;
            let s = poll().await;
            assert_eq!((s.tailscale_https_enabled, s.suggested_endpoint.as_deref()), (false, Some(&*format!("http://100.64.1.2:{}", s.port))));
            fs::write(dir.join("status"), r#"{"Self":{"DNSName":"mac.test."},"CertDomains":["mac.test"]}"#).unwrap();
            expire().await;
            let s = poll().await;
            assert_eq!((s.tailscale_https_enabled, s.suggested_endpoint.as_deref()), (true, Some("https://mac.test")));
            fs::remove_file(dir.join("ip")).unwrap();
            expire().await;
            let retained = poll().await;
            assert_eq!((retained.tailscale_ip.as_deref(), retained.tailscale_dns.as_deref()), (Some("100.64.1.2"), Some("mac.test")));
            gw.tailscale.lock().await.last_good.as_mut().unwrap().0 = SystemTime::now() - TAILSCALE_GRACE;
            let s = poll().await;
            assert!(s.tailscale_ip.is_none() && s.tailscale_dns.is_none() && s.suggested_endpoint.is_none());
        }

        #[test]
        fn parse_tailscale_requires_matching_cert_domain_for_https() {
            let ip = b"100.64.0.7\n";
            let https = |extra: &str| parse_tailscale(ip, format!(r#"{{"Self":{{"DNSName":"mac.test."}}{extra}}}"#).as_bytes()).unwrap().https_enabled;
            assert!(!https(""));
            assert!(!https(r#","CertDomains":null"#));
            assert!(!https(r#","CertDomains":[]"#));
            assert!(!https(r#","CertDomains":["other.ts.net"]"#));
            assert!(https(r#","CertDomains":["MAC.TEST."]"#));
            assert!(!parse_tailscale(ip, br#"{"Self":{},"CertDomains":["mac.test"]}"#).unwrap().https_enabled);
        }

        #[tokio::test]
        async fn refresh_tailscale_now_bypasses_ttl_and_sees_new_cert_domains() {
            let cli = FakeCli::new(r#"cd "${0%/*}"; case "$1" in ip) cat ip ;; status) cat status ;; esac"#);
            let dir = cli.0.parent().unwrap();
            fs::write(dir.join("ip"), "100.64.1.2").unwrap();
            fs::write(dir.join("status"), r#"{"Self":{"DNSName":"mac.test."},"CertDomains":null}"#).unwrap();
            let mut gw = RemoteGateway::default();
            gw.tailscale_binary = Some(cli.0.clone());
            let s = gw.refresh_tailscale_now().await;
            assert!(!s.tailscale_https_enabled);
            assert_eq!(s.suggested_endpoint.as_deref(), Some(&*format!("http://100.64.1.2:{}", s.port)));
            fs::write(dir.join("status"), r#"{"Self":{"DNSName":"mac.test."},"CertDomains":["mac.test"]}"#).unwrap();
            assert!(!gw.tailscale.lock().await.due(), "cache is still fresh");
            let s = gw.refresh_tailscale_now().await;
            assert!(s.tailscale_https_enabled);
            assert_eq!(s.suggested_endpoint.as_deref(), Some("https://mac.test"));
        }

        #[tokio::test]
        async fn sidecar_keeps_startup_and_runtime_stderr_across_recycles() {
            let cli = FakeCli::new(r#"printf 'INF https://fixture.trycloudflare.com\nINF Registered tunnel connection\nERR runtime \377\n' >&2"#);
            let path = cli.0.with_file_name(QUICK_TUNNEL_LOG);
            let err = cli.0.with_file_name(QUICK_TUNNEL_ERR);
            let metadata = cli.0.with_file_name(QUICK_TUNNEL_SIDECAR);
            fs::write(&err, "earlier attempt\n").unwrap();
            let data = b"INF https://fixture.trycloudflare.com\nINF Registered tunnel connection\nERR runtime \xff\n";
            for _ in 0..2 {
                let mut process = spawn_cloudflared(&cli.0, "http://127.0.0.1:54321", None, Some(&path)).await.unwrap();
                assert!(process.child.wait().await.unwrap().success());
                process.stderr.await.unwrap();
                kill_persisted_cloudflare(Some(&metadata)).await;
            }
            assert_eq!(fs::read(&path).unwrap(), data.repeat(2));
            assert_eq!(fs::read(&err).unwrap(), b"earlier attempt\n");
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            let mut log = TunnelLog::open(&path).unwrap();
            log.append(&vec![b'x'; QUICK_TUNNEL_LOG_LIMIT as usize]).await.unwrap();
            log.append(b"new\n").await.unwrap();
            assert_eq!(fs::read(path).unwrap(), b"new\n");
        }

        #[tokio::test]
        async fn cloudflared_is_reaped_on_stop_and_drop() {
            let cli = FakeCli::new("test \"$*\" = 'tunnel --config /dev/null --url http://127.0.0.1:54321 --no-autoupdate'\necho 'INF | https://unit-test.trycloudflare.com |' >&2\necho 'INF Registered tunnel connection connIndex=0' >&2\nexec sleep 60");
            for explicit_stop in [true, false] {
                let CloudflaredProcess { child, url, revoked, .. } = spawn_cloudflared(&cli.0, "http://127.0.0.1:54321", None, None).await.unwrap();
                assert_eq!(url, "https://unit-test.trycloudflare.com");
                let pid = child.id().unwrap().to_string();
                let mut gw = RemoteGateway::default();
                let (shutdown, mut stopped) = watch::channel(false);
                *gw.running.get_mut() = Some(Running::spawn(async move { let _ = stopped.wait_for(|s| *s).await; Ok(()) }, shutdown, ManagedTunnel::Cloudflare(CloudflareTunnel::Ephemeral { child, revoked }), gw.status.clone(), gw.auth.clone(), gw.signals.clone()));
                if explicit_stop { timeout(Duration::from_secs(3), gw.stop()).await.expect("stop hung"); }
                drop(gw);
                timeout(Duration::from_secs(3), async { while Command::new("/bin/kill").args(["-0", &pid]).stderr(Stdio::null()).status().await.unwrap().success() { tokio::time::sleep(Duration::from_millis(15)).await; } }).await.expect("cloudflared survived");
            }
        }

        #[tokio::test]
        async fn watch_cloudflared_stderr_debounces_revocation_across_time_and_handles_non_utf8() {
            let (mut w, r) = tokio::io::duplex(1024);
            let revoked = Arc::new(Notify::new());
            let watcher = tokio::spawn(watch_cloudflared_stderr_with_span(BufReader::new(r), revoked.clone(), Duration::from_millis(80), None));
            // Invalid UTF-8 bytes must not kill the stderr drainer.
            w.write_all(b"RAW \xff\xfe invalid utf8 line\n").await.unwrap();
            // A single burst of 3 lines within <80ms must NOT trigger revocation.
            for _ in 0..3 {
                w.write_all(b"ERR Register tunnel error error=\"Unauthorized: Tunnel not found\"\n").await.unwrap();
            }
            assert!(timeout(Duration::from_millis(40), revoked.notified()).await.is_err());
            // A successful registration resets both count and timer.
            w.write_all(b"INF Registered tunnel connection connIndex=0\n").await.unwrap();
            w.write_all(b"ERR Register tunnel error error=\"Unauthorized: Tunnel not found\"\n").await.unwrap();
            w.write_all(b"ERR Connection terminated error=\"Unauthorized: Tunnel not found\"\n").await.unwrap();
            tokio::time::sleep(Duration::from_millis(90)).await;
            assert!(timeout(Duration::from_millis(20), revoked.notified()).await.is_err());
            // Third hit after min_span confirms persistent revocation.
            w.write_all(b"ERR Register tunnel error error=\"Unauthorized: Tunnel not found\"\n").await.unwrap();
            timeout(Duration::from_secs(1), revoked.notified()).await.expect("revocation missed");
            // Pipe stays open and keeps draining after notify until EOF (no SIGPIPE).
            w.write_all(b"INF trailing log line after notify\n").await.unwrap();
            drop(w);
            watcher.await.unwrap();
        }

        #[tokio::test]
        async fn forward_tcp_to_private_unix_closes_upgraded_websocket_immediately_on_app_eof() {
            assert!(is_http_101_upgrade(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"));
            assert!(!is_http_101_upgrade(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"));
            let mut split_head = Vec::new();
            assert!(!detect_101_upgrade(&mut split_head, b"HTTP/1.1 "));
            assert!(detect_101_upgrade(&mut split_head, b"101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n"));

            let short = &uuid::Uuid::new_v4().simple().to_string()[..12];
            let dir = PathBuf::from(format!("/tmp/nc-ws-{short}"));
            let uid = ensure_private_socket_dir(&dir).unwrap();
            let sock = dir.join("r.sock");
            let unix_listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let tcp_addr = tcp_listener.local_addr().unwrap();

            let sock_for_proxy = sock.clone();
            let proxy = tokio::spawn(async move {
                let (mut tcp, _) = tcp_listener.accept().await.unwrap();
                forward_tcp_to_private_unix(&mut tcp, &sock_for_proxy, uid).await;
            });
            let app = tokio::spawn(async move {
                let (mut u, _) = unix_listener.accept().await.unwrap();
                let mut req = [0u8; 512];
                let _ = u.read(&mut req).await;
                u.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
                // Immediately close the upstream WebSocket (e.g. server shutdown / WS drop).
                let _ = u.shutdown().await;
            });

            let mut client = tokio::net::TcpStream::connect(tcp_addr).await.unwrap();
            client.write_all(b"GET /ws/chat HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
            let mut received = Vec::new();
            let t0 = std::time::Instant::now();
            timeout(Duration::from_secs(2), client.read_to_end(&mut received)).await
                .expect("upgraded WebSocket TCP socket hung after upstream EOF")
                .unwrap();
            assert!(t0.elapsed() < Duration::from_secs(1));
            let text = String::from_utf8_lossy(&received);
            assert!(text.starts_with("HTTP/1.1 101 Switching Protocols"));
            assert!(!text.contains("503 Service Unavailable"), "leaked 503 into upgraded WebSocket stream: {text}");

            app.await.unwrap();
            proxy.await.unwrap();
            let _ = fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn serve_preserves_existing_routes_and_cleans_up_its_own() {
            let _serial = SERVE_ROUTES.lock().await;
            let cli = FakeCli::new(SERVE_FAKE);
            let (config, calls) = (cli.0.with_file_name("config"), cli.0.with_file_name("calls"));
            let serve = |o: &str| ServeRoute::start(cli.0.clone(), "host.test", o.into());
            let start = || serve("http://127.0.0.1:54321");
            for explicit_stop in [true, false] {
                let mut t = ManagedTunnel::Serve(start().await.unwrap());
                let saved = fs::read(&config).unwrap();
                assert!(serve("http://127.0.0.1:6000").await.is_err() && fs::read(&config).unwrap() == saved);
                if explicit_stop { t.stop().await.unwrap(); assert!(!config.exists()); }
                drop(t);
                wait_until("route survived", || !config.exists()).await;
            }
            let orphan = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:54321"}}}}}"#;
            fs::write(&config, orphan).unwrap(); fs::remove_file(&calls).unwrap();
            let adopted = start().await.unwrap();
            assert!(!fs::read_to_string(&calls).unwrap().contains("--bg"));
            let current = start().await.unwrap();
            tokio::task::spawn_blocking(move || adopted.stop()).await.unwrap().unwrap();
            assert_eq!(fs::read_to_string(&config).unwrap(), orphan);
            drop(current);
            wait_until("adopted survived", || !config.exists()).await;

            let funnel = orphan.replacen('{', r#"{"AllowFunnel":{"host.test:443":true},"#, 1);
            fs::write(&config, &funnel).unwrap();
            assert!(start().await.is_err() && fs::read_to_string(&config).unwrap() == funnel);
            fs::remove_file(&config).unwrap();

            let route = start().await.unwrap();
            let repl = r#"{"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:6000"}}}}}"#;
            fs::write(&config, repl).unwrap(); fs::remove_file(&calls).unwrap();
            drop(route);
            wait_until("dropped route never checked", || calls.exists()).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!((fs::read_to_string(&calls).unwrap(), fs::read_to_string(config).unwrap()), ("serve status --json\n".into(), repl.into()));
        }

        #[tokio::test]
        async fn a_lost_serve_route_is_published_again_but_never_over_another_owner() {
            let _serial = SERVE_ROUTES.lock().await;
            let cli = FakeCli::new(SERVE_FAKE);
            let (config, calls) = (cli.0.with_file_name("config"), cli.0.with_file_name("calls"));
            let published = || fs::read_to_string(&calls).unwrap_or_default().lines().filter(|c| c.starts_with("serve --bg")).count();
            let route = ServeRoute::start(cli.0.clone(), "host.test", "http://127.0.0.1:54321".into()).await.unwrap();
            let check_now = Arc::new(Notify::new());
            let mut tunnel = ManagedTunnel::Serve(route);
            let watching = check_now.clone();
            let watcher = tokio::spawn(async move { let r = tunnel.exited(&watching).await; (tunnel, r) });
            check_now.notify_one(); tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(published() == 1 && !watcher.is_finished());
            fs::remove_file(&config).unwrap(); check_now.notify_one();
            wait_until("not republished", || published() >= 2 && config.exists()).await;
            assert!(!watcher.is_finished());
            let other = r#"{"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:6000"}}}}}"#;
            let other_tmp = cli.0.with_file_name("config.other");
            fs::write(&other_tmp, other).unwrap();
            fs::rename(&other_tmp, &config).unwrap();
            check_now.notify_one();
            let (tunnel, reason) = timeout(Duration::from_secs(3), watcher).await.expect("takeover missed").unwrap();
            assert_eq!((reason.as_str(), published()), (SERVE_PORT_IN_USE, 2));
            drop(tunnel); tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(fs::read_to_string(&config).unwrap(), other);
        }

        #[tokio::test]
        async fn serve_failures_name_what_the_user_has_to_fix() {
            for (input, exp) in [(&b"Serve is not enabled on your tailnet.\n"[..], SERVE_HTTPS_DISABLED), (b"error: foreground listener already exists for port 443", SERVE_PORT_IN_USE), (b"Logged out.", TAILSCALE_NOT_RUNNING), (b"exit status 1", SERVE_FAILED)] {
                assert_eq!(serve_failure(input), exp);
            }
            let _serial = SERVE_ROUTES.lock().await;
            let disabled = FakeCli::new(r#"case "$*" in 'serve status --json') echo '{}' ;; *) echo 'Serve is not enabled on your tailnet.' >&2; exit 1 ;; esac"#);
            let taken = FakeCli::new(r#"echo '{"TCP":{"443":{"HTTPS":true}},"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:6000"}}}}}'"#);
            let funnel = FakeCli::new(r#"echo '{"AllowFunnel":{"host.test:443":true},"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:54321"}}}}}'"#);
            for (cli, exp) in [(&disabled, SERVE_HTTPS_DISABLED), (&taken, SERVE_PORT_IN_USE), (&funnel, SERVE_FUNNEL_ON)] {
                assert_eq!(ServeRoute::start(cli.0.clone(), "host.test", "http://127.0.0.1:54321".into()).await.err().as_deref(), Some(exp));
            }
        }

        #[tokio::test]
        async fn a_hung_tailscale_cli_is_killed_at_the_deadline() {
            let cli = FakeCli::new("exec sleep 60");
            let (t0, bin) = (std::time::Instant::now(), cli.0.clone());
            assert!(tokio::task::spawn_blocking(move || run_bounded(&bin, &["serve", "status", "--json"], Duration::from_millis(200))).await.unwrap().is_none() && t0.elapsed() < Duration::from_secs(5));
            let (inherited, t0) = (FakeCli::new("sleep 2 &"), std::time::Instant::now());
            assert!(run_bounded(&inherited.0, &[], Duration::from_millis(150)).is_none() && t0.elapsed() < Duration::from_secs(1));
            let fast = FakeCli::new("echo '{}'");
            for _ in 0..10 {
                assert_eq!(run_bounded(&fast.0, &[], TAILSCALE_TIMEOUT).as_deref(), Some(b"{}\n".as_slice()));
            }
            let multi_chunk = FakeCli::new("head -c 10000 /dev/zero | tr '\\0' x");
            assert_eq!(run_bounded(&multi_chunk.0, &[], TAILSCALE_TIMEOUT).as_deref().map(<[u8]>::len), Some(10_000));
        }

        #[tokio::test]
        async fn wait_for_tunnel_ready_polls_until_origin_answers_non_5xx() {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                for st in ["530 Origin DNS Error", "502 Bad Gateway", "401 Unauthorized"] {
                    let (mut s, _) = l.accept().await.unwrap();
                    let _ = s.read(&mut [0u8; 512]).await;
                    let _ = s.write_all(format!("HTTP/1.1 {st}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").as_bytes()).await;
                }
            });
            assert!(wait_for_tunnel_ready(&format!("http://{addr}"), Duration::from_secs(3), Duration::from_millis(20)).await);
            srv.await.unwrap();
        }

        #[tokio::test]
        async fn wait_for_tunnel_ready_times_out_when_origin_stays_530() {
            let (addr, srv) = spawn_530_server().await;
            assert!(!wait_for_tunnel_ready(&format!("http://{addr}"), Duration::from_millis(120), Duration::from_millis(25)).await);
            srv.abort();
        }

        #[test]
        fn parse_doh_ipv4_extracts_valid_a_record_only_on_noerror() {
            let ok = serde_json::json!({"Status": 0, "Answer": [{"type": 5, "data": "alias.example."}, {"type": 1, "data": "104.16.230.132"}, {"type": 1, "data": "104.16.231.132"}, {"type": 1, "data": "104.16.230.132"}]});
            assert_eq!(parse_doh_ipv4s(&ok), vec![Ipv4Addr::new(104, 16, 230, 132), Ipv4Addr::new(104, 16, 231, 132)]);
            assert!(parse_doh_ipv4s(&serde_json::json!({"Status": 3, "Answer": []})).is_empty());
        }

        #[test]
        fn supervisor_attention_reprobes_unready_cloudflare_tunnel() {
            let gw = RemoteGateway::default();
            assert!(gw.needs_attention());
            { let mut s = gw.status.lock().unwrap(); s.enabled = true; s.tunnel_mode = Some("cloudflare".into()); s.tunnel_url = None; }
            assert!(gw.needs_attention());
            gw.record_cloudflare_readiness("https://ready-test.trycloudflare.com", true).unwrap();
            assert!(!gw.needs_attention());
            { let mut s = gw.status.lock().unwrap(); s.tunnel_mode = Some("none".into()); s.tunnel_url = None; }
            assert!(!gw.needs_attention());
        }

        #[tokio::test]
        async fn stop_cancels_in_flight_cloudflare_reprobe_immediately() {
            let gw = Arc::new(RemoteGateway::default());
            assert_eq!(gw.ensure_tunnel_ready().await.unwrap_err(), "remote listener is disabled");
            let (addr, srv) = spawn_530_server().await;
            let (shutdown, mut stopped) = watch::channel(false);
            let mut active = Running::spawn(async move { let _ = stopped.wait_for(|s| *s).await; Ok(()) }, shutdown, ManagedTunnel::None, gw.status.clone(), gw.auth.clone(), gw.signals.clone());
            active.cloudflare_url = Some(format!("http://{addr}"));
            *gw.running.lock().await = Some(active);
            { let mut s = gw.status.lock().unwrap(); s.enabled = true; s.tunnel_mode = Some("cloudflare".into()); s.tunnel_url = None; }
            let gw2 = gw.clone();
            let probe = tokio::spawn(async move { gw2.ensure_tunnel_ready().await });
            tokio::time::sleep(Duration::from_millis(80)).await;
            let t0 = std::time::Instant::now();
            timeout(Duration::from_secs(2), gw.stop()).await.expect("stop blocked");
            assert!(t0.elapsed() < Duration::from_secs(1));
            assert_eq!(timeout(Duration::from_secs(2), probe).await.expect("probe not cancelled").unwrap().unwrap_err(), "remote listener is disabled");
            srv.abort();
        }
    }
}
