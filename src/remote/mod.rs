//! Opt-in mobile listener. The local administration router is never nested here.
pub mod auth;
pub mod router;

pub use auth::{AuthenticatedDevice, RemoteAuthStore};
pub use router::{BridgeFuture, RemoteBridge, build_remote_router};

use axum::Extension;
use chat_protocol::RemoteStatus;
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::{Child, Command},
    sync::{Mutex as AsyncMutex, Notify, watch},
    task::JoinHandle,
    time::timeout,
};

#[derive(Debug, PartialEq, Eq)]
pub struct TailscaleInfo {
    pub ipv4: Ipv4Addr,
    pub dns_name: Option<String>,
}

const TAILSCALE_STATUS_TTL: Duration = Duration::from_secs(45);

async fn detect_tailscale(binary: Option<PathBuf>) -> Option<TailscaleInfo> {
    let binary = binary?;
    async fn output(binary: &Path, args: &[&str]) -> Option<Vec<u8>> {
        let output = Command::new(binary)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .ok()?;
        output.status.success().then_some(output.stdout)
    }
    timeout(Duration::from_secs(2), async {
        let (ip, status) = tokio::join!(
            output(&binary, &["ip", "-4"]),
            output(&binary, &["status", "--json", "--peers=false"])
        );
        parse_tailscale(&ip?, &status?)
    })
    .await
    .ok()
    .flatten()
}

pub(super) fn parse_tailscale(ip: &[u8], status: &[u8]) -> Option<TailscaleInfo> {
    #[derive(Deserialize)]
    struct Status {
        #[serde(rename = "Self")]
        node: Node,
    }
    #[derive(Deserialize)]
    struct Node {
        #[serde(rename = "DNSName", default)]
        dns_name: String,
    }
    let ipv4 = std::str::from_utf8(ip)
        .ok()?
        .trim()
        .parse::<Ipv4Addr>()
        .ok()?;
    let node = serde_json::from_slice::<Status>(status).ok()?.node;
    let dns = node.dns_name.trim_end_matches('.');
    let dns_name = (!dns.is_empty()
        && dns.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }))
    .then(|| dns.to_owned());
    Some(TailscaleInfo { ipv4, dns_name })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TunnelMode {
    None,
    Cloudflare,
    TailscaleServe,
}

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
        match self {
            Self::None => "none",
            Self::Cloudflare => "cloudflare",
            Self::TailscaleServe => "tailscale_serve",
        }
    }
}

/// File name of the persisted gateway settings, kept beside `remote_devices.json`.
pub const REMOTE_CONFIG_FILE: &str = "remote_config.json";

/// What the user last asked of the gateway. It is written when they enable or disable
/// it and never when the process merely shuts down, so a restarted app can bring the
/// same listener and tunnel back without anyone opening the pairing window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub enabled: bool,
    #[serde(default = "RemoteConfig::default_bind_addr")]
    pub bind_addr: String,
    #[serde(default = "RemoteConfig::default_port")]
    pub port: u16,
    #[serde(default = "RemoteConfig::default_tunnel")]
    pub tunnel: String,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addr: Self::default_bind_addr(),
            port: Self::default_port(),
            tunnel: Self::default_tunnel(),
        }
    }
}

impl RemoteConfig {
    fn default_bind_addr() -> String {
        Ipv4Addr::LOCALHOST.to_string()
    }

    fn default_port() -> u16 {
        4748
    }

    fn default_tunnel() -> String {
        TunnelMode::None.name().to_owned()
    }

    /// The saved settings. A missing or unreadable file means the gateway was never
    /// enabled, so nothing is restored.
    pub fn load(path: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    pub fn tunnel_mode(&self) -> Result<TunnelMode, String> {
        TunnelMode::parse(&self.tunnel)
    }
}

/// Delay before restore attempt `failures + 1`: 2s, 4s, 8s, 15s, 30s, 60s, then every
/// two minutes for as long as the saved settings still ask for the gateway.
pub fn restore_backoff(failures: u32) -> Duration {
    const STEPS: [u64; 7] = [2, 4, 8, 15, 30, 60, 120];
    let step = (failures.max(1) as usize - 1).min(STEPS.len() - 1);
    Duration::from_secs(STEPS[step])
}

/// How often the supervisor compares the saved settings with the live gateway when
/// nothing has told it about a change.
const SUPERVISE_INTERVAL: Duration = Duration::from_secs(15);

/// Keep the gateway matching its saved settings for the life of the process.
///
/// At launch this restores a gateway that was enabled before the restart, retrying
/// while Tailscale is still coming up at login. Afterwards it restarts a gateway that
/// went down by itself (`cloudflared` exited, the Tailscale Serve route was lost, the
/// listener failed). A gateway the user disabled stays down: disabling saves
/// `enabled: false` first. `bridge` returns `None` once the app is shutting down.
pub async fn supervise<F>(gateway: Arc<RemoteGateway>, config_path: PathBuf, bridge: F)
where
    F: Fn() -> Option<Arc<dyn RemoteBridge>> + Send + 'static,
{
    let mut failures = 0u32;
    loop {
        let wanted = RemoteConfig::load(&config_path).filter(|config| config.enabled);
        match wanted.filter(|_| gateway.needs_attention()) {
            Some(config) => {
                let Some(bridge) = bridge() else { return };
                match gateway.ensure(&config, bridge).await {
                    Ok(_) => {
                        failures = 0;
                        // The user may have disabled the gateway while it was starting.
                        if RemoteConfig::load(&config_path).is_some_and(|saved| saved.enabled) {
                            tracing::info!("remote gateway restored from saved settings");
                        } else {
                            gateway.stop().await;
                        }
                    }
                    Err(err) => {
                        failures = failures.saturating_add(1);
                        // The message is one of this module's fixed strings.
                        if failures <= 7 {
                            tracing::warn!("remote gateway restore attempt {failures} failed: {err}");
                        }
                        if !RemoteConfig::load(&config_path).is_some_and(|saved| saved.enabled) {
                            gateway.stop().await;
                        }
                    }
                }
            }
            None => failures = 0,
        }
        let wait = match failures {
            0 => SUPERVISE_INTERVAL,
            failures => restore_backoff(failures),
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = gateway.signals.stopped.notified() => {}
        }
    }
}

fn find_binary(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]
    .into_iter()
    .chain(std::env::split_paths(&path).filter(|p| p.is_absolute()))
    .map(|dir| dir.join(name))
    .find(|p| {
        let Ok(metadata) = p.metadata() else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        metadata.is_file()
    })
}

fn quick_tunnel_url(line: &str) -> Option<String> {
    line.split_whitespace().find_map(|word| {
        let slug = word
            .strip_prefix("https://")?
            .strip_suffix(".trycloudflare.com")?;
        (!slug.is_empty()
            && slug.len() <= 63
            && !slug.starts_with('-')
            && !slug.ends_with('-')
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
        .then(|| word.to_owned())
    })
}

async fn cloudflare_once(binary: &Path, origin: &str) -> Result<(Child, String), (String, bool)> {
    let mut cmd = Command::new(binary);
    cmd.arg("tunnel");
    #[cfg(unix)]
    cmd.args(["--config", "/dev/null"]);
    cmd.args(["--url", origin, "--no-autoupdate"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|_| ("could not start cloudflared".to_owned(), false))?;
    let mut stderr = BufReader::new(child.stderr.take().expect("piped stderr"));
    let url = read_cloudflare_url(&mut stderr, Duration::from_secs(15)).await?;
    // Continue draining the pipe so later logging cannot stall the tunnel.
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
    });
    Ok((child, url))
}

async fn read_cloudflare_url(
    stderr: &mut (impl tokio::io::AsyncBufRead + Unpin),
    startup_timeout: Duration,
) -> Result<String, (String, bool)> {
    let mut found_url = None;
    let mut transient_quick_id = false;
    let mut line = String::new();
    let deadline = tokio::time::Instant::now() + startup_timeout;
    loop {
        line.clear();
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let wait = if found_url.is_some() {
            remaining.min(Duration::from_secs(5))
        } else {
            remaining
        };
        if wait.is_zero() {
            break;
        }
        let Ok(read) = timeout(wait, stderr.read_line(&mut line)).await else {
            break;
        };
        if read.map_err(|_| ("could not read cloudflared output".to_owned(), false))? == 0 {
            if found_url.is_some() {
                break;
            }
            let msg = if transient_quick_id {
                "Cloudflare quick tunnel rate-limited (try again in a few seconds or use Tailscale HTTPS)"
            } else {
                "cloudflared exited before publishing a URL"
            };
            return Err((msg.to_owned(), transient_quick_id));
        }
        transient_quick_id |= line.contains("failed to parse quick Tunnel ID");
        if found_url.is_none() {
            found_url = quick_tunnel_url(&line);
        }
        if found_url.is_some() && line.contains("Registered tunnel connection") {
            break;
        }
    }
    found_url.ok_or_else(|| {
        (
            "cloudflared did not publish a URL within 15 seconds".to_owned(),
            false,
        )
    })
}

async fn cloudflare(binary: &Path, origin: &str) -> Result<(Child, String), String> {
    match cloudflare_once(binary, origin).await {
        Ok(ok) => Ok(ok),
        Err((_, true)) => {
            tokio::time::sleep(Duration::from_secs(2)).await;
            cloudflare_once(binary, origin).await.map_err(|(e, _)| e)
        }
        Err((e, false)) => Err(e),
    }
}

pub const TUNNEL_NOT_READY: &str = "Cloudflare tunnel has not reached the remote listener";
const CLOUDFLARE_READY_MAX_WAIT: Duration = Duration::from_secs(25);
const CLOUDFLARE_REPROBE_MAX_WAIT: Duration = Duration::from_secs(10);
const CLOUDFLARE_READY_POLL_INTERVAL: Duration = Duration::from_millis(500);
const CLOUDFLARE_READY_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const CLOUDFLARE_PROPAGATION_CUSHION: Duration = Duration::from_secs(2);

/// Returns true once the local origin behind a quick tunnel answers (e.g. `401` on
/// `/api/remote/bootstrap`), confirming both DNS propagation and Cloudflare edge routing.
fn is_tunnel_origin_ready(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
}

fn parse_doh_ipv4s(body: &serde_json::Value) -> Vec<Ipv4Addr> {
    if body.get("Status").and_then(|v| v.as_u64()) != Some(0) {
        return Vec::new();
    }
    let Some(answers) = body.get("Answer").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut ips = Vec::new();
    for entry in answers {
        if entry.get("type").and_then(|v| v.as_u64()) != Some(1) {
            continue;
        }
        if let Some(ip) = entry
            .get("data")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<Ipv4Addr>().ok())
            && !ips.contains(&ip)
        {
            ips.push(ip);
        }
    }
    ips
}

#[cfg(test)]
fn parse_doh_ipv4(body: &serde_json::Value) -> Option<Ipv4Addr> {
    parse_doh_ipv4s(body).into_iter().next()
}

async fn query_doh_ipv4s(client: &reqwest::Client, endpoint: &str, host: &str) -> Vec<Ipv4Addr> {
    let Ok(mut url) = url::Url::parse(endpoint) else {
        return Vec::new();
    };
    url.query_pairs_mut()
        .append_pair("name", host)
        .append_pair("type", "A");
    let Ok(resp) = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/dns-json")
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(body) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };
    parse_doh_ipv4s(&body)
}

