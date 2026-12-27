use crate::{
    AppState, harness, is_allowed_origin, models,
    remote::{self, AuthenticatedDevice, BridgeFuture, RemoteBridge, RemoteConfig},
};
use axum::{
    Json,
    extract::{Path, Query, State, ws::{WebSocket, WebSocketUpgrade}},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chat_protocol::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
use uuid::Uuid;

type App = State<Arc<AppState>>;
type Bf<'a, T> = BridgeFuture<'a, T>;

pub(crate) fn map_provider(kind: models::ProviderKind) -> Provider {
    match kind { models::ProviderKind::Codex => Provider::Codex, models::ProviderKind::Claude => Provider::Claude, models::ProviderKind::Antigravity => Provider::Antigravity }
}
pub(crate) fn provider_kind(provider: Provider) -> models::ProviderKind {
    match provider { Provider::Codex => models::ProviderKind::Codex, Provider::Claude => models::ProviderKind::Claude, Provider::Antigravity => models::ProviderKind::Antigravity }
}
fn provider_idx(p: Provider) -> usize { match p { Provider::Codex => 0, Provider::Claude => 1, Provider::Antigravity => 2 } }
fn clip(text: String, max_chars: usize) -> String {
    if text.len() <= max_chars { return text; }
    let cut = text.char_indices().nth(max_chars).map(|(end, _)| end);
    match cut { Some(end) => format!("{}…", &text[..end]), None => text }
}
/// Collapse whitespace and clip to `max_chars` in one bounded pass (avoids O(N) preview copies).
fn clip_collapsed(text: &str, max_chars: usize) -> Option<String> {
    let (mut out, mut count) = (String::with_capacity(max_chars.min(text.len()) + 3), 0usize);
    for word in text.split_whitespace() {
        if count > 0 {
            if count == max_chars { out.push('…'); return Some(out); }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count == max_chars { out.push('…'); return Some(out); }
            out.push(ch);
            count += 1;
        }
    }
    (!out.is_empty()).then_some(out)
}
fn err_json(status: StatusCode, error: impl serde::Serialize) -> Response { (status, Json(serde_json::json!({ "error": error }))).into_response() }
fn harness_json<T: serde::Serialize>(res: Result<T, String>, err_status: StatusCode) -> Response {
    match res { Ok(v) => Json(v).into_response(), Err(e) => err_json(err_status, e) }
}
fn harness_ack(res: Result<(), String>, err_status: StatusCode) -> Response { harness_json(res.map(|()| serde_json::json!({ "ok": true })), err_status) }
fn ok_reply() -> RemoteActionReply { RemoteActionReply { ok: true, message: None, quotas: None } }

/// Projects strictly non-secret Cook Order quota summaries for desktop WS & paired mobile clients.
pub async fn project_cook_order(state: &AppState) -> Vec<CookOrderProjection> {
    let snapshot = state.store.snapshot_arc().await;
    let news = state.news.read().await.clone();
    let Ok(dash) = tokio::task::spawn_blocking(move || crate::advisor::build_dashboard(&snapshot, news, "en")).await else {
        return Vec::new();
    };
    let active: HashMap<&str, bool> = dash.accounts.iter().map(|a| (a.id.as_str(), a.is_active_local)).collect();
    dash.recommendations.into_iter().map(|rec| CookOrderProjection {
        rank: rec.rank,
        is_active_local: active.get(rec.account_id.as_str()).copied().unwrap_or(false),
        account_id: rec.account_id,
        provider: map_provider(rec.provider),
        label: harness::mobile_alerts::public_text(&rec.label),
        tier_label: rec.tier_label,
        urgency: rec.urgency,
        session_remaining: rec.session_remaining,
        session_5h_mode: rec.session_5h_mode.map(|m| m.as_str().to_owned()),
        weekly_remaining: rec.weekly_remaining,
        headline: harness::mobile_alerts::public_text(&rec.headline),
    }).collect()
}

const RECENT_SESSIONS: usize = 90;
const RECENT_CANDIDATES: usize = 1_200;
const RECENT_SESSIONS_TTL: Duration = Duration::from_millis(1_500);
const RECENT_WORKSPACES: usize = 24;
const PREVIEW_CHARS: usize = 160;
const TRANSCRIPT_MESSAGES: usize = 300;
const TRANSCRIPT_MESSAGE_CHARS: usize = 64_000;
const TRANSCRIPT_TOOL_CHARS: usize = 4_000;

#[derive(Default)]
struct RecentCache(tokio::sync::Mutex<Option<(Instant, Arc<Vec<RemoteRecentSession>>)>>);
impl RecentCache {
    async fn get(&self, list: impl FnOnce() -> Vec<crate::sessions::SessionSummary> + Send + 'static) -> Arc<Vec<RemoteRecentSession>> {
        let mut cached = self.0.lock().await;
        if let Some((at, sessions)) = cached.as_ref() && at.elapsed() < RECENT_SESSIONS_TTL { return sessions.clone(); }
        let sessions = tokio::task::spawn_blocking(move || {
            Arc::new(list().into_iter().filter_map(project_recent_session).collect::<Vec<_>>())
        }).await.unwrap_or_default();
        *cached = Some((Instant::now(), sessions.clone()));
        sessions
    }
}

/// Attachment ids uploaded by paired write devices, readable by the uploader before any shared thread references them.
#[derive(Default)]
pub(crate) struct StagedUploads(Mutex<HashMap<String, (String, Instant)>>);
impl StagedUploads {
    /// Matches the on-disk attachment lifetime, so an id never outlives its file by design.
    pub(crate) const TTL: Duration = desktop_harness::ATTACHMENT_TTL;
    pub(crate) const MAX: usize = 512;

    pub(crate) fn record(&self, device_id: &str, id: &str, now: Instant) {
        let mut staged = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut staged, now);
        while staged.len() >= Self::MAX {
            let Some(oldest) = staged.iter().min_by_key(|(_, (_, at))| *at).map(|(id, _)| id.clone()) else { break };
            staged.remove(&oldest);
        }
        staged.insert(id.to_owned(), (device_id.to_owned(), now));
    }
    /// Whether `device_id` itself uploaded `id`. Other devices see it only through a shared thread.
    pub(crate) fn contains(&self, device_id: &str, id: &str, now: Instant) -> bool {
        let mut staged = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut staged, now);
        staged.get(id).is_some_and(|(owner, _)| owner == device_id)
    }
    fn prune(staged: &mut HashMap<String, (String, Instant)>, now: Instant) {
        staged.retain(|_, (_, at)| now.saturating_duration_since(*at) < Self::TTL);
    }
}

#[derive(Clone)]
struct AppRemoteBridge {
    state: Weak<AppState>, harness: harness::HarnessManager, auth: remote::RemoteAuthStore, recent: Arc<RecentCache>,
    attachments: PathBuf, staged_uploads: Arc<StagedUploads>,
}
pub fn remote_bridge(state: &Arc<AppState>) -> Arc<dyn RemoteBridge> {
    // Shared by every bridge: the gateway builds a new one on restart, and a phone may still hold a staged upload.
    static STAGED: LazyLock<Arc<StagedUploads>> = LazyLock::new(Arc::default);
    remote_bridge_with(
        Arc::downgrade(state), &state.harness, state.remote.auth.clone(), desktop_harness::attachments_dir(), STAGED.clone(),
    )
}
/// Bridge over explicit parts, so attachment access can be exercised against a private directory.
pub(crate) fn remote_bridge_with(
    state: Weak<AppState>, harness: &harness::HarnessManager, auth: remote::RemoteAuthStore,
    attachments: PathBuf, staged_uploads: Arc<StagedUploads>,
) -> Arc<dyn RemoteBridge> {
    Arc::new(AppRemoteBridge {
        state, harness: harness.remote_only(), auth, recent: Arc::default(), attachments, staged_uploads,
    })
}

/// Whether a thread this manager can see references `id` as an attachment.
fn thread_references_attachment(harness: &harness::HarnessManager, id: &str) -> bool {
    harness.list_threads().iter().any(|t| harness.get_snapshot(&t.thread_id).is_some_and(|snap| {
        snap.items.iter().any(|item| {
            item.metadata.get("attachments").and_then(Value::as_array)
                .is_some_and(|list| list.iter().any(|a| a.get("id").and_then(Value::as_str) == Some(id)))
        })
    }))
}

impl AppRemoteBridge {
    /// Paired devices reach only attachments of currently shared threads, plus what they uploaded themselves.
    async fn may_use_attachment(&self, dev: &AuthenticatedDevice, id: &str) -> bool {
        if dev.allow_write && self.staged_uploads.contains(&dev.device_id, id, Instant::now()) { return true; }
        let (harness, id) = (self.harness.clone(), id.to_owned());
        tokio::task::spawn_blocking(move || thread_references_attachment(&harness, &id)).await.unwrap_or(false)
    }
    fn ws_attachment_resolver(&self, device_id: String) -> harness::ws::ResolveAttachment {
        let bridge = Arc::new(self.clone());
        Arc::new(move |id| {
            let (bridge, dev) = (bridge.clone(), bridge.auth.device(&device_id));
            Box::pin(async move {
                let dev = dev?;
                if !bridge.may_use_attachment(&dev, &id).await { return None; }
                Some(bridge.attachments.join(id).to_string_lossy().into_owned())
            })
        })
    }
    async fn store_staged(
        &self, dev: AuthenticatedDevice,
        store: impl FnOnce(&FsPath) -> Result<AttachmentUploadResponse, String> + Send + 'static,
    ) -> Result<AttachmentUploadResponse, String> {
        if !dev.allow_write { return Err("permission_denied".into()); }
        let dir = self.attachments.clone();
        let stored = tokio::task::spawn_blocking(move || store(&dir))
            .await.unwrap_or_else(|_| Err("attachment_write_failed".into()))?;
        if let Some(id) = &stored.id { self.staged_uploads.record(&dev.device_id, id, Instant::now()); }
        Ok(stored)
    }
    async fn fresh_quotas(&self, lang: Option<String>, range: Option<String>) -> Result<RemoteActionReply, String> {
        Ok(RemoteActionReply { ok: true, message: None, quotas: Some(self.quotas(RemoteQuotasQuery { lang, range }).await?) })
    }
    fn acting_for(&self, dev: &AuthenticatedDevice) -> harness::HarnessManager { self.harness.with_remote_scope(dev.allow_write, dev.allow_approvals) }
    async fn recent_candidates(&self) -> Arc<Vec<RemoteRecentSession>> {
        self.recent.get(|| crate::sessions::list_unified_sessions_with_options(RECENT_CANDIDATES, false)).await
    }
    async fn visible_recent_sessions(&self) -> Vec<RemoteRecentSession> {
        let sessions = self.recent_candidates().await;
        let threads = self.harness.list_threads();
        let left: HashSet<_> = threads.iter().flat_map(left_sessions).collect();
        balanced_recent_sessions(&sessions, |p, id| !left.contains(&(p, id)) && self.harness.may_resume(p, id))
            .into_iter().cloned().collect()
    }
}

fn project_recent_session(s: crate::sessions::SessionSummary) -> Option<RemoteRecentSession> {
    project_recent_session_with_opts(s, false)
}

fn project_recent_session_with_opts(s: crate::sessions::SessionSummary, allow_background: bool) -> Option<RemoteRecentSession> {
    let provider = map_provider(s.provider);
    let resume_id = s.resume_id?;
    if (!allow_background && s.is_background_worker) || !harness::valid_resume_id(&resume_id) { return None; }
    let preview = s.last_assistant_message.as_deref().or(s.last_user_message.as_deref())
        .and_then(|t| clip_collapsed(t, PREVIEW_CHARS));
    Some(RemoteRecentSession {
        id: s.id, provider, title: s.title, cwd: s.cwd, project: s.project, model: s.model,
        updated_at: Some(s.updated_at.to_rfc3339()), resume_id, cli_resumable: s.cli_resumable,
        message_count: u32::try_from(s.message_count).unwrap_or(u32::MAX), preview,
        status: s.status, turn_completed: s.turn_completed, live_activity: s.live_activity.map(|t| clip(t, 96)),
        revision: s.revision,
    })
}

/// Stops checking visibility once no further session could take a reserved or spare slot.
fn balanced_recent_sessions(sessions: &[RemoteRecentSession], may_resume: impl Fn(Provider, &str) -> bool) -> Vec<&RemoteRecentSession> {
    let mut visible = Vec::with_capacity(sessions.len().min(RECENT_SESSIONS * 3));
    let mut counts = [0usize; 3];
    for s in sessions {
        let idx = provider_idx(s.provider);
        if counts[idx] >= RECENT_SESSIONS || !may_resume(s.provider, &s.resume_id) { continue; }
        counts[idx] += 1;
        visible.push(s);
        if counts.iter().all(|&c| c >= RECENT_SESSIONS / 3) { break; }
    }
    for c in &mut counts { *c = (*c).min(RECENT_SESSIONS / 3); }
    let mut spare = RECENT_SESSIONS - counts.iter().sum::<usize>();
    let mut out = Vec::with_capacity(visible.len().min(RECENT_SESSIONS));
    for s in visible {
        let reserved = &mut counts[provider_idx(s.provider)];
        let slots = if *reserved > 0 { reserved } else { &mut spare };
        if *slots > 0 { *slots -= 1; out.push(s); }
    }
    out
}

/// Whether the chat is using this session now, by the rule a phone pairs rows with chats.
fn uses_session(t: &HarnessThreadSummary, provider: Provider, id: &str) -> bool {
    t.provider == provider && (t.native_resume_id.as_deref() == Some(id) || t.thread_id == id)
}

/// The sessions a chat left behind in other CLIs. The chat stands for them, so they are not listed on their own.
fn left_sessions(t: &HarnessThreadSummary) -> impl Iterator<Item = (Provider, &str)> {
    t.cli_sessions.iter()
        .filter_map(|s| Some((s.provider, s.native_resume_id.as_deref()?)))
        .filter(move |&(provider, id)| !uses_session(t, provider, id))
}

fn project_recent_cwds<'a>(sessions: impl IntoIterator<Item = &'a RemoteRecentSession>) -> Vec<RecentWorkspace> {
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc();
    let mut seen = HashSet::with_capacity(RECENT_WORKSPACES);
    let mut out = Vec::with_capacity(RECENT_WORKSPACES);
    for s in sessions {
        let Some(path) = s.cwd.as_deref().map(|p| p.trim_end_matches('/')).filter(|p| !p.is_empty() && !p.contains('\0')) else { continue };
        if !seen.insert(nfc.normalize(path).into_owned()) { continue; }
        let project = s.project.clone().filter(|p| !p.trim().is_empty())
            .or_else(|| path.rsplit('/').next().map(str::to_owned)).unwrap_or_default();
        out.push(RecentWorkspace { path: path.to_owned(), project, provider: s.provider });
        if out.len() == RECENT_WORKSPACES { break; }
    }
    out
}

/// Searches both live harness threads (in memory) and historical Mac transcripts (Codex/Claude/Antigravity),
/// prioritizing user prompt matches and deduplicating live threads against their archived disk twins.
pub async fn search_unified_live_and_recent(
    harness: &harness::HarnessManager,
    q: RemoteSessionSearchQuery,
    remote_only: bool,
    include_background: bool,
) -> RemoteSessionSearchReply {
    search_with_disk(harness, q, remote_only, include_background, crate::sessions::search_unified_sessions).await
}

fn search_live_threads(
    harness: &harness::HarnessManager,
    query: &str,
    threads: &[HarnessThreadSummary],
    provider: Option<Provider>,
) -> HashMap<String, (u32, RemoteSessionSearchHit)> {
    let mut thread_hits = HashMap::new();
    for t in threads.iter().filter(|t| provider.is_none_or(|p| t.provider == p)) {
        let mut user_prompts = Vec::new();
        let mut assistant_chunks = Vec::new();
        if let Some(snap) = harness.get_snapshot(&t.thread_id) {
            for item in snap.items {
                if item.text.trim().is_empty() { continue; }
                if item.role == ChatRole::User {
                    user_prompts.push(item.text);
                } else if item.role == ChatRole::Assistant && !matches!(item.kind, ChatItemKind::ToolCall | ChatItemKind::Command | ChatItemKind::Diff | ChatItemKind::FileChange) {
                    assistant_chunks.push(item.text);
                }
            }
        }
        let proj = t.cwd.as_deref().and_then(|c| std::path::Path::new(c).file_name().and_then(|n| n.to_str())).map(crate::sessions::compose_hangul);
        if let Some(m) = crate::sessions::match_search_corpus(
            query,
            &t.title,
            proj.as_deref(),
            t.cwd.as_deref(),
            &user_prompts,
            &assistant_chunks,
        ) {
            thread_hits.insert(t.thread_id.clone(), (m.score, RemoteSessionSearchHit {
                kind: "thread".into(),
                provider: t.provider,
                thread_id: Some(t.thread_id.clone()),
                session_id: t.native_resume_id.clone(),
                title: t.title.clone(),
                cwd: t.cwd.clone(),
                project: proj,
                updated_at: Some(t.updated_at.clone()),
                match_role: m.match_role.to_owned(),
                match_snippet: m.match_snippet,
                match_count: m.match_count,
                session: None,
            }));
        }
    }
    thread_hits
}

