//! Opt-in mobile listener. The local administration router is never nested here.
pub mod auth;
pub mod router;

pub use auth::{AuthenticatedDevice, RemoteAuthStore};
pub use router::build_remote_router;

use axum::{Extension, extract::ws::WebSocket};
use chat_protocol::{
    ApprovalResolution, CookOrderProjection, HarnessThreadSummary, Provider, ProviderCapabilities,
    ProviderSettings, RemoteStatus, ThreadSnapshot,
};
use serde::Deserialize;
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    process::Command,
    sync::{Mutex as AsyncMutex, broadcast, watch},
    task::JoinHandle,
    time::timeout,
};

pub type BridgeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The adapter supplies public projections and opaque account handles. It must
/// enforce remote sharing and workspace policy at dispatch (including approval
/// lookup), and apply the device scopes to every inbound WebSocket command.
pub trait RemoteBridge: Send + Sync + 'static {
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>>;
    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>>;
    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>>;
    fn get_snapshot(&self, thread_id: String) -> BridgeFuture<'_, Option<ThreadSnapshot>>;
    fn create_thread(
        &self,
        provider: Provider,
        cwd: Option<String>,
        resume_id: Option<String>,
        settings: Option<ProviderSettings>,
        initial_prompt: Option<String>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>>;
    fn send_turn(
        &self,
        thread_id: String,
        prompt: String,
        settings: Option<ProviderSettings>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>>;
    fn steer_turn(
        &self,
        thread_id: String,
        expected_turn_id: String,
        prompt: String,
        command_id: String,
    ) -> BridgeFuture<'_, Result<(), String>>;
    fn interrupt_turn(
        &self,
        thread_id: String,
        turn_id: Option<String>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<(), String>>;
    fn resolve_approval(
        &self,
        approval_id: String,
        resolution: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>>;
    fn activate_codex_account(
        &self,
        account_id: String,
    ) -> BridgeFuture<'_, Result<String, String>>;
    fn handle_ws(
        &self,
        socket: WebSocket,
        device: AuthenticatedDevice,
        revoke_rx: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()>;
}

#[derive(Debug, PartialEq, Eq)]
pub struct TailscaleInfo {
    pub ipv4: Ipv4Addr,
    pub dns_name: Option<String>,
}

pub async fn detect_tailscale() -> Option<TailscaleInfo> {
    async fn output(args: &[&str]) -> Option<Vec<u8>> {
        let output = Command::new("tailscale")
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
            output(&["ip", "-4"]),
            output(&["status", "--json", "--peers=false"])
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

struct Running {
    shutdown: watch::Sender<bool>,
    server: JoinHandle<()>,
}

pub struct RemoteGateway {
    pub auth: RemoteAuthStore,
    status: Arc<Mutex<RemoteStatus>>,
    running: AsyncMutex<Option<Running>>,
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
            status: Arc::new(Mutex::new(RemoteStatus {
                enabled: false,
                listening: false,
                port: 4748,
                bind_address: Ipv4Addr::LOCALHOST.to_string(),
                tailscale_ip: None,
                tailscale_dns: None,
                suggested_endpoint: None,
                devices: Vec::new(),
                last_error: None,
            })),
            running: AsyncMutex::new(None),
        }
    }

    pub fn status(&self) -> RemoteStatus {
        let mut status = self.status.lock().unwrap().clone();
        status.devices = self.auth.devices();
        status
    }

    pub async fn start(
        &self,
        bind_addr: String,
        port: u16,
        bridge: Arc<dyn RemoteBridge>,
    ) -> Result<RemoteStatus, String> {
        let mut running = self.running.lock().await;
        if running.as_ref().is_some_and(|r| !r.server.is_finished()) {
            return Err("remote listener already running".into());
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
        let tailscale = detect_tailscale().await;
        // This server speaks HTTP. Off-tailnet TLS terminates at a trusted
        // loopback reverse proxy. Direct HTTP is confined to the tailnet.
        if !ip.is_loopback()
            && !tailscale
                .as_ref()
                .is_some_and(|ts| ip == IpAddr::V4(ts.ipv4))
        {
            return Err(fail("bind to loopback or the local Tailscale address"));
        }
        let listener = TcpListener::bind(SocketAddr::new(ip, port))
            .await
            .map_err(|_| fail("remote listener bind failed"))?;
        let addr = listener
            .local_addr()
            .map_err(|_| fail("remote listener address unavailable"))?;
        let (shutdown, mut stopped) = watch::channel(false);
        let router =
            build_remote_router(self.auth.clone(), bridge).layer(Extension(stopped.clone()));
        {
            let mut status = self.status.lock().unwrap();
            status.enabled = true;
            status.listening = true;
            status.port = addr.port();
            status.bind_address = ip.to_string();
            status.tailscale_ip = tailscale.as_ref().map(|t| t.ipv4.to_string());
            status.tailscale_dns = tailscale.and_then(|t| t.dns_name);
            status.suggested_endpoint = if ip.is_loopback() {
                status
                    .tailscale_dns
                    .as_ref()
                    .map(|dns| format!("https://{dns}"))
            } else {
                Some(format!("http://{addr}"))
            };
            status.last_error = None;
        }
        let status = self.status.clone();
        let server = tokio::spawn(async move {
            let result = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = stopped.wait_for(|v| *v).await;
            })
            .await;
            let mut status = status.lock().unwrap();
            status.enabled = false;
            status.listening = false;
            status.suggested_endpoint = None;
            if result.is_err() {
                status.last_error = Some("remote listener stopped unexpectedly".into());
            }
        });
        *running = Some(Running { shutdown, server });
        Ok(self.status())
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
        if !running.as_ref().is_some_and(|r| !r.server.is_finished()) {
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
        let mut running = self.running.lock().await;
        self.auth.clear_invites();
        if let Some(active) = running.as_mut() {
            active.shutdown.send_replace(true);
            let _ = (&mut active.server).await;
            // Upgraded sockets run outside the HTTP server task.
            active.shutdown.closed().await;
        }
        *running = None;
        self.status()
    }
}