async fn resolve_doh_ipv4s(client: &reqwest::Client, host: &str) -> Vec<Ipv4Addr> {
    let ips = query_doh_ipv4s(client, "https://cloudflare-dns.com/dns-query", host).await;
    if !ips.is_empty() {
        return ips;
    }
    query_doh_ipv4s(client, "https://dns.google/resolve", host).await
}

async fn wait_for_tunnel_ready(
    base_url: &str,
    max_wait: Duration,
    poll_interval: Duration,
) -> bool {
    let Ok(base_client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(CLOUDFLARE_READY_PROBE_TIMEOUT)
        .build()
    else {
        return false;
    };
    probe_tunnel(&base_client, base_url, max_wait, poll_interval).await
}

async fn probe_tunnel(
    base_client: &reqwest::Client,
    base_url: &str,
    max_wait: Duration,
    poll_interval: Duration,
) -> bool {
    let Ok(parsed) = url::Url::parse(base_url) else {
        return false;
    };
    let host = parsed.host_str().map(str::to_owned);
    let is_trycloudflare = parsed.scheme() == "https"
        && host
            .as_deref()
            .is_some_and(|h| h.ends_with(".trycloudflare.com"));
    let probe_url = format!("{}/api/remote/bootstrap", base_url.trim_end_matches('/'));
    let deadline = tokio::time::Instant::now() + max_wait;

    // Prefer DoH to avoid caching NXDOMAIN locally, but reserve time for the OS
    // resolver when both DoH services are blocked.
    let doh_deadline = deadline - Duration::from_secs(6);
    let mut resolved_ips: Vec<Ipv4Addr> = Vec::new();
    let mut ip_cursor: usize = 0;
    let mut empty_doh_rounds: u32 = 0;
    loop {
        if is_trycloudflare {
            if let Some(ref h) = host {
                if resolved_ips.is_empty() || ip_cursor >= resolved_ips.len() {
                    let fresh =
                        tokio::time::timeout_at(doh_deadline, resolve_doh_ipv4s(base_client, h))
                            .await
                            .unwrap_or_default();
                    if !fresh.is_empty() {
                        resolved_ips = fresh;
                        empty_doh_rounds = 0;
                    } else {
                        empty_doh_rounds = empty_doh_rounds.saturating_add(1);
                    }
                    ip_cursor = 0;
                }
                if let Some(&ip) = resolved_ips.get(ip_cursor) {
                    ip_cursor += 1;
                    if let Ok(client) = reqwest::Client::builder()
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::none())
                        .timeout(CLOUDFLARE_READY_PROBE_TIMEOUT)
                        .resolve(h, SocketAddr::new(IpAddr::V4(ip), 443))
                        .build()
                        && let Ok(resp) = client.get(&probe_url).send().await
                        && is_tunnel_origin_ready(resp.status())
                    {
                        // Give recursive ISP/VPN DNS resolvers a brief cushion after authoritative readiness.
                        tokio::time::sleep(CLOUDFLARE_PROPAGATION_CUSHION).await;
                        return true;
                    }
                }
                if (empty_doh_rounds >= 2 || tokio::time::Instant::now() >= doh_deadline)
                    && let Ok(resp) = base_client.get(&probe_url).send().await
                    && is_tunnel_origin_ready(resp.status())
                {
                    // Last-resort OS-DNS fallback when corporate/ISP firewalls block DoH.
                    return true;
                }
            }
        } else if let Ok(resp) = base_client.get(&probe_url).send().await
            && is_tunnel_origin_ready(resp.status())
        {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        tokio::time::sleep(poll_interval.min(deadline - now)).await;
    }
}

/// The local `tailscaled` answers these in milliseconds. A hung CLI must not hold the
/// gateway lock or process shutdown for longer than this.
const TAILSCALE_TIMEOUT: Duration = Duration::from_secs(5);

/// What a CLI run left behind, whether or not it succeeded.
struct CliRun {
    success: bool,
    output: Vec<u8>,
}

/// Run a CLI on the calling (blocking) thread until it exits or `limit` passes, when it
/// is killed. `None` means it never started. With `with_stderr` the output also carries
/// what the CLI said on stderr, which is where it explains a failure.
fn run_cli(binary: &Path, args: &[&str], limit: Duration, with_stderr: bool) -> Option<CliRun> {
    use std::{
        io::Read,
        os::{fd::OwnedFd, unix::net::UnixStream},
        time::Instant,
    };

    let deadline = Instant::now() + limit;
    let (mut stdout, writer) = UnixStream::pair().ok()?;
    let stderr = if with_stderr {
        Stdio::from(OwnedFd::from(writer.try_clone().ok()?))
    } else {
        Stdio::null()
    };
    // The command is a temporary: it must drop its copies of the write end here, or the
    // read below would never see the end of the output.
    let mut child = std::process::Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(stderr)
        .spawn()
        .ok()?;
    // A descendant may inherit stdout even after the CLI exits. Bound every read
    // by the original deadline, including when output keeps trickling in.
    let mut output = Vec::new();
    let mut buf = [0u8; 8192];
    let drained = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || stdout.set_read_timeout(Some(remaining)).is_err() {
            break false;
        }
        match stdout.read(&mut buf) {
            Ok(0) => break true,
            Ok(n) => output.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break false,
        }
    };
    if drained {
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Some(CliRun {
                        success: status.success(),
                        output,
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Some(CliRun {
        success: false,
        output,
    })
}

/// Run a CLI to completion on the calling (blocking) thread and return its stdout.
/// `None` covers a failed start, a non-zero exit and a kill at the deadline alike.
fn run_bounded(binary: &Path, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    run_cli(binary, args, limit, false)
        .filter(|run| run.success)
        .map(|run| run.output)
}

const TAILSCALE_NOT_INSTALLED: &str = "Tailscale is not installed on this Mac";
const TAILSCALE_NOT_RUNNING: &str =
    "Tailscale is not running or not signed in on this Mac. Open Tailscale and connect.";
const MAGICDNS_DISABLED: &str = "Tailscale MagicDNS is off for this tailnet. Turn on MagicDNS in the Tailscale admin console (DNS page).";
const SERVE_HTTPS_DISABLED: &str = "Tailscale HTTPS is off for this tailnet. Turn on HTTPS Certificates (and Serve) in the Tailscale admin console (DNS page), then enable again.";
const SERVE_PORT_IN_USE: &str = "Tailscale Serve port 443 is already in use by another service on this Mac. Check `tailscale serve status`, or choose another connection mode.";
const SERVE_FUNNEL_ON: &str = "Tailscale Funnel is publishing port 443 to the internet. Turn it off with `tailscale funnel reset` before using the tailnet-only connection.";
const SERVE_FAILED: &str = "Tailscale Serve failed. Check tailnet HTTPS and Serve permissions.";
const SERVE_UNREACHABLE: &str =
    "Tailscale stopped answering, so the Tailscale HTTPS route could not be verified";

/// Turn what `tailscale serve --bg` printed into the one thing the user has to fix.
/// The text itself is never shown: it can carry the node's enablement URL.
fn serve_failure(output: &[u8]) -> &'static str {
    let text = String::from_utf8_lossy(output).to_ascii_lowercase();
    let says = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if says(&["not enabled on your tailnet", "https cert", "enable https"]) {
        SERVE_HTTPS_DISABLED
    } else if says(&["already exists", "already in use", "already serving"]) {
        SERVE_PORT_IN_USE
    } else if says(&[
        "logged out",
        "not logged in",
        "needslogin",
        "tailscale is stopped",
        "not running",
        "failed to connect to local tailscale",
    ]) {
        TAILSCALE_NOT_RUNNING
    } else {
        SERVE_FAILED
    }
}

/// How often a published Serve route is checked against tailscaled's configuration.
const SERVE_HEALTH_INTERVAL: Duration = Duration::from_secs(30);
/// Consecutive checks tailscaled may leave unanswered before the route counts as lost.
const SERVE_HEALTH_MAX_UNANSWERED: u32 = 3;

enum ServeHealth {
    /// tailscaled serves the route, possibly because it was just published again.
    Healthy,
    /// tailscaled did not answer. Its saved configuration survives a daemon restart.
    Unanswered,
    /// The route is gone and may not or could not be published again.
    Lost(String),
}

// The local tailscaled has a single HTTPS listener on port 443. Hold the lock
// through the CLI operations so an ownership check and its mutation are atomic.
static SERVE_GENERATION: Mutex<u64> = Mutex::new(0);

struct ServeRoute {
    binary: PathBuf,
    host: String,
    origin: String,
    armed: bool,
    generation: u64,
}

impl ServeRoute {
    async fn start(binary: PathBuf, dns: &str, origin: String) -> Result<Self, String> {
        let route = ServeRoute {
            binary,
            host: format!("{dns}:443"),
            origin,
            armed: false,
            generation: 0,
        };
        tokio::task::spawn_blocking(move || {
            let mut route = route;
            let mut generation = SERVE_GENERATION.lock().unwrap();
            let config = route.config()?;
            if let Some(conflict) = route.conflict(&config) {
                return Err(conflict.to_owned());
            }
            let adopted = route.owns_proxy(&config);
            *generation += 1;
            route.generation = *generation;
            route.armed = true;
            if !adopted {
                route.publish()?;
            }
            Ok(route)
        })
        .await
        .map_err(|_| "Tailscale Serve status check failed")?
    }

    fn stop(mut self) -> Result<(), String> {
        self.remove()?;
        self.armed = false;
        Ok(())
    }

    fn config(&self) -> Result<serde_json::Value, String> {
        let output = run_bounded(
            &self.binary,
            &["serve", "status", "--json"],
            TAILSCALE_TIMEOUT,
        )
        .ok_or("could not inspect Tailscale Serve configuration")?;
        serde_json::from_slice(&output).map_err(|_| "invalid Tailscale Serve configuration".into())
    }

    fn owns_proxy(&self, config: &serde_json::Value) -> bool {
        let proxy = &config["Web"][&self.host]["Handlers"]["/"]["Proxy"];
        proxy.as_str().map(|s| s.trim_end_matches('/')) == Some(self.origin.as_str())
    }

    /// Why this route must not be published over what tailscaled serves now, if
    /// anything: a Funnel on the same listener, or somebody else's use of port 443.
    fn conflict(&self, config: &serde_json::Value) -> Option<&'static str> {
        if config["AllowFunnel"][&self.host].as_bool() == Some(true) {
            Some(SERVE_FUNNEL_ON)
        } else if !self.owns_proxy(config)
            && (!config["TCP"]["443"].is_null() || !config["Web"][&self.host].is_null())
        {
            Some(SERVE_PORT_IN_USE)
        } else {
            None
        }
    }

    /// Publish the route and confirm tailscaled now serves it to the tailnet only.
    /// The caller holds `SERVE_GENERATION`.
    fn publish(&self) -> Result<(), String> {
        let run = run_cli(
            &self.binary,
            &["serve", "--bg", &self.origin],
            Duration::from_secs(15),
            true,
        )
        .ok_or(SERVE_FAILED)?;
        if !run.success {
            return Err(serve_failure(&run.output).to_owned());
        }
        let config = self.config()?;
        // Somebody else may have claimed the listener while this was being published.
        if let Some(conflict) = self.conflict(&config) {
            return Err(conflict.to_owned());
        }
        if !self.owns_proxy(&config) {
            return Err("Tailscale did not publish the requested tailnet-only route".into());
        }
        Ok(())
    }

    /// A disarmed copy for a health check on the blocking pool. Dropping it does nothing.
    fn probe(&self) -> Self {
        Self {
            binary: self.binary.clone(),
            host: self.host.clone(),
            origin: self.origin.clone(),
            armed: false,
            generation: self.generation,
        }
    }

    /// Check that tailscaled still serves this route, and publish it again when an
    /// external `tailscale serve reset` or a daemon reset dropped it. A listener
    /// somebody else took over in the meantime is left alone.
    fn heal(&self) -> ServeHealth {
        let generation = SERVE_GENERATION.lock().unwrap();
        if self.generation != *generation {
            return ServeHealth::Lost("the Tailscale HTTPS route was replaced".into());
        }
        let Ok(config) = self.config() else {
            return ServeHealth::Unanswered;
        };
        if let Some(conflict) = self.conflict(&config) {
            return ServeHealth::Lost(conflict.to_owned());
        }
        if self.owns_proxy(&config) {
            return ServeHealth::Healthy;
        }
        match self.publish() {
            Ok(()) => ServeHealth::Healthy,
            Err(reason) => ServeHealth::Lost(reason),
        }
    }

    fn remove(&self) -> Result<(), String> {
        let generation = SERVE_GENERATION.lock().unwrap();
        if self.generation != *generation || !self.owns_proxy(&self.config()?) {
            return Ok(());
        }
        run_bounded(
            &self.binary,
            &["serve", "--https=443", "--set-path=/", "off"],
            TAILSCALE_TIMEOUT,
        )
        .map(|_| ())
        .ok_or_else(|| "could not stop Tailscale Serve".into())
    }
}

const QUICK_TUNNEL_SIDECAR: &str = "quick_tunnel.json";
const QUICK_TUNNEL_LOG: &str = "quick_tunnel.log";
const QUICK_TUNNEL_ERR: &str = "quick_tunnel.err";
#[cfg(unix)]
const REMOTE_UNIX_SOCKET_NAME: &str = "remote.sock";

#[derive(Serialize, Deserialize)]
struct QuickTunnelSidecar {
    pid: u32,
    #[serde(default)]
    cloudflared_pid: u32,
    url: String,
    origin: String,
    metrics_addr: String,
}

#[cfg(unix)]
fn ensure_private_socket_dir(dir: &Path) -> std::io::Result<u32> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "remote socket directory must not be a symlink",
        ));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let verified = std::fs::symlink_metadata(dir)?;
    if verified.file_type().is_symlink() || !verified.is_dir() || verified.mode() & 0o077 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "remote socket directory is not private (0700)",
        ));
    }
    let probe_path = dir.join(format!(".uid-probe-{}", uuid::Uuid::new_v4().simple()));
    let mut probe = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&probe_path)?;
    let _ = probe.write_all(b"");
    let current_uid = probe.metadata().map(|m| m.uid());
    drop(probe);
    let _ = std::fs::remove_file(&probe_path);
    let current_uid = current_uid?;
    if verified.uid() != current_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "remote socket directory owned by another user",
        ));
    }
    Ok(current_uid)
}