async fn search_with_disk(
    harness: &harness::HarnessManager,
    q: RemoteSessionSearchQuery,
    remote_only: bool,
    include_background: bool,
    search_disk: impl Fn(&str, crate::sessions::SessionSearchOptions<'_>) -> Vec<crate::sessions::SessionSearchHit> + Send + 'static,
) -> RemoteSessionSearchReply {
    let query: String = crate::sessions::compose_hangul(q.q.trim()).into_chars().take(200).collect();
    if query.is_empty() {
        return RemoteSessionSearchReply { query, hits: Vec::new(), truncated: false };
    }
    let limit = q.limit.unwrap_or(30).clamp(1, 50);
    let provider_filter = q.provider;
    let allow_bg = !remote_only && include_background;
    // may_resume and snapshot visibility depend on the manager's scope.
    let harness = if remote_only { harness.remote_only() } else { harness.clone() };

    // 1. Live in-memory harness threads (respecting `remote_shared` on remote gateway). Threads on another CLI than the one
    // asked for are not searched, but stay in the list so that a disk hit in a session they left behind is known as theirs.
    let threads: Arc<Vec<HarnessThreadSummary>> = Arc::new(harness.list_threads().into_iter()
        .filter(|t| !remote_only || t.remote_shared)
        .collect());
    let (live_harness, live_query, live_threads) = (harness.clone(), query.clone(), Arc::clone(&threads));
    let live_scan = tokio::task::spawn_blocking(move || search_live_threads(&live_harness, &live_query, &live_threads, provider_filter));

    let mut live_by_twin = HashMap::new();
    let mut previous: HashMap<Provider, HashSet<String>> = HashMap::new();
    for t in threads.iter() {
        live_by_twin.insert((t.provider, t.thread_id.as_str()), t);
        if let Some(rid) = t.native_resume_id.as_deref() {
            live_by_twin.entry((t.provider, rid)).or_insert(t);
        }
        for left in &t.cli_sessions {
            if let Some(rid) = left.native_resume_id.as_deref() {
                live_by_twin.entry((left.provider, rid)).or_insert(t);
                if provider_filter == Some(t.provider) && left.provider != t.provider {
                    previous.entry(left.provider).or_default().insert(rid.to_owned());
                }
            }
        }
    }

    // 2. Apply visibility before the per-provider cutoff. Recheck it at merge time
    // because the sharing state can change while the disk scan is in flight.
    let q_disk = query.clone();
    let p_disk = provider_filter.map(provider_kind);
    let disk_limit = (limit * 3).clamp(60, 180);
    let disk_harness = harness.clone();
    let disk_hits = tokio::task::spawn_blocking(move || {
        let scan = |provider, ids: Option<&HashSet<String>>| search_disk(&q_disk, crate::sessions::SessionSearchOptions {
            provider, limit: disk_limit, include_background: allow_bg,
            visible: &|s| s.resume_id.as_deref().is_some_and(|id| {
                ids.is_none_or(|set| set.contains(id) || set.contains(&s.id))
                    && harness::valid_resume_id(id) && (!remote_only || disk_harness.may_resume(map_provider(s.provider), id))
            }),
        });
        let mut hits = scan(p_disk, None);
        for (provider, ids) in previous { hits.extend(scan(Some(provider_kind(provider)), Some(&ids))); }
        hits
    }).await.unwrap_or_default();
    let mut thread_hits = live_scan.await.unwrap_or_default();

    let mut session_hits: Vec<(u32, RemoteSessionSearchHit)> = Vec::new();
    let mut seen_sessions: HashSet<(Provider, String)> = HashSet::new();
    for hit in disk_hits {
        let Some(projected) = project_recent_session_with_opts(hit.summary, allow_bg) else { continue };
        if remote_only && !harness.may_resume(projected.provider, &projected.resume_id) {
            continue;
        }
        // Check if this disk session is already open as a live thread
        let twin = live_by_twin.get(&(projected.provider, projected.resume_id.as_str()))
            .or_else(|| live_by_twin.get(&(projected.provider, projected.id.as_str())));
        if let Some(live) = twin {
            // The chat has moved on from the CLI asked for, so it is listed under the one it uses now.
            if provider_filter.is_some_and(|p| live.provider != p) { continue; }
            // Only the session in use stands for the chat. One left in another CLI lends its match, never its payload.
            let in_use = [&projected.resume_id, &projected.id].into_iter().any(|id| uses_session(live, projected.provider, id));
            let entry = thread_hits.get_mut(&live.thread_id);
            match entry {
                Some((score, existing)) if hit.score <= *score => {
                    // Preserve canonical disk session_id and fallback session payload even when live score wins,
                    // so a thread closing mid-search never leaves an invisible hit on mobile/web.
                    if in_use {
                        existing.session_id = Some(projected.id.clone());
                        existing.session = Some(projected);
                    }
                }
                Some((score, existing)) if !in_use && existing.session.is_some() => {
                    // Keep the session to open when a previous CLI wins on score.
                    *score = hit.score;
                    existing.match_role = hit.match_role;
                    existing.match_snippet = hit.match_snippet;
                    existing.match_count = hit.match_count;
                }
                _ => {
                    thread_hits.insert(live.thread_id.clone(), (hit.score, RemoteSessionSearchHit {
                        kind: "thread".into(),
                        provider: live.provider,
                        thread_id: Some(live.thread_id.clone()),
                        session_id: if in_use { Some(projected.id.clone()) } else { live.native_resume_id.clone() },
                        title: live.title.clone(),
                        cwd: live.cwd.clone().or_else(|| projected.cwd.clone()),
                        project: projected.project.clone(),
                        updated_at: Some(live.updated_at.clone()),
                        match_role: hit.match_role,
                        match_snippet: hit.match_snippet,
                        match_count: hit.match_count,
                        session: in_use.then_some(projected),
                    }));
                }
            }
            continue;
        }
        if !seen_sessions.insert((projected.provider, projected.id.clone())) { continue; }
        session_hits.push((hit.score, RemoteSessionSearchHit {
            kind: "session".into(),
            provider: projected.provider,
            thread_id: None,
            session_id: Some(projected.id.clone()),
            title: projected.title.clone(),
            cwd: projected.cwd.clone(),
            project: projected.project.clone(),
            updated_at: projected.updated_at.clone(),
            match_role: hit.match_role,
            match_snippet: hit.match_snippet,
            match_count: hit.match_count,
            session: Some(projected),
        }));
    }

    // Live matches (including titles) may predate a sharing change during a long disk scan.
    if remote_only { thread_hits.retain(|id, _| harness.ensure_visible(id).is_ok()); }
    // Only the current CLI's session is attached above. Compare instants before applying the result limit.
    let mut combined: Vec<_> = thread_hits.into_values().chain(session_hits).map(|(score, mut hit)| {
        let parse = |time: &str| chrono::DateTime::parse_from_rfc3339(time).ok();
        let mut date = hit.updated_at.as_deref().and_then(parse);
        if hit.thread_id.is_some() && let Some(time) = hit.session.as_ref().and_then(|s| s.updated_at.as_deref())
            && let Some(newer) = parse(time) && date.is_none_or(|old| newer > old)
        {
            hit.updated_at = Some(time.to_owned());
            date = Some(newer);
        }
        (std::cmp::Reverse((score, date, hit.match_count)), hit)
    }).collect();
    combined.sort_by_key(|(rank, _)| *rank);
    let truncated = combined.len() > limit;
    let hits = combined.into_iter().take(limit).map(|(_, h)| h).collect();
    RemoteSessionSearchReply { query, hits, truncated }
}

pub(crate) fn project_transcript(detail: crate::sessions::SessionDetail, may_resume: impl Fn(Provider, &str) -> bool) -> Result<RemoteSessionTranscript, String> {
    let summary = detail.summary;
    let provider = map_provider(summary.provider);
    if summary.is_background_worker || summary.resume_id.as_deref().is_some_and(|id| !may_resume(provider, id)) {
        return Err("not_found".into());
    }
    let fallback_time = summary.updated_at.to_rfc3339();
    let items: Vec<ChatItem> = if !detail.items.is_empty() {
        let skipped = detail.items.len().saturating_sub(TRANSCRIPT_MESSAGES);
        detail.items.into_iter().skip(skipped).map(|mut it| {
            let max_chars = match it.kind {
                ChatItemKind::Message => TRANSCRIPT_MESSAGE_CHARS,
                ChatItemKind::Reasoning => 16_000,
                ChatItemKind::FileChange | ChatItemKind::Diff => 12_000,
                _ => TRANSCRIPT_TOOL_CHARS,
            };
            it.text = clip(it.text, max_chars);
            if it.timestamp.trim().is_empty() {
                it.timestamp = fallback_time.clone();
            }
            it
        }).collect()
    } else {
        let skipped = detail.messages.len().saturating_sub(TRANSCRIPT_MESSAGES);
        detail.messages.into_iter().enumerate().skip(skipped).filter(|(_, m)| !m.text.trim().is_empty()).map(|(i, m)| ChatItem {
            id: format!("{}-{i}", summary.id), turn_id: None,
            role: if m.role == "user" { ChatRole::User } else { ChatRole::Assistant },
            kind: ChatItemKind::Message, text: clip(m.text, TRANSCRIPT_MESSAGE_CHARS),
            title: None, status: None, tool_name: None, command: None, cwd: None, diff: None,
            parent_tool_use_id: None, plan_steps: Vec::new(), metadata: serde_json::Value::Null,
            timestamp: m.timestamp.unwrap_or_else(|| fallback_time.clone()),
        }).collect()
    };
    Ok(RemoteSessionTranscript {
        id: summary.id, provider, title: summary.title, cwd: summary.cwd, project: summary.project,
        cli_resumable: summary.cli_resumable, status: summary.status, turn_completed: summary.turn_completed,
        active_run: detail.active_run, live_activity: summary.live_activity.map(|s| clip(s, 96)), updated_at: Some(fallback_time),
        revision: detail.revision, latest_plan: detail.latest_plan, items,
    })
}

/// The phone and the web only take a transcript under the id they asked for, which may name an earlier part of the chat.
fn detail_under_id(kind: models::ProviderKind, id: &str) -> Option<crate::sessions::SessionDetail> {
    let mut detail = crate::sessions::get_session_detail(kind, id)?;
    id.clone_into(&mut detail.summary.id);
    Some(detail)
}

pub(crate) fn load_watched_transcript(
    harness: &harness::HarnessManager,
    provider: Provider,
    session_id: &str,
    enforce_remote_scope: bool,
) -> Option<harness::ws::WatchedTranscript> {
    if enforce_remote_scope && !harness.may_resume(provider, session_id) { return None; }
    let mut detail = detail_under_id(provider_kind(provider), session_id)?;
    let resume_id = detail.summary.resume_id.clone();
    if !enforce_remote_scope {
        // Local desktop watches include background sessions.
        detail.summary.is_background_worker = false;
    }
    let transcript = project_transcript(detail, |p, id| !enforce_remote_scope || harness.may_resume(p, id)).ok()?;
    Some(harness::ws::WatchedTranscript { transcript, resume_id })
}

pub(crate) fn watch_session_stamp(provider: Provider, session_id: &str) -> Option<harness::ws::SessionStamp> {
    crate::sessions::session_watch_stamp(provider_kind(provider), session_id)
}

mod quota_projection {
    use super::{HashMap, map_provider, models};
    use crate::{analytics, harness::mobile_alerts::public_text};
    use chat_protocol::*;
    use sha2::{Digest, Sha256};

    fn display_id(id: &str) -> String { format!("{:x}", Sha256::digest(id.as_bytes())) }
    fn iso(dt: Option<chrono::DateTime<chrono::Utc>>) -> Option<String> { dt.map(|at| at.to_rfc3339()) }
    fn pub_vec(v: &[String]) -> Vec<String> { v.iter().map(|s| public_text(s)).collect() }
    fn map_vec<A, B: From<A>>(v: Vec<A>) -> Vec<B> { v.into_iter().map(Into::into).collect() }

    macro_rules! proj_from {
        ($src:ty => $dst:ty, |$r:ident| { copy: [$($c:ident),* $(,)?] $(, $($k:ident : $v:expr),* $(,)?)? }) => {
            impl From<$src> for $dst { fn from($r: $src) -> Self { Self { $($c: $r.$c,)* $($($k: $v,)*)? } } }
        };
    }

    pub(super) fn dashboard_news(mut news: models::NewsSnapshot, lang: &str) -> models::NewsSnapshot {
        let summary = if lang == "ko" { "예정된 쿼터 리셋" } else { "Scheduled quota reset" };
        for reset in &mut news.upcoming_resets {
            reset.author = reset.provider.display_name().to_owned();
            reset.summary = summary.into();
        }
        news
    }

    fn map_auto_redeem_status(s: &models::AutoRedeemStatusSummary) -> RemoteAutoRedeemStatus {
        RemoteAutoRedeemStatus {
            armed_count: s.armed_count,
            keep_awake_active: s.keep_awake_active,
            next_credit_label: s.next_credit_label.as_deref().map(public_text),
            next_account_label: s.next_account_label.as_deref().map(public_text),
            next_provider: s.next_provider.map(map_provider),
            next_expires_at: iso(s.next_expires_at),
            next_trigger_at: iso(s.next_trigger_at),
            next_usable_now: s.next_usable_now,
            next_has_usage: s.next_has_usage,
            next_skip_reason: s.next_skip_reason.as_deref().map(public_text),
            last_attempt_at: iso(s.last_attempt_at),
            last_attempt_outcome: s.last_attempt_outcome.as_deref().map(public_text),
            last_attempt_error: s.last_attempt_error.as_deref().map(public_text),
            last_attempt_provider: s.last_attempt_provider.map(map_provider),
            last_attempt_account_label: s.last_attempt_account_label.as_deref().map(public_text),
            last_attempt_credit_label: s.last_attempt_credit_label.as_deref().map(public_text),
            last_attempt_detail: s.last_attempt_detail.as_deref().map(public_text),
        }
    }

    pub(super) fn project(
        snapshot: &models::PersistedStore, dash: models::DashboardResponse,
        usage: analytics::UsageAnalytics, monthly: Option<&analytics::UsageAnalytics>,
        auto_redeem: Option<&models::AutoRedeemStatusSummary>,
    ) -> RemoteQuotas {
        let baseline = monthly.unwrap_or(&usage);
        let by_id: HashMap<_, _> = snapshot.accounts.iter().map(|a| (a.id.as_str(), a)).collect();
        let accounts = dash.accounts.into_iter().map(|acc| {
            let startable = by_id.get(acc.id.as_str())
                .map(|r| crate::startable_5h_windows(r, dash.generated_at).into_iter().map(|(id, _)| id).collect())
                .unwrap_or_default();
            account_card(acc, startable)
        }).collect();
        RemoteQuotas {
            generated_at: dash.generated_at.to_rfc3339(), range: usage.range.clone(),
            notifications_enabled: dash.notifications.enabled, auto_start_5h_enabled: dash.auto_start_5h.enabled,
            monthly_utilization_pct: baseline.overall_utilization_pct, monthly_utilized_usd: Some(baseline.total_utilized_usd),
            summary: dash.summary.into(), recommendations: map_vec(dash.recommendations), accounts,
            timeline: dash.timeline.into_iter().filter(|e| matches!(e.kind.as_str(),
                "weekly_reset" | "final_cycle" | "banked_expiry" | "subscription_end" | "renewal"
                | "credit_expiry" | "perk_credit_expiry" | "global_reset" | "promo_expiry"
            )).map(Into::into).collect(),
            analytics: Some(usage.into()),
            auto_redeem_status: auto_redeem.map(map_auto_redeem_status),
            protected_capacity: dash.protected_capacity.into_iter().map(|p| RemoteProtectedCapacity {
                provider: map_provider(p.provider),
                protected_pct: p.protected_pct,
                protected_until: iso(p.protected_until),
                note: p.note.map(|n| public_text(&n)),
            }).collect(),
        }
    }

    fn account_card(r: models::PublicAccount, startable_window_ids: Vec<String>) -> RemoteAccountCard {
        RemoteAccountCard {
            id: r.id, provider: map_provider(r.provider), provider_name: r.provider_name, label: public_text(&r.label),
            plan: r.plan, tier_label: r.token_estimate.tier_label.clone(), has_credentials: r.has_credentials,
            is_active_local: r.is_active_local, enabled: r.enabled, burn_score: r.burn_score, burn_reasons: pub_vec(&r.burn_reasons),
            auto_renew: r.billing.auto_renew, monthly_cost: r.billing.monthly_cost, currency: r.billing.currency,
            next_renewal_iso: r.next_renewal_iso, renewal_days_left: r.renewal_days_left,
            extra_credits_balance: r.extra_credits_balance, extra_credits_is_prepaid: r.billing.extra_credits_is_prepaid,
            manual_promo_credits_usd: r.billing.manual_promo_credits_usd,
            manual_promo_credits_expires_at: r.billing.manual_promo_credits_expires_at,
            windows: map_vec(r.windows), session_5h_mode: r.session_5h_mode.map(|m| m.as_str().to_owned()),
            startable_window_ids, banked_resets: map_vec(r.banked_resets), token_estimate: r.token_estimate.into(),
            last_synced_at: iso(r.last_synced_at), sync_failed: r.last_error.is_some(),
            perks: r.perks.items.into_iter().filter(|p| p.availability != "unavailable_in_region").map(Into::into).collect(),
        }
    }

    proj_from!(models::DashboardSummary => RemoteDashboardSummary, |r| {
        copy: [total_accounts, total_banked_resets, expiring_banked_resets_72h, expiring_banked_resets_7d,
            upcoming_renewals_7d, ending_subscriptions_7d, ending_subscriptions_14d, total_remaining_tokens,
            total_banked_tokens, total_available_tokens, total_remaining_weekly_value_usd,
            total_available_value_usd, monthly_cost_krw, monthly_cost_usd]
    });
    proj_from!(models::BurnRecommendation => RemoteBurnRecommendation, |r| {
        copy: [rank, account_id, provider_name, tier_label, score, urgency, session_remaining, weekly_remaining,
            remaining_weekly_tokens, total_available_tokens, remaining_weekly_value_usd, total_available_value_usd,
            banked_count, earliest_banked_expiry_hours, renewal_days_left, auto_renew, subscription_cutoff_risk, surviving_banked_count,
            protected_pct, eligible_remaining_pct],
        provider: map_provider(r.provider), label: public_text(&r.label), headline: public_text(&r.headline),
        action_tip: public_text(&r.action_tip), reasons: pub_vec(&r.reasons), session_5h_mode: r.session_5h_mode.map(|m| m.as_str().to_owned()),
        policy_note: r.policy_note.map(|n| public_text(&n)),
    });
    proj_from!(models::SubscriptionPerk => RemotePerk, |r| {
        copy: [id, availability, resets_monthly, requires_claim, claimed, estimated_monthly_usd],
        title: public_text(&r.title), summary: public_text(&r.summary),
    });
    proj_from!(models::QuotaWindow => RemoteQuotaWindow, |r| {
        copy: [id, remaining_percent, used_percent, window_seconds], label: public_text(&r.label), resets_at: iso(r.resets_at),
    });
    proj_from!(models::BankedResetCredit => RemoteBankedReset, |r| {
        copy: [survival_policy, usable_now, use_requires_limit], id: display_id(&r.id), label: public_text(&r.label),
        expires_at: iso(r.expires_at), effective_expires_at: iso(r.effective_expires_at),
        cutoff_by_subscription: r.cutoff_by_subscription.unwrap_or(false),
    });
    proj_from!(models::TokenEstimate => RemoteTokenEstimate, |r| {
        copy: [effective_monthly_usd, weekly_capacity_tokens, remaining_weekly_tokens, banked_reset_tokens,
            total_available_tokens, remaining_weekly_value_usd, banked_reset_value_usd, total_available_value_usd,
            daily_burn_target_usd, actual_7d_tokens],
        tier_label: public_text(&r.tier_label), burn_pace: r.burn_pace.map(Into::into), burn_plan: r.burn_plan.map(Into::into),
    });
    proj_from!(models::BurnPace => RemoteBurnPace, |r| {
        copy: [avg_daily_tokens, required_daily_tokens, projected_waste_tokens, projected_days_to_empty, status],
        daily_history: map_vec(r.daily_history),
    });
    proj_from!(models::DailyTokenBucket => RemoteDailyTokenBucket, |r| { copy: [date, tokens] });
    proj_from!(models::BurnPlan => RemoteBurnPlan, |r| {
        copy: [must_burn_usd, must_burn_tokens, firm_usd, conditional_usd, banked_included, pressure_usd_per_day],
        deadline_at: iso(r.deadline_at),
    });
    proj_from!(models::TimelineEvent => RemoteTimelineEvent, |r| {
        copy: [kind, days_from_now, account_id, urgent, value_usd, tokens, remaining_percent, policy_tag, policy_note],
        id: display_id(&r.id), at: r.at.to_rfc3339(), nominal_at: iso(r.nominal_at), provider: r.provider.map(map_provider),
        account_label: public_text(&r.account_label), title: public_text(&r.title), detail: public_text(&r.detail),
    });
    proj_from!(analytics::UsageAnalytics => RemoteUsageAnalytics, |r| {
        copy: [range, billed_months, monthly_subscription_usd, period_subscription_usd, overall_utilization_pct,
            api_equivalent_usd_30d, roi_multiplier, total_tokens_30d, total_sessions_30d, archive_since],
        total_utilized_usd: Some(r.total_utilized_usd), total_idle_usd: Some(r.total_idle_usd),
        archive_days: Some(u32::try_from(r.archive_days).unwrap_or(u32::MAX)),
        chart_buckets: if r.chart_buckets.is_empty() {
            r.daily_14d.into_iter().map(|d| RemoteChartBucket {
                label: d.date.get(5..).unwrap_or(&d.date).to_owned(), key: d.date,
                tokens: d.tokens, api_usd: d.api_usd, granularity: "day".into(),
            }).collect()
        } else { map_vec(r.chart_buckets) },
        by_account: map_vec(r.by_account), by_provider: map_vec(r.by_provider),
        top_models: map_vec(r.top_models), top_projects: map_vec(r.top_projects),
    });
    proj_from!(analytics::AccountEfficiencyRow => RemoteAccountEfficiency, |r| {
        copy: [account_id, provider_name, tier_label, monthly_subscription_usd, period_subscription_usd, utilization_pct,
            utilized_usd, idle_usd, status, tracked_days, active_days, full_burn_weeks, is_estimated],
        label: public_text(&r.label), provider: map_provider(r.provider),
    });
    proj_from!(analytics::ProviderSpendRow => RemoteProviderSpend, |r| {
        copy: [tokens, local_tokens, api_usd, monthly_subscription_usd, period_subscription_usd, utilization_pct,
            utilized_usd, idle_usd, active_days, status, roi_multiplier, sessions, fast_tokens],
        provider: map_provider(r.provider), provider_name: public_text(&r.provider_name),
    });
    proj_from!(analytics::ModelSpendRow => RemoteModelSpend, |r| {
        copy: [tokens, api_usd], model: public_text(&r.model),
        provider: map_provider(r.provider), speed_tier: r.speed_tier.as_deref().map(public_text),
    });
    proj_from!(analytics::ProjectSpendRow => RemoteProjectSpend, |r| {
        copy: [project, tokens, api_usd, sessions], provider: map_provider(r.provider),
    });
    proj_from!(analytics::ChartSpendBucket => RemoteChartBucket, |r| {
        copy: [key, tokens, api_usd, granularity], label: public_text(&r.label),
    });
}

fn remote_start_5h_error(error: crate::Start5hError, lang: &str) -> Result<RemoteActionReply, String> {
    match error {
        crate::Start5hError::AccountNotFound => Err("account_not_found".into()),
        crate::Start5hError::Provider(_) => Err("start_failed".into()),
        _ => Ok(RemoteActionReply { ok: false, message: Some(error.message(lang).into()), quotas: None }),
    }
}

fn native_session_watcher() -> harness::ws::SessionWatcher {
    harness::ws::SessionWatcher {
        stamp: Arc::new(watch_session_stamp),
        load: Arc::new(load_watched_transcript),
    }
}

impl RemoteBridge for AppRemoteBridge {
    fn advertised_endpoints(&self) -> Bf<'_, Vec<String>> {
        Box::pin(async move { self.state.upgrade().map(|s| s.remote.advertised_endpoints()).unwrap_or_default() })
    }
    fn capabilities(&self) -> Bf<'_, Vec<ProviderCapabilities>> { Box::pin(self.harness.bootstrap_capabilities()) }
    fn cook_order(&self) -> Bf<'_, Vec<CookOrderProjection>> {
        Box::pin(async move { match self.state.upgrade() { Some(s) => project_cook_order(&s).await, None => Vec::new() } })
    }
    fn alert_head(&self) -> Bf<'_, AlertCursor> { Box::pin(async { self.harness.mobile_alerts().head_cursor() }) }
    fn bot_decision_revision(&self) -> u64 { self.harness.mobile_alerts().bot_decision_revision() }
    fn recent_alerts(&self) -> Bf<'_, Vec<MobileAlert>> {
        Box::pin(async {
            let mut alerts = self.harness.mobile_alerts().recent_alerts(harness::mobile_alerts::HISTORY_LIMIT);
            alerts.retain(|a| self.harness.alert_visible(a));
            alerts.drain(..alerts.len().saturating_sub(128));
            alerts
        })
    }
    fn quotas(&self, query: RemoteQuotasQuery) -> Bf<'_, Result<RemoteQuotas, String>> {
        Box::pin(async move {
            use crate::analytics::AnalyticsRange;
            let state = self.state.upgrade().ok_or("unavailable")?;
            let (snapshot, news) = (state.store.snapshot_arc().await, state.news.read().await.clone());
            let lang = if query.lang.as_deref() == Some("ko") { "ko" } else { "en" };
            let range = AnalyticsRange::from_str_lossy(query.range.as_deref());
            let attempts = state.auto_redeem_state.lock().await.clone();
            let last = state.auto_redeem_last.lock().unwrap_or_else(|e| e.into_inner()).clone();
            tokio::task::spawn_blocking(move || {
                let dash = crate::advisor::build_dashboard(&snapshot, quota_projection::dashboard_news(news, lang), lang);
                let awake = crate::should_keep_awake_for_banked_redeem(&snapshot, &attempts, dash.generated_at);
                let status = crate::auto_redeem_status_summary(&snapshot, &attempts, last, awake, lang, dash.generated_at);
                let usage = crate::analytics_for_dashboard(&snapshot, &dash, range);
                let monthly = (range != AnalyticsRange::Days30)
                    .then(|| crate::analytics_for_dashboard(&snapshot, &dash, AnalyticsRange::Days30));
                quota_projection::project(&snapshot, dash, usage, monthly.as_ref(), status.as_ref())
            }).await.map_err(|_| "unavailable".into())
        })
    }
    fn refresh_quotas(&self, req: RemoteRefreshQuotasReq) -> Bf<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("unavailable")?;
            if let Some(id) = req.account_id {
                crate::sync_account_serialized(&state, &id).await.ok_or("account_not_found")?;
            } else {
                crate::refresh_all_accounts(&state).await;
            }
            crate::run_post_sync_passes(&state, false).await;
            self.fresh_quotas(req.lang, req.range).await
        })
    }
    fn start_5h(&self, req: RemoteStart5hReq) -> Bf<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("unavailable")?;
            let start = tokio::spawn(async move {
                crate::start_manual_window(&state, &req.account_id, req.window_id.as_deref()).await?;
                crate::run_post_sync_passes(&state, false).await;
                Ok(())
            }).await.map_err(|_| "unavailable")?;
            if let Err(err) = start { return remote_start_5h_error(err, req.lang.as_deref().unwrap_or("en")); }
            self.fresh_quotas(req.lang, req.range).await
        })
    }
    fn activate_account(&self, dev: AuthenticatedDevice, req: RemoteActivateAccountReq) -> Bf<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("unavailable")?;
            let (_, _, note) = tokio::spawn({
                let state = state.clone();
                async move { crate::switch_active_account_from(&state, provider_kind(req.provider), &req.account_id, "remote", None, Some(&dev.device_id)).await }
            }).await.map_err(|_| "unavailable")?.map_err(|_| "activation_failed")?;
            Ok(RemoteActionReply { message: note.map(|n| crate::switch_note(&n, state.language()).to_owned()), ..ok_reply() })
        })
    }
    fn toggle_notifications(&self, req: RemoteToggleNotificationsReq) -> Bf<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("unavailable")?;
            let _guard = state.notification_settings_lock.lock().await;
            let mut settings = state.store.snapshot_arc().await.notifications.clone();
            settings.enabled = req.enabled;
            state.store.update_notifications(settings).await.map_err(|_| "unavailable")?;
            crate::run_auto_failover(&state.switch_checks);
            Ok(ok_reply())
        })
    }
    fn list_threads(&self) -> Bf<'_, Vec<HarnessThreadSummary>> { Box::pin(async move { self.harness.list_threads() }) }
    fn get_snapshot(&self, id: String) -> Bf<'_, Option<ThreadSnapshot>> { Box::pin(async move { self.harness.get_snapshot(&id) }) }
    fn recent_sessions(&self) -> Bf<'_, Vec<RemoteRecentSession>> { Box::pin(self.visible_recent_sessions()) }
    fn normalize_search_query(&self, q: &str) -> String { crate::sessions::compose_hangul(q) }
    fn search_sessions(&self, q: RemoteSessionSearchQuery) -> Bf<'_, RemoteSessionSearchReply> {
        Box::pin(async move { search_unified_live_and_recent(&self.harness, q, true, false).await })
    }
    fn recent_cwds(&self) -> Bf<'_, Vec<RecentWorkspace>> {
        Box::pin(async move {
            let (sessions, harness) = (self.recent_candidates().await, self.harness.clone());
            tokio::task::spawn_blocking(move || {
                project_recent_cwds(balanced_recent_sessions(&sessions, |p, id| harness.may_resume(p, id)))
            }).await.unwrap_or_default()
        })
    }
    fn session_transcript<'a>(&'a self, p: Provider, id: &'a str) -> Bf<'a, Result<RemoteSessionTranscript, String>> {
        Box::pin(async move {
            let (kind, id, harness) = (provider_kind(p), id.to_owned(), self.harness.clone());
            tokio::task::spawn_blocking(move || {
                detail_under_id(kind, &id).ok_or_else(|| "not_found".to_owned())
                    .and_then(|detail| project_transcript(detail, |p, id| harness.may_resume(p, id)))
            }).await.unwrap_or_else(|_| Err("not_found".into()))
        })
    }
    fn queue_session_prompt(&self, dev: AuthenticatedDevice, p: Provider, id: String, prompt: String) -> Bf<'_, Result<String, String>> {
        Box::pin(async move {
            if p != Provider::Codex { return Err("unsupported".into()); }
            let detail = tokio::task::spawn_blocking(move || crate::sessions::get_session_detail(provider_kind(p), &id))
                .await.ok().flatten().ok_or("not_found")?;
            let resume_id = detail.summary.resume_id.as_deref()
                .filter(|rid| !detail.summary.is_background_worker && self.acting_for(&dev).may_resume(Provider::Codex, rid))
                .ok_or("not_found")?
                .to_owned();
            let extra_dirs = tokio::task::spawn_blocking(harness::cli_dirs).await.unwrap_or_default();
            crate::sessions::queue_codex_prompt_for_session(&resume_id, detail.summary.cwd.as_deref(), &prompt, &extra_dirs).await
        })
    }
    fn close_thread<'a>(&'a self, dev: AuthenticatedDevice, tid: &'a str) -> Bf<'a, Result<(), String>> {
        Box::pin(async move { self.acting_for(&dev).close_thread(tid).await })
    }
    fn create_thread(
        &self, dev: AuthenticatedDevice, p: Provider, cwd: Option<String>, rid: Option<String>,
        s: Option<ProviderSettings>, prompt: Option<String>, cmd: String,
    ) -> Bf<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async move { self.acting_for(&dev).create_thread(p, cwd, rid, s, prompt, &cmd).await })
    }
    fn create_thread_from_request(&self, dev: AuthenticatedDevice, r: remote::router::Create) -> Bf<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async move {
            self.acting_for(&dev).create_thread_with_worktree(
                r.provider, r.cwd, r.resume_id, r.continue_from, r.settings, r.initial_prompt, r.create_worktree, &r.command_id,
            ).await
        })
    }
    fn send_turn(
        &self, dev: AuthenticatedDevice, tid: String, prompt: String, s: Option<ProviderSettings>, cmd: String,
    ) -> Bf<'_, Result<Option<String>, String>> {
        Box::pin(async move { Ok(Some(self.acting_for(&dev).send_turn(&tid, &prompt, s, &cmd).await?.turn_id)) })
    }
    fn send_turn_with_attachments(
        &self, dev: AuthenticatedDevice, tid: String, prompt: String, s: Option<ProviderSettings>, ids: Vec<String>, cmd: String,
    ) -> Bf<'_, Result<Option<String>, String>> {
        Box::pin(async move {
            let mut refs = Vec::with_capacity(ids.len());
            for id in ids {
                if !desktop_harness::valid_attachment_id(&id) { return Err("attachment_not_allowed".into()); }
                if !self.may_use_attachment(&dev, &id).await { return Err("attachment_not_found".into()); }
                refs.push(AttachmentRef { path: self.attachments.join(id).to_string_lossy().into_owned(), mime: None });
            }
            Ok(Some(self.acting_for(&dev).send_turn_with_attachments(&tid, &prompt, s, &refs, &cmd).await?.turn_id))
        })
    }
    fn upload_attachment(&self, dev: AuthenticatedDevice, upload: remote::router::AttachmentUpload) -> Bf<'_, Result<AttachmentUploadResponse, String>> {
        Box::pin(self.store_staged(dev, move |dir| desktop_harness::store_remote_upload(dir, upload)))
    }
    fn upload_attachment_raw(&self, dev: AuthenticatedDevice, upload: remote::router::RawAttachmentUpload) -> Bf<'_, Result<AttachmentUploadResponse, String>> {
        Box::pin(self.store_staged(dev, move |dir| desktop_harness::store_remote_upload_raw(dir, upload)))
    }
    fn get_attachment(&self, dev: AuthenticatedDevice, id: String, headers: HeaderMap) -> Bf<'_, Response> {
        Box::pin(async move {
            if !self.may_use_attachment(&dev, &id).await { return err_json(StatusCode::NOT_FOUND, "attachment_not_found"); }
            desktop_harness::sweep_and_serve(self.attachments.clone(), id, headers).await
        })
    }
    fn steer_turn(&self, dev: AuthenticatedDevice, tid: String, exp: String, prompt: String, cmd: String) -> Bf<'_, Result<(), String>> {
        Box::pin(async move { self.acting_for(&dev).steer_turn(&tid, &exp, &prompt, &cmd).await })
    }
    fn interrupt_turn(&self, dev: AuthenticatedDevice, tid: String, turn: Option<String>, cmd: String) -> Bf<'_, Result<(), String>> {
        Box::pin(async move { self.acting_for(&dev).interrupt_turn(&tid, turn.as_deref(), &cmd).await })
    }
    fn resolve_approval(&self, dev: AuthenticatedDevice, aid: String, res: ApprovalResolution) -> Bf<'_, Result<(), String>> {
        Box::pin(async move { self.acting_for(&dev).resolve_approval(&aid, res) })
    }
    fn relay_preview(&self, dev: AuthenticatedDevice, req: RemoteRelayPreviewReq) -> Bf<'_, Result<RemoteRelayPreview, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("gateway stopped")?;
            handle_remote_relay_preview(&state, Some(&dev), &req).await
        })
    }
    fn relay_execute(&self, dev: AuthenticatedDevice, req: RemoteRelayExecuteReq) -> Bf<'_, Result<RemoteRelayExecuteReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("gateway stopped")?;
            handle_remote_relay_execute(&state, Some(&dev), &req).await
        })
    }
    fn thread_recovery(&self, thread_id: String) -> Bf<'_, Result<ThreadRecoveryContext, String>> {
        Box::pin(async move { crate::recovery::build_recovery_context(&self.harness, &thread_id).await })
    }
    fn recover_thread(&self, dev: AuthenticatedDevice, thread_id: String, req: ThreadRecoverReq) -> Bf<'_, Result<ThreadRecoverReply, String>> {
        Box::pin(async move { crate::recovery::recover_thread(&self.acting_for(&dev), &thread_id, &req).await })
    }
    fn dismiss_thread_recovery(&self, dev: AuthenticatedDevice, thread_id: String) -> Bf<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async move { crate::recovery::dismiss_recovery(&self.acting_for(&dev), &thread_id) })
    }
    fn remote_bots(&self) -> Bf<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(remote_bots_unavailable)?;
            remote_bots_with_manager(&state.bots).await
        })
    }
    fn remote_bot_runs(&self, bot_id: String, limit: Option<i64>) -> Bf<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(remote_bots_unavailable)?;
            remote_bot_runs_with_manager(&state.bots, &bot_id, limit).await
        })
    }
    fn remote_bot_dry_run(&self, bot_id: String) -> Bf<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(remote_bots_unavailable)?;
            remote_bot_dry_run_with_manager(&state.bots, &bot_id).await
        })
    }
    fn remote_bot_needs_you(&self, status: Option<String>) -> Bf<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(remote_bots_unavailable)?;
            remote_bot_needs_you_with_manager(&state.bots, status.as_deref()).await
        })
    }
    fn remote_bot_run(&self, dev: AuthenticatedDevice, bot_id: String) -> Bf<'_, Result<(StatusCode, Value), (StatusCode, Value)>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(remote_bots_unavailable)?;
            remote_bot_run_with_manager(&state.bots, &dev, &bot_id).await
        })
    }
    fn remote_bot_toggle(&self, dev: AuthenticatedDevice, bot_id: String, enabled: bool) -> Bf<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(remote_bots_unavailable)?;
            remote_bot_toggle_with_manager(&state.bots, &dev, &bot_id, enabled).await
        })
    }
    fn remote_bot_respond_needs_you(
        &self,
        dev: AuthenticatedDevice,
        item_id: String,
        action_id: String,
        note: Option<String>,
    ) -> Bf<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or_else(remote_bots_unavailable)?;
            remote_bot_respond_needs_you_with_manager(&state.bots, &dev, &item_id, action_id, note).await
        })
    }
    fn handle_ws(&self, socket: WebSocket, dev: AuthenticatedDevice, revoke_rx: broadcast::Receiver<String>) -> Bf<'_, ()> {
        self.handle_ws_with_shutdown(socket, dev, revoke_rx, None)
    }
    fn handle_ws_with_shutdown(&self, socket: WebSocket, dev: AuthenticatedDevice, revoke_rx: broadcast::Receiver<String>, shutdown: Option<tokio::sync::watch::Receiver<bool>>) -> Bf<'_, ()> {
        self.handle_ws_with_proxy(socket, dev, revoke_rx, shutdown, remote::router::ProxiedBy::Direct)
    }
    fn handle_ws_with_proxy(
        &self,
        socket: WebSocket,
        dev: AuthenticatedDevice,
        revoke_rx: broadcast::Receiver<String>,
        shutdown: Option<tokio::sync::watch::Receiver<bool>>,
        proxied: remote::router::ProxiedBy,
    ) -> Bf<'_, ()> {
        Box::pin(async move {
            let (auth, id) = (self.auth.clone(), dev.device_id.clone());
            let scope = move || auth.device(&id).map(|d| harness::RemoteScope { write: d.allow_write, approvals: d.allow_approvals });
            let heartbeat = if proxied == remote::router::ProxiedBy::Cloudflare {
                harness::ws::WsHeartbeat::cloudflare_proxy()
            } else {
                harness::ws::WsHeartbeat::direct()
            };
            let resolve = self.ws_attachment_resolver(dev.device_id.clone());
            harness::ws::serve_ws_with_heartbeat(socket, self.harness.clone(), self.cook_order(),
                Some(harness::ws::WsDevice { id: dev.device_id, revocations: revoke_rx, scope: Box::new(scope) }),
                Some(native_session_watcher()), shutdown, heartbeat, Some(resolve)).await;
        })
    }
}

