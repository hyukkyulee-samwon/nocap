//! Local-only, read-only views of explicitly paired nocap servers.
//! No delegated routes, client metadata, credentials or transcripts are persisted.
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{StatusCode, header},
    routing::{delete, get, post},
};
use chat_protocol::{ChatItemKind, ChatRole, Provider, ThreadRunStatus};
use reqwest::{Client, Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use uuid::Uuid;

const BAD: StatusCode = StatusCode::BAD_REQUEST;
const GONE: StatusCode = StatusCode::GONE;
const FAILED: StatusCode = StatusCode::BAD_GATEWAY;
type Reply<T> = Result<Json<T>, StatusCode>;

#[derive(Default)]
struct Pool {
    peers: Mutex<HashMap<Uuid, Arc<Peer>>>,
    pairing: tokio::sync::Mutex<()>,
}

struct Peer {
    host: String,
    client: Client,
    token: String,
    // A detail request must name a thread from this peer's latest list.
    shared: tokio::sync::Mutex<HashMap<Uuid, String>>,
}

impl Pool {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, Arc<Peer>>> {
        self.peers.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn peer(&self, id: Uuid) -> Result<Arc<Peer>, StatusCode> {
        self.lock().get(&id).cloned().ok_or(GONE)
    }

    async fn read<T: DeserializeOwned>(&self, id: Uuid, peer: &Peer, thread: Option<Uuid>) -> Result<T, StatusCode> {
        let mut url = format!("https://{}/api/remote/threads", peer.host);
        if let Some(thread) = thread { url.push_str(&format!("/{thread}")); }
        let response = peer.client.get(url).bearer_auth(&peer.token).send().await.map_err(|_| FAILED)?;
        if matches!(response.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            self.lock().remove(&id);
            return Err(GONE);
        }
        let result = bounded_json(response, 12 * 1024 * 1024).await?;
        self.peer(id)?; // disconnect may have raced the network
        Ok(result)
    }
}

pub fn router() -> Router {
    Router::new()
        .route("/hosts", get(hosts))
        .route("/preview", post(preview))
        .route("/connect", post(connect))
        .route("/{peer}", delete(disconnect))
        .route("/{peer}/threads", get(threads))
        .route("/{peer}/threads/{thread}", get(transcript))
        .layer(DefaultBodyLimit::max(8192))
        .layer(axum::middleware::map_response(|mut response: axum::response::Response| async move {
            response.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
            response
        }))
        .with_state(Arc::new(Pool::default()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invite { link: String, confirmed_host: Option<String> }

fn valid_label(label: &str) -> bool {
    (1..=63).contains(&label.len()) && !label.starts_with('-') && !label.ends_with('-') && !label.starts_with("xn--")
        && label.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

// Validate the literal authority before any URL normalization. Only nocap's
// default TLS origins are valid, with no ports, userinfo, path or fallbacks.
fn trusted_host(endpoint: &str) -> Option<&str> {
    let rest = endpoint.strip_prefix("https://")?;
    let host = rest.strip_suffix('/').unwrap_or(rest);
    let valid = if let Some(slug) = host.strip_suffix(".trycloudflare.com") {
        valid_label(slug)
    } else if let Some(slug) = host.strip_suffix(".ts.net") {
        slug.split_once('.').is_some_and(|(machine, tailnet)| valid_label(machine) && valid_label(tailnet))
    } else { false };
    valid.then_some(host)
}

fn parse_link(link: &str) -> Option<(String, String)> {
    let query = link.strip_prefix("nocap://pair?")?;
    if !query.is_ascii() || query.contains('#') || query.len() > 4096 { return None; }
    let (mut version, mut host, mut code, mut alternate) = (false, None, None, false);
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "v" if !version && value == "1" => version = true,
            "endpoint" if host.is_none() => host = Some(trusted_host(&value)?.to_owned()),
            "code" if code.is_none() && value.len() == 22
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) => code = Some(value.into_owned()),
            "alt" if !alternate => alternate = true, // intentionally never used
            _ => return None,
        }
    }
    if !version { return None; }
    Some((host?, code?))
}

async fn bounded_json<T: DeserializeOwned>(mut response: Response, limit: usize) -> Result<T, StatusCode> {
    if !response.status().is_success() { return Err(FAILED); }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| FAILED)? {
        if chunk.len() > limit - data.len() { return Err(FAILED); }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| FAILED)
}

#[derive(Serialize)]
struct Host { id: Uuid, host: String }

async fn hosts(State(pool): State<Arc<Pool>>) -> Json<Vec<Host>> {
    Json(pool.lock().iter().map(|(&id, peer)| Host { id, host: peer.host.clone() }).collect())
}

async fn preview(input: Result<Json<Invite>, JsonRejection>) -> Reply<String> {
    let (host, _) = parse_link(&input.map_err(|_| BAD)?.link).ok_or(BAD)?;
    Ok(Json(host))
}

#[derive(Deserialize)]
struct Issued { bearer_token: String, allow_write: bool, allow_approvals: bool }

async fn connect(State(pool): State<Arc<Pool>>, input: Result<Json<Invite>, JsonRejection>) -> Reply<Host> {
    let invite = input.map_err(|_| BAD)?;
    let (host, code) = parse_link(&invite.link).ok_or(BAD)?;
    if invite.confirmed_host.as_deref() != Some(host.as_str()) { return Err(BAD); }
    let _guard = pool.pairing.try_lock().map_err(|_| StatusCode::CONFLICT)?;
    {
        let existing = pool.lock();
        if existing.len() >= 8 || existing.values().any(|p| p.host == host) { return Err(StatusCode::CONFLICT); }
    }
    let client = Client::builder().no_proxy().https_only(true).redirect(reqwest::redirect::Policy::none())
        .referer(false).timeout(Duration::from_secs(12)).build().map_err(|_| FAILED)?;
    let reply = client.post(format!("https://{host}/api/remote/pair/viewer"))
        .json(&serde_json::json!({ "code": code }))
        .send().await.map_err(|_| FAILED)?;
    let Issued { bearer_token: token, allow_write, allow_approvals } = bounded_json(reply, 4096).await?;
    if allow_write || allow_approvals { return Err(FAILED); }
    if !(32..=256).contains(&token.len()) || !token.starts_with("ncp_")
        || !token.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) { return Err(FAILED); }
    let id = Uuid::new_v4();
    pool.lock().insert(id, Arc::new(Peer { host: host.clone(), client, token, shared: Default::default() }));
    Ok(Json(Host { id, host }))
}

async fn disconnect(State(pool): State<Arc<Pool>>, Path(id): Path<Uuid>) -> StatusCode {
    pool.lock().remove(&id);
    StatusCode::NO_CONTENT
}

#[derive(Deserialize, Serialize)]
struct Summary {
    thread_id: Uuid,
    provider: Provider,
    title: String,
    status: ThreadRunStatus,
    updated_at: String,
    #[serde(skip_serializing)] epoch: String,
    #[serde(skip_serializing, default)] remote_shared: bool,
}

// Only a small projection of shared chats ever crosses into the web view.
// In particular, never echo a credential a peer includes in a title or message.
fn excerpt(text: &str, max: usize) -> String {
    if text.contains("ncp_") || text.contains("nocap://pair?") || text.contains("Bearer ") { return "•••".into(); }
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() { out.push('…'); }
    out
}

async fn threads(State(pool): State<Arc<Pool>>, Path(id): Path<Uuid>) -> Reply<Vec<Summary>> {
    let peer = pool.peer(id)?;
    let mut shared = peer.shared.lock().await;
    shared.clear();
    let mut rows: Vec<Summary> = pool.read(id, &peer, None).await?;
    rows.retain(|row| row.remote_shared);
    rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    rows.truncate(300);
    for row in &mut rows {
        row.title = excerpt(&row.title, 160);
        row.updated_at = excerpt(&row.updated_at, 40);
        shared.insert(row.thread_id, row.epoch.clone());
    }
    Ok(Json(rows))
}

#[derive(Deserialize)]
struct Snapshot { thread: Summary, items: Vec<Item> }
#[derive(Deserialize)]
struct Item {
    kind: ChatItemKind, role: ChatRole, #[serde(default)] text: String, parent_tool_use_id: Option<String>,
}
#[derive(Serialize)]
struct Message { role: ChatRole, text: String }

fn messages(snapshot: Snapshot, id: Uuid, epoch: &str) -> Reply<Vec<Message>> {
    if !snapshot.thread.remote_shared || snapshot.thread.thread_id != id || snapshot.thread.epoch != epoch {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut messages: Vec<_> = snapshot.items.into_iter().rev()
        .filter(|i| i.kind == ChatItemKind::Message && matches!(i.role, ChatRole::User | ChatRole::Assistant)
            && i.parent_tool_use_id.is_none() && !i.text.trim().is_empty())
        .take(20).map(|i| Message { role: i.role, text: excerpt(&i.text, 4096) }).collect();
    messages.reverse();
    Ok(Json(messages))
}

async fn transcript(State(pool): State<Arc<Pool>>, Path((id, thread)): Path<(Uuid, Uuid)>) -> Reply<Vec<Message>> {
    let peer = pool.peer(id)?;
    let shared = peer.shared.lock().await;
    let epoch = shared.get(&thread).ok_or(StatusCode::NOT_FOUND)?;
    messages(pool.read(id, &peer, Some(thread)).await?, thread, epoch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_invites_accept_only_explicit_tls_origins() {
        for endpoint in ["https://machine.example.ts.net", "https://abc-xyz.trycloudflare.com/"] {
            assert!(trusted_host(endpoint).is_some());
        }
        for endpoint in [
            "http://machine.example.ts.net", "https://127.0.0.1", "https://localhost", "https://example.org",
            "https://a.b.ts.net.example.org", "https://a.b.ts.net:444", "https://a.b.ts.net/../",
            "https://user@a.b.ts.net", "https://a.b.ts.net#foo", "https://a.b.ts.net?a", "https://a.b.ts.net.",
            "https://.trycloudflare.com", "https://a.b.trycloudflare.com", "https://-a.trycloudflare.com",
            "https://a.trycloudflare.com\\@b.example.ts.net", "https://xn--a.trycloudflare.com",
        ] {
            assert_eq!(trusted_host(endpoint), None);
        }
        let link = "nocap://pair?v=1&endpoint=https%3A%2F%2Fsample.trycloudflare.com&code=abcdefghijklmnopqrstuv";
        assert_eq!(parse_link(link).unwrap().0, "sample.trycloudflare.com");
        assert!(parse_link(&format!("{link}&code=abcdefghijklmnopqrstuv")).is_none());
        assert!(parse_link(&format!("{link}&endpoint=https://new.trycloudflare.com")).is_none());
        assert!(parse_link(&format!("{link}&alt=http://localhost")).is_some());
    }

    #[tokio::test]
    async fn peer_confirmation_must_match_before_pairing() {
        let pool = Arc::new(Pool::default());
        for confirmed_host in [None, Some("other.trycloudflare.com".to_owned())] {
            let invite = Invite { link: "nocap://pair?v=1&endpoint=https://sample.trycloudflare.com&code=abcdefghijklmnopqrstuv".into(), confirmed_host };
            assert!(matches!(connect(State(pool.clone()), Ok(Json(invite))).await, Err(BAD)));
        }
        assert!(pool.lock().is_empty());
    }

    #[test]
    fn peer_snapshot_is_read_only_and_bound_to_shared_epoch() {
        let id = Uuid::new_v4();
        let snapshot = |shared| serde_json::from_value(serde_json::json!({
            "thread":{"thread_id":id, "epoch":"e", "remote_shared":shared, "provider":"codex", "status":"idle", "title":"One", "updated_at":"now"},
            "items":[
                {"role":"user","kind":"message","text":"question"},
                {"role":"assistant","kind":"reasoning","text":"reasoning"},
                {"role":"assistant","kind":"message","text":"child","parent_tool_use_id":"a"},
                {"role":"assistant","kind":"message","text":"answer","metadata":{"hidden":"tool"}},
                {"role":"assistant","kind":"message","text":"ncp_fixture"}
            ]
        })).unwrap();
        assert!(messages(snapshot(false), id, "e").is_err());
        assert!(messages(snapshot(true), id, "old").is_err());
        assert!(messages(snapshot(true), Uuid::new_v4(), "e").is_err());
        let Json(rows) = messages(snapshot(true), id, "e").unwrap();
        assert_eq!(rows.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["question", "answer", "•••"]);
    }
}