#[cfg(unix)]
pub(crate) fn resolve_private_socket_path(sidecar_path: &Path) -> std::io::Result<(PathBuf, u32)> {
    let primary_dir = sidecar_path.with_file_name("run");
    let primary_sock = primary_dir.join(REMOTE_UNIX_SOCKET_NAME);
    // macOS `sockaddr_un.sun_path` caps paths at 104 bytes (103 + NUL).
    if primary_sock.as_os_str().as_encoded_bytes().len() < 100 {
        let uid = ensure_private_socket_dir(&primary_dir)?;
        return Ok((primary_sock, uid));
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(sidecar_path.as_os_str().as_encoded_bytes());
    let mut tag = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut tag, "{byte:02x}");
    }
    let fallback_dir = PathBuf::from(format!("/tmp/nocap-s-{tag}"));
    let uid = ensure_private_socket_dir(&fallback_dir)?;
    Ok((fallback_dir.join(REMOTE_UNIX_SOCKET_NAME), uid))
}

#[cfg(unix)]
struct UnixSocketCleanupGuard {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
impl Drop for UnixSocketCleanupGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && (meta.dev(), meta.ino()) == (self.dev, self.ino)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
struct PrivateUnixListener {
    inner: tokio::net::UnixListener,
    owner_uid: u32,
    _guard: UnixSocketCleanupGuard,
}

#[cfg(unix)]
impl PrivateUnixListener {
    fn bind(sock_path: &Path, owner_uid: u32) -> Result<Self, String> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if let Ok(existing) = std::fs::symlink_metadata(sock_path) {
            if existing.is_dir() {
                return Err("remote unix socket path is a directory".into());
            }
            let _ = std::fs::remove_file(sock_path);
        }
        let inner = tokio::net::UnixListener::bind(sock_path)
            .map_err(|_| "remote listener bind failed".to_owned())?;
        if std::fs::set_permissions(sock_path, std::fs::Permissions::from_mode(0o600)).is_err() {
            let _ = std::fs::remove_file(sock_path);
            return Err("remote unix socket permission setup failed".into());
        }
        let meta = match std::fs::symlink_metadata(sock_path) {
            Ok(meta) if meta.uid() == owner_uid && meta.mode() & 0o777 == 0o600 => meta,
            _ => {
                let _ = std::fs::remove_file(sock_path);
                return Err("remote unix socket ownership verification failed".into());
            }
        };
        Ok(Self {
            inner,
            owner_uid,
            _guard: UnixSocketCleanupGuard {
                path: sock_path.to_path_buf(),
                dev: meta.dev(),
                ino: meta.ino(),
            },
        })
    }
}

#[cfg(unix)]
impl axum::serve::Listener for PrivateUnixListener {
    type Io = tokio::net::UnixStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, _)) => {
                    if stream.peer_cred().is_ok_and(|cred| cred.uid() == self.owner_uid) {
                        return (stream, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
                    }
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
    }
}

async fn probe_local_quicktunnel_metrics(metrics_addr: &str, expected_url: &str) -> bool {
    #[derive(Deserialize)]
    struct QuickTunnelInfo {
        hostname: String,
    }
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(800))
        .build()
    else {
        return false;
    };
    let Ok(resp) = client
        .get(format!("http://{metrics_addr}/quicktunnel"))
        .send()
        .await
    else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    let Ok(info) = resp.json::<QuickTunnelInfo>().await else {
        return false;
    };
    let host = info.hostname.trim_start_matches("https://").trim_end_matches('/');
    !host.is_empty() && format!("https://{host}") == expected_url
}

async fn is_cloudflared_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid <= 1 {
            return false;
        }
        let Ok(Ok(out)) = timeout(
            Duration::from_millis(500),
            Command::new("/bin/ps")
                .args(["-p", &pid.to_string(), "-o", "comm="])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output(),
        )
        .await
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let comm = String::from_utf8_lossy(&out.stdout);
        let base = comm.trim().rsplit('/').next().unwrap_or("");
        base == "cloudflared"
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

async fn is_tunnel_sidecar_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid <= 1 {
            return false;
        }
        let Ok(Ok(out)) = timeout(
            Duration::from_millis(500),
            Command::new("/bin/ps")
                .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output(),
        )
        .await
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let cmdline = String::from_utf8_lossy(&out.stdout);
        cmdline.contains("--tunnel-sidecar")
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(unix)]
async fn terminate_verified_pid(pid: u32) {
    let pid_str = pid.to_string();
    let _ = Command::new("/bin/kill")
        .args(["-TERM", &pid_str])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(450);
    while tokio::time::Instant::now() < deadline {
        let alive = Command::new("/bin/kill")
            .args(["-0", &pid_str])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|s| s.success());
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn kill_persisted_cloudflare(sidecar_path: Option<&Path>) {
    let Some(path) = sidecar_path else { return };
    let saved = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<QuickTunnelSidecar>(&raw).ok());
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_file_name(QUICK_TUNNEL_LOG));
    let _ = std::fs::remove_file(path.with_file_name(QUICK_TUNNEL_ERR));
    #[cfg(unix)]
    if let Some(saved) = saved {
        if saved.pid > 1
            && (is_tunnel_sidecar_pid(saved.pid).await || is_cloudflared_pid(saved.pid).await)
        {
            terminate_verified_pid(saved.pid).await;
        }
        if saved.cloudflared_pid > 1
            && saved.cloudflared_pid != saved.pid
            && is_cloudflared_pid(saved.cloudflared_pid).await
        {
            terminate_verified_pid(saved.cloudflared_pid).await;
        }
    }
}

#[cfg(unix)]
fn remove_sidecar_if_owned(sidecar_path: &Path, owner_pid: u32) {
    if let Ok(raw) = std::fs::read_to_string(sidecar_path)
        && let Ok(saved) = serde_json::from_str::<QuickTunnelSidecar>(&raw)
        && saved.pid == owner_pid
    {
        let _ = std::fs::remove_file(sidecar_path);
    }
}