fn remote_bots_unavailable() -> (StatusCode, Value) {
    (StatusCode::SERVICE_UNAVAILABLE, json!({ "ok": false, "code": "unavailable", "error": "gateway unavailable" }))
}

fn map_remote_bot_err(err: crate::bots::BotError) -> (StatusCode, Value) {
    let (status, body) = crate::bots::api::map_bot_error(&err);
    (status, serde_json::to_value(body).unwrap_or_else(|_| json!({ "ok": false, "error": "bot request failed" })))
}

async fn remote_bots_with_manager(bots: &crate::bots::BotManager) -> Result<Value, (StatusCode, Value)> {
    let list = bots.list_bots().await;
    let ny = bots.list_needs_you(false).await;
    Ok(json!({
        "bots": list.bots.into_iter().map(sanitize_remote_bot_view).collect::<Vec<_>>(),
        "needs_you": ny.items.into_iter().map(sanitize_remote_needs_you_item).collect::<Vec<_>>(),
        "active_run_count": list.active_run_count,
        "pending_needs_you_count": list.pending_needs_you_count,
        "generated_at": chrono::Utc::now().to_rfc3339(),
    }))
}

async fn remote_bot_runs_with_manager(
    bots: &crate::bots::BotManager,
    bot_id: &str,
    limit: Option<i64>,
) -> Result<Value, (StatusCode, Value)> {
    let id = crate::bots::api::validate_resource_id(bot_id, "bot id").map_err(map_remote_bot_err)?;
    let clamped = crate::bots::api::clamp_runs_limit(limit);
    let resp = bots.list_runs(&id, clamped).await.map_err(map_remote_bot_err)?;
    Ok(json!({
        "bot_id": resp.bot_id,
        "runs": resp.runs.into_iter().map(sanitize_remote_bot_run).collect::<Vec<_>>(),
    }))
}

async fn remote_bot_dry_run_with_manager(
    bots: &crate::bots::BotManager,
    bot_id: &str,
) -> Result<Value, (StatusCode, Value)> {
    let id = crate::bots::api::validate_resource_id(bot_id, "bot id").map_err(map_remote_bot_err)?;
    let report = bots.dry_run(&id).await.map_err(map_remote_bot_err)?;
    Ok(sanitize_remote_dry_run_value(
        serde_json::to_value(report).map_err(|_| remote_bots_unavailable())?,
    ))
}

async fn remote_bot_needs_you_with_manager(
    bots: &crate::bots::BotManager,
    status: Option<&str>,
) -> Result<Value, (StatusCode, Value)> {
    let include_resolved = crate::bots::api::parse_needs_you_include_resolved(status).map_err(map_remote_bot_err)?;
    let resp = bots.list_needs_you(include_resolved).await;
    Ok(json!({
        "items": resp.items.into_iter().map(sanitize_remote_needs_you_item).collect::<Vec<_>>(),
        "pending_count": resp.pending_count,
    }))
}

async fn remote_bot_run_with_manager(
    bots: &crate::bots::BotManager,
    dev: &AuthenticatedDevice,
    bot_id: &str,
) -> Result<(StatusCode, Value), (StatusCode, Value)> {
    if !dev.allow_write {
        return Err((StatusCode::FORBIDDEN, json!({"error": "write access required"})));
    }
    let id = crate::bots::api::validate_resource_id(bot_id, "bot id").map_err(map_remote_bot_err)?;
    let existing = bots.get_bot(&id).await.map_err(map_remote_bot_err)?;
    if existing.spec.permission_mode == crate::bots::BotPermissionMode::WorktreeWrite && !dev.allow_approvals {
        return Err((StatusCode::FORBIDDEN, json!({"error": "approval access required"})));
    }
    let outcome = bots
        .dispatch_run(&id, crate::bots::BotRunTrigger::Manual, false, false)
        .await
        .map_err(map_remote_bot_err)?;
    let (status, mut payload) = crate::bots::api::map_dispatch_outcome(outcome);
    payload = sanitize_remote_dry_run_value(payload);
    if let Ok(bot) = bots.get_bot(&id).await
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("bot".into(), sanitize_remote_bot_view(bot));
    }
    Ok((status, payload))
}

async fn remote_bot_toggle_with_manager(
    bots: &crate::bots::BotManager,
    dev: &AuthenticatedDevice,
    bot_id: &str,
    enabled: bool,
) -> Result<Value, (StatusCode, Value)> {
    if !dev.allow_write {
        return Err((StatusCode::FORBIDDEN, json!({"error": "write access required"})));
    }
    let id = crate::bots::api::validate_resource_id(bot_id, "bot id").map_err(map_remote_bot_err)?;
    if enabled {
        let existing = bots.get_bot(&id).await.map_err(map_remote_bot_err)?;
        if existing.spec.permission_mode == crate::bots::BotPermissionMode::WorktreeWrite && !dev.allow_approvals {
            return Err((StatusCode::FORBIDDEN, json!({"error": "approval access required"})));
        }
    }
    let bot = bots
        .update_bot(&id, crate::bots::UpdateBotRequest { enabled: Some(enabled), ..Default::default() })
        .await
        .map_err(map_remote_bot_err)?;
    let confirmed = bot.spec.enabled;
    Ok(json!({
        "ok": true,
        "enabled": confirmed,
        "bot": sanitize_remote_bot_view(bot),
    }))
}

async fn remote_bot_respond_needs_you_with_manager(
    bots: &crate::bots::BotManager,
    dev: &AuthenticatedDevice,
    item_id: &str,
    action_id: String,
    note: Option<String>,
) -> Result<Value, (StatusCode, Value)> {
    if !dev.allow_approvals {
        return Err((StatusCode::FORBIDDEN, json!({"error": "approval access required"})));
    }
    let clean_item_id = crate::bots::api::validate_resource_id(item_id, "item_id").map_err(map_remote_bot_err)?;
    let reply = bots
        .respond_needs_you(&clean_item_id, crate::bots::RespondNeedsYouRequest { action_id, note })
        .await
        .map_err(map_remote_bot_err)?;
    let safe_msg = reply
        .message
        .as_deref()
        .map(|m| crate::bots::api::sanitize_error_message(m, "completed"));
    Ok(json!({
        "ok": reply.ok,
        "item": sanitize_remote_needs_you_item(reply.item),
        "message": safe_msg,
    }))
}

fn project_remote_folder_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if last.is_empty()
        || matches!(last, "." | ".." | "~")
        || (last.len() == 2 && last.as_bytes()[1] == b':' && last.as_bytes()[0].is_ascii_alphabetic())
    {
        return None;
    }
    Some(last.to_owned())
}

fn sanitize_remote_bot_view(mut view: crate::bots::BotView) -> Value {
    let folder = project_remote_folder_basename(&view.spec.cwd).unwrap_or_default();
    view.spec.cwd = folder.clone();
    // Never ship raw unredacted prompt text to remote devices; mobile UI only displays summary metadata.
    view.spec.prompt.clear();
    if let Some(desc) = view.spec.description.take() {
        let (redacted, _) = crate::vault::redact_secrets_in_text(&desc);
        view.spec.description = Some(harness::mobile_alerts::public_text(&redacted));
    }
    view.spec.name = harness::mobile_alerts::public_text(&view.spec.name);
    let mut val = serde_json::to_value(view).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("project".into(), json!(folder));
    }
    val
}

fn sanitize_gate_map(gate: &mut serde_json::Map<String, Value>) {
    if let Some(lbl) = gate
        .get("selected_account_label")
        .and_then(Value::as_str)
        .map(harness::mobile_alerts::public_text)
    {
        gate.insert("selected_account_label".into(), json!(lbl));
    }
    if let Some(cands) = gate.get_mut("candidates").and_then(Value::as_array_mut) {
        for cand in cands {
            if let Some(obj) = cand.as_object_mut() {
                if let Some(lbl) = obj
                    .get("label")
                    .and_then(Value::as_str)
                    .map(harness::mobile_alerts::public_text)
                {
                    obj.insert("label".into(), json!(lbl));
                }
                if let Some(det) = obj
                    .get("detail")
                    .and_then(Value::as_str)
                    .map(harness::mobile_alerts::public_text)
                {
                    obj.insert("detail".into(), json!(det));
                }
            }
        }
    }
}

fn sanitize_remote_bot_run(mut rec: crate::bots::BotRunRecord) -> Value {
    let wt_folder = rec.worktree_path.take().and_then(|p| project_remote_folder_basename(&p));
    rec.bot_name = harness::mobile_alerts::public_text(&rec.bot_name);
    rec.account_label = rec.account_label.map(|l| harness::mobile_alerts::public_text(&l));
    rec.summary = harness::mobile_alerts::public_text(&rec.summary);
    let mut val = serde_json::to_value(rec).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        if let Some(folder) = wt_folder {
            obj.insert("worktree_folder".into(), json!(folder));
        }
        if let Some(gate_obj) = obj.get_mut("gate_decision").and_then(Value::as_object_mut) {
            sanitize_gate_map(gate_obj);
        }
    }
    val
}

fn sanitize_remote_needs_you_item(mut item: crate::bots::NeedsYouItem) -> Value {
    // A legacy worktree path identifies the repository, but loses the dispatch subdirectory.
    item.project = item.project.as_deref().and_then(project_remote_folder_basename);
    let wt_folder = item.worktree_path.take().and_then(|p| project_remote_folder_basename(&p));
    item.bot_name = harness::mobile_alerts::public_text(&item.bot_name);
    item.title = harness::mobile_alerts::public_text(&item.title);
    item.summary = harness::mobile_alerts::public_text(&item.summary);
    let mut val = serde_json::to_value(item).unwrap_or_else(|_| json!({}));
    if let (Some(obj), Some(folder)) = (val.as_object_mut(), wt_folder) {
        obj.insert("worktree_folder".into(), json!(folder));
    }
    val
}

fn sanitize_remote_dry_run_value(mut val: Value) -> Value {
    if let Some(obj) = val.as_object_mut() {
        sanitize_gate_map(obj);
        if let Some(gate_obj) = obj.get_mut("gate").and_then(Value::as_object_mut) {
            sanitize_gate_map(gate_obj);
        }
        if let Some(gate_obj) = obj.get_mut("gate_decision").and_then(Value::as_object_mut) {
            sanitize_gate_map(gate_obj);
        }
        if let Some(run_obj) = obj.get_mut("run").and_then(Value::as_object_mut) {
            for field in ["account_label", "bot_name", "summary"] {
                if let Some(masked) = run_obj
                    .get(field)
                    .and_then(Value::as_str)
                    .map(harness::mobile_alerts::public_text)
                {
                    run_obj.insert(field.into(), json!(masked));
                }
            }
            if let Some(gate_obj) = run_obj.get_mut("gate_decision").and_then(Value::as_object_mut) {
                sanitize_gate_map(gate_obj);
            }
        }
    }
    val
}

pub async fn ws_chat(State(state): App, headers: HeaderMap, ws: WebSocketUpgrade) -> impl IntoResponse {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) && !is_allowed_origin(origin) {
        return (StatusCode::FORBIDDEN, "Forbidden origin").into_response();
    }
    ws.max_message_size(2 * 1024 * 1024).on_upgrade(move |socket| async move {
        harness::ws::serve_ws_with_watcher(socket, state.harness.clone(), project_cook_order(&state), None, Some(native_session_watcher())).await;
    }).into_response()
}