#[cfg(unix)]
async fn sidecar_spawn_cloudflared_once(
    binary: &Path,
    bridge_port: u16,
    log_path: &Path,
) -> Result<(Child, String, String), (String, bool)> {
    let metrics_port = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| ("could not allocate metrics port".to_owned(), false))?
        .local_addr()
        .map_err(|_| ("could not read metrics port".to_owned(), false))?
        .port();
    let metrics_addr = format!("127.0.0.1:{metrics_port}");
    let origin = format!("http://127.0.0.1:{bridge_port}");
    let mut log_opts = std::fs::OpenOptions::new();
    log_opts.create(true).write(true).truncate(true);
    std::os::unix::fs::OpenOptionsExt::mode(&mut log_opts, 0o600);
    let log_file = log_opts
        .open(log_path)
        .map_err(|_| ("could not open cloudflared log".to_owned(), false))?;

    let mut cmd = Command::new(binary);
    cmd.args([
        "tunnel",
        "--config",
        "/dev/null",
        "--protocol",
        "http2",
        "--metrics",
        &metrics_addr,
        "--url",
        &origin,
        "--no-autoupdate",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::from(log_file))
    .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|_| ("could not start cloudflared".to_owned(), false))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut found_url: Option<(String, tokio::time::Instant)> = None;
    let mut transient_quick_id = false;

    loop {
        if let Ok(raw) = std::fs::read_to_string(log_path) {
            for line in raw.lines() {
                transient_quick_id |= line.contains("failed to parse quick Tunnel ID");
                if found_url.is_none()
                    && let Some(u) = quick_tunnel_url(line)
                {
                    found_url = Some((u, tokio::time::Instant::now()));
                }
                if let Some((ref u, _)) = found_url
                    && line.contains("Registered tunnel connection")
                {
                    return Ok((child, u.clone(), metrics_addr));
                }
            }
        }
        if let Ok(Some(_)) = child.try_wait() {
            let msg = if transient_quick_id {
                "Cloudflare quick tunnel rate-limited (try again in a few seconds or use Tailscale HTTPS)"
            } else {
                "cloudflared exited before publishing a URL"
            };
            return Err((msg.to_owned(), transient_quick_id));
        }
        if let Some((ref u, seen_at)) = found_url
            && seen_at.elapsed() >= Duration::from_secs(5)
        {
            return Ok((child, u.clone(), metrics_addr));
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill().await;
            return Err(("cloudflared did not publish a URL within 15 seconds".to_owned(), false));
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

#[cfg(unix)]
async fn forward_tcp_to_private_unix(
    tcp: &mut tokio::net::TcpStream,
    sock_path: &Path,
    expected_uid: u32,
) {
    use std::os::unix::fs::MetadataExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let valid_target = std::fs::symlink_metadata(sock_path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.uid() == expected_uid);
    if valid_target
        && let Ok(Ok(mut unix)) = timeout(
            Duration::from_secs(2),
            tokio::net::UnixStream::connect(sock_path),
        )
        .await
        && unix.peer_cred().is_ok_and(|c| c.uid() == expected_uid)
    {
        let _ = tokio::io::copy_bidirectional(tcp, &mut unix).await;
        return;
    }
    let mut scratch = [0u8; 1024];
    let _ = timeout(Duration::from_millis(100), tcp.read(&mut scratch)).await;
    let _ = tcp
        .write_all(
            b"HTTP/1.1 503 Service Unavailable\r\n\
              Content-Type: application/json\r\n\
              Content-Length: 31\r\n\
              Cache-Control: no-store\r\n\
              Connection: close\r\n\r\n\
              {\"error\":\"nocap_app_is_closed\"}",
        )
        .await;
    let _ = tcp.shutdown().await;
}

#[cfg(unix)]
async fn run_tunnel_sidecar_inner(
    cloudflared_bin: &Path,
    sock_path: &Path,
    sidecar_path: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let parent = sock_path
        .parent()
        .ok_or_else(|| "invalid remote socket path".to_owned())?;
    let expected_uid = std::fs::symlink_metadata(parent)
        .map_err(|_| "remote socket parent directory unavailable".to_owned())?
        .uid();

    // Hold this ephemeral loopback listener open for the entire life of `cloudflared`,
    // including while `nocap.app` is quit (`Cmd+Q`), so no other process on the Mac can
    // ever bind this port, and forward every stream exclusively to `remote.sock` (`0600`).
    let bridge_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| "could not allocate sidecar bridge port".to_owned())?;
    let bridge_port = bridge_listener
        .local_addr()
        .map_err(|_| "could not read sidecar bridge port".to_owned())?
        .port();

    let log_path = sidecar_path.with_file_name(QUICK_TUNNEL_LOG);
    let (mut child, url, metrics_addr) =
        match sidecar_spawn_cloudflared_once(cloudflared_bin, bridge_port, &log_path).await {
            Ok(ok) => Ok(ok),
            Err((_, true)) => {
                tokio::time::sleep(Duration::from_secs(2)).await;
                sidecar_spawn_cloudflared_once(cloudflared_bin, bridge_port, &log_path)
                    .await
                    .map_err(|(e, _)| e)
            }
            Err((e, false)) => Err(e),
        }?;

    let sidecar_pid = std::process::id();
    let record = QuickTunnelSidecar {
        pid: sidecar_pid,
        cloudflared_pid: child.id().unwrap_or(0),
        url,
        origin: format!("unix://{}", sock_path.display()),
        metrics_addr,
    };
    let json = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
    let tmp = sidecar_path.with_file_name(format!(".{QUICK_TUNNEL_SIDECAR}.tmp.{sidecar_pid}"));
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true).mode(0o600);
    match opts
        .open(&tmp)
        .and_then(|mut file| std::io::Write::write_all(&mut file, &json))
        .and_then(|()| std::fs::rename(&tmp, sidecar_path))
    {
        Ok(()) => {}
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            let _ = child.kill().await;
            return Err("could not persist quick tunnel metadata".into());
        }
    }

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|_| "could not install SIGTERM handler".to_owned())?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .map_err(|_| "could not install SIGINT handler".to_owned())?;
    let sock_target = sock_path.to_path_buf();

    loop {
        tokio::select! {
            accepted = bridge_listener.accept() => {
                match accepted {
                    Ok((mut tcp, _)) => {
                        let _ = tcp.set_nodelay(true);
                        let target = sock_target.clone();
                        tokio::spawn(async move {
                            forward_tcp_to_private_unix(&mut tcp, &target, expected_uid).await;
                        });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
            _ = child.wait() => {
                break;
            }
            _ = sigterm.recv() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                break;
            }
            _ = sigint.recv() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                break;
            }
        }
    }
    remove_sidecar_if_owned(sidecar_path, sidecar_pid);
    Ok(())
}

#[allow(dead_code)]
pub async fn run_tunnel_sidecar_cli(args: &[String]) {
    #[cfg(unix)]
    {
        if args.len() < 3 {
            eprintln!("expected: --tunnel-sidecar <cloudflared> <socket> <sidecar>");
            std::process::exit(2);
        }
        if let Err(err) = run_tunnel_sidecar_inner(
            Path::new(&args[0]),
            Path::new(&args[1]),
            Path::new(&args[2]),
        )
        .await
        {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        std::process::exit(2);
    }
}

#[cfg(unix)]
async fn start_or_adopt_cloudflare_unix(
    cloudflared_bin: &Path,
    sock_path: &Path,
    sidecar_path: &Path,
    sidecar_exe_override: Option<&Path>,
) -> Result<(CloudflareTunnel, String, bool), String> {
    let origin = format!("unix://{}", sock_path.display());
    if let Ok(raw) = std::fs::read_to_string(sidecar_path)
        && let Ok(saved) = serde_json::from_str::<QuickTunnelSidecar>(&raw)
        && saved.pid > 1
        && saved.origin == origin
        && quick_tunnel_url(&saved.url).is_some()
        && is_tunnel_sidecar_pid(saved.pid).await
        && probe_local_quicktunnel_metrics(&saved.metrics_addr, &saved.url).await
    {
        tracing::info!(
            "adopted running cloudflared unix-socket quick tunnel ({})",
            saved.url
        );
        return Ok((
            CloudflareTunnel::Detached {
                pid: saved.pid,
                url: saved.url.clone(),
                metrics_addr: saved.metrics_addr,
                sidecar: sidecar_path.to_path_buf(),
            },
            saved.url,
            true,
        ));
    }

    kill_persisted_cloudflare(Some(sidecar_path)).await;
    let sidecar_exe = match sidecar_exe_override {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe()
            .map_err(|_| "could not locate nocap executable for tunnel sidecar".to_owned())?,
    };
    let err_path = sidecar_path.with_file_name(QUICK_TUNNEL_ERR);
    let mut err_opts = std::fs::OpenOptions::new();
    err_opts.create(true).write(true).truncate(true);
    std::os::unix::fs::OpenOptionsExt::mode(&mut err_opts, 0o600);
    let err_file = err_opts
        .open(&err_path)
        .map_err(|_| "could not open tunnel sidecar log".to_owned())?;

    let mut cmd = Command::new(&sidecar_exe);
    cmd.arg("--tunnel-sidecar")
        .arg(cloudflared_bin)
        .arg(sock_path)
        .arg(sidecar_path)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err_file))
        .kill_on_drop(false);

    let mut child = cmd
        .spawn()
        .map_err(|_| "could not start cloudflared".to_owned())?;
    let sidecar_pid = child.id().unwrap_or(0);
    let log_path = sidecar_path.with_file_name(QUICK_TUNNEL_LOG);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(22);

    loop {
        if let Ok(raw) = std::fs::read_to_string(sidecar_path)
            && let Ok(saved) = serde_json::from_str::<QuickTunnelSidecar>(&raw)
            && saved.pid == sidecar_pid
            && quick_tunnel_url(&saved.url).is_some()
        {
            return Ok((
                CloudflareTunnel::Detached {
                    pid: sidecar_pid,
                    url: saved.url.clone(),
                    metrics_addr: saved.metrics_addr,
                    sidecar: sidecar_path.to_path_buf(),
                },
                saved.url,
                false,
            ));
        }
        if let Ok(Some(_)) = child.try_wait() {
            let err_text = std::fs::read_to_string(&err_path).unwrap_or_default();
            let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
            let combined = format!("{err_text}\n{log_text}");
            if combined.contains("rate-limited")
                || combined.contains("failed to parse quick Tunnel ID")
            {
                return Err(
                    "Cloudflare quick tunnel rate-limited (try again in a few seconds or use Tailscale HTTPS)"
                        .into(),
                );
            }
            if combined.contains("did not publish a URL within 15 seconds") {
                return Err("cloudflared did not publish a URL within 15 seconds".into());
            }
            if combined.contains("could not start cloudflared") {
                return Err("could not start cloudflared".into());
            }
            return Err("cloudflared exited before publishing a URL".into());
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
    Ephemeral(Child),
    #[cfg(unix)]
    Detached {
        pid: u32,
        url: String,
        metrics_addr: String,
        sidecar: PathBuf,
    },
}

#[derive(Default)]
enum ManagedTunnel {
    #[default]
    None,
    Cloudflare(CloudflareTunnel),
    Serve(ServeRoute),
}

impl Drop for ServeRoute {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let route = ServeRoute {
            binary: std::mem::take(&mut self.binary),
            host: std::mem::take(&mut self.host),
            origin: std::mem::take(&mut self.origin),
            generation: self.generation,
            armed: false,
        };
        // This runs wherever the owner is dropped, including on a runtime worker when a
        // start is cancelled. The CLI calls block, so they go to the blocking pool.
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(move || route.remove())),
            Err(_) => drop(route.remove()),
        }
    }
}

impl ManagedTunnel {
    #[cfg(unix)]
    async fn start_cloudflare_unix(
        sock_path: &Path,
        sidecar_path: &Path,
        sidecar_exe_override: Option<&Path>,
        cloudflared_override: Option<PathBuf>,
    ) -> Result<(Self, Option<String>, bool), String> {
        let binary = cloudflared_override
            .or_else(|| find_binary("cloudflared"))
            .ok_or("cloudflared is not installed")?;
        let (handle, url, adopted) =
            start_or_adopt_cloudflare_unix(&binary, sock_path, sidecar_path, sidecar_exe_override)
                .await?;
        Ok((Self::Cloudflare(handle), Some(url), adopted))
    }

    async fn start_tcp(
        mode: TunnelMode,
        port: u16,
        ts: Option<&TailscaleInfo>,
        sidecar_path: Option<&Path>,
        cloudflared_override: Option<PathBuf>,
    ) -> Result<(Self, Option<String>, bool), String> {
        let origin = format!("http://127.0.0.1:{port}");
        if mode != TunnelMode::Cloudflare {
            kill_persisted_cloudflare(sidecar_path).await;
        }
        match mode {
            TunnelMode::None => Ok((Self::None, None, false)),
            TunnelMode::Cloudflare => {
                let binary = cloudflared_override
                    .or_else(|| find_binary("cloudflared"))
                    .ok_or("cloudflared is not installed")?;
                let (child, url) = cloudflare(&binary, &origin).await?;
                Ok((
                    Self::Cloudflare(CloudflareTunnel::Ephemeral(child)),
                    Some(url),
                    false,
                ))
            }
            TunnelMode::TailscaleServe => {
                let binary = find_binary("tailscale").ok_or(TAILSCALE_NOT_INSTALLED)?;
                // At login the daemon may not be up yet: this one clears by itself.
                let ts = ts.ok_or(TAILSCALE_NOT_RUNNING)?;
                let dns = ts.dns_name.as_deref().ok_or(MAGICDNS_DISABLED)?;
                let url = format!("https://{dns}");
                let tunnel = Self::Serve(ServeRoute::start(binary, dns, origin).await?);
                Ok((tunnel, Some(url), false))
            }
        }
    }

    /// Resolves with the reason once the tunnel is gone for good. A Serve route is
    /// checked every 30 seconds, and at once when `check_now` fires, because nothing
    /// else reports an external `tailscale serve reset`.
    async fn exited(&mut self, check_now: &Notify) -> String {
        match self {
            Self::None => std::future::pending().await,
            Self::Cloudflare(CloudflareTunnel::Ephemeral(child)) => {
                let _ = child.wait().await;
                "cloudflared stopped unexpectedly".into()
            }
            #[cfg(unix)]
            Self::Cloudflare(CloudflareTunnel::Detached {
                pid,
                url,
                metrics_addr,
                sidecar,
            }) => {
                let mut misses = 0u32;
                loop {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    if is_tunnel_sidecar_pid(*pid).await
                        && probe_local_quicktunnel_metrics(metrics_addr, url).await
                    {
                        misses = 0;
                    } else {
                        misses += 1;
                        if misses >= 3 {
                            kill_persisted_cloudflare(Some(sidecar)).await;
                            return "cloudflared stopped unexpectedly".into();
                        }
                    }
                }
            }
            Self::Serve(route) => {
                let mut unanswered = 0;
                loop {
                    tokio::select! {
                        () = tokio::time::sleep(SERVE_HEALTH_INTERVAL) => {}
                        () = check_now.notified() => {}
                    }
                    let probe = route.probe();
                    match tokio::task::spawn_blocking(move || probe.heal()).await {
                        Ok(ServeHealth::Healthy) => unanswered = 0,
                        Ok(ServeHealth::Lost(reason)) => return reason,
                        Ok(ServeHealth::Unanswered) | Err(_) => {
                            unanswered += 1;
                            if unanswered >= SERVE_HEALTH_MAX_UNANSWERED {
                                return SERVE_UNREACHABLE.into();
                            }
                        }
                    }
                }
            }
        }
    }

    async fn stop(&mut self) -> Result<(), String> {
        match std::mem::take(self) {
            Self::None => Ok(()),
            Self::Cloudflare(CloudflareTunnel::Ephemeral(mut child)) => {
                if child.id().is_some() {
                    child
                        .kill()
                        .await
                        .map_err(|_| "could not stop cloudflared")?;
                }
                Ok(())
            }
            #[cfg(unix)]
            // Detached sidecars intentionally outlive nocap-server restarts; explicit user
            // disable tears them down via `kill_persisted_cloudflare`.
            Self::Cloudflare(CloudflareTunnel::Detached { .. }) => Ok(()),
            Self::Serve(route) => tokio::task::spawn_blocking(move || route.stop())
                .await
                .map_err(|_| "Tailscale Serve cleanup failed")?,
        }
    }
}

/// Wake-ups between the gateway, its running listener and the supervisor.
#[derive(Default)]
struct Signals {
    /// Ask a running Serve tunnel to verify its route now.
    check_tunnel: Notify,
    /// The listener has gone down, for whatever reason.
    stopped: Notify,
}

struct Running {
    cloudflare_url: Option<String>,
    shutdown: watch::Sender<bool>,
    server: JoinHandle<()>,
}

impl Running {
    fn spawn(
        server: impl Future<Output = std::io::Result<()>> + Send + 'static,
        shutdown: watch::Sender<bool>,
        mut tunnel: ManagedTunnel,
        status: Arc<Mutex<RemoteStatus>>,
        auth: RemoteAuthStore,
        signals: Arc<Signals>,
    ) -> Self {
        let signal = shutdown.clone();
        let mut shutdown_requested = shutdown.subscribe();
        let server = tokio::spawn(async move {
            tokio::pin!(server);
            let (finished, error) = tokio::select! {
                result = &mut server => (
                    true,
                    result.err().map(|_| "remote listener stopped unexpectedly".to_owned()),
                ),
                reason = tunnel.exited(&signals.check_tunnel) => (false, Some(reason)),
                _ = shutdown_requested.wait_for(|stop| *stop) => (false, None),
            };
            drop(shutdown_requested);
            signal.send_replace(true);
            auth.clear_invites();
            let cleanup_error = tunnel.stop().await.err();
            if !finished {
                let _ = server.await;
            }
            // Upgraded sockets run outside the HTTP server task.
            signal.closed().await;
            {
                let mut status = status.lock().unwrap();
                status.enabled = false;
                status.listening = false;
                if status.bind_address.starts_with("unix:") {
                    status.bind_address = Ipv4Addr::LOCALHOST.to_string();
                }
                status.suggested_endpoint = None;
                status.tunnel_mode = None;
                status.tunnel_url = None;
                status.last_error = cleanup_error.or(error);
            }
            // Lets the supervisor restart a gateway that went down by itself right away.
            signals.stopped.notify_one();
        });
        Self { shutdown, server, cloudflare_url: None }
    }
}

pub struct RemoteGateway {
    pub auth: RemoteAuthStore,
    /// Serializes settings writes and invalidates enables still probing when disabled.
    pub(crate) disable_generation: AsyncMutex<u64>,
    status: Arc<Mutex<RemoteStatus>>,
    /// Serializes discovery and dates the last probe, including a miss.
    tailscale_checked: Arc<AsyncMutex<Option<tokio::time::Instant>>>,
    #[cfg(test)]
    tailscale_binary: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) sidecar_binary: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) cloudflared_binary: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) skip_external_cloudflare_probe: bool,
    /// Why paired devices are not being saved. It outlives listener restarts.
    storage_error: Mutex<Option<String>>,
    running: AsyncMutex<Option<Running>>,
    signals: Arc<Signals>,
}

impl Default for RemoteGateway {
    fn default() -> Self {
        Self::new(RemoteAuthStore::new())
    }
}

impl RemoteGateway {
    pub fn new(auth: RemoteAuthStore) -> Self {
        Self {
            auth,
            disable_generation: AsyncMutex::new(0),
            status: Arc::new(Mutex::new(RemoteStatus {
                enabled: false,
                listening: false,
                port: 4748,
                bind_address: Ipv4Addr::LOCALHOST.to_string(),
                tailscale_ip: None,
                tailscale_dns: None,
                suggested_endpoint: None,
                tunnel_url: None,
                tunnel_mode: None,
                cloudflared_installed: false,
                devices: Vec::new(),
                last_error: None,
            })),
            tailscale_checked: Arc::default(),
            #[cfg(test)]
            tailscale_binary: None,
            #[cfg(test)]
            sidecar_binary: None,
            #[cfg(test)]
            cloudflared_binary: None,
            #[cfg(test)]
            skip_external_cloudflare_probe: false,
            storage_error: Mutex::new(None),
            running: AsyncMutex::new(None),
            signals: Arc::default(),
        }
    }

    fn skip_cloudflare_probe(&self) -> bool {
        #[cfg(not(test))]
        { false }
        #[cfg(test)]
        { self.skip_external_cloudflare_probe }
    }

    fn sidecar_exe_override(&self) -> Option<&Path> {
        #[cfg(not(test))]
        { None }
        #[cfg(test)]
        { self.sidecar_binary.as_deref() }
    }

    fn cloudflared_bin_override(&self) -> Option<PathBuf> {
        #[cfg(not(test))]
        { None }
        #[cfg(test)]
        { self.cloudflared_binary.clone() }
    }

    /// Whether the listener is up. It turns false when the user disables the gateway
    /// and also when the listener or its tunnel dies.
    pub fn is_enabled(&self) -> bool {
        self.status.lock().unwrap().enabled
    }

    /// Whether the supervisor should reconcile the gateway: either it is down or a running
    /// Cloudflare quick tunnel has not yet passed its readiness check and needs re-probing.
    pub fn needs_attention(&self) -> bool {
        let status = self.status.lock().unwrap();
        !status.enabled
            || (status.tunnel_mode.as_deref() == Some("cloudflare") && status.tunnel_url.is_none())
    }

    /// Re-probe a running Cloudflare quick tunnel if its public URL is not yet marked ready.
    /// Drops the `running` lock before network I/O so `stop()` cancels the probe immediately.
    pub async fn ensure_tunnel_ready(&self) -> Result<RemoteStatus, String> {
        let probe = {
            let running = self.running.lock().await;
            let Some(active) = running.as_ref().filter(|r| !*r.shutdown.borrow()) else {
                return Err("remote listener is disabled".into());
            };
            active
                .cloudflare_url
                .clone()
                .filter(|_| self.status.lock().unwrap().tunnel_url.is_none())
                .map(|url| (url, active.shutdown.subscribe()))
        };
        if let Some((url, stopped)) = probe {
            self.probe_cloudflare_cancellable(&url, CLOUDFLARE_REPROBE_MAX_WAIT, stopped)
                .await?;
        }
        Ok(self.status())
    }

    /// Bring the gateway up as the saved settings describe, unless they say it is off
    /// or it is up already. A live Tailscale Serve route is verified now instead of at
    /// its next poll, which is what a Mac waking from sleep needs.
    pub async fn ensure(
        &self,
        config: &RemoteConfig,
        bridge: Arc<dyn RemoteBridge>,
    ) -> Result<RemoteStatus, String> {
        if !config.enabled {
            return Ok(self.status());
        }
        self.signals.check_tunnel.notify_one();
        if let Some(status) = self.check_running_tunnel().await? {
            return Ok(status);
        }
        let mode = config.tunnel_mode()?;
        match self
            .start_with_tunnel(config.bind_addr.clone(), config.port, bridge, mode)
            .await
        {
            // Another caller (the supervisor, the pairing window) started it first.
            Err(e) if e == "remote listener already running" => {
                self.check_running_tunnel().await?.ok_or(e)
            }
            Ok(status) if mode == TunnelMode::Cloudflare && status.tunnel_url.is_none() => {
                Err(status.last_error.unwrap_or_else(|| TUNNEL_NOT_READY.into()))
            }
            result => result,
        }
    }

    async fn check_running_tunnel(&self) -> Result<Option<RemoteStatus>, String> {
        let probe = {
            let running = self.running.lock().await;
            let Some(active) = running.as_ref().filter(|r| !*r.shutdown.borrow()) else {
                return Ok(None);
            };
            // Once a quick tunnel URL has been verified ready, never wipe it on a transient
            // Wi-Fi reconnect after Mac sleep/wake; local `exited()` monitors process liveness.
            active
                .cloudflare_url
                .clone()
                .filter(|_| self.status.lock().unwrap().tunnel_url.is_none())
                .map(|url| (url, active.shutdown.subscribe()))
        };
        if let Some((url, stopped)) = probe {
            self.probe_cloudflare_cancellable(&url, CLOUDFLARE_READY_MAX_WAIT, stopped)
                .await?;
        }
        Ok(Some(self.status()))
    }

    /// Report that the grants file could not be loaded, so `auth` is an empty store
    /// that forgets new pairings on restart. `status()` shows it until it is fixed.
    pub fn set_storage_error(&self, message: String) {
        *self.storage_error.lock().unwrap() = Some(message);
    }

    fn tailscale_binary(&self) -> Option<PathBuf> {
        #[cfg(not(test))]
        { find_binary("tailscale") }
        #[cfg(test)]
        { self.tailscale_binary.clone() }
    }