pub async fn get_harness_capabilities(State(state): App) -> impl IntoResponse { Json(state.harness.probe_capabilities_fresh().await) }
/// JSON a polling client can revalidate: `304 Not Modified` without a body if it already holds exactly these bytes. The tag
/// is their hash. `no-store` is set here because a tagged reply would otherwise be sent as `no-cache`, and chat titles and
/// paths must stay out of a browser's disk cache. Clients keep the last body themselves.
fn json_if_changed(value: &impl serde::Serialize, headers: &HeaderMap) -> Response {
    use sha2::{Digest, Sha256};
    let Ok(body) = serde_json::to_vec(value) else { return err_json(StatusCode::INTERNAL_SERVER_ERROR, "encode_failed") };
    let etag = header::HeaderValue::from_str(&format!("W/\"{:x}\"", Sha256::digest(&body))).expect("hex is a valid header value");
    let unchanged = crate::etag_matches(headers, &etag);
    let tagged = [
        (header::ETAG, etag),
        (header::CACHE_CONTROL, header::HeaderValue::from_static("no-cache, no-store, must-revalidate")),
    ];
    if unchanged { return (StatusCode::NOT_MODIFIED, tagged).into_response(); }
    (tagged, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}
pub async fn get_harness_threads(State(state): App, headers: HeaderMap) -> Response {
    json_if_changed(&state.harness.list_threads(), &headers)
}

async fn relay_dashboard(state: &AppState) -> Result<models::DashboardResponse, String> {
    let snapshot = state.store.snapshot_arc().await;
    let news = state.news.read().await.clone();
    tokio::task::spawn_blocking(move || crate::advisor::build_dashboard(&snapshot, news, "en"))
        .await.map_err(|_| "unavailable".into())
}

// Host route entry points. Pass the authenticated device from the gateway
// extension for /api/remote/relay/* and None only for local desktop routes.
pub async fn handle_remote_relay_preview(
    state: &AppState, device: Option<&AuthenticatedDevice>, req: &RemoteRelayPreviewReq,
) -> Result<RemoteRelayPreview, String> {
    let dash = relay_dashboard(state).await?;
    crate::relay::build_relay_preview(&state.harness, &dash, req, device.is_some()).await
}

pub async fn handle_remote_relay_execute(
    state: &AppState, device: Option<&AuthenticatedDevice>, req: &RemoteRelayExecuteReq,
) -> Result<RemoteRelayExecuteReply, String> {
    let harness = match device {
        Some(dev) if !dev.allow_write => return Err("permission_denied".into()),
        Some(dev) => state.harness.with_remote_scope(dev.allow_write, dev.allow_approvals),
        None => state.harness.clone(),
    };
    let dash = relay_dashboard(state).await?;
    crate::relay::execute_relay_handoff(&harness, &dash, req, device.is_some()).await
}

pub async fn post_relay_preview(State(state): App, Json(req): Json<RemoteRelayPreviewReq>) -> impl IntoResponse {
    match handle_remote_relay_preview(&state, None, &req).await {
        Ok(preview) => Json(preview).into_response(),
        Err(e) => {
            let code = if e == "thread_not_found" || e == "not_found" { StatusCode::NOT_FOUND } else { StatusCode::BAD_REQUEST };
            (code, Json(serde_json::json!({ "error": e }))).into_response()
        }
    }
}

fn relay_execute_error_status(err: &str) -> StatusCode {
    if err == "thread_not_found" || err == "not_found" {
        StatusCode::NOT_FOUND
    } else if err.starts_with("target_") {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    }
}

pub async fn post_relay_execute(State(state): App, Json(req): Json<RemoteRelayExecuteReq>) -> impl IntoResponse {
    match handle_remote_relay_execute(&state, None, &req).await {
        Ok(reply) => Json(reply).into_response(),
        Err(e) => (relay_execute_error_status(&e), Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

fn recovery_error_status(err: &str) -> StatusCode {
    match err {
        "thread_not_found" | "not_found" => StatusCode::NOT_FOUND,
        "not_interrupted" | "turn_active" => StatusCode::CONFLICT,
        "permission_denied" | "approval_scope_required" | "api_credit_mode_desktop_only" => StatusCode::FORBIDDEN,
        "command_id_required" => StatusCode::BAD_REQUEST,
        _ => StatusCode::BAD_REQUEST,
    }
}

pub async fn get_harness_thread_recovery(State(state): App, Path(id): Path<String>) -> impl IntoResponse {
    match crate::recovery::build_recovery_context(&state.harness, &id).await {
        Ok(ctx) => Json(ctx).into_response(),
        Err(e) => err_json(recovery_error_status(&e), e),
    }
}

pub async fn post_harness_thread_recover(State(state): App, Path(id): Path<String>, Json(req): Json<ThreadRecoverReq>) -> impl IntoResponse {
    match crate::recovery::recover_thread(&state.harness, &id, &req).await {
        Ok(reply) => Json(reply).into_response(),
        Err(e) => err_json(recovery_error_status(&e), e),
    }
}

pub async fn post_harness_thread_recovery_dismiss(State(state): App, Path(id): Path<String>) -> impl IntoResponse {
    match crate::recovery::dismiss_recovery(&state.harness, &id) {
        Ok(thread) => Json(serde_json::json!({ "ok": true, "thread": thread })).into_response(),
        Err(e) => err_json(recovery_error_status(&e), e),
    }
}

pub mod desktop_harness {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{collections::VecDeque, fmt::Write as _, fs, io::{self, Seek, SeekFrom, Write}};
    use tokio::io::AsyncReadExt;

    pub(crate) const MAX_ATTACHMENT_BYTES: usize = 50 * 1024 * 1024;
    const MAX_ENCODED_BYTES: usize = MAX_ATTACHMENT_BYTES.div_ceil(3) * 4;
    pub const REQUEST_LIMIT: usize = MAX_ENCODED_BYTES + 16_384;
    pub(crate) const ATTACHMENT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
    const SWEEP_INTERVAL_SECS: u64 = 15 * 60;
    const STREAM_CHUNK_BYTES: u64 = 65_536;
    const MAX_DISPLAY_NAMES: usize = 4096;
    const ATTACHMENT_CSP: &str = "default-src 'none'; media-src 'self'; img-src 'self'; sandbox";

    pub(crate) fn attachments_dir() -> PathBuf { std::env::temp_dir().join("nocap-attachments") }

    /// Upload ids are bare file names inside the private attachment directory; anything path-like is refused.
    pub(crate) fn valid_attachment_id(id: &str) -> bool {
        (1..=180).contains(&id.len())
            && !id.starts_with('.')
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }

    /// Pure-Rust percent-decoding for `X-Attachment-Name` UTF-8 headers.
    pub(crate) fn percent_decode_utf8(input: &str) -> String {
        fn hex_val(b: u8) -> Option<u8> {
            match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            }
        }
        let bytes = input.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                out.push((hi << 4) | lo);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
    }

    fn ext_of(name: &str) -> Option<String> {
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let (_, ext) = base.rsplit_once('.')?;
        let lower = ext.trim().to_ascii_lowercase();
        (!lower.is_empty()).then_some(lower)
    }

    pub(crate) fn mime_and_kind_for_ext(ext: &str) -> Option<(&'static str, &'static str)> {
        Some(match ext.to_ascii_lowercase().as_str() {
            // Images
            "png" => ("image/png", "image"),
            "jpg" | "jpeg" => ("image/jpeg", "image"),
            "webp" => ("image/webp", "image"),
            "gif" => ("image/gif", "image"),
            "heic" => ("image/heic", "image"),
            "heif" => ("image/heif", "image"),
            "avif" => ("image/avif", "image"),
            "bmp" => ("image/bmp", "image"),
            "tif" | "tiff" => ("image/tiff", "image"),
            // Audio
            "m4a" => ("audio/mp4", "audio"),
            "mp3" => ("audio/mpeg", "audio"),
            "wav" => ("audio/wav", "audio"),
            "ogg" | "oga" => ("audio/ogg", "audio"),
            "opus" => ("audio/opus", "audio"),
            "weba" => ("audio/webm", "audio"),
            "aac" => ("audio/aac", "audio"),
            "flac" => ("audio/flac", "audio"),
            "amr" => ("audio/amr", "audio"),
            // Video
            "mp4" | "m4v" => ("video/mp4", "video"),
            "mov" => ("video/quicktime", "video"),
            "webm" => ("video/webm", "video"),
            "mkv" => ("video/x-matroska", "video"),
            "3gp" => ("video/3gpp", "video"),
            "avi" => ("video/x-msvideo", "video"),
            // Documents
            "pdf" => ("application/pdf", "document"),
            "docx" => ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "document"),
            "xlsx" => ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "document"),
            "pptx" => ("application/vnd.openxmlformats-officedocument.presentationml.presentation", "document"),
            "doc" => ("application/msword", "document"),
            "xls" => ("application/vnd.ms-excel", "document"),
            "ppt" => ("application/vnd.ms-powerpoint", "document"),
            // Text / Code
            "txt" | "log" => ("text/plain", "file"),
            "md" => ("text/markdown", "file"),
            "csv" => ("text/csv", "file"),
            "tsv" => ("text/tab-separated-values", "file"),
            "json" => ("application/json", "file"),
            "xml" => ("application/xml", "file"),
            "yaml" | "yml" => ("application/yaml", "file"),
            "py" => ("text/x-python", "file"),
            "js" | "jsx" => ("text/javascript", "file"),
            "ts" | "tsx" => ("application/typescript", "file"),
            "css" => ("text/css", "file"),
            "html" | "htm" => ("text/html", "file"),
            "sql" => ("application/sql", "file"),
            "sh" => ("application/x-sh", "file"),
            "rs" | "swift" | "kt" | "java" | "go" | "c" | "cpp" | "h" | "toml" | "ini" => ("text/plain", "file"),
            // Archives
            "zip" => ("application/zip", "file"),
            "gz" => ("application/gzip", "file"),
            "tar" => ("application/x-tar", "file"),
            "7z" => ("application/x-7z-compressed", "file"),
            _ => return None,
        })
    }

    fn source_ext_spec(ext: &str) -> Option<(&'static str, &'static str, &'static str)> {
        Some(match ext {
            "rs" => ("text/plain", "rs", "file"),
            "swift" => ("text/plain", "swift", "file"),
            "kt" => ("text/plain", "kt", "file"),
            "java" => ("text/plain", "java", "file"),
            "go" => ("text/plain", "go", "file"),
            "c" => ("text/plain", "c", "file"),
            "cpp" => ("text/plain", "cpp", "file"),
            "h" => ("text/plain", "h", "file"),
            "tsx" => ("text/plain", "tsx", "file"),
            "jsx" => ("text/plain", "jsx", "file"),
            "toml" => ("text/plain", "toml", "file"),
            "ini" => ("text/plain", "ini", "file"),
            "log" => ("text/plain", "log", "file"),
            "yml" => ("application/yaml", "yml", "file"),
            "md" => ("text/markdown", "md", "file"),
            "csv" => ("text/csv", "csv", "file"),
            "tsv" => ("text/tab-separated-values", "tsv", "file"),
            "json" => ("application/json", "json", "file"),
            "xml" => ("application/xml", "xml", "file"),
            "yaml" => ("application/yaml", "yaml", "file"),
            "py" => ("text/x-python", "py", "file"),
            "js" => ("text/javascript", "js", "file"),
            "ts" => ("application/typescript", "ts", "file"),
            "css" => ("text/css", "css", "file"),
            "sql" => ("application/sql", "sql", "file"),
            "sh" => ("application/x-sh", "sh", "file"),
            "html" => ("text/html", "html", "file"),
            "htm" => ("text/html", "htm", "file"),
            "txt" => ("text/plain", "txt", "file"),
            _ => return None,
        })
    }

    fn spec_from_ext(ext: &str) -> Option<(&'static str, &'static str, &'static str)> {
        if let Some(s) = source_ext_spec(ext) {
            return Some(s);
        }
        Some(match ext {
            "png" => ("image/png", "png", "image"),
            "jpg" | "jpeg" => ("image/jpeg", "jpg", "image"),
            "webp" => ("image/webp", "webp", "image"),
            "gif" => ("image/gif", "gif", "image"),
            "heic" => ("image/heic", "heic", "image"),
            "heif" => ("image/heif", "heif", "image"),
            "avif" => ("image/avif", "avif", "image"),
            "bmp" => ("image/bmp", "bmp", "image"),
            "tif" | "tiff" => ("image/tiff", "tiff", "image"),
            "m4a" => ("audio/mp4", "m4a", "audio"),
            "mp3" => ("audio/mpeg", "mp3", "audio"),
            "wav" => ("audio/wav", "wav", "audio"),
            "ogg" | "oga" => ("audio/ogg", "ogg", "audio"),
            "opus" => ("audio/opus", "opus", "audio"),
            "weba" => ("audio/webm", "weba", "audio"),
            "aac" => ("audio/aac", "aac", "audio"),
            "flac" => ("audio/flac", "flac", "audio"),
            "amr" => ("audio/amr", "amr", "audio"),
            "mp4" | "m4v" => ("video/mp4", "mp4", "video"),
            "mov" => ("video/quicktime", "mov", "video"),
            "webm" => ("video/webm", "webm", "video"),
            "mkv" => ("video/x-matroska", "mkv", "video"),
            "3gp" => ("video/3gpp", "3gp", "video"),
            "avi" => ("video/x-msvideo", "avi", "video"),
            "pdf" => ("application/pdf", "pdf", "document"),
            "docx" => ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx", "document"),
            "xlsx" => ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx", "document"),
            "pptx" => ("application/vnd.openxmlformats-officedocument.presentationml.presentation", "pptx", "document"),
            "doc" => ("application/msword", "doc", "document"),
            "xls" => ("application/vnd.ms-excel", "xls", "document"),
            "ppt" => ("application/vnd.ms-powerpoint", "ppt", "document"),
            "zip" => ("application/zip", "zip", "file"),
            "gz" => ("application/gzip", "gz", "file"),
            "tar" => ("application/x-tar", "tar", "file"),
            "7z" => ("application/x-7z-compressed", "7z", "file"),
            _ => return None,
        })
    }

    fn infer_from_magic(bytes: &[u8]) -> Option<(&'static str, &'static str, &'static str)> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { return Some(("image/png", "png", "image")); }
        if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) { return Some(("image/jpeg", "jpg", "image")); }
        if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" { return Some(("image/webp", "webp", "image")); }
        if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { return Some(("image/gif", "gif", "image")); }
        if bytes.starts_with(b"BM") { return Some(("image/bmp", "bmp", "image")); }
        if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") { return Some(("image/tiff", "tiff", "image")); }
        if bytes.starts_with(b"%PDF-") { return Some(("application/pdf", "pdf", "document")); }
        if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" { return Some(("audio/wav", "wav", "audio")); }
        if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"AVI " { return Some(("video/x-msvideo", "avi", "video")); }
        if bytes.starts_with(b"OggS") { return Some(("audio/ogg", "ogg", "audio")); }
        if bytes.starts_with(b"fLaC") { return Some(("audio/flac", "flac", "audio")); }
        if bytes.starts_with(b"#!AMR") { return Some(("audio/amr", "amr", "audio")); }
        if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) { return Some(("video/webm", "webm", "video")); }
        if bytes.starts_with(&[0x1F, 0x8B]) { return Some(("application/gzip", "gz", "file")); }
        if bytes.starts_with(b"7z\xBC\xAF\x27\x1C") { return Some(("application/x-7z-compressed", "7z", "file")); }
        if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") { return Some(("application/zip", "zip", "file")); }
        if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" { return Some(("video/mp4", "mp4", "video")); }
        if !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok() { return Some(("text/plain", "txt", "file")); }
        None
    }

    fn resolve_mime_and_ext(mime: &str, name: &str, bytes: &[u8]) -> Option<(&'static str, &'static str, &'static str)> {
        let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if base == "image/svg+xml" {
            return None;
        }
        let ext = ext_of(name);
        if matches!(base.as_str(), "" | "application/octet-stream") {
            if let Some(ref e) = ext && let Some(spec) = spec_from_ext(e) {
                return Some(spec);
            }
            return infer_from_magic(bytes);
        }
        if base == "text/plain" {
            if let Some(ref e) = ext && let Some(spec) = source_ext_spec(e) {
                return Some(spec);
            }
            return Some(("text/plain", "txt", "file"));
        }
        Some(match base.as_str() {
            // Images
            "image/png" => ("image/png", "png", "image"),
            "image/jpeg" | "image/jpg" => ("image/jpeg", "jpg", "image"),
            "image/webp" => ("image/webp", "webp", "image"),
            "image/gif" => ("image/gif", "gif", "image"),
            "image/heic" => ("image/heic", "heic", "image"),
            "image/heif" => ("image/heif", "heif", "image"),
            "image/avif" => ("image/avif", "avif", "image"),
            "image/bmp" => ("image/bmp", "bmp", "image"),
            "image/tiff" => ("image/tiff", "tiff", "image"),
            // Audio
            "audio/mp4" | "audio/m4a" | "audio/x-m4a" => ("audio/mp4", "m4a", "audio"),
            "audio/mpeg" | "audio/mp3" => ("audio/mpeg", "mp3", "audio"),
            "audio/wav" | "audio/x-wav" | "audio/wave" => ("audio/wav", "wav", "audio"),
            "audio/ogg" => ("audio/ogg", "ogg", "audio"),
            "audio/opus" => ("audio/opus", "opus", "audio"),
            "audio/webm" => ("audio/webm", "weba", "audio"),
            "audio/aac" => ("audio/aac", "aac", "audio"),
            "audio/flac" => ("audio/flac", "flac", "audio"),
            "audio/3gpp" => ("audio/3gpp", "3gp", "audio"),
            "audio/amr" => ("audio/amr", "amr", "audio"),
            // Video
            "video/mp4" => ("video/mp4", "mp4", "video"),
            "video/quicktime" => ("video/quicktime", "mov", "video"),
            "video/webm" => ("video/webm", "webm", "video"),
            "video/x-matroska" | "video/matroska" => ("video/x-matroska", "mkv", "video"),
            "video/3gpp" => ("video/3gpp", "3gp", "video"),
            "video/x-msvideo" | "video/avi" => ("video/x-msvideo", "avi", "video"),
            // Documents
            "application/pdf" => ("application/pdf", "pdf", "document"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => (
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx", "document",
            ),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => (
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx", "document",
            ),
            "application/vnd.openxmlformats-officedocument.presentationml.presentation" => (
                "application/vnd.openxmlformats-officedocument.presentationml.presentation", "pptx", "document",
            ),
            "application/msword" => ("application/msword", "doc", "document"),
            "application/vnd.ms-excel" => ("application/vnd.ms-excel", "xls", "document"),
            "application/vnd.ms-powerpoint" => ("application/vnd.ms-powerpoint", "ppt", "document"),
            // Text / Code
            "text/markdown" => ("text/markdown", "md", "file"),
            "text/csv" => ("text/csv", "csv", "file"),
            "text/tab-separated-values" => ("text/tab-separated-values", "tsv", "file"),
            "application/json" => ("application/json", "json", "file"),
            "application/xml" | "text/xml" => ("application/xml", "xml", "file"),
            "application/yaml" | "text/yaml" => ("application/yaml", "yaml", "file"),
            "text/x-python" => ("text/x-python", "py", "file"),
            "text/javascript" | "application/javascript" => ("text/javascript", "js", "file"),
            "application/typescript" => ("application/typescript", "ts", "file"),
            "text/css" => ("text/css", "css", "file"),
            "text/html" => ("text/html", "html", "file"),
            "application/sql" => ("application/sql", "sql", "file"),
            "application/x-sh" => ("application/x-sh", "sh", "file"),
            // Archives
            "application/zip" => ("application/zip", "zip", "file"),
            "application/gzip" | "application/x-gzip" => ("application/gzip", "gz", "file"),
            "application/x-tar" => ("application/x-tar", "tar", "file"),
            "application/x-7z-compressed" => ("application/x-7z-compressed", "7z", "file"),
            _ => return None,
        })
    }

    fn matches_magic_bytes(canonical_mime: &str, bytes: &[u8]) -> bool {
        match canonical_mime {
            // Images
            "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
            "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
            "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            "image/bmp" => bytes.starts_with(b"BM"),
            "image/tiff" => bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*"),
            "image/heic" | "image/heif" | "image/avif" => bytes.len() >= 12 && &bytes[4..8] == b"ftyp",
            // Audio / Video
            "audio/mp4" | "video/mp4" | "audio/3gpp" | "video/3gpp" => bytes.len() >= 12 && &bytes[4..8] == b"ftyp",
            "video/quicktime" => bytes.len() >= 8 && matches!(&bytes[4..8], b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free"),
            "audio/wav" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE",
            "video/x-msvideo" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"AVI ",
            "audio/ogg" | "audio/opus" => bytes.starts_with(b"OggS"),
            "audio/flac" => bytes.starts_with(b"fLaC"),
            "audio/webm" | "video/webm" | "video/x-matroska" => bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
            "audio/mpeg" => bytes.starts_with(b"ID3") || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0),
            "audio/aac" => bytes.starts_with(b"ID3") || (bytes.len() >= 12 && &bytes[4..8] == b"ftyp") || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xF0) == 0xF0),
            "audio/amr" => bytes.starts_with(b"#!AMR"),
            // Documents
            "application/pdf" => bytes.starts_with(b"%PDF-"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/zip" => bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06"),
            "application/msword"
            | "application/vnd.ms-excel"
            | "application/vnd.ms-powerpoint" => bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]),
            // Archives
            "application/gzip" => bytes.starts_with(&[0x1F, 0x8B]),
            "application/x-7z-compressed" => bytes.starts_with(b"7z\xBC\xAF\x27\x1C"),
            "application/x-tar" => (bytes.len() >= 262 && &bytes[257..262] == b"ustar") || !bytes.is_empty(),
            // Text / Code
            m if m.starts_with("text/")
                || matches!(m, "application/json" | "application/xml" | "application/yaml" | "application/typescript" | "application/sql" | "application/x-sh") =>
            {
                !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
            }
            _ => false,
        }
    }

    /// Removes private regular files in `dir` whose modification time is older than `max_age`.
    fn sweep_expired_attachments(dir: &FsPath, max_age: Duration) -> usize {
        use std::{os::unix::fs::MetadataExt, time::SystemTime};
        let Ok(meta) = dir.symlink_metadata() else { return 0 };
        if !meta.is_dir() || meta.mode() & 0o077 != 0 { return 0; }
        let Ok(entries) = fs::read_dir(dir) else { return 0 };
        let (now, mut removed) = (SystemTime::now(), 0usize);
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(m) = path.symlink_metadata() && m.is_file() && m.uid() == meta.uid()
                && let Ok(modified) = m.modified()
                && now.duration_since(modified).is_ok_and(|age| age >= max_age)
                && fs::remove_file(&path).is_ok()
            { removed += 1; }
        }
        removed
    }

    fn maybe_sweep_attachments(dir: &FsPath) {
        use std::{sync::atomic::{AtomicU64, Ordering}, time::{SystemTime, UNIX_EPOCH}};
        static LAST_SWEEP: AtomicU64 = AtomicU64::new(0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let prev = LAST_SWEEP.load(Ordering::Relaxed);
        if (prev == 0 || now.saturating_sub(prev) >= SWEEP_INTERVAL_SECS)
            && LAST_SWEEP.compare_exchange(prev, now, Ordering::AcqRel, Ordering::Relaxed).is_ok()
        { let _ = sweep_expired_attachments(dir, ATTACHMENT_TTL); }
    }

    /// Sweeps `dir` right away and then every `every`, until `owner` is dropped.
    pub(crate) async fn sweep_while_alive<T>(owner: Weak<T>, dir: PathBuf, every: Duration, max_age: Duration) {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if owner.strong_count() == 0 { return; }
            let dir = dir.clone();
            let _ = tokio::task::spawn_blocking(move || sweep_expired_attachments(&dir, max_age)).await;
        }
    }

    /// Uploads stop triggering sweeps once they stop, so expired files also need a timer.
    pub(super) fn spawn_sweeper(state: &Arc<AppState>) {
        let every = Duration::from_secs(SWEEP_INTERVAL_SECS);
        tokio::spawn(sweep_while_alive(Arc::downgrade(state), attachments_dir(), every, ATTACHMENT_TTL));
    }

    #[derive(Deserialize)]
    pub struct CommandsQuery { provider: Provider, cwd: Option<String> }

    #[allow(clippy::result_large_err)]
    pub async fn commands(State(state): App, Query(q): Query<CommandsQuery>) -> Result<Json<Vec<SlashCommandInfo>>, Response> {
        let live = state.harness.live_commands(q.provider);
        tokio::task::spawn_blocking(move || harness::commands::discover_commands(q.provider, q.cwd.as_deref(), &live))
            .await.map(Json).map_err(|_| err_json(StatusCode::INTERNAL_SERVER_ERROR, "discovery_failed"))
    }

    #[derive(Deserialize)]
    pub struct FilesQuery { cwd: String, #[serde(default)] q: String }

    pub async fn files(Query(q): Query<FilesQuery>) -> Response {
        match tokio::task::spawn_blocking(move || harness::commands::workspace_files(&q.cwd, &q.q)).await {
            Ok(Ok(files)) => Json(files).into_response(),
            Ok(Err(_)) => err_json(StatusCode::BAD_REQUEST, "invalid_workspace"),
            Err(_) => err_json(StatusCode::INTERNAL_SERVER_ERROR, "discovery_failed"),
        }
    }

    #[derive(Deserialize)]
    pub struct Upload { name: String, mime: String, data_base64: String }

    fn filename(name: &str, ext: &str, kind: &str) -> String {
        let base = name.rsplit(['/', '\\']).next().unwrap_or("");
        let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
        let safe: String = stem.chars().take(100)
            .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
        let stem = safe.trim_matches(['.', '_', '-']);
        let fallback = if kind == "image" { "image" } else { "file" };
        format!("{}.{ext}", if stem.is_empty() { fallback } else { stem })
    }

    /// Name shown to people: composed Unicode without path parts, control characters or bidi overrides.
    pub(crate) fn display_filename(name: &str, ext: &str, kind: &str) -> String {
        const TRIM: [char; 4] = ['.', ' ', '_', '-'];
        let base = name.rsplit(['/', '\\']).next().unwrap_or("");
        let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
        let stripped: String = stem.chars()
            .filter(|c| !c.is_control() && !matches!(c,
                '/' | '\\' | '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
            .collect();
        let clean = icu_normalizer::ComposingNormalizer::new_nfc().normalize(&stripped);
        let capped: String = clean.trim_matches(TRIM).chars().take(100).collect();
        let stem = capped.trim_end_matches(TRIM);
        let fallback = if kind == "image" { "image" } else { "file" };
        format!("{}.{ext}", if stem.is_empty() { fallback } else { stem })
    }

    /// Display names by attachment id. Files keep ASCII names, so after a restart downloads fall back to those.
    #[derive(Default)]
    struct DisplayNames { by_id: HashMap<String, String>, order: VecDeque<String> }
    impl DisplayNames {
        fn insert(&mut self, id: String, name: String) {
            while self.order.len() >= MAX_DISPLAY_NAMES && let Some(oldest) = self.order.pop_front() { self.by_id.remove(&oldest); }
            if self.by_id.insert(id.clone(), name).is_none() { self.order.push_back(id); }
        }
    }
    fn display_names() -> std::sync::MutexGuard<'static, DisplayNames> {
        static NAMES: LazyLock<Mutex<DisplayNames>> = LazyLock::new(Mutex::default);
        NAMES.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn attachment_display_name(id: &str) -> Option<String> {
        display_names().by_id.get(id).cloned()
    }

    fn save_private(dir: &FsPath, name: &str, bytes: &[u8]) -> io::Result<(PathBuf, String)> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
        unsafe extern "C" { fn geteuid() -> u32; }
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let mut directory = dir.symlink_metadata()?;
        if !directory.is_dir() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unsafe attachment directory"));
        }
        if directory.mode() & 0o077 != 0 {
            let euid = unsafe { geteuid() };
            if directory.uid() != euid {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "foreign attachment directory"));
            }
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            directory = dir.symlink_metadata()?;
        }
        if !directory.is_dir() || directory.mode() & 0o077 != 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unsafe attachment directory"));
        }
        let id = format!("{}-{name}", Uuid::new_v4());
        let path = dir.join(&id);
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        let write = (|| {
            if file.metadata()?.uid() != directory.uid() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "foreign attachment directory"));
            }
            file.write_all(bytes)
        })();
        if let Err(e) = write { let _ = fs::remove_file(&path); return Err(e); }
        Ok((path, id))
    }

    fn store_upload_bytes(dir: &FsPath, name: &str, mime: &str, bytes: &[u8]) -> Result<AttachmentUploadResponse, (StatusCode, &'static str)> {
        let too_large = (StatusCode::PAYLOAD_TOO_LARGE, "attachment_too_large");
        if bytes.len() > MAX_ATTACHMENT_BYTES { return Err(too_large); }
        if bytes.is_empty() { return Err((StatusCode::BAD_REQUEST, "empty_attachment")); }
        let (canonical_mime, ext, kind) = resolve_mime_and_ext(mime, name, bytes)
            .ok_or((StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_image_type"))?;
        if !matches_magic_bytes(canonical_mime, bytes) {
            return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, "attachment_content_mismatch"));
        }
        let safe_name = filename(name, ext, kind);
        let (path, id) = save_private(dir, &safe_name, bytes)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "attachment_write_failed"))?;
        let display_name = display_filename(name, ext, kind);
        display_names().insert(id.clone(), display_name.clone());
        Ok(AttachmentUploadResponse {
            path: path.to_string_lossy().into_owned(),
            name: display_name,
            size: bytes.len() as u64,
            id: Some(id),
            mime: Some(canonical_mime.to_owned()),
            kind: Some(kind.to_owned()),
        })
    }

    fn store_upload(dir: &FsPath, upload: Upload) -> Result<AttachmentUploadResponse, (StatusCode, &'static str)> {
        let too_large = (StatusCode::PAYLOAD_TOO_LARGE, "attachment_too_large");
        // Reject explicitly unsupported types like image/svg+xml before base64 decoding.
        let base_mime = upload.mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if base_mime == "image/svg+xml" {
            return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_image_type"));
        }
        if upload.data_base64.len() > MAX_ENCODED_BYTES { return Err(too_large); }
        let bytes = STANDARD.decode(upload.data_base64).map_err(|_| (StatusCode::BAD_REQUEST, "invalid_base64"))?;
        store_upload_bytes(dir, &upload.name, &upload.mime, &bytes)
    }

    pub(super) fn store_remote_upload(dir: &FsPath, upload: remote::router::AttachmentUpload) -> Result<AttachmentUploadResponse, String> {
        maybe_sweep_attachments(dir);
        store_upload(dir, Upload { name: upload.name, mime: upload.mime, data_base64: upload.data_base64 })
            .map_err(|(_, code)| code.to_owned())
    }

    pub(super) fn store_remote_upload_raw(dir: &FsPath, upload: remote::router::RawAttachmentUpload) -> Result<AttachmentUploadResponse, String> {
        maybe_sweep_attachments(dir);
        store_upload_bytes(dir, &upload.name, &upload.mime, &upload.bytes)
            .map_err(|(_, code)| code.to_owned())
    }

    fn is_json_content_type(headers: &HeaderMap) -> bool {
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"))
            .unwrap_or(false)
    }

    pub async fn attachments(headers: HeaderMap, body: axum::body::Bytes) -> Response { store_request(attachments_dir(), headers, body).await }

    pub(crate) async fn store_request(dir: PathBuf, headers: HeaderMap, body: axum::body::Bytes) -> Response {
        // `X-Attachment-Name` marks a raw upload, so a `.json` file keeps its own Content-Type.
        if !headers.contains_key("x-attachment-name") && is_json_content_type(&headers) {
            let Ok(upload) = serde_json::from_slice::<Upload>(&body) else {
                return err_json(StatusCode::BAD_REQUEST, "invalid request body");
            };
            match tokio::task::spawn_blocking(move || { maybe_sweep_attachments(&dir); store_upload(&dir, upload) }).await {
                Ok(Ok(file)) => Json(file).into_response(),
                Ok(Err((status, code))) => err_json(status, code),
                Err(_) => err_json(StatusCode::INTERNAL_SERVER_ERROR, "attachment_write_failed"),
            }
        } else {
            let name = headers
                .get("x-attachment-name")
                .and_then(|v| v.to_str().ok())
                .map(percent_decode_utf8)
                .unwrap_or_default();
            let mime = headers
                .get("x-attachment-mime")
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.trim().is_empty())
                .or_else(|| headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()))
                .unwrap_or("")
                .to_owned();
            match tokio::task::spawn_blocking(move || { maybe_sweep_attachments(&dir); store_upload_bytes(&dir, &name, &mime, &body) }).await {
                Ok(Ok(file)) => Json(file).into_response(),
                Ok(Err((status, code))) => err_json(status, code),
                Err(_) => err_json(StatusCode::INTERNAL_SERVER_ERROR, "attachment_write_failed"),
            }
        }
    }

    fn strip_uuid_prefix(id: &str) -> &str {
        let bytes = id.as_bytes();
        if bytes.len() > 37 && bytes[36] == b'-' && id.get(..36).is_some_and(|u| Uuid::parse_str(u).is_ok()) {
            &id[37..]
        } else {
            id
        }
    }

    fn sanitize_disposition_name(name: &str) -> String {
        let clean: String = name
            .chars()
            .filter(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\\' | ';'))
            .take(120)
            .collect();
        if clean.is_empty() { "file".into() } else { clean }
    }

    /// ASCII `filename` for old clients plus the RFC 5987 UTF-8 `filename*` that current ones prefer.
    fn content_disposition(kind: &str, id: &str) -> String {
        let ascii = strip_uuid_prefix(id);
        let display = attachment_display_name(id);
        let mut out = format!("{kind}; filename=\"{}\"; filename*=UTF-8''", sanitize_disposition_name(ascii));
        for b in display.as_deref().unwrap_or(ascii).bytes() {
            if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) { out.push(char::from(b)); }
            else { let _ = write!(out, "%{b:02X}"); }
        }
        out
    }

    /// Streams `len` bytes from the file's current position; a file that ends early fails instead of falling short.
    fn stream_file(file: fs::File, len: u64) -> axum::body::Body {
        axum::body::Body::from_stream(futures_util::stream::try_unfold(
            (tokio::fs::File::from_std(file), len),
            |(mut file, left)| async move {
                if left == 0 { return Ok::<_, io::Error>(None); }
                let mut chunk = vec![0u8; left.min(STREAM_CHUNK_BYTES) as usize];
                let read = file.read(&mut chunk).await?;
                if read == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
                chunk.truncate(read);
                Ok(Some((axum::body::Bytes::from(chunk), (file, left - read as u64))))
            },
        ))
    }

    fn parse_byte_range(raw: &str, total: u64) -> Option<(u64, u64)> {
        let spec = raw.trim().strip_prefix("bytes=")?;
        if spec.contains(',') || total == 0 {
            return None;
        }
        let (start_s, end_s) = spec.split_once('-')?;
        let (start_s, end_s) = (start_s.trim(), end_s.trim());
        if start_s.is_empty() {
            let suffix: u64 = end_s.parse().ok()?;
            if suffix == 0 { return None; }
            let start = total.saturating_sub(suffix);
            Some((start, total - 1))
        } else {
            let start: u64 = start_s.parse().ok()?;
            if start >= total { return None; }
            let end = if end_s.is_empty() {
                total - 1
            } else {
                let e: u64 = end_s.parse().ok()?;
                if e < start { return None; }
                e.min(total - 1)
            };
            Some((start, end))
        }
    }

    fn apply_security_headers(headers: &mut HeaderMap) {
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
        headers.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, no-store"));
        headers.insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static(ATTACHMENT_CSP));
    }

    pub(crate) fn serve_attachment_file(dir: &FsPath, id: &str, req_headers: &HeaderMap) -> Response {
        use std::os::unix::fs::MetadataExt;
        if !valid_attachment_id(id) {
            return err_json(StatusCode::BAD_REQUEST, "attachment_not_allowed");
        }
        let Ok(dir_meta) = dir.symlink_metadata() else {
            return err_json(StatusCode::NOT_FOUND, "attachment_not_found");
        };
        if !dir_meta.is_dir() || dir_meta.mode() & 0o077 != 0 {
            return err_json(StatusCode::NOT_FOUND, "attachment_not_found");
        }
        let Ok(dir_canon) = dir.canonicalize() else {
            return err_json(StatusCode::NOT_FOUND, "attachment_not_found");
        };
        let target = dir.join(id);
        let Ok(meta) = target.symlink_metadata() else {
            return err_json(StatusCode::NOT_FOUND, "attachment_not_found");
        };
        if !meta.is_file() || meta.uid() != dir_meta.uid() {
            return err_json(StatusCode::NOT_FOUND, "attachment_not_found");
        }
        let Ok(canon) = target.canonicalize() else {
            return err_json(StatusCode::NOT_FOUND, "attachment_not_found");
        };
        if canon == dir_canon || !canon.starts_with(&dir_canon) {
            return err_json(StatusCode::BAD_REQUEST, "attachment_not_allowed");
        }
        let Ok(mut file) = fs::File::open(&canon) else {
            return err_json(StatusCode::NOT_FOUND, "attachment_not_found");
        };
        let total = file.metadata().map(|m| m.len()).unwrap_or(0);
        if total > MAX_ATTACHMENT_BYTES as u64 {
            return err_json(StatusCode::PAYLOAD_TOO_LARGE, "attachment_too_large");
        }

        let ext = ext_of(id).unwrap_or_default();
        let (detected_mime, _kind) = mime_and_kind_for_ext(&ext).unwrap_or(("application/octet-stream", "file"));
        let force_download = matches!(
            detected_mime,
            "text/html" | "application/xhtml+xml" | "image/svg+xml" | "text/javascript" | "application/javascript"
        ) || matches!(ext.as_str(), "html" | "htm" | "svg" | "js" | "xml");

        let is_inline_safe = !force_download
            && (matches!(
                detected_mime,
                "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/bmp" | "image/avif"
                | "application/pdf" | "text/plain"
            ) || detected_mime.starts_with("audio/") || detected_mime.starts_with("video/"));

        let content_type = if force_download { "application/octet-stream" } else { detected_mime };
        let disposition = content_disposition(if is_inline_safe { "inline" } else { "attachment" }, id);

        let range_hdr = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok());
        let (status, start, end) = if let Some(raw_range) = range_hdr {
            match parse_byte_range(raw_range, total) {
                Some((s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
                None => {
                    let mut resp = Response::builder()
                        .status(StatusCode::RANGE_NOT_SATISFIABLE)
                        .body(axum::body::Body::empty())
                        .unwrap();
                    let h = resp.headers_mut();
                    h.insert(header::ACCEPT_RANGES, header::HeaderValue::from_static("bytes"));
                    if let Ok(v) = header::HeaderValue::from_str(&format!("bytes */{total}")) {
                        h.insert(header::CONTENT_RANGE, v);
                    }
                    apply_security_headers(h);
                    return resp;
                }
            }
        } else {
            (StatusCode::OK, 0, total.saturating_sub(1))
        };

        let to_read = if total == 0 { 0 } else { end - start + 1 };
        if file.seek(SeekFrom::Start(start)).is_err() {
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, "attachment_read_failed");
        }

        let mut resp = Response::builder()
            .status(status)
            .body(stream_file(file, to_read))
            .unwrap();
        let h = resp.headers_mut();
        h.insert(header::ACCEPT_RANGES, header::HeaderValue::from_static("bytes"));
        if let Ok(v) = header::HeaderValue::from_str(content_type) {
            h.insert(header::CONTENT_TYPE, v);
        }
        if let Ok(v) = header::HeaderValue::from_str(&disposition) {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
        if let Ok(v) = header::HeaderValue::from_str(&to_read.to_string()) {
            h.insert(header::CONTENT_LENGTH, v);
        }
        if status == StatusCode::PARTIAL_CONTENT
            && let Ok(v) = header::HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
        {
            h.insert(header::CONTENT_RANGE, v);
        }
        apply_security_headers(h);
        resp
    }

    pub async fn get_attachment(Path(id): Path<String>, headers: HeaderMap) -> Response {
        sweep_and_serve(attachments_dir(), id, headers).await
    }

    pub(super) async fn sweep_and_serve(dir: PathBuf, id: String, headers: HeaderMap) -> Response {
        tokio::task::spawn_blocking(move || { maybe_sweep_attachments(&dir); serve_attachment_file(&dir, &id, &headers) })
            .await
            .unwrap_or_else(|_| err_json(StatusCode::INTERNAL_SERVER_ERROR, "attachment_read_failed"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::{MetadataExt, symlink};

        fn upload(mime: &str, data: String) -> Upload {
            Upload { name: "../../folder\\my screen.exe".into(), mime: mime.into(), data_base64: data }
        }

        const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nfixture";
        const JPEG_BYTES: &[u8] = b"\xFF\xD8\xFF\xE0fixture";
        const WEBP_BYTES: &[u8] = b"RIFF\x10\0\0\0WEBPfixture";
        const GIF_BYTES: &[u8] = b"GIF89afixture";
        const PDF_BYTES: &[u8] = b"%PDF-1.7\nfixture";
        const TXT_BYTES: &[u8] = b"hello utf-8 \xF0\x9F\x94\xA5";
        const MP4_BYTES: &[u8] = b"\0\0\0\x18ftypmp42\0\0\0\0fixture";
        const MP3_BYTES: &[u8] = b"ID3\x03\0\0\0\0\0\0fixture";
        const WAV_BYTES: &[u8] = b"RIFF\x24\0\0\0WAVEfmt fixture";
        const ZIP_BYTES: &[u8] = b"PK\x03\x04fixture";
        const HTML_BYTES: &[u8] = b"<!doctype html><script>alert(1)</script>";

        #[test]
        fn images_have_unique_private_paths_and_mime_extensions() {
            let dir = std::env::temp_dir().join(format!("nocap-upload-test-{}", Uuid::new_v4()));
            for (mime, ext, raw) in [
                ("image/png", "png", PNG_BYTES), ("image/jpeg", "jpg", JPEG_BYTES), ("image/webp", "webp", WEBP_BYTES),
                ("image/gif", "gif", GIF_BYTES), ("application/pdf", "pdf", PDF_BYTES), ("text/plain; charset=utf-8", "txt", TXT_BYTES),
            ] {
                let write = || store_upload(&dir, upload(mime, STANDARD.encode(raw))).unwrap();
                let (first, second) = (write(), write());
                assert_ne!(first.path, second.path);
                assert_eq!((first.name, first.size), (format!("my screen.{ext}"), raw.len() as u64));
                assert!(first.id.as_deref().is_some_and(|id| valid_attachment_id(id) && id.ends_with(&format!("-my_screen.{ext}"))));
                let path = FsPath::new(&first.path);
                assert_eq!((path.parent(), fs::metadata(path).unwrap().mode() & 0o777, fs::read(path).unwrap()),
                    (Some(dir.as_path()), 0o600, raw.to_vec()));
            }
            let alias = dir.with_extension("link");
            symlink(&dir, &alias).unwrap();
            assert!(store_upload(&alias, upload("image/png", STANDARD.encode(PNG_BYTES))).is_err());
            fs::remove_file(alias).unwrap();
            fs::remove_dir_all(dir).unwrap();
        }

        #[tokio::test]
        async fn unicode_upload_names_reach_chat_metadata_notes_and_api_files() {
            let dir = std::env::temp_dir().join(format!("nocap-upload-api-{}", Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            let manager = harness::HarnessManager::with_binaries("unused", "unused", "unused");
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            manager.set_native_api_runner(Arc::new(move |req, _| {
                tx.send(req.payload).unwrap();
                Box::pin(async { Err("fixture finished".into()) })
            }));
            let settings = ProviderSettings::Codex(CodexSettings { api_credit_account_id: Some("auto".into()), ..Default::default() });
            let thread = manager.create_thread(Provider::Codex, Some(dir.display().to_string()), None, Some(settings), None, "create").await.unwrap();
            let files = [("스크린샷.png", "image/png", PNG_BYTES), ("회의록.pdf", "application/pdf", PDF_BYTES), ("설명.txt", "text/plain", TXT_BYTES)];
            let refs = files.map(|(name, mime, bytes)| {
                let upload = store_upload_bytes(&attachments_dir(), name, mime, bytes).unwrap();
                assert!(upload.id.unwrap().is_ascii());
                AttachmentRef { path: upload.path, mime: None }
            });
            manager.send_turn_with_attachments(&thread.thread_id, "read", None, &refs, "send").await.unwrap();
            let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
            let parts = &payload["input"][0]["content"];
            assert_eq!(parts[1]["type"], "input_file");
            assert_eq!(parts[1]["filename"], "회의록.pdf");
            assert!(parts[2]["text"].as_str().unwrap().contains("설명.txt"));
            let snap = manager.get_snapshot(&thread.thread_id).unwrap();
            let user = snap.items.iter().find(|i| i.role == ChatRole::User).unwrap();
            for (i, (name, _, _)) in files.iter().enumerate() {
                assert_eq!(user.metadata["attachments"][i]["name"], *name);
                fs::remove_file(&refs[i].path).unwrap();
            }
            manager.shutdown().await;
            fs::remove_dir(dir).unwrap();
        }

        #[test]
        fn raw_binary_upload_supports_universal_media_code_and_archives() {
            let dir = std::env::temp_dir().join(format!("nocap-upload-raw-{}", Uuid::new_v4()));
            let cases = [
                ("clip.mp4", "video/mp4", MP4_BYTES, "video/mp4", "mp4", "video"),
                ("voice.m4a", "audio/x-m4a", MP4_BYTES, "audio/mp4", "m4a", "audio"),
                ("song.mp3", "audio/mp3", MP3_BYTES, "audio/mpeg", "mp3", "audio"),
                ("memo.wav", "audio/x-wav", WAV_BYTES, "audio/wav", "wav", "audio"),
                ("archive.zip", "application/zip", ZIP_BYTES, "application/zip", "zip", "file"),
                ("report.docx", "application/octet-stream", ZIP_BYTES, "application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx", "document"),
                ("main.rs", "application/octet-stream", b"fn main() {}\n", "text/plain", "rs", "file"),
                ("notes.md", "text/plain", b"# Title\n", "text/markdown", "md", "file"),
                ("data.json", "application/json", b"{\"ok\":true}", "application/json", "json", "file"),
            ];
            for (name, mime, bytes, exp_mime, exp_ext, exp_kind) in cases {
                let res = store_upload_bytes(&dir, name, mime, bytes).unwrap();
                assert_eq!(res.mime.as_deref(), Some(exp_mime), "{name}");
                assert_eq!(res.kind.as_deref(), Some(exp_kind), "{name}");
                assert!(res.name.ends_with(&format!(".{exp_ext}")), "{name} -> {}", res.name);
                assert!(res.id.as_deref().is_some_and(valid_attachment_id));
            }
            assert_eq!(percent_decode_utf8("%EC%82%AC%EC%A7%84%201.png"), "사진 1.png");
            fs::remove_dir_all(dir).unwrap();
        }

        #[tokio::test]
        async fn serve_attachment_supports_range_206_416_and_xss_headers() {
            use axum::body::to_bytes;
            let dir = std::env::temp_dir().join(format!("nocap-serve-test-{}", Uuid::new_v4()));
            let mp4 = store_upload_bytes(&dir, "clip.mp4", "video/mp4", MP4_BYTES).unwrap();
            let mp4_id = mp4.id.unwrap();

            // Full 200 OK
            let full = serve_attachment_file(&dir, &mp4_id, &HeaderMap::new());
            assert_eq!(full.status(), StatusCode::OK);
            assert_eq!(full.headers().get(header::ACCEPT_RANGES).unwrap(), "bytes");
            assert_eq!(full.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
            assert_eq!(full.headers().get(header::CACHE_CONTROL).unwrap(), "private, no-store");
            assert_eq!(full.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(), ATTACHMENT_CSP);
            assert!(full.headers().get(header::CONTENT_DISPOSITION).unwrap().to_str().unwrap().starts_with("inline;"));
            assert_eq!(to_bytes(full.into_body(), 1024).await.unwrap().as_ref(), MP4_BYTES);

            // 206 Partial Content
            let mut rh = HeaderMap::new();
            rh.insert(header::RANGE, header::HeaderValue::from_static("bytes=4-7"));
            let partial = serve_attachment_file(&dir, &mp4_id, &rh);
            assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(partial.headers().get(header::CONTENT_RANGE).unwrap(), &format!("bytes 4-7/{}", MP4_BYTES.len()));
            assert_eq!(partial.headers().get(header::CONTENT_LENGTH).unwrap(), "4");
            assert_eq!(to_bytes(partial.into_body(), 1024).await.unwrap().as_ref(), b"ftyp");

            // 416 Range Not Satisfiable
            let mut bad_rh = HeaderMap::new();
            bad_rh.insert(header::RANGE, header::HeaderValue::from_static("bytes=999-1000"));
            let oob = serve_attachment_file(&dir, &mp4_id, &bad_rh);
            assert_eq!(oob.status(), StatusCode::RANGE_NOT_SATISFIABLE);
            assert_eq!(oob.headers().get(header::CONTENT_RANGE).unwrap(), &format!("bytes */{}", MP4_BYTES.len()));

            // XSS-capable HTML forced to attachment + application/octet-stream
            let html = store_upload_bytes(&dir, "evil.html", "text/html", HTML_BYTES).unwrap();
            let html_resp = serve_attachment_file(&dir, html.id.as_deref().unwrap(), &HeaderMap::new());
            assert_eq!(html_resp.status(), StatusCode::OK);
            assert_eq!(html_resp.headers().get(header::CONTENT_TYPE).unwrap(), "application/octet-stream");
            assert!(html_resp.headers().get(header::CONTENT_DISPOSITION).unwrap().to_str().unwrap().starts_with("attachment;"));

            // Traversal rejected
            assert_eq!(serve_attachment_file(&dir, "../evil.html", &HeaderMap::new()).status(), StatusCode::BAD_REQUEST);
            fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn validates_encoded_decoded_size_and_magic_bytes_before_writing() {
            let dir = std::env::temp_dir().join(format!("nocap-upload-test-{}", Uuid::new_v4()));
            for (mime, data, status, code) in [
                ("image/svg+xml", "AAAA".into(), StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_image_type"),
                ("image/png", "%%%".into(), StatusCode::BAD_REQUEST, "invalid_base64"),
                ("image/png", String::new(), StatusCode::BAD_REQUEST, "empty_attachment"),
                ("image/png", "A".repeat(MAX_ENCODED_BYTES + 1), StatusCode::PAYLOAD_TOO_LARGE, "attachment_too_large"),
                ("image/png", STANDARD.encode(vec![0; MAX_ATTACHMENT_BYTES + 1]), StatusCode::PAYLOAD_TOO_LARGE, "attachment_too_large"),
                ("image/png", STANDARD.encode(b"not a png"), StatusCode::UNSUPPORTED_MEDIA_TYPE, "attachment_content_mismatch"),
                ("image/jpeg", STANDARD.encode(PNG_BYTES), StatusCode::UNSUPPORTED_MEDIA_TYPE, "attachment_content_mismatch"),
                ("image/webp", STANDARD.encode(b"RIFF1234AVI "), StatusCode::UNSUPPORTED_MEDIA_TYPE, "attachment_content_mismatch"),
                ("image/gif", STANDARD.encode(b"GIF99a"), StatusCode::UNSUPPORTED_MEDIA_TYPE, "attachment_content_mismatch"),
                ("application/pdf", STANDARD.encode(b"<html>fake</html>"), StatusCode::UNSUPPORTED_MEDIA_TYPE, "attachment_content_mismatch"),
                ("text/plain", STANDARD.encode([0xFF, 0xFE, 0x00]), StatusCode::UNSUPPORTED_MEDIA_TYPE, "attachment_content_mismatch"),
                ("text/plain", STANDARD.encode(b"has\0nul"), StatusCode::UNSUPPORTED_MEDIA_TYPE, "attachment_content_mismatch"),
            ] {
                assert_eq!(store_upload(&dir, upload(mime, data)).unwrap_err(), (status, code), "{mime}/{code}");
                assert!(!dir.exists());
            }
            let mut max_png = vec![0u8; MAX_ATTACHMENT_BYTES];
            max_png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
            assert_eq!(store_upload_bytes(&dir, "big.png", "image/png", &max_png).unwrap().size, MAX_ATTACHMENT_BYTES as u64);
            // TTL sweep removes expired regular files and spares fresh ones.
            assert_eq!(sweep_expired_attachments(&dir, Duration::from_secs(60)), 0);
            assert_eq!(sweep_expired_attachments(&dir, Duration::ZERO), 1);
            assert!(fs::read_dir(&dir).unwrap().next().is_none());
            fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn save_private_tightens_owned_0755_dir_and_rejects_symlinks() {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("nocap-upload-mode-{}", Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(fs::symlink_metadata(&dir).unwrap().mode() & 0o777, 0o755);
            let stored = store_upload_bytes(&dir, "ok.png", "image/png", PNG_BYTES).unwrap();
            assert_eq!(fs::symlink_metadata(&dir).unwrap().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(&stored.path).unwrap().mode() & 0o777, 0o600);
            let alias = dir.with_extension("link");
            symlink(&dir, &alias).unwrap();
            assert!(store_upload_bytes(&alias, "bad.png", "image/png", PNG_BYTES).is_err());
            fs::remove_file(alias).unwrap();
            fs::remove_dir_all(dir).unwrap();
        }
    }
}

pub use harness::CreateThreadReq;
fn cmd_id_or_new(command_id: Option<String>) -> String { command_id.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| Uuid::new_v4().to_string()) }
pub async fn post_harness_thread(State(state): App, Json(r): Json<CreateThreadReq>) -> impl IntoResponse {
    let command_id = Some(cmd_id_or_new(r.command_id));
    match state.harness.create_thread_from(CreateThreadReq { command_id, ..r }).await {
        Ok(thread) => Json(thread).into_response(),
        Err(err) => stored_create_error(err),
    }
}
fn stored_create_error(err: String) -> Response {
    err_json(if err == "worktree_not_found" { StatusCode::NOT_FOUND } else { StatusCode::BAD_REQUEST }, err)
}
fn git_error(err: String) -> Response {
    err_json(match err.as_str() {
        "worktree_not_found" => StatusCode::NOT_FOUND,
        "worktree_protected" => StatusCode::CONFLICT,
        "worktree_create_failed" | "worktree_remove_failed" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    }, err)
}
async fn git_task<T: Send + 'static>(task: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(task).await.unwrap_or_else(|_| Err("git_unavailable".into()))
}
#[derive(Deserialize)]
pub struct GitStatusQuery { #[serde(default)] pub cwd: String }
pub async fn get_harness_git_status(Query(q): Query<GitStatusQuery>) -> Json<GitStatusInfo> {
    let fallback = GitStatusInfo { is_git_repo: false, repo_root: None, branch: None, is_worktree: false, dirty_files: 0, dirty_files_known: None, has_commits: None, worktrees: Vec::new() };
    if q.cwd.trim().is_empty() { return Json(fallback); }
    Json(git_task(move || Ok(harness::worktree::git_status(&q.cwd))).await.unwrap_or(fallback))
}
#[derive(Deserialize)]
pub struct CreateWorktreeReq { pub cwd: String, #[serde(default)] pub name: Option<String> }
pub async fn post_harness_worktree(Json(req): Json<CreateWorktreeReq>) -> impl IntoResponse {
    match git_task(move || harness::worktree::create_worktree(&req.cwd, req.name.as_deref())).await {
        Ok(wt) => Json::<GitWorktreeInfo>(wt).into_response(),
        Err(err) => git_error(err),
    }
}
#[derive(Deserialize)]
pub struct RemoveWorktreeReq { pub path: String }
pub async fn delete_harness_worktree(State(state): App, Json(req): Json<RemoveWorktreeReq>) -> impl IntoResponse {
    match git_task(move || state.harness.remove_unprotected_worktree(&req.path)).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(err) => git_error(err),
    }
}
pub async fn get_harness_worktrees(State(state): App, Query(q): Query<GitStatusQuery>) -> impl IntoResponse {
    if q.cwd.trim().is_empty() { return Json(Vec::<harness::worktree::ManagedWorktreeInfo>::new()).into_response(); }
    match state.harness.list_managed_worktrees(std::path::Path::new(&q.cwd)).await {
        Ok(list) => Json(list).into_response(),
        Err(err) => git_error(err),
    }
}
#[derive(Deserialize)]
pub struct MergeWorktreeReq { pub path: String, #[serde(default)] pub base_branch: Option<String> }
pub async fn post_harness_worktree_merge(State(state): App, Json(req): Json<MergeWorktreeReq>) -> impl IntoResponse {
    match state.harness.merge_worktree_into_base(std::path::Path::new(&req.path), req.base_branch.as_deref()).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(err) => git_error(err),
    }
}
#[derive(Deserialize)]
pub struct PruneWorktreesReq { pub cwd: String }
pub async fn post_harness_worktrees_prune(State(state): App, Json(req): Json<PruneWorktreesReq>) -> impl IntoResponse {
    match state.harness.prune_orphan_worktrees(std::path::Path::new(&req.cwd)).await {
        Ok(removed) => Json(serde_json::json!({ "removed": removed })).into_response(),
        Err(err) => git_error(err),
    }
}
// Sent without an ETag: the web keeps the parsed body of every tagged GET and edits a fetched snapshot's `items` in
// place, so a 304 could replay an altered copy.
pub async fn get_harness_thread_snapshot(State(state): App, Path(id): Path<String>) -> impl IntoResponse {
    harness_json(state.harness.get_snapshot(&id).ok_or_else(|| "thread_not_found".into()), StatusCode::NOT_FOUND)
}
pub async fn delete_harness_thread(State(state): App, Path(id): Path<String>) -> impl IntoResponse {
    harness_ack(state.harness.close_thread(&id).await, StatusCode::NOT_FOUND)
}
#[derive(Deserialize)]
pub struct SendTurnReq {
    pub prompt: String, #[serde(default)] pub settings: Option<ProviderSettings>,
    #[serde(default)] pub command_id: Option<String>, #[serde(default)] pub attachments: Vec<AttachmentRef>,
}
pub async fn post_harness_turn(State(state): App, Path(id): Path<String>, Json(req): Json<SendTurnReq>) -> impl IntoResponse {
    let cmd = cmd_id_or_new(req.command_id);
    let res = state.harness.send_turn_with_attachments(&id, &req.prompt, req.settings, &req.attachments, &cmd).await
        .map(|r| serde_json::json!({ "ok": true, "thread_id": r.thread_id, "turn_id": r.turn_id }));
    harness_json(res, StatusCode::BAD_REQUEST)
}
pub async fn post_harness_thread_command(State(state): App, Path(id): Path<String>, Json(r): Json<ThreadCommandRequest>) -> impl IntoResponse {
    let cmd = cmd_id_or_new(r.command_id);
    harness_json(state.harness.run_thread_command_once(&id, &r.command, r.argument.as_deref(), &cmd).await, StatusCode::BAD_REQUEST)
}
pub async fn post_harness_side_question(State(state): App, Path(id): Path<String>, Json(r): Json<SideQuestionRequest>) -> impl IntoResponse {
    let cmd = cmd_id_or_new(r.command_id);
    harness_json(state.harness.side_question_command(&id, &r.question, &r.history, &cmd).await, StatusCode::BAD_REQUEST)
}
#[derive(Deserialize)]
pub struct SteerTurnReq { pub expected_turn_id: String, pub prompt: String, #[serde(default)] pub command_id: Option<String> }
pub async fn post_harness_steer(State(state): App, Path(id): Path<String>, Json(r): Json<SteerTurnReq>) -> impl IntoResponse {
    let cmd = cmd_id_or_new(r.command_id);
    harness_ack(state.harness.steer_turn(&id, &r.expected_turn_id, &r.prompt, &cmd).await, StatusCode::BAD_REQUEST)
}
#[derive(Deserialize, Default)] #[serde(default)]
pub struct InterruptTurnReq { pub turn_id: Option<String>, pub command_id: Option<String> }
pub async fn post_harness_interrupt(State(state): App, Path(id): Path<String>, Json(r): Json<InterruptTurnReq>) -> impl IntoResponse {
    let cmd = cmd_id_or_new(r.command_id);
    harness_ack(state.harness.interrupt_turn(&id, r.turn_id.as_deref(), &cmd).await, StatusCode::BAD_REQUEST)
}
#[derive(Deserialize)]
pub struct ShareThreadReq { #[serde(alias = "shared")] remote_shared: bool }
pub async fn patch_harness_share(State(state): App, Path(id): Path<String>, Json(r): Json<ShareThreadReq>) -> impl IntoResponse {
    harness_json(state.harness.set_remote_shared(&id, r.remote_shared), StatusCode::NOT_FOUND)
}
#[derive(Deserialize)]
pub struct UpdateSettingsReq { pub settings: ProviderSettings }
pub async fn patch_harness_settings(State(state): App, Path(id): Path<String>, Json(r): Json<UpdateSettingsReq>) -> impl IntoResponse {
    harness_json(state.harness.update_settings(&id, r.settings).await, StatusCode::BAD_REQUEST)
}
#[derive(Deserialize)]
pub struct SwitchCliReq { pub provider: Provider, pub settings: Option<ProviderSettings>, pub command_id: Option<String> }
pub async fn post_harness_switch(State(state): App, Path(id): Path<String>, Json(r): Json<SwitchCliReq>) -> impl IntoResponse {
    let command_id = r.command_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    harness_json(state.harness.switch_cli(&id, r.provider, r.settings, &command_id).await, StatusCode::BAD_REQUEST)
}
pub async fn post_harness_approval(State(state): App, Path(id): Path<String>, Json(res): Json<ApprovalResolution>) -> impl IntoResponse {
    harness_ack(state.harness.resolve_approval(&id, res), StatusCode::BAD_REQUEST)
}

fn remote_config_path(state: &AppState) -> Option<PathBuf> { Some(state.store.store_path().parent()?.join(remote::REMOTE_CONFIG_FILE)) }
fn save_remote_config(path: &FsPath, config: &RemoteConfig) -> Result<(), String> { crate::store::write_json_atomic_0600(path, config) }

fn save_remote_disabled(path: &FsPath) {
    let Some(mut config) = RemoteConfig::load(path) else { return };
    config.enabled = false;
    if save_remote_config(path, &config).is_err() && std::fs::remove_file(path).is_err() {
        tracing::error!("could not save that the remote gateway is disabled");
    }
}

fn protected_bot_worktrees(bots: &crate::bots::BotManager) -> HashSet<PathBuf> {
    // Only the runner knows the randomized checkout suffix until it publishes a Needs You item.
    let (running, pending) = tokio::runtime::Handle::current().block_on(async {
        let running = if bots.active_run_count() == 0 { Vec::new() } else { bots.snapshot_for_scheduler().await };
        (running, bots.list_needs_you(false).await)
    });
    let mut paths: HashSet<_> = pending.items.into_iter().filter_map(|item| item.worktree_path.map(PathBuf::from)).collect();
    for (spec, runtime) in running {
        if runtime.active_run_id.is_some() && spec.permission_mode == crate::bots::BotPermissionMode::WorktreeWrite {
            paths.extend(harness::worktree::worktrees_for_hint(&spec.cwd, &spec.name));
        }
    }
    paths
}

pub fn spawn_remote_supervisor(state: &Arc<AppState>) -> Option<tokio::task::JoinHandle<()>> {
    let bots = Arc::clone(&state.bots);
    state.harness.set_protected_worktrees_provider(Arc::new(move || protected_bot_worktrees(&bots)));
    desktop_harness::spawn_sweeper(state);
    let path = remote_config_path(state)?;
    let (gateway, weak) = (state.remote.clone(), Arc::downgrade(state));
    gateway.set_desired_enabled(RemoteConfig::load(&path).is_some_and(|cfg| cfg.enabled));
    Some(tokio::spawn(remote::supervise(gateway, path, move || weak.upgrade().map(|s| remote_bridge(&s)))))
}

async fn ensure_remote(
    gateway: &remote::RemoteGateway, config_path: Option<&FsPath>, bridge: impl FnOnce() -> Arc<dyn RemoteBridge>,
) -> Result<RemoteStatus, String> {
    let loaded = match config_path.map(FsPath::to_path_buf) {
        Some(p) => tokio::task::spawn_blocking(move || RemoteConfig::load(&p)).await.ok().flatten(),
        None => None,
    };
    match loaded {
        Some(cfg) if cfg.enabled || !gateway.is_enabled() => gateway.ensure(&cfg, bridge()).await,
        _ if gateway.is_enabled() => gateway.ensure(&RemoteConfig { enabled: true, ..Default::default() }, bridge()).await,
        _ => Ok(gateway.status()),
    }
}

pub async fn post_remote_ensure(State(state): App) -> impl IntoResponse {
    let path = remote_config_path(&state);
    let result = ensure_remote(&state.remote, path.as_deref(), || remote_bridge(&state)).await;
    harness_json(result.map(|status| with_pairings(&state.remote, status)), StatusCode::SERVICE_UNAVAILABLE)
}

// Keep the public invite IDs on desktop responses only. The phone protocol and disk grants are unchanged.
#[derive(serde::Serialize)]
struct DesktopStatus {
    #[serde(flatten)] status: RemoteStatus,
    pairings: std::collections::BTreeMap<String, Option<String>>,
}

fn with_pairings(gateway: &remote::RemoteGateway, status: RemoteStatus) -> DesktopStatus {
    DesktopStatus { status, pairings: gateway.auth.pairing_status() }
}

fn desktop_remote_status(gateway: &remote::RemoteGateway) -> RemoteStatus { with_desktop_enabled(gateway.status()) }

fn with_desktop_enabled(mut status: RemoteStatus) -> RemoteStatus {
    // Older menu bars use enabled for keep-awake and listening for readiness.
    status.enabled |= status.desired_enabled;
    status
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RemoteStatusQuery { refresh: Option<String> }

impl RemoteStatusQuery {
    fn wants_refresh(&self) -> bool {
        self.refresh.as_deref().is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
    }
}

pub async fn get_remote_status(State(state): App, Query(q): Query<RemoteStatusQuery>) -> impl IntoResponse {
    let status = if q.wants_refresh() { with_desktop_enabled(state.remote.refresh_tailscale_now().await) } else { desktop_remote_status(&state.remote) };
    Json(with_pairings(&state.remote, status))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct EnableRemoteReq { pub bind_addr: Option<String>, pub port: Option<u16>, pub tunnel: Option<String> }

fn record_settings_result(status: &mut RemoteStatus, saved: Result<(), String>) {
    if let Err(err) = saved {
        tracing::warn!("remote gateway settings were not saved ({err})");
        let warning = "Remote gateway settings were not saved";
        status.last_error = Some(match status.last_error.take() {
            Some(prev) => format!("{prev}. {warning}"),
            None => warning.into(),
        });
    }
}

async fn save_enabled_remote(
    gateway: &remote::RemoteGateway, generation: u64, mut status: RemoteStatus, path: Option<PathBuf>, config: &RemoteConfig,
) -> RemoteStatus {
    let current_gen = gateway.disable_generation.lock().await;
    if *current_gen != generation || !status.enabled { return gateway.status(); }
    let saved = match path {
        Some(p) => {
            let cfg = config.clone();
            tokio::task::spawn_blocking(move || save_remote_config(&p, &cfg))
                .await.unwrap_or_else(|_| Err("save task panicked".into()))
        }
        None => Err("no settings directory".to_owned()),
    };
    record_settings_result(&mut status, saved);
    status
}

pub async fn post_remote_enable(State(state): App, Json(req): Json<EnableRemoteReq>) -> impl IntoResponse {
    let bind_addr = req.bind_addr.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "127.0.0.1".into());
    let port = req.port.unwrap_or(4748);
    let mode = req.tunnel.as_deref().map(remote::TunnelMode::parse).transpose().map(|m| m.unwrap_or(remote::TunnelMode::None));
    let generation = *state.remote.disable_generation.lock().await;
    let result = match mode {
        Ok(mode) => {
            let bridge = remote_bridge(&state);
            match mode {
                remote::TunnelMode::None => state.remote.start(bind_addr.clone(), port, bridge).await,
                _ => state.remote.start_with_tunnel(bind_addr.clone(), port, bridge, mode).await,
            }.map(|status| (status, mode))
        }
        Err(err) => Err(err),
    };
    match result {
        Ok((status, mode)) => {
            let cfg = RemoteConfig { enabled: true, bind_addr, port, tunnel: mode.name().to_owned() };
            Json(save_enabled_remote(&state.remote, generation, status, remote_config_path(&state), &cfg).await).into_response()
        }
        Err(err) => err_json(StatusCode::BAD_REQUEST, err),
    }
}

pub async fn post_remote_disable(State(state): App) -> impl IntoResponse {
    Json(state.remote.stop_after(|| {
        if let Some(path) = remote_config_path(&state) { save_remote_disabled(&path); }
    }).await)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct CreatePairingReq {
    pub endpoint: Option<String>,
    pub ttl_secs: Option<u64>,
    pub allow_loopback: bool,
    pub allow_write: Option<bool>,
    pub allow_approvals: Option<bool>,
    pub keep_existing: bool,
}

pub async fn post_remote_pairing(State(state): App, Json(req): Json<CreatePairingReq>) -> impl IntoResponse {
    let explicit = req.endpoint.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let mut status = state.remote.status();
    let managed = matches!(status.tunnel_mode.as_deref(), Some("cloudflare" | "tailscale_serve"));
    if explicit.is_none() && status.enabled && status.tunnel_mode.as_deref() == Some("cloudflare") && status.tunnel_url.is_none() {
        let _ = state.remote.ensure_tunnel_ready().await;
        status = state.remote.status();
    }
    if explicit.is_none() && status.enabled && managed && status.tunnel_url.is_none() {
        return err_json(StatusCode::BAD_REQUEST, status.last_error.unwrap_or_else(|| remote::TUNNEL_NOT_READY.to_owned()));
    }
    let endpoint = explicit.or(status.tunnel_url).or(status.suggested_endpoint).unwrap_or_else(|| {
        let h = status.bind_address;
        if h.contains(':') { format!("http://[{h}]:{}", status.port) } else { format!("http://{h}:{}", status.port) }
    });
    harness_json(
        state.remote.create_pairing_with(
            &endpoint, req.allow_loopback, req.ttl_secs.unwrap_or(300).clamp(30, 900),
            req.allow_write.unwrap_or(false), req.allow_approvals.unwrap_or(false), req.keep_existing,
        ).await,
        StatusCode::BAD_REQUEST,
    )
}

pub async fn delete_remote_device(State(state): App, Path(id): Path<String>) -> impl IntoResponse {
    let ok = state.remote.auth.revoke_device(&id);
    Json(serde_json::json!({ "ok": ok, "status": with_pairings(&state.remote, state.remote.status()) }))
}
pub async fn patch_remote_device(State(state): App, Path(id): Path<String>, Json(s): Json<remote::router::DeviceScopes>) -> impl IntoResponse {
    remote::router::patch_device_scopes(state.remote.auth.clone(), id, s).await
}
pub async fn api_not_found() -> impl IntoResponse { err_json(StatusCode::NOT_FOUND, "endpoint not found") }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionSummary;

    fn session(id: &str, resume_id: Option<&str>, provider: models::ProviderKind) -> SessionSummary {
        SessionSummary {
            id: id.into(), resume_id: resume_id.map(str::to_owned), provider, provider_name: "fixture".into(),
            title: format!("title {id}"), project: Some("project".into()), cwd: Some("/work".into()),
            last_user_message: Some("private user text".into()), last_assistant_message: Some("private assistant text".into()),
            updated_at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(), status: "idle".into(),
            revision: 42, message_count: 3, model: Some("m".into()), native_app: "fixture".into(), profile_label: None,
            is_background_worker: false, turn_completed: true, cli_resumable: true, live_activity: None,
        }
    }
    fn message(role: &str, text: &str) -> crate::sessions::SessionMessage {
        crate::sessions::SessionMessage { role: role.into(), text: text.into(), timestamp: None, model: None }
    }
    fn detail(summary: SessionSummary, messages: Vec<crate::sessions::SessionMessage>) -> crate::sessions::SessionDetail {
        crate::sessions::SessionDetail {
            revision: summary.revision, summary, messages, items: Vec::new(), latest_plan: Vec::new(), active_run: false, last_run_error: None,
        }
    }
    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nocap-chat-api-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }
    fn project_recent_sessions(sessions: Vec<SessionSummary>, may_resume: impl Fn(Provider, &str) -> bool) -> Vec<RemoteRecentSession> {
        let candidates: Vec<_> = sessions.into_iter().filter_map(project_recent_session).collect();
        balanced_recent_sessions(&candidates, may_resume).into_iter().cloned().collect()
    }

    fn search_thread(id: &str, shared: bool, prompt: &str) -> ThreadSnapshot {
        let provider = Provider::Claude;
        let thread = HarnessThreadSummary {
            thread_id: format!("live-{id}"), native_resume_id: Some(id.into()), provider,
            title: "Fixture thread".into(), cwd: None, status: ThreadRunStatus::Idle, active_turn_id: None,
            settings: ProviderSettings::default_for(provider), pending_approval_count: 0, epoch: "fixture".into(),
            last_seq: 0, last_completed_seq: None, updated_at: "2026-01-01T00:00:00Z".into(),
            model: None, last_error: None, remote_shared: shared, api_credit_route: None, parent_thread_id: None,
            interrupted_reason: None, cli_sessions: vec![],
        };
        let transcript = detail(session(id, Some(id), models::ProviderKind::Claude), vec![message("user", prompt)]);
        ThreadSnapshot {
            epoch: thread.epoch.clone(), thread, items: project_transcript(transcript, |_, _| true).unwrap().items,
            pending_approvals: vec![], seq: 0, token_usage: None, rate_limit: None, account_switched: false, latest_plan: vec![], latest_diff: None,
        }
    }

    const LEFT_CODEX: &str = "0199aaaa-bbbb-7ccc-8ddd-eeeeffff0001";
    fn cli_session(provider: Provider, id: &str) -> CliSession {
        CliSession { provider, native_resume_id: Some(id.into()), settings: ProviderSettings::default_for(provider), model: None, seen_item_id: None }
    }
    fn manager_with(dir: &FsPath, threads: &[ThreadSnapshot]) -> harness::HarnessManager {
        let path = dir.join("threads.json");
        std::fs::write(&path, json!({"version": 1, "threads": threads}).to_string()).unwrap();
        harness::HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_persistence(path)
    }

    #[tokio::test]
    async fn search_lists_a_chat_that_changed_cli_once_under_the_one_it_uses_now() {
        type Hit = (String, Provider, String, Option<(Provider, String)>);
        async fn search(manager: &harness::HarnessManager, home: &FsPath, remote_only: bool, q: &str, provider: Option<Provider>) -> Vec<Hit> {
            let (query, home) = (RemoteSessionSearchQuery { q: q.into(), provider, limit: Some(10) }, home.to_owned());
            let reply = search_with_disk(manager, query, remote_only, false, move |q, opts| {
                crate::sessions::search_fixture_sessions(&home, q, opts)
            }).await;
            if q == "river bank" { assert!(reply.hits[0].match_snippet.contains("river bank")); }
            reply.hits.into_iter().map(|h| (h.kind, h.provider, h.session_id.unwrap(), h.session.map(|s| (s.provider, s.id)))).collect()
        }
        let root = temp_dir();
        let (claude, codex) = (root.join(".claude/projects/demo"), root.join(".codex/sessions"));
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::create_dir_all(&codex).unwrap();
        let said = |text: &str| json!({"type":"user", "message":{"content":text}}).to_string();
        // Two prompts make the session in use the better match, so the one left in Codex is merged after it.
        std::fs::write(claude.join("claude-1.jsonl"), [said("blue heron"), said("blue heron again"), said("river near the bank")].join("\n")).unwrap();
        for (file, id, text) in [("rollout-left", LEFT_CODEX, "blue heron, first seen in codex, river bank"), ("rollout-other", "other", "blue heron elsewhere")] {
            let rows = [
                json!({"type":"session_meta", "payload":{"id":id}}),
                json!({"type":"event_msg", "payload":{"type":"user_message", "message":text}}),
            ];
            std::fs::write(codex.join(format!("{file}.jsonl")), rows.map(|r| r.to_string()).join("\n")).unwrap();
        }
        let mut thread = search_thread("claude-1", true, "blue heron");
        thread.thread.cli_sessions = vec![cli_session(Provider::Codex, LEFT_CODEX)];
        let manager = manager_with(&root, &[thread]);
        let chat = |session: Option<&str>| ("thread".to_owned(), Provider::Claude, "claude-1".to_owned(), session.map(|id| (Provider::Claude, id.to_owned())));
        let other = || ("session".to_owned(), Provider::Codex, "rollout-other".to_owned(), Some((Provider::Codex, "rollout-other".to_owned())));
        for remote_only in [false, true] {
            let find = |q, provider| search(&manager, &root, remote_only, q, provider);
            assert_eq!(find("blue heron", None).await, [chat(Some("claude-1")), other()]);
            // Only the session left in Codex says this. It finds the chat but is not offered as its session.
            assert_eq!(find("first seen", None).await, [chat(None)]);
            assert_eq!(find("first seen", Some(Provider::Claude)).await, [chat(None)]);
            assert_eq!(find("blue heron", Some(Provider::Codex)).await, [other()]);
            assert!(find("first seen", Some(Provider::Codex)).await.is_empty());
            assert_eq!(find("blue heron", Some(Provider::Claude)).await, [chat(Some("claude-1"))]);
            // The filtered search reads Claude first, then finds the exact phrase in Codex.
            assert_eq!(find("river bank", Some(Provider::Claude)).await, [chat(Some("claude-1"))]);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_watched_chat_keeps_its_id_after_an_edit_starts_a_new_part() {
        let root = temp_dir();
        let dir = root.join(".codex/sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let parts = [format!("rollout-1-{LEFT_CODEX}"), format!("rollout-2-{LEFT_CODEX}_{}", Uuid::new_v4())];
        for part in &parts {
            let rows = [json!({"type":"session_meta", "payload":{"id":LEFT_CODEX}}), json!({"type":"event_msg", "payload":{"type":"user_message", "message":part}})];
            std::fs::write(dir.join(format!("{part}.jsonl")), rows.map(|r| r.to_string()).join("\n")).unwrap();
        }
        let manager = harness::HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        crate::sessions::CODEX_FIXTURE_HOME.set(Some(root.clone()));
        let watched = parts.each_ref().map(|id| load_watched_transcript(&manager, Provider::Codex, id, true).unwrap().transcript);
        crate::sessions::CODEX_FIXTURE_HOME.set(None);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(watched.each_ref().map(|t| &t.id), parts.each_ref());
        assert!(watched.iter().all(|t| t.items[0].text == parts[1]));
    }

    #[tokio::test]
    async fn recents_leave_out_sessions_a_chat_left_in_another_cli() {
        use models::ProviderKind::{Claude, Codex};
        let dir = temp_dir();
        let (mut moved, mut back) = (search_thread("claude-1", true, "hi"), search_thread("claude-2", true, "hi"));
        moved.thread.cli_sessions = vec![cli_session(Provider::Codex, LEFT_CODEX)];
        // Claude came back to this chat and has not been told what it missed. That session is still the one in use.
        back.thread.cli_sessions = vec![cli_session(Provider::Claude, "claude-2")];
        let manager = manager_with(&dir, &[moved, back]);
        let bridge = AppRemoteBridge {
            state: Weak::new(), harness: manager.remote_only(), auth: remote::RemoteAuthStore::new(), recent: Arc::default(),
            attachments: dir.clone(), staged_uploads: Arc::default(),
        };
        let on_disk = [
            session("claude-1", Some("claude-1"), Claude), session("rollout-left", Some(LEFT_CODEX), Codex),
            session("claude-2", Some("claude-2"), Claude), session("rollout-other", Some("other"), Codex),
        ];
        // Stamped ahead, so the cache never lists the real disk.
        *bridge.recent.0.lock().await = Some((
            Instant::now() + Duration::from_secs(60), Arc::new(on_disk.into_iter().filter_map(project_recent_session).collect()),
        ));
        let ids = || async { bridge.recent_sessions().await.into_iter().map(|s| s.id).collect::<Vec<_>>() };
        assert_eq!(ids().await, ["claude-1", "claude-2", "rollout-other"]);
        manager.set_remote_shared("live-claude-1", false).unwrap();
        assert_eq!(ids().await, ["claude-2", "rollout-other"]);
        manager.shutdown().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_unchanged_thread_list_is_answered_without_a_body() {
        use axum::{body::{Body, Bytes, to_bytes}, extract::Request, middleware, routing};
        async fn dispatch<S: axum::ServiceExt<Request>>(mut r: S, req: Request) -> S::Response
        where S::Error: std::fmt::Debug { r.call(req).await.unwrap() }
        async fn poll(router: &axum::Router, held: Option<&str>) -> (StatusCode, HeaderMap, Bytes) {
            let mut req = Request::get("/api/harness/threads").body(Body::empty()).unwrap();
            if let Some(tag) = held { req.headers_mut().insert(header::IF_NONE_MATCH, tag.parse().unwrap()); }
            let (head, body) = dispatch(router.clone(), req).await.into_parts();
            (head.status, head.headers, to_bytes(body, 64 * 1024).await.unwrap())
        }
        let threads = Arc::new(Mutex::new(["claude-1", "claude-2"].map(|id| search_thread(id, true, "hi").thread).to_vec()));
        let list = || serde_json::to_vec(&*threads.lock().unwrap()).unwrap();
        let served = threads.clone();
        // Behind the desktop server's own middleware, so the Cache-Control checked is the one a client receives.
        let router = axum::Router::new()
            .route("/api/harness/threads", routing::get(move |headers: HeaderMap| async move { json_if_changed(&*served.lock().unwrap(), &headers) }))
            .layer(middleware::from_fn(crate::cache_headers_middleware));
        let cache_control = "no-cache, no-store, must-revalidate";
        let (status, headers, body) = poll(&router, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(headers[header::CACHE_CONTROL], cache_control);
        assert_eq!(body, list());
        let etag = headers[header::ETAG].to_str().unwrap().to_owned();
        for held in [etag.clone(), etag.trim_prefix("W/").to_owned(), format!("\"older\", {etag}"), "*".to_owned()] {
            let (status, headers, body) = poll(&router, Some(&held)).await;
            assert_eq!((status, body.len()), (StatusCode::NOT_MODIFIED, 0), "{held}");
            assert_eq!(headers[header::ETAG], etag);
            assert_eq!(headers[header::CACHE_CONTROL], cache_control);
        }
        threads.lock().unwrap()[0].cli_sessions = vec![cli_session(Provider::Codex, LEFT_CODEX)];
        let (status, headers, body) = poll(&router, Some(&etag)).await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(headers[header::ETAG], etag);
        assert_eq!(body, list());
    }

    #[tokio::test]
    async fn search_breaks_score_ties_with_the_current_session_before_truncation() {
        let root = temp_dir();
        let mut a = search_thread("a", true, "review");
        let mut b = search_thread("b", true, "review");
        b.thread.updated_at = "2026-01-02T00:00:00Z".into();
        b.thread.cli_sessions = vec![cli_session(Provider::Codex, LEFT_CODEX)];
        let best = search_thread("best", true, "review");
        for disk_wins in [false, true] {
            if disk_wins { a.items.clear(); }
            let manager = manager_with(&root, &[a.clone(), b.clone(), best.clone()]);
            let query = RemoteSessionSearchQuery { q: "review".into(), provider: None, limit: Some(2) };
            let reply = search_with_disk(&manager, query, true, false, move |_, _| {
                let hit = |id: &str, provider, day, score| {
                    let mut summary = session(id, Some(id), provider);
                    summary.updated_at = format!("2026-01-{day:02}T00:00:00Z").parse().unwrap();
                    crate::sessions::SessionSearchHit {
                        summary, score, match_role: "user".into(), match_snippet: "review".into(), match_count: 1,
                    }
                };
                use models::ProviderKind::{Claude, Codex};
                vec![hit("best", Claude, 1, 140), hit("a", Claude, 3, if disk_wins { 131 } else { 100 }),
                    hit("b", Claude, 1, 131), hit(LEFT_CODEX, Codex, 4, 131)]
            }).await;
            assert!(reply.truncated);
            assert_eq!(reply.hits.iter().map(|h| h.thread_id.as_deref()).collect::<Vec<_>>(), [Some("live-best"), Some("live-a")]);
            assert_eq!(reply.hits[1].updated_at.as_deref(), Some("2026-01-03T00:00:00+00:00"));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn remote_search_drops_a_live_hit_unshared_during_the_disk_scan() {
        let root = temp_dir();
        let manager = manager_with(&root, &[search_thread("hidden", true, "private"), search_thread("shown", true, "public")]);
        let desktop = manager.clone();
        let query = RemoteSessionSearchQuery { q: "Fixture thread".into(), provider: None, limit: Some(1) };
        let reply = search_with_disk(&manager, query, true, false, move |_, _| {
            desktop.set_remote_shared("live-hidden", false).unwrap();
            Vec::new()
        }).await;
        assert!(!reply.truncated);
        assert_eq!(reply.hits.len(), 1);
        assert_eq!(reply.hits[0].thread_id.as_deref(), Some("live-shown"));
        manager.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn remote_search_checks_visibility_before_cutoff_and_merges_single_hangul_hits() {
        use serde_json::json;
        let root = temp_dir();
        let dir = root.join(".claude/projects/demo");
        std::fs::create_dir_all(&dir).unwrap();
        let write = |id: &str, prompt: &str, sidechain: bool| {
            let row = json!({"type":"user", "message":{"content":prompt}, "isSidechain":sidechain});
            std::fs::write(dir.join(format!("{id}.jsonl")), row.to_string()).unwrap();
        };
        write("older", "봇 세로 바", false);
        write("shared", "봇 세로 바", false);
        write("worker", "봇 세로 바", true);
        let mut threads = vec![search_thread("shared", true, "봇 세로바"), search_thread("only-live", true, "봇 바")];
        // Enough newer private twins to crowd out every visible disk hit at the 60-hit cutoff.
        for i in 0..60 {
            let id = format!("hidden-{i}");
            write(&id, "봇 세로 바", false);
            threads.push(search_thread(&id, false, "봇 세로 바"));
        }
        let path = root.join("threads.json");
        std::fs::write(&path, json!({"version":1, "threads":threads}).to_string()).unwrap();
        let manager = harness::HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_persistence(path);
        assert_eq!(manager.list_threads().len(), 62);
        assert_eq!(manager.remote_only().list_threads().len(), 2);
        for q in [" 봇 ", "바", "세로바", "세로 바"] {
            let query = RemoteSessionSearchQuery { q: q.into(), provider: None, limit: Some(10) };
            let home = root.clone();
            let reply = search_with_disk(&manager, query, true, true, move |q, opts| {
                crate::sessions::search_fixture_sessions(&home, q, opts)
            }).await;
            assert_eq!(reply.query, q.trim());
            assert!(!reply.truncated);
            let mut ids: Vec<_> = reply.hits.iter().map(|h| h.session_id.as_deref().unwrap()).collect();
            ids.sort();
            let expected = if q.starts_with("세로") { vec!["older", "shared"] } else { vec!["older", "only-live", "shared"] };
            assert_eq!(ids, expected);
            assert!(reply.hits.iter().all(|h| h.match_role == "user"));
            let shared = reply.hits.iter().find(|h| h.session_id.as_deref() == Some("shared")).unwrap();
            assert_eq!(shared.thread_id.as_deref(), Some("live-shared"));
            assert_eq!(shared.match_snippet, if q == "세로 바" { "봇 세로 바" } else { "봇 세로바" });
            assert!(reply.hits.iter().any(|h| h.kind == "session" && h.match_snippet == "봇 세로 바"));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn web_search_preserves_global_relevance_provider_filter_and_final_limit() {
        let manager = harness::HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let root = temp_dir();
        let claude = root.join(".claude/projects/demo");
        let codex = root.join(".codex/sessions");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(claude.join("assistant.jsonl"), concat!(
            r#"{"type":"user","message":{"content":"question"}}"#, "\n",
            r#"{"type":"assistant","message":{"content":"DebugMode"}}"#,
        )).unwrap();
        std::fs::write(codex.join("prompt.jsonl"), concat!(
            r#"{"type":"session_meta","payload":{"id":"native-prompt"}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"debug\u2003mode"}}"#,
        )).unwrap();
        for provider in [None, Some(Provider::Claude)] {
            let home = root.clone();
            let query = RemoteSessionSearchQuery { q: "DebugMode".into(), provider, limit: Some(1) };
            let reply = search_with_disk(&manager, query, false, false, move |q, opts| {
                crate::sessions::search_fixture_sessions(&home, q, opts)
            }).await;
            assert_eq!(reply.hits.len(), 1);
            assert_eq!(reply.truncated, provider.is_none());
            let hit = &reply.hits[0];
            if provider.is_none() {
                assert_eq!((hit.provider, hit.match_role.as_str(), hit.match_snippet.as_str()), (Provider::Codex, "user", "debug mode"));
            } else {
                assert_eq!((hit.provider, hit.match_role.as_str()), (Provider::Claude, "assistant"));
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mobile_start_rejections_include_the_public_reason_only() {
        use crate::Start5hError;
        for lang in ["ko", "en"] {
            for err in [Start5hError::Rejected("fixture rejection", "거부됨"), Start5hError::Unconfirmed] {
                let expected = err.message(lang).to_owned();
                let reply = remote_start_5h_error(err, lang).unwrap();
                assert!(!reply.ok && reply.message == Some(expected) && reply.quotas.is_none());
            }
            assert_eq!(remote_start_5h_error(Start5hError::AccountNotFound, lang).unwrap_err(), "account_not_found");
            assert_eq!(remote_start_5h_error(Start5hError::Provider("private fixture".into()), lang).unwrap_err(), "start_failed");
        }
    }

    #[test]
    fn idle_provider_timer_stays_startable_past_the_billing_date() {
        use crate::{advisor, models::*};
        use chrono::{Duration, Utc};
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"ending", "provider":"codex", "source":"o_auth", "enabled":true, "label":"Fixture", "credentials":{},
            "billing":{"auto_renew":false,"next_renewal_date":"2030-01-01"},
            "windows":[
                {"id":"session","label":"Session (5h)","window_seconds":18000,"remaining_percent":100.0},
                {"id":"weekly","label":"Weekly","window_seconds":604800,"remaining_percent":50.0}
            ],
            "manual_banked_resets":[{"id":"credit","label":"Weekly","expires_at":"2030-01-03T00:00:00Z","source":"manual"}]
        })).unwrap();
        let end = advisor::subscription_end_at(&account.billing, Utc::now()).unwrap();
        let snap = PersistedStore { accounts: vec![account], ..Default::default() };
        for seconds in [-1, 0, 60, 3600] {
            let now = end + Duration::seconds(seconds);
            let dash = advisor::build_dashboard_at(&snap, NewsSnapshot::default(), "en", now);
            let days = dash.accounts[0].renewal_days_left;
            let quotas = quota_projection::project(&snap, dash, Default::default(), None, None);
            let card = &quotas.accounts[0];
            assert_eq!(card.renewal_days_left, days);
            assert_eq!(card.banked_resets.len(), 1);
            assert_eq!(card.startable_window_ids, ["session"]);
            assert!(crate::validate_manual_start_5h_target(&snap.accounts[0], Some("session"), now).is_ok());
        }
    }

    #[test]
    fn weekly_only_card_never_advertises_a_legacy_manual_session_as_startable() {
        use crate::{advisor, models::*};
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"weekly-only", "provider":"claude", "source":"manual", "enabled":true, "label":"Fixture", "plan":"Ultra",
            "windows":[{"id":"manual-session","label":"Session (5h)","window_seconds":18000,"remaining_percent":100.0}]
        })).unwrap();
        let snap = PersistedStore { accounts: vec![account], ..Default::default() };
        let dash = advisor::build_dashboard(&snap, NewsSnapshot::default(), "en");
        assert!(quota_projection::project(&snap, dash, Default::default(), None, None).accounts[0].startable_window_ids.is_empty());
    }

    #[test]
    fn quota_projection_preserves_final_cycle_redeem_status_and_protected_capacity() {
        use crate::{advisor, models::*};
        let at = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let snap = PersistedStore {
            protected_capacity: vec![ProtectedCapacityPolicy {
                provider: ProviderKind::Claude, protected_pct: 25.0, protected_until: Some(at),
                note: Some("Reserve for fixture@example.invalid".into()),
            }],
            ..Default::default()
        };
        let mut dash = advisor::build_dashboard(&snap, NewsSnapshot::default(), "en");
        dash.timeline.push(TimelineEvent {
            id: "fixture-cycle".into(), kind: "final_cycle".into(), at, days_from_now: 2.0,
            provider: Some(ProviderKind::Claude), account_id: None, account_label: "Fixture".into(),
            title: "Final cycle".into(), detail: "Last window".into(), urgent: true, nominal_at: None,
            value_usd: None, tokens: None, remaining_percent: None, policy_tag: None, policy_note: None,
        });
        let status = AutoRedeemStatusSummary {
            armed_count: 2, keep_awake_active: true, next_provider: Some(ProviderKind::Claude),
            next_account_label: Some("fixture@example.invalid".into()),
            next_credit_label: Some("Credit fixture@example.invalid".into()),
            next_expires_at: Some(at), next_trigger_at: Some(at), next_usable_now: false, next_has_usage: true,
            next_skip_reason: Some("Wait fixture@example.invalid".into()), last_attempt_at: Some(at),
            last_attempt_outcome: Some("failed".into()), last_attempt_error: Some("Retry fixture@example.invalid".into()),
            last_attempt_provider: Some(ProviderKind::Codex),
            last_attempt_account_label: Some("fixture@example.invalid".into()),
            last_attempt_credit_label: Some("Codex Reset #1".into()),
            last_attempt_detail: Some("Weekly 71% used → reset (fixture@example.invalid)".into()),
        };
        let q = quota_projection::project(&snap, dash, Default::default(), None, Some(&status));
        assert!(q.timeline.iter().any(|e| e.kind == "final_cycle" && e.at == at.to_rfc3339()));
        assert!(!serde_json::to_string(&q).unwrap().contains("fixture@example.invalid"));
        let s = q.auto_redeem_status.unwrap();
        assert_eq!((s.armed_count, s.next_provider), (2, Some(Provider::Claude)));
        assert!(s.keep_awake_active && s.next_has_usage && !s.next_usable_now);
        assert_eq!(s.next_expires_at, Some(at.to_rfc3339()));
        assert_eq!(s.next_trigger_at, Some(at.to_rfc3339()));
        assert_eq!(s.last_attempt_at, Some(at.to_rfc3339()));
        assert_eq!(s.last_attempt_outcome.as_deref(), Some("failed"));
        assert_eq!(s.next_account_label.as_deref(), Some("fi•••"));
        assert_eq!(s.next_credit_label.as_deref(), Some("Credit fi•••"));
        assert_eq!(s.next_skip_reason.as_deref(), Some("Wait fi•••"));
        assert_eq!(s.last_attempt_error.as_deref(), Some("Retry fi•••"));
        assert_eq!(s.last_attempt_provider, Some(Provider::Codex));
        assert_eq!(s.last_attempt_account_label.as_deref(), Some("fi•••"));
        assert_eq!(s.last_attempt_credit_label.as_deref(), Some("Codex Reset #1"));
        assert_eq!(s.last_attempt_detail.as_deref(), Some("Weekly 71% used → reset (fi•••)"));
        let policy = &q.protected_capacity[0];
        assert_eq!((policy.provider, policy.protected_pct), (Provider::Claude, 25.0));
        assert_eq!(policy.protected_until, Some(at.to_rfc3339()));
        assert_eq!(policy.note.as_deref(), Some("Reserve for fi•••"));
    }

    #[test]
    fn remote_quotas_alerts_private_fields_and_monthly_baseline() {
        use crate::{advisor, analytics, models::*};
        use serde_json::json;
        let expires = chrono::Utc::now() + chrono::Duration::days(2);
        let acc: AccountRecord = serde_json::from_value(json!({
            "id":"work-id", "provider":"claude", "source":"o_auth", "enabled":true,
            "label":"Work Team fixture@example.invalid", "email":"fixture@example.invalid",
            "preferred_browser":"private-browser", "last_error":"private-http-error",
            "credentials":{"access_token":"private-access","refresh_token":"private-refresh"},
            "windows":[{"id":"session","label":"Session (5h)","window_seconds":18000,"remaining_percent":100.0,"extra_note":"private-window-note"}],
            "api_banked_resets":[{"id":"claude-ce-private-grant-0","grant_id":"private-grant","label":"Banked Reset","expires_at":expires,"source":"claude_api"}]
        })).unwrap();
        let snap = PersistedStore { accounts: vec![acc], ..Default::default() };
        let news: NewsSnapshot = serde_json::from_value(json!({
            "feed_items":[{"id":"news-id","source":"private-feed","author":"private-author","title":"private-feed","text":"private-feed","kind":"official","is_reset_signal":true}],
            "upcoming_resets":[{"id":"scheduled","provider":"claude","author":"private-author","summary":"private-scheduled-copy","target_at":expires,"confidence":90,"signal_type":"official"}]
        })).unwrap();
        let mut dash = advisor::build_dashboard(&snap, quota_projection::dashboard_news(news, "en"), "en");
        let mut noise = dash.timeline[0].clone();
        (noise.kind, noise.title) = ("news".into(), "private-feed".into());
        dash.timeline.push(noise);
        let usage = analytics::UsageAnalytics {
            range: "90d".into(), overall_utilization_pct: Some(42.0), total_utilized_usd: 90.0,
            daily_14d: vec![analytics::DailySpendBucket { date: "2026-10-19".into(), tokens: 123, api_usd: 2.0 }], ..Default::default()
        };
        let base = analytics::UsageAnalytics { overall_utilization_pct: Some(75.0), total_utilized_usd: 30.0, ..Default::default() };
        let q = quota_projection::project(&snap, dash, usage, Some(&base), None);
        let json = serde_json::to_string(&q).unwrap();
        for s in ["private-", "fixture@example.invalid", "grant_id", "preferred_browser", "last_error", "access_token", "refresh_token", "feed_items", "\"email\"", "\"credentials\""] {
            assert!(!json.contains(s), "leaked {s}");
        }
        assert_eq!((q.accounts[0].label.as_str(), q.accounts[0].sync_failed, q.accounts[0].has_credentials, q.accounts[0].banked_resets.len()),
            ("Work Team fi•••", true, true, 1));
        assert_eq!(q.accounts[0].startable_window_ids, ["session"]);
        assert!(q.timeline.iter().any(|e| e.kind == "banked_expiry") && q.timeline.iter().any(|e| e.kind == "global_reset"));
        assert_eq!((q.monthly_utilized_usd, q.monthly_utilization_pct), (Some(30.0), Some(75.0)));
        let a = q.analytics.unwrap();
        assert_eq!((a.total_utilized_usd, a.chart_buckets[0].label.as_str(), a.chart_buckets[0].granularity.as_str()), (Some(90.0), "10-19", "day"));
    }

    #[test]
    fn recent_sessions_expose_only_resumable_shared_metadata() {
        use models::ProviderKind::{Antigravity, Claude, Codex};
        let mut worker = session("worker", Some("worker-1"), Claude);
        worker.is_background_worker = true;
        let mut desktop = session("e", Some("conv_1"), Antigravity);
        (desktop.cli_resumable, desktop.last_assistant_message, desktop.last_user_message) =
            (false, None, Some(format!("line one\n\n  {}", "가".repeat(400))));
        let mut sessions = vec![
            session("a", Some("0199-abc"), Codex), session("b", Some("--dangerously-skip-permissions"), Claude),
            session("c", None, Claude), worker, session("d", Some("unshared"), Claude), desktop, session("f", Some("claude-1"), Claude),
        ];
        sessions.extend((0..120).map(|i| session(&format!("n{i}"), Some("many"), Codex)));
        let p = project_recent_sessions(sessions, |pr, id| !(pr == Provider::Claude && id == "unshared"));
        assert_eq!((p.len(), RECENT_SESSIONS), (90, 90));
        assert_eq!(p.iter().take(4).map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a", "e", "f", "n0"]);
        assert_eq!(p.iter().take(3).map(|s| s.provider).collect::<Vec<_>>(), [Provider::Codex, Provider::Antigravity, Provider::Claude]);
        assert_eq!(p[0], RemoteRecentSession {
            id: "a".into(), provider: Provider::Codex, title: "title a".into(), cwd: Some("/work".into()),
            project: Some("project".into()), model: Some("m".into()), updated_at: Some("2023-11-14T22:13:20+00:00".into()),
            resume_id: "0199-abc".into(), cli_resumable: true, message_count: 3,
            preview: Some("private assistant text".into()), status: "idle".into(), turn_completed: true, live_activity: None, revision: 42,
        });
        let preview = p[1].preview.as_deref().unwrap();
        assert!(!p[1].cli_resumable && p[1].project.as_deref() == Some("project") && preview.starts_with("line one 가") && preview.chars().count() == PREVIEW_CHARS + 1);
        let wire = serde_json::to_value(&p).unwrap();
        assert_eq!((&wire[0]["cli_resumable"], &wire[1]["cli_resumable"], &wire[1]["project"], &wire[0]["message_count"]),
            (&serde_json::json!(true), &serde_json::json!(false), &serde_json::json!("project"), &serde_json::json!(3)));
    }

    #[test]
    fn visibility_precedes_provider_shares_and_unused_slots_are_filled() {
        use models::ProviderKind::{Antigravity, Claude, Codex};
        let sessions = [Codex, Claude, Antigravity].into_iter().flat_map(|k| {
            (0..90).map(move |i| session(&i.to_string(), Some(if i < 40 { "hidden" } else { "visible" }), k))
        }).collect();
        let visible = project_recent_sessions(sessions, |_, id| id == "visible");
        for p in [Provider::Codex, Provider::Claude, Provider::Antigravity] {
            assert_eq!(visible.iter().filter(|s| s.provider == p).count(), 30);
        }
    }

    #[test]
    fn workspace_dedup_preserves_the_first_unicode_spelling() {
        let paths = ["/work/e\u{301}/\u{1100}\u{1161}", "/work/é/가", "/work/É/가"];
        let listed = paths.iter().map(|p| { let mut s = session("id", Some("id"), models::ProviderKind::Claude); s.cwd = Some((*p).to_owned()); s }).collect();
        let projected = project_recent_cwds(&project_recent_sessions(listed, |_, _| true));
        assert_eq!(projected.iter().map(|w| w.path.as_str()).collect::<Vec<_>>(), [paths[0], paths[2]]);
    }

    #[test]
    fn recent_cwds_are_distinct_folders_in_recency_order() {
        use models::ProviderKind::{Antigravity, Claude, Codex};
        fn mk(id: &str, rid: &str, p: models::ProviderKind, cwd: Option<&str>, proj: Option<&str>) -> SessionSummary {
            let mut s = session(id, Some(rid), p); (s.cwd, s.project) = (cwd.map(str::to_owned), proj.map(str::to_owned)); s
        }
        let vis = project_recent_sessions(vec![
            mk("a", "a-1", Claude, Some("/work/app/"), None), mk("b", "b-1", Codex, Some("/work/app"), Some("project")),
            mk("c", "c-1", Antigravity, None, Some("project")), mk("d", "unshared", Codex, Some("/secret"), Some("project")),
            mk("e", "e-1", Codex, Some("/work/site"), Some("Site")),
        ], |_, id| id != "unshared");
        assert_eq!(project_recent_cwds(&vis), [
            RecentWorkspace { path: "/work/app".into(), project: "app".into(), provider: Provider::Claude },
            RecentWorkspace { path: "/work/site".into(), project: "Site".into(), provider: Provider::Codex },
        ]);
        let many = (0..60).map(|i| mk(&format!("s{i}"), "id", Codex, Some(&format!("/work/{i}")), Some("project"))).collect();
        assert_eq!(project_recent_cwds(&project_recent_sessions(many, |_, _| true)).len(), RECENT_WORKSPACES);
    }

    #[tokio::test]
    async fn recent_sessions_are_listed_from_disk_once_per_ttl() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (cache, n) = (RecentCache::default(), Arc::new(AtomicUsize::new(0)));
        let list = || { let n = n.clone(); move || { n.fetch_add(1, Ordering::SeqCst); vec![session("a", Some("a-1"), models::ProviderKind::Codex)] } };
        let (a, b) = tokio::join!(cache.get(list()), cache.get(list()));
        assert_eq!((a.len(), b.len()), (1, 1));
        for _ in 0..5 { assert_eq!(cache.get(list()).await[0].id, "a"); }
        assert_eq!(n.load(Ordering::SeqCst), 1);
        cache.0.lock().await.as_mut().unwrap().0 = Instant::now().checked_sub(RECENT_SESSIONS_TTL).unwrap();
        cache.get(list()).await;
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn transcripts_are_read_only_bounded_and_hide_private_sessions() {
        use models::ProviderKind::{Antigravity, Claude};
        let mut summary = session("conv", Some("conv"), Antigravity);
        summary.cli_resumable = false;
        let mut msgs = vec![message("user", "first question"), message("assistant", "   "), message("assistant", &"x".repeat(TRANSCRIPT_MESSAGE_CHARS + 50))];
        msgs[0].timestamp = Some("2026-12-05T01:02:03Z".into());
        let tr = project_transcript(detail(summary, msgs), |_, _| true).unwrap();
        assert_eq!((tr.id.as_str(), tr.provider, tr.cli_resumable, tr.project.as_deref(), tr.items.len()), ("conv", Provider::Antigravity, false, Some("project"), 2));
        let (q, a) = (&tr.items[0], &tr.items[1]);
        assert_eq!((q.role, q.kind, q.text.as_str(), q.timestamp.as_str()), (ChatRole::User, ChatItemKind::Message, "first question", "2026-12-05T01:02:03Z"));
        assert_eq!((a.role, a.id.as_str(), a.text.chars().count(), a.timestamp.as_str()), (ChatRole::Assistant, "conv-2", TRANSCRIPT_MESSAGE_CHARS + 1, "2023-11-14T22:13:20+00:00"));
        let long = project_transcript(detail(session("l", Some("l"), Claude), (0..TRANSCRIPT_MESSAGES + 30).map(|i| message("user", &format!("m{i}"))).collect()), |_, _| true).unwrap();
        assert_eq!((long.items.len(), long.items[0].text.as_str()), (TRANSCRIPT_MESSAGES, "m30"));
        let mut worker = session("w", Some("w"), Claude);
        worker.is_background_worker = true;
        assert_eq!(project_transcript(detail(worker, vec![message("user", "secret")]), |_, _| true), Err("not_found".into()));
        assert_eq!(project_transcript(detail(session("u", Some("u"), Claude), vec![message("user", "secret")]), |_, _| false), Err("not_found".into()));
    }

    #[test]
    fn create_thread_request_deserializes_optional_continue_from() {
        let req: CreateThreadReq = serde_json::from_value(serde_json::json!({
            "provider": "antigravity", "continue_from": {"provider": "antigravity", "session_id": "conv_1"}, "initial_prompt": "keep going"
        })).unwrap();
        assert_eq!(req.continue_from, Some(ContinueFrom { provider: Provider::Antigravity, session_id: "conv_1".into() }));
        assert_eq!(serde_json::from_value::<CreateThreadReq>(serde_json::json!({"provider": "codex"})).unwrap().continue_from, None);
    }

    #[tokio::test]
    async fn cancelled_enable_preserves_disabled_settings() {
        let (dir, gw) = (temp_dir(), remote::RemoteGateway::default());
        let (path, generation) = (dir.join(remote::REMOTE_CONFIG_FILE), *gw.disable_generation.lock().await);
        let cfg = RemoteConfig { enabled: true, ..Default::default() };
        let mut status = gw.status();
        save_enabled_remote(&gw, generation, status.clone(), Some(path.clone()), &cfg).await;
        assert!(!path.exists());
        status.enabled = true;
        save_enabled_remote(&gw, generation, status.clone(), Some(path.clone()), &cfg).await;
        assert!(RemoteConfig::load(&path).unwrap().enabled);
        gw.stop_after(|| save_remote_disabled(&path)).await;
        save_enabled_remote(&gw, generation, status, Some(path.clone()), &cfg).await;
        assert!(!RemoteConfig::load(&path).unwrap().enabled);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_settings_save_is_visible_and_preserves_the_tunnel_warning() {
        let (mut status, dir) = (remote::RemoteGateway::default().status(), temp_dir());
        status.last_error = Some("waiting for tunnel".into());
        record_settings_result(&mut status, save_remote_config(&dir, &RemoteConfig::default()));
        assert_eq!(status.last_error.as_deref(), Some("waiting for tunnel. Remote gateway settings were not saved"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn worktree_errors_distinguish_bad_input_from_checkout_failures() {
        for (res, expected) in [
            (git_error("not_a_git_repo".into()), StatusCode::BAD_REQUEST),
            (git_error("git_repo_has_no_commits".into()), StatusCode::BAD_REQUEST),
            (git_error("cwd_not_found".into()), StatusCode::BAD_REQUEST),
            (git_error("worktree_protected".into()), StatusCode::CONFLICT),
            (git_error("worktree_create_failed".into()), StatusCode::INTERNAL_SERVER_ERROR),
            (stored_create_error("worktree_create_failed".into()), StatusCode::BAD_REQUEST),
            (stored_create_error("worktree_not_found".into()), StatusCode::NOT_FOUND),
        ] { assert_eq!(res.status(), expected); }
    }

    #[test]
    fn remote_config_round_trips_atomically_with_owner_only_access() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir();
        let path = dir.join(remote::REMOTE_CONFIG_FILE);
        assert_eq!(RemoteConfig::load(&path), None);
        save_remote_disabled(&path);
        assert!(!path.exists());
        let cfg = RemoteConfig { enabled: true, bind_addr: "127.0.0.1".into(), port: 4748, tunnel: remote::TunnelMode::TailscaleServe.name().into() };
        save_remote_config(&path, &cfg).unwrap();
        assert_eq!(RemoteConfig::load(&path), Some(cfg.clone()));
        assert!(cfg.tunnel_mode().is_ok() && std::fs::metadata(&path).unwrap().permissions().mode() & 0o777 == 0o600);
        assert_eq!(std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>(), [remote::REMOTE_CONFIG_FILE]);
        save_remote_disabled(&path);
        assert_eq!(RemoteConfig::load(&path), Some(RemoteConfig { enabled: false, ..cfg }));
        std::fs::write(&path, "{").unwrap();
        assert_eq!(RemoteConfig::load(&path), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[derive(Default)]
    struct NoBridge {
        queued: std::sync::atomic::AtomicUsize,
        started: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }
    impl RemoteBridge for NoBridge {
        fn advertised_endpoints(&self) -> Bf<'_, Vec<String>> {
            Box::pin(async { vec!["https://fixture.trycloudflare.com".into(), "http://100.64.1.2:4748".into()] })
        }
        fn capabilities(&self) -> Bf<'_, Vec<ProviderCapabilities>> { Box::pin(async { Vec::new() }) }
        fn cook_order(&self) -> Bf<'_, Vec<CookOrderProjection>> { Box::pin(async { Vec::new() }) }
        fn list_threads(&self) -> Bf<'_, Vec<HarnessThreadSummary>> { Box::pin(async { Vec::new() }) }
        fn get_snapshot(&self, _: String) -> Bf<'_, Option<ThreadSnapshot>> { Box::pin(async { None }) }
        fn queue_session_prompt(&self, _: AuthenticatedDevice, _: Provider, _: String, _: String) -> Bf<'_, Result<String, String>> {
            Box::pin(async move {
                let n = self.queued.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if n == 1 { self.started.notify_one(); self.resume.notified().await; }
                Ok(format!("queued {n}"))
            })
        }
        fn create_thread(&self, _: AuthenticatedDevice, _: Provider, _: Option<String>, _: Option<String>, _: Option<ProviderSettings>, _: Option<String>, _: String) -> Bf<'_, Result<HarnessThreadSummary, String>> { Box::pin(async { Err("unsupported".into()) }) }
        fn send_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: Option<ProviderSettings>, _: String) -> Bf<'_, Result<Option<String>, String>> { Box::pin(async { Err("unsupported".into()) }) }
        fn steer_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: String, _: String) -> Bf<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
        fn interrupt_turn(&self, _: AuthenticatedDevice, _: String, _: Option<String>, _: String) -> Bf<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
        fn resolve_approval(&self, _: AuthenticatedDevice, _: String, _: ApprovalResolution) -> Bf<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
        fn activate_codex_account(&self, _: String) -> Bf<'_, Result<String, String>> { Box::pin(async { Err("unsupported".into()) }) }
        fn handle_ws(&self, _: WebSocket, _: AuthenticatedDevice, _: broadcast::Receiver<String>) -> Bf<'_, ()> { Box::pin(async {}) }
    }

    #[test]
    fn desktop_keeps_awake_while_a_desired_listener_is_restarting() {
        let gw = remote::RemoteGateway::default();
        gw.set_desired_enabled(true);
        let status = desktop_remote_status(&gw);
        assert!(status.enabled && status.desired_enabled && !status.listening);
        assert!(gw.needs_attention() && !gw.is_enabled());
        gw.set_desired_enabled(false);
        assert!(!desktop_remote_status(&gw).enabled);
    }

    #[test]
    fn desktop_status_links_a_retried_pairing_without_exposing_the_code_or_token() {
        let gw = remote::RemoteGateway::default();
        let invite = gw.auth.create_invite("https://fixture.invalid", 60, false, false);
        let redeem = || gw.auth.redeem_invite_with_options(&invite.code, "Phone", Some("0123456789abcdef"), None).unwrap();
        let phone = redeem();
        assert_eq!(redeem().device_id, phone.device_id);
        let status = gw.status();
        let value = serde_json::to_value(with_pairings(&gw, status.clone())).unwrap();
        let text = value.to_string();
        assert!(!text.contains(&invite.code) && !text.contains(&phone.bearer_token));
        assert_eq!(value["pairings"][&invite.invite_id], phone.device_id);
        assert_eq!(serde_json::from_value::<RemoteStatus>(value).unwrap(), status);
    }

    #[test]
    fn remote_status_refresh_query_accepts_one_and_true() {
        let wants = |v: Option<&str>| RemoteStatusQuery { refresh: v.map(str::to_owned) }.wants_refresh();
        assert!(wants(Some("1")) && wants(Some("true")) && wants(Some("TRUE")));
        assert!(!wants(None) && !wants(Some("0")) && !wants(Some("false")) && !wants(Some("")));
    }

    #[tokio::test]
    async fn bootstrap_returns_bridge_endpoints_in_order() {
        use axum::{body::{Body, to_bytes}, extract::Request};
        let auth = remote::RemoteAuthStore::new();
        let phone = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, false, false).code, "Phone").unwrap();
        let mut service = remote::build_remote_router(auth, Arc::new(NoBridge::default())).into_service::<Body>();
        let req = Request::get("/api/remote/bootstrap")
            .header("authorization", format!("Bearer {}", phone.bearer_token)).body(Body::empty()).unwrap();
        async fn dispatch<S: axum::ServiceExt<Request>>(r: &mut S, req: Request) -> S::Response
        where S::Error: std::fmt::Debug { r.call(req).await.unwrap() }
        let reply = dispatch(&mut service, req).await;
        assert_eq!(reply.status(), StatusCode::OK);
        let etag = reply.headers().get(header::ETAG).expect("bootstrap must emit ETag").to_str().unwrap().to_owned();
        let data = to_bytes(reply.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(body["endpoints"], serde_json::json!(["https://fixture.trycloudflare.com", "http://100.64.1.2:4748"]));

        // Matching If-None-Match returns 304 Not Modified with empty body.
        let req_304 = Request::get("/api/remote/bootstrap")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .header(header::IF_NONE_MATCH, &etag)
            .body(Body::empty()).unwrap();
        let reply_304 = dispatch(&mut service, req_304).await;
        assert_eq!(reply_304.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(reply_304.headers().get(header::ETAG).unwrap().to_str().unwrap(), etag);
        assert!(to_bytes(reply_304.into_body(), 4096).await.unwrap().is_empty());

        // Accept-Encoding: gzip compresses JSON responses.
        let req_gz = Request::get("/api/remote/bootstrap")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty()).unwrap();
        let reply_gz = dispatch(&mut service, req_gz).await;
        assert_eq!(reply_gz.status(), StatusCode::OK);
        assert_eq!(reply_gz.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()), Some("gzip"));
    }

    #[tokio::test]
    async fn queued_prompt_survives_gateway_router_restart() {
        use axum::{Extension, body::{Body, to_bytes}, extract::Request};
        async fn dispatch<S: axum::ServiceExt<Request>>(mut r: S, req: Request) -> S::Response
        where S::Error: std::fmt::Debug { r.call(req).await.unwrap() }
        let gw = remote::RemoteGateway::default();
        let phone = gw.auth.redeem_invite(&gw.auth.create_invite("https://fixture.invalid", 60, true, false).code, "Phone").unwrap();
        let bridge = Arc::new(NoBridge::default());
        let send = |router: axum::Router| dispatch(router, Request::post("/api/remote/sessions/codex/s1/queue")
            .header("authorization", format!("Bearer {}", phone.bearer_token)).header("content-type", "application/json")
            .body(Body::from(r#"{"prompt":"hello","command_id":"c1"}"#)).unwrap());
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let first = gw.build_router(bridge.clone()).layer(Extension(stopped));
        let first = send(first);
        tokio::pin!(first);
        tokio::select! {
            _ = bridge.started.notified() => stop.send_replace(true),
            reply = &mut first => panic!("queue returned early: {}", reply.status()),
        };
        assert_eq!(first.await.status(), StatusCode::SERVICE_UNAVAILABLE);
        let retry = send(gw.build_router(bridge.clone()));
        bridge.resume.notify_one();
        let reply = retry.await;
        assert_eq!(reply.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(&to_bytes(reply.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(body["message"], "queued 1");
        assert_eq!(bridge.queued.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn remote_ws_turn_rechecks_sharing_and_upload_owner() {
        let dir = temp_dir();
        let path = dir.join("threads.json");
        let mut thread = search_thread("source", true, "photo");
        thread.items[0].metadata = json!({"attachments": [{"id": "photo.png"}]});
        std::fs::write(&path, json!({"version": 1, "threads": [thread]}).to_string()).unwrap();
        let manager = harness::HarnessManager::with_binaries("unused", "unused", "unused").with_persistence(path);
        let auth = remote::RemoteAuthStore::new();
        let phone = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, true, false).code, "Phone").unwrap();
        let bridge = AppRemoteBridge {
            state: Weak::new(), harness: manager.remote_only(), auth, recent: Arc::default(),
            attachments: dir.clone(), staged_uploads: Arc::default(),
        };
        let resolve = bridge.ws_attachment_resolver(phone.device_id.clone());
        // A missing destination lets authorized IDs reach thread lookup without running a provider.
        let send = || harness::ws::command(manager.with_remote_scope(true, false), WsClientMsg::SendTurn {
            command_id: "c1".into(), thread_id: "missing".into(), prompt: "hi".into(), settings: None,
            attachments: vec![AttachmentRef { path: "photo.png".into(), mime: None }],
        }, Some(resolve.clone()));
        let ack = |error: &str| WsServerMsg::CommandAck {
            command_id: "c1".into(), ok: false, error: Some(error.into()), thread_id: Some("missing".into()), turn_id: None,
        };
        assert_eq!(send().await, ack("thread_not_found"));
        manager.set_remote_shared("live-source", false).unwrap();
        bridge.staged_uploads.record("other", "photo.png", Instant::now());
        assert_eq!(send().await, ack("attachment_not_found"));
        bridge.staged_uploads.record(&phone.device_id, "photo.png", Instant::now());
        assert_eq!(send().await, ack("thread_not_found"));
        manager.shutdown().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn remote_http_turn_rejects_nonempty_attachments_before_dispatch() {
        use axum::{body::{Body, to_bytes}, extract::Request};
        async fn dispatch<S: axum::ServiceExt<Request>>(mut r: S, req: Request) -> S::Response
        where S::Error: std::fmt::Debug { r.call(req).await.unwrap() }
        let auth = remote::RemoteAuthStore::new();
        let phone = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, true, false).code, "Phone").unwrap();
        let router = remote::build_remote_router(auth, Arc::new(NoBridge::default()));
        for (att, expected) in [
            (None, StatusCode::CONFLICT), (Some(serde_json::json!(null)), StatusCode::CONFLICT),
            (Some(serde_json::json!([])), StatusCode::CONFLICT), (Some(serde_json::json!([{"id": "fixture"}])), StatusCode::BAD_REQUEST),
        ] {
            let mut body = serde_json::json!({"prompt": "hello", "command_id": "fixture"});
            if let Some(items) = att { body["attachments"] = items; }
            let req = Request::post("/api/remote/threads/fixture/turns")
                .header("authorization", format!("Bearer {}", phone.bearer_token))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())).unwrap();
            let reply = dispatch(router.clone(), req).await;
            assert_eq!(reply.status(), expected);
            if expected == StatusCode::BAD_REQUEST {
                let bytes = to_bytes(reply.into_body(), 1024).await.unwrap();
                assert_eq!(serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(), serde_json::json!({"error": "attachments_unsupported"}));
            }
        }
        // >64 KiB prompts are accepted up to 512 KiB; traversal attachment ids are refused at the router.
        let large_prompt = serde_json::json!({"prompt": "x".repeat(120 * 1024), "command_id": "big"}).to_string();
        let req = Request::post("/api/remote/threads/fixture/turns")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .header("content-type", "application/json")
            .body(Body::from(large_prompt)).unwrap();
        assert_eq!(dispatch(router.clone(), req).await.status(), StatusCode::CONFLICT);
        let bad_id = serde_json::json!({"prompt": "hi", "command_id": "bad", "attachments": [{"id": "../secret.png"}]}).to_string();
        let req = Request::post("/api/remote/threads/fixture/turns")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .header("content-type", "application/json")
            .body(Body::from(bad_id)).unwrap();
        let reply = dispatch(router.clone(), req).await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&to_bytes(reply.into_body(), 1024).await.unwrap()).unwrap(), serde_json::json!({"error": "attachment_not_allowed"}));
        let upload = Request::post("/api/remote/attachments")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"name":"a.png","mime":"image/png","data_base64":"AAAA"}"#)).unwrap();
        assert_eq!(dispatch(router.clone(), upload).await.status(), StatusCode::BAD_REQUEST);

        // Raw binary upload on remote route hits bridge upload_attachment_raw (returns 400 attachments_unsupported on NoBridge).
        let raw_upload = Request::post("/api/remote/attachments")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .header("content-type", "application/octet-stream")
            .header("x-attachment-name", "%EC%82%AC%EC%A7%84.png")
            .header("x-attachment-mime", "image/png")
            .body(Body::from(b"\x89PNG\r\n\x1a\nfixture".to_vec())).unwrap();
        assert_eq!(dispatch(router.clone(), raw_upload).await.status(), StatusCode::BAD_REQUEST);

        // GET /api/remote/attachments/{id}: requires auth, rejects Origin, rejects traversal IDs.
        let unauth = Request::get("/api/remote/attachments/fixture.png").body(Body::empty()).unwrap();
        assert_eq!(dispatch(router.clone(), unauth).await.status(), StatusCode::UNAUTHORIZED);
        let bad_origin = Request::get("/api/remote/attachments/fixture.png")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .header("origin", "https://evil.example")
            .body(Body::empty()).unwrap();
        assert_eq!(dispatch(router.clone(), bad_origin).await.status(), StatusCode::FORBIDDEN);
        let trav = Request::get("/api/remote/attachments/..secret.png")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .body(Body::empty()).unwrap();
        assert_eq!(dispatch(router.clone(), trav).await.status(), StatusCode::BAD_REQUEST);
        // Read-only device can hit GET /api/remote/attachments/{id} (404 missing, not 403).
        let ro_auth = remote::RemoteAuthStore::new();
        let ro_phone = ro_auth.redeem_invite(&ro_auth.create_invite("https://fixture.invalid", 60, false, false).code, "RO").unwrap();
        let ro_router = remote::build_remote_router(ro_auth, Arc::new(NoBridge::default()));
        let ro_get = Request::get("/api/remote/attachments/123e4567-e89b-12d3-a456-426614174000-photo.png")
            .header("authorization", format!("Bearer {}", ro_phone.bearer_token))
            .body(Body::empty()).unwrap();
        assert_eq!(dispatch(ro_router, ro_get).await.status(), StatusCode::NOT_FOUND);

        let missing = Request::get("/api/remote/attachments/123e4567-e89b-12d3-a456-426614174000-photo.png")
            .header("authorization", format!("Bearer {}", phone.bearer_token))
            .body(Body::empty()).unwrap();
        assert_eq!(dispatch(router, missing).await.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn ensure_restarts_a_gateway_that_is_enabled_but_down() {
        let (dir, gw) = (temp_dir(), remote::RemoteGateway::new(remote::RemoteAuthStore::new()));
        let path = dir.join(remote::REMOTE_CONFIG_FILE);
        let bridge = || -> Arc<dyn RemoteBridge> { Arc::new(NoBridge::default()) };
        let ensure = || ensure_remote(&gw, Some(&path), bridge);
        assert!(!ensure().await.unwrap().enabled && !ensure_remote(&gw, None, bridge).await.unwrap().enabled);
        let mut cfg = RemoteConfig { enabled: false, bind_addr: "127.0.0.1".into(), port: 0, tunnel: remote::TunnelMode::None.name().into() };
        save_remote_config(&path, &cfg).unwrap();
        assert!(!ensure().await.unwrap().enabled);
        cfg.enabled = true;
        save_remote_config(&path, &cfg).unwrap();
        // When the OS forbids loopback listeners, both attempts must report the bind
        // failure and retain the enabled configuration for the next retry.
        let bind_denied = std::net::TcpListener::bind(("127.0.0.1", 0))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        for _ in 0..2 {
            if bind_denied {
                assert_eq!(ensure().await.unwrap_err(), "remote listener bind failed");
                let status = gw.status();
                assert!(status.desired_enabled && !status.enabled && !status.listening);
                assert_eq!(status.last_error.as_deref(), Some("remote listener bind failed"));
            } else {
                let status = ensure().await.unwrap();
                assert!(status.enabled && status.listening && ensure().await.unwrap().port == status.port);
            }
            gw.stop().await;
            assert!(!gw.is_enabled());
            assert_eq!(RemoteConfig::load(&path).as_ref(), Some(&cfg));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_desktop_router_serves_the_remote_persistence_routes() {
        let main = include_str!("main.rs");
        for w in [
            r#".route("/remote/enable", post(chat_api::post_remote_enable))"#,
            r#".route("/remote/disable", post(chat_api::post_remote_disable))"#,
            r#".route("/remote/ensure", post(chat_api::post_remote_ensure))"#,
            "chat_api::spawn_remote_supervisor(&state)",
        ] { assert!(main.contains(w), "main.rs is missing {w}"); }
    }

    #[test]
    fn relay_and_recovery_http_error_status_mapping() {
        assert_eq!(relay_execute_error_status("target_protected_capacity"), StatusCode::CONFLICT);
        assert_eq!(relay_execute_error_status("target_banked_reset_required"), StatusCode::CONFLICT);
        assert_eq!(relay_execute_error_status("target_not_ready"), StatusCode::CONFLICT);
        assert_eq!(relay_execute_error_status("preview_required"), StatusCode::BAD_REQUEST);
        assert_eq!(relay_execute_error_status("preview_expired"), StatusCode::BAD_REQUEST);
        assert_eq!(relay_execute_error_status("preview_mismatch"), StatusCode::BAD_REQUEST);
        assert_eq!(relay_execute_error_status("same_provider"), StatusCode::BAD_REQUEST);
        assert_eq!(relay_execute_error_status("thread_not_found"), StatusCode::NOT_FOUND);
        assert_eq!(relay_execute_error_status("not_found"), StatusCode::NOT_FOUND);

        assert_eq!(recovery_error_status("thread_not_found"), StatusCode::NOT_FOUND);
        assert_eq!(recovery_error_status("not_interrupted"), StatusCode::CONFLICT);
        assert_eq!(recovery_error_status("turn_active"), StatusCode::CONFLICT);
        assert_eq!(recovery_error_status("permission_denied"), StatusCode::FORBIDDEN);
        assert_eq!(recovery_error_status("command_id_required"), StatusCode::BAD_REQUEST);
        assert_eq!(recovery_error_status("prompt_too_long"), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn remote_decisions_keep_the_original_project_without_sending_paths() {
        for (id, project) in [("a", "docs"), ("b", "server")] {
            let item = crate::bots::NeedsYouItem {
                id: id.into(),
                bot_id: format!("bot-{id}"),
                bot_name: "Audit".into(),
                project: Some(format!("/Users/private/repo/{project}")),
                worktree_path: Some(format!("/Users/private/repo/.nocap-worktrees/{id}")),
                ..Default::default()
            };
            let wire = sanitize_remote_needs_you_item(item);
            assert_eq!(wire["project"], project);
            assert_eq!(wire["worktree_folder"], id);
            assert!(!wire.to_string().contains("/Users/private"));
        }
        let legacy = serde_json::from_value(json!({
            "worktree_path": "/Users/private/repo/.nocap-worktrees/old"
        })).unwrap();
        assert!(sanitize_remote_needs_you_item(legacy).get("project").is_none());
    }

    #[test]
    fn sanitize_remote_bot_run_masks_gate_decision_labels_and_worktree_path() {
        let now = chrono::Utc::now();
        let rec = crate::bots::BotRunRecord {
            id: "run-1".into(),
            bot_id: "bot-1".into(),
            bot_name: "Bot owner@example.invalid".into(),
            trigger: crate::bots::BotRunTrigger::Manual,
            outcome: crate::bots::BotRunOutcome::Success,
            provider: Some(models::ProviderKind::Claude),
            account_id: Some("acc-1".into()),
            account_label: Some("owner@example.invalid".into()),
            summary: "Completed for owner@example.invalid".into(),
            worktree_path: Some("/Users/private/repo/.nocap-worktrees/wt-run-1".into()),
            gate_decision: Some(crate::bots::GateDecision::allow(
                models::ProviderKind::Claude,
                "acc-1".into(),
                "owner@example.invalid".into(),
                vec![crate::bots::GateCandidateEval {
                    account_id: "acc-1".into(),
                    label: "owner@example.invalid".into(),
                    provider: models::ProviderKind::Claude,
                    remaining_pct: Some(80.0),
                    protected_pct: 20.0,
                    safety_margin_pct: 10.0,
                    surplus_pct: Some(50.0),
                    session_5h_remaining_pct: Some(90.0),
                    quota_age_secs: Some(15),
                    admitted: true,
                    deny_reason: None,
                    detail: "Admitted candidate@example.invalid".into(),
                }],
                now,
            )),
            ..Default::default()
        };
        let sanitized = sanitize_remote_bot_run(rec);
        let wire = serde_json::to_string(&sanitized).unwrap();
        assert!(!wire.contains("owner@example.invalid"), "leaked owner email: {wire}");
        assert!(!wire.contains("candidate@example.invalid"), "leaked candidate email: {wire}");
        assert!(!wire.contains("/Users/private"), "leaked raw worktree path: {wire}");
        assert_eq!(sanitized["worktree_folder"], json!("wt-run-1"));
        assert_eq!(sanitized["gate_decision"]["selected_account_label"], json!("ow•••"));
        assert_eq!(sanitized["gate_decision"]["candidates"][0]["label"], json!("ow•••"));
    }

    #[tokio::test]
    async fn remote_bot_run_and_enable_require_approvals_scope_for_worktree_write_bots() {
        use axum::{body::{Body, to_bytes}, extract::Request};
        use std::os::unix::fs::PermissionsExt;

        struct TestBotHost(Arc<models::PersistedStore>);
        impl crate::bots::BotHost for TestBotHost {
            fn store_snapshot(&self) -> crate::bots::BoxFuture<'_, Arc<models::PersistedStore>> {
                let s = Arc::clone(&self.0);
                Box::pin(async move { s })
            }
            fn news_snapshot(&self) -> crate::bots::BoxFuture<'_, models::NewsSnapshot> {
                Box::pin(async { models::NewsSnapshot::default() })
            }
            fn api_credit_summaries(&self, _: chrono::DateTime<chrono::Utc>) -> crate::bots::BoxFuture<'_, Vec<models::ApiCreditAccountSummary>> {
                Box::pin(async { vec![] })
            }
            fn notify_bot_event(&self, _: Option<models::ProviderKind>, _: &str, _: &str, _: &str) {}
            fn notify_needs_you(&self, _: &crate::bots::NeedsYouItem) {}
        }

        struct BotBridge(crate::bots::BotManager);
        impl RemoteBridge for BotBridge {
            fn capabilities(&self) -> Bf<'_, Vec<ProviderCapabilities>> { Box::pin(async { vec![] }) }
            fn cook_order(&self) -> Bf<'_, Vec<CookOrderProjection>> { Box::pin(async { vec![] }) }
            fn list_threads(&self) -> Bf<'_, Vec<HarnessThreadSummary>> { Box::pin(async { vec![] }) }
            fn get_snapshot(&self, _: String) -> Bf<'_, Option<ThreadSnapshot>> { Box::pin(async { None }) }
            fn create_thread(&self, _: AuthenticatedDevice, _: Provider, _: Option<String>, _: Option<String>, _: Option<ProviderSettings>, _: Option<String>, _: String) -> Bf<'_, Result<HarnessThreadSummary, String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn send_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: Option<ProviderSettings>, _: String) -> Bf<'_, Result<Option<String>, String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn steer_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: String, _: String) -> Bf<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn interrupt_turn(&self, _: AuthenticatedDevice, _: String, _: Option<String>, _: String) -> Bf<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn resolve_approval(&self, _: AuthenticatedDevice, _: String, _: ApprovalResolution) -> Bf<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn activate_codex_account(&self, _: String) -> Bf<'_, Result<String, String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn handle_ws(&self, _: WebSocket, _: AuthenticatedDevice, _: broadcast::Receiver<String>) -> Bf<'_, ()> { Box::pin(async {}) }
            fn remote_bots(&self) -> Bf<'_, Result<Value, (StatusCode, Value)>> {
                Box::pin(async move { remote_bots_with_manager(&self.0).await })
            }
            fn remote_bot_run(&self, dev: AuthenticatedDevice, bot_id: String) -> Bf<'_, Result<(StatusCode, Value), (StatusCode, Value)>> {
                Box::pin(async move { remote_bot_run_with_manager(&self.0, &dev, &bot_id).await })
            }
            fn remote_bot_toggle(&self, dev: AuthenticatedDevice, bot_id: String, enabled: bool) -> Bf<'_, Result<Value, (StatusCode, Value)>> {
                Box::pin(async move { remote_bot_toggle_with_manager(&self.0, &dev, &bot_id, enabled).await })
            }
        }

        let dir = temp_dir();
        let data_dir = dir.join("data");
        let work_dir = dir.join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();
        assert!(std::process::Command::new("/usr/bin/git").current_dir(&work_dir).args(["init", "-b", "main"]).status().unwrap().success());
        std::fs::write(work_dir.join("README.md"), "ok\n").unwrap();
        assert!(std::process::Command::new("/usr/bin/git").current_dir(&work_dir).args(["add", "."]).status().unwrap().success());
        harness::worktree::fixture_snapshot(&work_dir, "init");

        let fake_codex = dir.join("codex");
        std::fs::write(&fake_codex, "#!/bin/sh\necho ok\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_codex, std::fs::Permissions::from_mode(0o700)).unwrap();

        let mgr = crate::bots::BotManager::load(data_dir, Arc::new(TestBotHost(Arc::new(models::PersistedStore::default()))))
            .with_bins(crate::bots::RunnerBins { codex: fake_codex, claude: dir.join("claude"), agy: dir.join("agy") });

        let ro_bot = mgr.create_bot(crate::bots::CreateBotRequest {
            name: "ReadOnly Bot".into(),
            provider: Some(models::ProviderKind::Codex),
            cwd: work_dir.display().to_string(),
            prompt: "Inspect".into(),
            permission_mode: crate::bots::BotPermissionMode::ReadOnly,
            enabled: false,
            ..Default::default()
        }).await.unwrap();

        let ww_bot = mgr.create_bot(crate::bots::CreateBotRequest {
            name: "WorktreeWrite Bot".into(),
            provider: Some(models::ProviderKind::Codex),
            cwd: work_dir.display().to_string(),
            prompt: "Fix lint".into(),
            permission_mode: crate::bots::BotPermissionMode::WorktreeWrite,
            enabled: false,
            ..Default::default()
        }).await.unwrap();

        let auth = remote::RemoteAuthStore::new();
        let write_only = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, true, false).code, "WriteOnly").unwrap();
        let full_approver = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, true, true).code, "Approver").unwrap();
        let router = remote::build_remote_router(auth, Arc::new(BotBridge(mgr.clone())));

        async fn call(router: axum::Router, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
            async fn dispatch<S: axum::ServiceExt<Request>>(mut r: S, req: Request) -> S::Response
            where S::Error: std::fmt::Debug { r.call(req).await.unwrap() }
            let req = Request::post(path)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())).unwrap();
            let res = dispatch(router, req).await;
            let st = res.status();
            let b = to_bytes(res.into_body(), 8192).await.unwrap();
            (st, serde_json::from_slice(&b).unwrap_or(Value::Null))
        }

        // Write-only (`allow_write && !allow_approvals`) CAN toggle/run ReadOnly bot
        let (st, _) = call(router.clone(), &format!("/api/remote/bots/{}/toggle", ro_bot.spec.id), &write_only.bearer_token, json!({"enabled": true})).await;
        assert_eq!(st, StatusCode::OK);

        // Write-only MUST BE BLOCKED with 403 {"error":"approval access required"} on WorktreeWrite run and enable
        let (st_run, body_run) = call(router.clone(), &format!("/api/remote/bots/{}/run", ww_bot.spec.id), &write_only.bearer_token, json!({})).await;
        assert_eq!(st_run, StatusCode::FORBIDDEN);
        assert_eq!(body_run["error"], "approval access required");

        let (st_en, body_en) = call(router.clone(), &format!("/api/remote/bots/{}/toggle", ww_bot.spec.id), &write_only.bearer_token, json!({"enabled": true})).await;
        assert_eq!(st_en, StatusCode::FORBIDDEN);
        assert_eq!(body_en["error"], "approval access required");

        // Full approver (`allow_write && allow_approvals`) CAN enable WorktreeWrite bot, and write-only CAN pause (`enabled: false`)
        let (st_ap_en, _) = call(router.clone(), &format!("/api/remote/bots/{}/toggle", ww_bot.spec.id), &full_approver.bearer_token, json!({"enabled": true})).await;
        assert_eq!(st_ap_en, StatusCode::OK);
        let (st_wo_pause, _) = call(router, &format!("/api/remote/bots/{}/toggle", ww_bot.spec.id), &write_only.bearer_token, json!({"enabled": false})).await;
        assert_eq!(st_wo_pause, StatusCode::OK);

        mgr.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