    async fn refresh_tailscale(status: &Mutex<RemoteStatus>, binary: Option<PathBuf>) -> Option<TailscaleInfo> {
        let info = detect_tailscale(binary).await;
        let mut status = status.lock().unwrap();
        status.tailscale_ip = info.as_ref().map(|ts| ts.ipv4.to_string());
        status.tailscale_dns = info.as_ref().and_then(|ts| ts.dns_name.clone());
        info
    }

    pub fn status(&self) -> RemoteStatus {
        if let Ok(mut checked) = self.tailscale_checked.clone().try_lock_owned()
            && checked.is_none_or(|at| at.elapsed() >= TAILSCALE_STATUS_TTL)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let status = self.status.clone();
            let binary = self.tailscale_binary();
            runtime.spawn(async move {
                Self::refresh_tailscale(&status, binary).await;
                *checked = Some(tokio::time::Instant::now());
            });
        }
        let mut status = self.status.lock().unwrap().clone();
        if !status.enabled && status.suggested_endpoint.is_none() {
            status.suggested_endpoint = status.tailscale_dns.as_ref()
                .map(|dns| format!("https://{dns}"))
                .or_else(|| status.tailscale_ip.as_ref().map(|ip| format!("http://{ip}:{}", status.port)));
        }
        status.cloudflared_installed = find_binary("cloudflared").is_some();
        status.devices = self.auth.devices();
        if status.last_error.is_none() {
            status.last_error = self.storage_error.lock().unwrap().clone();
        }
        status
    }

    pub async fn start(
        &self,
        bind_addr: String,
        port: u16,
        bridge: Arc<dyn RemoteBridge>,
    ) -> Result<RemoteStatus, String> {
        self.start_with_tunnel(bind_addr, port, bridge, TunnelMode::None)
            .await
    }

    pub async fn start_with_tunnel(
        &self,
        bind_addr: String,
        port: u16,
        bridge: Arc<dyn RemoteBridge>,
        mode: TunnelMode,
    ) -> Result<RemoteStatus, String> {
        let mut running = self.running.lock().await;
        if let Some(active) = running.as_mut() {
            if !active.server.is_finished() && !*active.shutdown.borrow() {
                return Err("remote listener already running".into());
            }
            // A listener that is winding down still holds its port and tunnel.
            let _ = (&mut active.server).await;
            *running = None;
        }
        let fail = |message: &str| {
            self.status.lock().unwrap().last_error = Some(message.to_owned());
            message.to_owned()
        };
        let ip: IpAddr = bind_addr
            .parse()
            .map_err(|_| fail("expected a bind IP address"))?;
        if ip.is_unspecified() || port == 4747 {
            return Err(fail("unsupported remote listener address or port"));
        }
        if mode != TunnelMode::None && ip != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return Err(fail("managed tunnels require a 127.0.0.1 listener"));
        }
        // Bind authorization and Serve setup always use a fresh local address.
        let tailscale = {
            let mut checked = self.tailscale_checked.lock().await;
            let info = Self::refresh_tailscale(&self.status, self.tailscale_binary()).await;
            *checked = Some(tokio::time::Instant::now());
            info
        };
        // This server speaks HTTP. Off-tailnet TLS terminates at a trusted
        // loopback reverse proxy. Direct HTTP is confined to the tailnet.
        if !ip.is_loopback()
            && !tailscale
                .as_ref()
                .is_some_and(|ts| ip == IpAddr::V4(ts.ipv4))
        {
            return Err(fail("bind to loopback or the local Tailscale address"));
        }
        let sidecar = self.auth.sidecar_path(QUICK_TUNNEL_SIDECAR);
        let (shutdown, mut stopped) = watch::channel(false);
        let proxied = match mode {
            TunnelMode::None => router::ProxiedBy::Direct,
            TunnelMode::Cloudflare => router::ProxiedBy::Cloudflare,
            TunnelMode::TailscaleServe => router::ProxiedBy::TailscaleServe,
        };
        let router = build_remote_router(self.auth.clone(), bridge)
            .layer(Extension(stopped.clone()))
            .layer(Extension(proxied));

        #[cfg(unix)]
        if mode == TunnelMode::Cloudflare
            && let Some(ref sidecar_path) = sidecar
        {
            let (sock_path, owner_uid) = resolve_private_socket_path(sidecar_path)
                .map_err(|_| fail("remote unix socket directory unavailable"))?;
            let unix_listener =
                PrivateUnixListener::bind(&sock_path, owner_uid).map_err(|err| fail(&err))?;
            let (tunnel, tunnel_url, adopted_cloudflare) = ManagedTunnel::start_cloudflare_unix(
                &sock_path,
                sidecar_path,
                self.sidecar_exe_override(),
                self.cloudflared_bin_override(),
            )
            .await
            .map_err(|err| fail(&err))?;
            let already_ready = adopted_cloudflare || self.skip_cloudflare_probe();
            let cloudflare_probe_url = tunnel_url.clone();
            {
                let mut status = self.status.lock().unwrap();
                status.enabled = true;
                status.listening = true;
                status.port = port;
                status.bind_address = format!("unix:{REMOTE_UNIX_SOCKET_NAME}");
                status.tunnel_url = tunnel_url.clone().filter(|_| already_ready);
                status.tunnel_mode = Some(mode.name().into());
                status.suggested_endpoint = status.tunnel_url.clone();
                status.last_error = cloudflare_probe_url
                    .as_ref()
                    .filter(|_| !already_ready)
                    .map(|_| TUNNEL_NOT_READY.to_owned());
            }
            let unix_router = router.layer(Extension(axum::extract::ConnectInfo(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            )));
            let server = std::future::IntoFuture::into_future(
                axum::serve(unix_listener, unix_router).with_graceful_shutdown(async move {
                    let _ = stopped.wait_for(|v| *v).await;
                }),
            );
            let mut active = Running::spawn(
                server,
                shutdown,
                tunnel,
                self.status.clone(),
                self.auth.clone(),
                self.signals.clone(),
            );
            let probe_shutdown = active.shutdown.subscribe();
            active.cloudflare_url = cloudflare_probe_url.clone();
            *running = Some(active);
            drop(running);
            if !already_ready
                && let Some(url) = cloudflare_probe_url
            {
                let _ = self
                    .probe_cloudflare_cancellable(&url, CLOUDFLARE_READY_MAX_WAIT, probe_shutdown)
                    .await;
            }
            return Ok(self.status());
        }

        let listener = TcpListener::bind(SocketAddr::new(ip, port))
            .await
            .map_err(|_| fail("remote listener bind failed"))?;
        let addr = listener
            .local_addr()
            .map_err(|_| fail("remote listener address unavailable"))?;
        let (tunnel, tunnel_url, adopted_cloudflare) = ManagedTunnel::start_tcp(
            mode,
            addr.port(),
            tailscale.as_ref(),
            sidecar.as_deref(),
            self.cloudflared_bin_override(),
        )
        .await
        .map_err(|err| fail(&err))?;
        let cloudflare_probe_url = (mode == TunnelMode::Cloudflare)
            .then(|| tunnel_url.clone())
            .flatten();
        {
            let mut status = self.status.lock().unwrap();
            status.enabled = true;
            status.listening = true;
            status.port = addr.port();
            status.bind_address = ip.to_string();
            status.tunnel_url = tunnel_url
                .clone()
                .filter(|_| mode != TunnelMode::Cloudflare || adopted_cloudflare);
            status.tunnel_mode = Some(mode.name().into());
            status.suggested_endpoint = status.tunnel_url.clone().or_else(|| {
                (mode == TunnelMode::None && !ip.is_loopback()).then(|| format!("http://{addr}"))
            });
            status.last_error = cloudflare_probe_url
                .as_ref()
                .filter(|_| !adopted_cloudflare)
                .map(|_| TUNNEL_NOT_READY.to_owned());
        }
        let server = std::future::IntoFuture::into_future(
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = stopped.wait_for(|v| *v).await;
            }),
        );
        let mut active = Running::spawn(
            server,
            shutdown,
            tunnel,
            self.status.clone(),
            self.auth.clone(),
            self.signals.clone(),
        );
        let probe_shutdown = active.shutdown.subscribe();
        active.cloudflare_url = cloudflare_probe_url.clone();
        *running = Some(active);
        // Release the running lock before network probing so `stop()` can cancel immediately.
        drop(running);
        if !adopted_cloudflare
            && let Some(url) = cloudflare_probe_url
        {
            let _ = self
                .probe_cloudflare_cancellable(&url, CLOUDFLARE_READY_MAX_WAIT, probe_shutdown)
                .await;
        }
        Ok(self.status())
    }

    async fn probe_cloudflare_cancellable(
        &self,
        url: &str,
        max_wait: Duration,
        mut stopped: watch::Receiver<bool>,
    ) -> Result<(), String> {
        let ready = tokio::select! {
            _ = stopped.wait_for(|v| *v) => return Err("remote listener is disabled".into()),
            ready = wait_for_tunnel_ready(url, max_wait, CLOUDFLARE_READY_POLL_INTERVAL) => ready,
        };
        self.record_cloudflare_readiness(url, ready)
    }

    fn record_cloudflare_readiness(&self, url: &str, ready: bool) -> Result<(), String> {
        let mut status = self.status.lock().unwrap();
        if !status.enabled {
            return Err("remote listener is disabled".into());
        }
        status.tunnel_url = ready.then(|| url.to_owned());
        status.suggested_endpoint = status.tunnel_url.clone();
        status.last_error = (!ready).then(|| TUNNEL_NOT_READY.to_owned());
        if ready { Ok(()) } else { Err(TUNNEL_NOT_READY.into()) }
    }

    pub async fn create_pairing(
        &self,
        endpoint: &str,
        allow_loopback: bool,
        ttl: u64,
        write: bool,
        approvals: bool,
    ) -> Result<chat_protocol::RemotePairingInvite, String> {
        let running = self.running.lock().await;
        if !running
            .as_ref()
            .is_some_and(|r| !r.server.is_finished() && !*r.shutdown.borrow())
        {
            return Err("remote listener is disabled".into());
        }
        let url = url::Url::parse(endpoint).map_err(|_| "invalid pairing endpoint")?;
        if !matches!(url.scheme(), "https" | "http")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("invalid pairing endpoint".into());
        }
        let loopback = match url.host() {
            Some(url::Host::Domain(host)) => host.trim_end_matches('.') == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => {
                ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
            }
            None => false,
        };
        if loopback && !allow_loopback {
            return Err("loopback pairing requires allow_loopback".into());
        }
        Ok(self.auth.create_invite(endpoint, ttl, write, approvals))
    }

    pub async fn stop(&self) -> RemoteStatus {
        self.stop_after(|| {}).await
    }

    /// Graceful process-exit shutdown (`Cmd+Q` / app update `SIGTERM`): closes the in-process
    /// listener and unlinks `remote.sock`, while keeping a detached Cloudflare quick-tunnel
    /// sidecar alive so the next launch adopts the exact same `*.trycloudflare.com` URL.
    pub async fn shutdown_for_process_exit(&self) -> RemoteStatus {
        self.stop_with_options(|| {}, false).await
    }

    pub(crate) async fn stop_after(&self, before_stop: impl FnOnce()) -> RemoteStatus {
        self.stop_with_options(before_stop, true).await
    }

    async fn stop_with_options(
        &self,
        before_stop: impl FnOnce(),
        kill_detached_sidecar: bool,
    ) -> RemoteStatus {
        let mut generation = self.disable_generation.lock().await;
        *generation += 1;
        before_stop();
        let mut running = self.running.lock().await;
        self.auth.clear_invites();
        if let Some(active) = running.as_mut() {
            active.shutdown.send_replace(true);
            let _ = (&mut active.server).await;
        }
        *running = None;
        if kill_detached_sidecar {
            let sidecar = self.auth.sidecar_path(QUICK_TUNNEL_SIDECAR);
            kill_persisted_cloudflare(sidecar.as_deref()).await;
        }
        self.status()
    }
}

impl Drop for RemoteGateway {
    fn drop(&mut self) {
        if let Some(active) = self.running.get_mut().take() {
            active.shutdown.send_replace(true);
            active.server.abort();
        }
    }
}

#[cfg(test)]
mod tunnel_tests {
    use super::*;

    #[test]
    fn tunnel_modes_and_quick_urls() {
        for mode in ["none", "cloudflare", "tailscale_serve"] {
            assert_eq!(TunnelMode::parse(mode).unwrap().name(), mode);
        }
        assert!(TunnelMode::parse("public").is_err());
        let url = "https://a-1-test.trycloudflare.com";
        assert_eq!(
            quick_tunnel_url(&format!("INF | {url} |")).as_deref(),
            Some(url)
        );
        for word in [
            "http://abc.trycloudflare.com",
            "https://.trycloudflare.com",
            "https://-abc.trycloudflare.com",
            "https://abc.trycloudflare.com.evil",
            "https://user@abc.trycloudflare.com",
            "https://x.y.trycloudflare.com",
        ] {
            assert!(quick_tunnel_url(word).is_none());
        }
    }

    #[tokio::test]
    async fn blocked_doh_reaches_system_dns_within_the_probe_budget() {
        use reqwest::dns::{Name, Resolve, Resolving};
        use tokio::sync::mpsc;
        struct BlockedDns {
            lookups: mpsc::UnboundedSender<String>,
            hang: bool,
        }
        impl Resolve for BlockedDns {
            fn resolve(&self, name: Name) -> Resolving {
                let _ = self.lookups.send(name.as_str().to_owned());
                if self.hang {
                    Box::pin(std::future::pending())
                } else {
                    Box::pin(async { Err("synthetic DNS failure".into()) })
                }
            }
        }
        for hang in [false, true] {
            let (lookups, mut received) = mpsc::unbounded_channel();
            let client = reqwest::Client::builder()
                .no_proxy()
                .dns_resolver(Arc::new(BlockedDns { lookups, hang }))
                .build()
                .unwrap();
            // With hanging DoH this leaves 100ms to resolve before the six-second reserve.
            let budget = if hang {
                Duration::from_millis(6100)
            } else {
                Duration::from_secs(25)
            };
            let probe = probe_tunnel(
                &client,
                "https://fixture.trycloudflare.com",
                budget,
                Duration::from_millis(5),
            );
            let observed = async {
                let mut resolvers = Vec::new();
                while let Some(name) = received.recv().await {
                    if name == "fixture.trycloudflare.com" {
                        break;
                    }
                    resolvers.push(name);
                }
                resolvers
            };
            tokio::select! {
                result = timeout(Duration::from_secs(2), observed) => {
                    let names = result.expect("OS resolver was never tried");
                    if hang {
                        assert_eq!(names, ["cloudflare-dns.com"]);
                    } else {
                        assert_eq!(names, ["cloudflare-dns.com", "dns.google", "cloudflare-dns.com", "dns.google"]);
                    }
                }
                _ = probe => panic!("probe ended before DNS fallback"),
            }
        }
    }

    #[tokio::test]
    async fn cloudflare_startup_deadline_preserves_the_published_url() {
        use tokio::io::AsyncWriteExt;
        let (mut writer, reader) = tokio::io::duplex(128);
        let mut log = BufReader::new(reader);
        let budget = Duration::from_millis(30);
        assert!(read_cloudflare_url(&mut log, budget).await.is_err());
        writer
            .write_all(b"INF https://fixture.trycloudflare.com\n")
            .await
            .unwrap();
        assert_eq!(
            read_cloudflare_url(&mut log, budget).await.unwrap(),
            "https://fixture.trycloudflare.com"
        );
    }

    #[test]
    fn cloudflare_readiness_tracks_origin_recovery_and_loss() {
        let gateway = RemoteGateway::default();
        let url = "https://fixture.invalid";
        gateway.status.lock().unwrap().enabled = true;
        for ready in [false, true, false] {
            assert_eq!(gateway.record_cloudflare_readiness(url, ready).is_ok(), ready);
            let status = gateway.status();
            assert_eq!(status.tunnel_url.as_deref(), ready.then_some(url));
            assert_eq!(status.suggested_endpoint, status.tunnel_url);
            assert_eq!(status.last_error.as_deref(), (!ready).then_some(TUNNEL_NOT_READY));
        }
        assert!(!is_tunnel_origin_ready(reqwest::StatusCode::NOT_FOUND));
        assert!(is_tunnel_origin_ready(reqwest::StatusCode::UNAUTHORIZED));
    }

    #[cfg(unix)]
    mod lifecycle {
        use super::*;
        use std::{fs, os::unix::fs::PermissionsExt};

        struct FakeCli(PathBuf);

        impl FakeCli {
            fn new(script: &str) -> Self {
                let dir =
                    std::env::temp_dir().join(format!("nocap-tunnel-{}", uuid::Uuid::new_v4()));
                fs::create_dir(&dir).unwrap();
                let path = dir.join("cli");
                // The script is written by a child process. Were this process to hold it
                // open for writing, a CLI another test starts at that moment would inherit
                // the descriptor and running the script could fail as "text file busy".
                let mut writer = std::process::Command::new("/bin/sh")
                    .args(["-c", r#"cat > "$0""#])
                    .arg(&path)
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = writer.stdin.take().unwrap();
                std::io::Write::write_all(
                    &mut stdin,
                    format!("#!/bin/sh\nset -eu\n{script}\n").as_bytes(),
                )
                .unwrap();
                drop(stdin);
                assert!(writer.wait().unwrap().success());
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                Self(path)
            }
        }

        impl Drop for FakeCli {
            fn drop(&mut self) {
                fs::remove_dir_all(self.0.parent().unwrap()).unwrap();
            }
        }

        /// Serve routes share one process-wide generation, as they share tailscaled's
        /// one listener. Tests that start a route take turns, or one test's route would
        /// supersede another's mid-assertion.
        static SERVE_ROUTES: AsyncMutex<()> = AsyncMutex::const_new(());

        #[tokio::test]
        async fn status_caches_tailscale_misses_and_refreshes_magicdns_after_expiry() {
            let cli = FakeCli::new(r#"
                cd "${0%/*}"
                case "$1" in
                  ip) echo probe >> calls; cat ip ;;
                  status) cat status ;;
                esac
            "#);
            let dir = cli.0.parent().unwrap();
            let mut gateway = RemoteGateway::default();
            gateway.tailscale_binary = Some(cli.0.clone());
            let poll = async || {
                gateway.status();
                // Discovery holds this lock until both subprocesses have exited.
                drop(gateway.tailscale_checked.lock().await);
                gateway.status()
            };
            let expire = async || {
                *gateway.tailscale_checked.lock().await =
                    Some(tokio::time::Instant::now() - TAILSCALE_STATUS_TTL);
            };
            assert!(poll().await.tailscale_ip.is_none());
            fs::write(dir.join("ip"), "100.64.1.2").unwrap();
            fs::write(dir.join("status"), r#"{"Self":{}}"#).unwrap();
            assert!(poll().await.tailscale_ip.is_none());
            assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "probe\n");
            expire().await;
            let status = poll().await;
            assert_eq!(status.tailscale_ip.as_deref(), Some("100.64.1.2"));
            assert!(status.tailscale_dns.is_none());
            fs::write(dir.join("status"), r#"{"Self":{"DNSName":"mac.test."}}"#).unwrap();
            expire().await;
            assert_eq!(poll().await.suggested_endpoint.as_deref(), Some("https://mac.test"));
            fs::remove_file(dir.join("ip")).unwrap();
            expire().await;
            let status = poll().await;
            assert!(status.tailscale_ip.is_none() && status.suggested_endpoint.is_none());
        }

        #[tokio::test]
        async fn cloudflared_is_reaped_on_stop_and_drop() {
            let cli = FakeCli::new(
                r#"
                test "$*" = 'tunnel --config /dev/null --url http://127.0.0.1:54321 --no-autoupdate'
                echo 'INF | https://unit-test.trycloudflare.com |' >&2
                echo 'INF Registered tunnel connection connIndex=0' >&2
                exec sleep 60
            "#,
            );
            for explicit_stop in [true, false] {
                let (child, url) = cloudflare(&cli.0, "http://127.0.0.1:54321").await.unwrap();
                assert_eq!(url, "https://unit-test.trycloudflare.com");
                let pid = child.id().unwrap().to_string();
                let mut gateway = RemoteGateway::default();
                let (shutdown, mut stopped) = watch::channel(false);
                let server = async move {
                    let _ = stopped.wait_for(|stop| *stop).await;
                    Ok(())
                };
                *gateway.running.get_mut() = Some(Running::spawn(
                    server,
                    shutdown,
                    ManagedTunnel::Cloudflare(CloudflareTunnel::Ephemeral(child)),
                    gateway.status.clone(),
                    gateway.auth.clone(),
                    gateway.signals.clone(),
                ));
                if explicit_stop {
                    timeout(Duration::from_secs(3), gateway.stop())
                        .await
                        .expect("gateway stop hung");
                }
                drop(gateway);
                timeout(Duration::from_secs(3), async {
                    while Command::new("/bin/kill")
                        .args(["-0", &pid])
                        .stderr(Stdio::null())
                        .status()
                        .await
                        .unwrap()
                        .success()
                    {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                })
                .await
                .expect("cloudflared survived teardown");
            }
        }

        #[tokio::test]
        async fn serve_preserves_existing_routes_and_cleans_up_its_own() {
            let _serial = SERVE_ROUTES.lock().await;
            let cli = FakeCli::new(
                r#"
                cd "${0%/*}"
                echo "$*" >> calls
                case "$*" in
                  'serve status --json') if test -f config; then cat config; else echo '{}'; fi ;;
                  'serve --bg http://127.0.0.1:54321')
                    echo '{"TCP":{"443":{"HTTPS":true}},"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:54321"}}}}}' > config ;;
                  'serve --https=443 --set-path=/ off') rm config ;;
                  *) exit 2 ;;
                esac
            "#,
            );
            let config = cli.0.with_file_name("config");
            let calls = cli.0.with_file_name("calls");
            let serve = |origin: &str| ServeRoute::start(cli.0.clone(), "host.test", origin.into());
            let start = || serve("http://127.0.0.1:54321");
            // A dropped route cleans up on the blocking pool.
            let removed = || async {
                timeout(Duration::from_secs(3), async {
                    while config.exists() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("the route survived its owner");
            };
            for explicit_stop in [true, false] {
                let mut tunnel = ManagedTunnel::Serve(start().await.unwrap());
                let saved = fs::read(&config).unwrap();
                // Somebody else's use of port 443 is never taken over.
                assert!(serve("http://127.0.0.1:6000").await.is_err());
                assert_eq!(fs::read(&config).unwrap(), saved);
                if explicit_stop {
                    tunnel.stop().await.unwrap();
                    assert!(!config.exists());
                }
                drop(tunnel);
                removed().await;
            }

            // A crash left our own route behind: adopt it without publishing again.
            let orphan = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:54321"}}}}}"#;
            fs::write(&config, orphan).unwrap();
            fs::remove_file(&calls).unwrap();
            let adopted = start().await.unwrap();
            assert!(!fs::read_to_string(&calls).unwrap().contains("--bg"));
            assert_eq!(fs::read_to_string(&config).unwrap(), orphan);
            let current = start().await.unwrap();
            // Finish the older generation's cleanup after the next adoption.
            tokio::task::spawn_blocking(move || adopted.stop())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(fs::read_to_string(&config).unwrap(), orphan);
            drop(current);
            removed().await;

            // The same route opened to the internet is not ours to adopt.
            let funnel = orphan.replacen('{', r#"{"AllowFunnel":{"host.test:443":true},"#, 1);
            fs::write(&config, &funnel).unwrap();
            assert!(start().await.is_err());
            assert_eq!(fs::read_to_string(&config).unwrap(), funnel);
            fs::remove_file(&config).unwrap();

            let route = start().await.unwrap();
            let replacement =
                r#"{"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:6000"}}}}}"#;
            fs::write(&config, replacement).unwrap();
            fs::remove_file(&calls).unwrap();
            drop(route);
            // The dropped route inspects the configuration, sees another owner and leaves it.
            timeout(Duration::from_secs(3), async {
                while !calls.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the dropped route never inspected the configuration");
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(fs::read_to_string(&calls).unwrap(), "serve status --json\n");
            assert_eq!(fs::read_to_string(config).unwrap(), replacement);
        }

        #[tokio::test]
        async fn a_lost_serve_route_is_published_again_but_never_over_another_owner() {
            let _serial = SERVE_ROUTES.lock().await;
            let cli = FakeCli::new(
                r#"
                cd "${0%/*}"
                echo "$*" >> calls
                case "$*" in
                  'serve status --json') if test -f config; then cat config; else echo '{}'; fi ;;
                  'serve --bg http://127.0.0.1:54321')
                    echo '{"TCP":{"443":{"HTTPS":true}},"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:54321"}}}}}' > config ;;
                  'serve --https=443 --set-path=/ off') rm config ;;
                  *) exit 2 ;;
                esac
            "#,
            );
            let config = cli.0.with_file_name("config");
            let calls = cli.0.with_file_name("calls");
            let published = || {
                fs::read_to_string(&calls)
                    .unwrap_or_default()
                    .lines()
                    .filter(|call| call.starts_with("serve --bg"))
                    .count()
            };
            let route = ServeRoute::start(cli.0.clone(), "host.test", "http://127.0.0.1:54321".into())
                .await
                .unwrap();
            let check_now = Arc::new(Notify::new());
            let mut tunnel = ManagedTunnel::Serve(route);
            let watching = check_now.clone();
            let watcher = tokio::spawn(async move {
                let reason = tunnel.exited(&watching).await;
                (tunnel, reason)
            });

            // A healthy route is left exactly as it is.
            check_now.notify_one();
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(published(), 1);
            assert!(!watcher.is_finished());

            // An external `tailscale serve reset` drops it: the next check publishes again.
            fs::remove_file(&config).unwrap();
            check_now.notify_one();
            timeout(Duration::from_secs(3), async {
                while published() < 2 || !config.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the lost route was never published again");
            assert!(!watcher.is_finished());

            // Somebody else took port 443 meanwhile: report it and leave their route alone.
            let other =
                r#"{"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:6000"}}}}}"#;
            fs::write(&config, other).unwrap();
            check_now.notify_one();
            let (tunnel, reason) = timeout(Duration::from_secs(3), watcher)
                .await
                .expect("the takeover was never noticed")
                .unwrap();
            assert_eq!(reason, SERVE_PORT_IN_USE);
            assert_eq!(published(), 2);
            drop(tunnel);
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(fs::read_to_string(&config).unwrap(), other);
        }

        #[tokio::test]
        async fn serve_failures_name_what_the_user_has_to_fix() {
            assert_eq!(
                serve_failure(b"Serve is not enabled on your tailnet.\nTo enable, visit:\n"),
                SERVE_HTTPS_DISABLED
            );
            assert_eq!(
                serve_failure(b"error: foreground listener already exists for port 443"),
                SERVE_PORT_IN_USE
            );
            assert_eq!(serve_failure(b"Logged out."), TAILSCALE_NOT_RUNNING);
            assert_eq!(serve_failure(b"exit status 1"), SERVE_FAILED);

            // The reason comes from stderr, and the enablement URL never leaves this module.
            let _serial = SERVE_ROUTES.lock().await;
            let cli = FakeCli::new(
                r#"
                case "$*" in
                  'serve status --json') echo '{}' ;;
                  *) echo 'Serve is not enabled on your tailnet.' >&2
                     echo 'To enable, visit: https://login.tailscale.test/f/serve?node=private' >&2
                     exit 1 ;;
                esac
            "#,
            );
            let start = |origin: &str| ServeRoute::start(cli.0.clone(), "host.test", origin.into());
            let Err(error) = start("http://127.0.0.1:54321").await else {
                panic!("a tailnet without HTTPS published a route");
            };
            assert_eq!(error, SERVE_HTTPS_DISABLED);

            let taken = FakeCli::new(
                r#"echo '{"TCP":{"443":{"HTTPS":true}},"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:6000"}}}}}'"#,
            );
            let funnel = FakeCli::new(
                r#"echo '{"AllowFunnel":{"host.test:443":true},"Web":{"host.test:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:54321"}}}}}'"#,
            );
            for (cli, expected) in [(&taken, SERVE_PORT_IN_USE), (&funnel, SERVE_FUNNEL_ON)] {
                let started =
                    ServeRoute::start(cli.0.clone(), "host.test", "http://127.0.0.1:54321".into());
                let Err(error) = started.await else {
                    panic!("an occupied listener was taken over");
                };
                assert_eq!(error, expected);
            }
        }

        #[tokio::test]
        async fn a_hung_tailscale_cli_is_killed_at_the_deadline() {
            let cli = FakeCli::new("exec sleep 60");
            let started = std::time::Instant::now();
            let binary = cli.0.clone();
            let output = tokio::task::spawn_blocking(move || {
                run_bounded(&binary, &["serve", "status", "--json"], Duration::from_millis(200))
            })
            .await
            .unwrap();
            assert!(output.is_none());
            assert!(started.elapsed() < Duration::from_secs(5));
            let inherited = FakeCli::new("sleep 2 &");
            let started = std::time::Instant::now();
            assert!(run_bounded(&inherited.0, &[], Duration::from_millis(150)).is_none());
            assert!(started.elapsed() < Duration::from_secs(1));
            let cli = FakeCli::new("echo '{}'");
            assert_eq!(
                run_bounded(&cli.0, &[], TAILSCALE_TIMEOUT).as_deref(),
                Some(b"{}\n".as_slice())
            );
        }

        #[tokio::test]
        async fn wait_for_tunnel_ready_polls_until_origin_answers_non_5xx() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                for status in ["530 Origin DNS Error", "502 Bad Gateway", "401 Unauthorized"] {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut buf = [0u8; 512];
                    let _ = stream.read(&mut buf).await;
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                }
            });
            let ready = wait_for_tunnel_ready(
                &format!("http://{addr}"),
                Duration::from_secs(3),
                Duration::from_millis(20),
            )
            .await;
            assert!(ready);
            server.await.unwrap();
        }

        #[tokio::test]
        async fn wait_for_tunnel_ready_times_out_when_origin_stays_530() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let mut buf = [0u8; 512];
                    let _ = stream.read(&mut buf).await;
                    let _ = stream
                        .write_all(b"HTTP/1.1 530 Origin DNS Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
            let ready = wait_for_tunnel_ready(
                &format!("http://{addr}"),
                Duration::from_millis(120),
                Duration::from_millis(25),
            )
            .await;
            assert!(!ready);
            server.abort();
        }

        #[test]
        fn parse_doh_ipv4_extracts_valid_a_record_only_on_noerror() {
            let ok = serde_json::json!({
                "Status": 0,
                "Answer": [
                    {"type": 5, "data": "alias.example."},
                    {"type": 1, "data": "104.16.230.132"},
                    {"type": 1, "data": "104.16.231.132"},
                    {"type": 1, "data": "104.16.230.132"}
                ]
            });
            assert_eq!(parse_doh_ipv4(&ok), Some(Ipv4Addr::new(104, 16, 230, 132)));
            assert_eq!(
                parse_doh_ipv4s(&ok),
                vec![
                    Ipv4Addr::new(104, 16, 230, 132),
                    Ipv4Addr::new(104, 16, 231, 132),
                ]
            );
            let nxdomain = serde_json::json!({ "Status": 3, "Answer": [] });
            assert_eq!(parse_doh_ipv4(&nxdomain), None);
            assert!(parse_doh_ipv4s(&nxdomain).is_empty());
        }

        #[test]
        fn supervisor_attention_reprobes_unready_cloudflare_tunnel() {
            let gateway = RemoteGateway::default();
            assert!(gateway.needs_attention());
            {
                let mut status = gateway.status.lock().unwrap();
                status.enabled = true;
                status.tunnel_mode = Some("cloudflare".into());
                status.tunnel_url = None;
            }
            assert!(gateway.needs_attention());
            gateway
                .record_cloudflare_readiness("https://ready-test.trycloudflare.com", true)
                .unwrap();
            assert!(!gateway.needs_attention());
            {
                let mut status = gateway.status.lock().unwrap();
                status.tunnel_mode = Some("none".into());
                status.tunnel_url = None;
            }
            assert!(!gateway.needs_attention());
        }

        #[tokio::test]
        async fn stop_cancels_in_flight_cloudflare_reprobe_immediately() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let gateway = Arc::new(RemoteGateway::default());
            assert_eq!(
                gateway.ensure_tunnel_ready().await.unwrap_err(),
                "remote listener is disabled"
            );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let mut buf = [0u8; 256];
                    let _ = stream.read(&mut buf).await;
                    let _ = stream
                        .write_all(b"HTTP/1.1 530 Origin DNS Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
            let (shutdown, mut stopped) = watch::channel(false);
            let dummy = async move {
                let _ = stopped.wait_for(|stop| *stop).await;
                Ok(())
            };
            let mut active = Running::spawn(
                dummy,
                shutdown,
                ManagedTunnel::None,
                gateway.status.clone(),
                gateway.auth.clone(),
                gateway.signals.clone(),
            );
            active.cloudflare_url = Some(format!("http://{addr}"));
            *gateway.running.lock().await = Some(active);
            {
                let mut status = gateway.status.lock().unwrap();
                status.enabled = true;
                status.tunnel_mode = Some("cloudflare".into());
                status.tunnel_url = None;
            }
            let gw = gateway.clone();
            let probe = tokio::spawn(async move { gw.ensure_tunnel_ready().await });
            tokio::time::sleep(Duration::from_millis(80)).await;
            let started = std::time::Instant::now();
            timeout(Duration::from_secs(2), gateway.stop())
                .await
                .expect("stop blocked behind in-flight probe");
            assert!(started.elapsed() < Duration::from_secs(1));
            assert_eq!(
                timeout(Duration::from_secs(2), probe)
                    .await
                    .expect("probe did not cancel on stop")
                    .unwrap()
                    .unwrap_err(),
                "remote listener is disabled"
            );
            server.abort();
        }
    }
}
