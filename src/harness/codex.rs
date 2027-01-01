use super::*;
use std::collections::HashSet;
use std::fmt::Write as _;
use tokio::sync::OnceCell;

pub(super) const THREAD_COMMANDS: [&str; 6] = ["compact", "review", "fork", "side", "mcp", "skills"];
const SIDE: &str = "side";
const RESUMED: &str = "nocapResumed";
const RETRYING: &str = "codex_retry: ";
/// How long a thread status or `error` that ends a turn waits for the `turn/completed` that normally comes right behind
/// it, which alone knows how the turn ended.
const SETTLE_GRACE: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(2) };
const MODELS_CACHE_VERSION: u32 = 1;
const MODELS_TTL_SECS: i64 = 6 * 3600;
/// An unchanged model list is written again only after this long, which moves its expiry on.
const MODELS_REWRITE_SECS: i64 = 3600;
const UNSUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CHILD_THREADS: usize = 512;
const APPROVAL_POLICIES: [&str; 3] = ["untrusted", "on-request", "never"];
const SANDBOX_MODES: [&str; 3] = ["read-only", "workspace-write", "danger-full-access"];

struct Handshake<'a> { pipe: &'a Pipe, complete: bool }
impl Drop for Handshake<'_> {
    fn drop(&mut self) { if !self.complete { self.pipe.stop.send_replace(true); } }
}

type Connection = Arc<OnceCell<Result<Arc<Pipe>>>>;

/// Where the spawned `codex` keeps its state. Like [`cli_command`], nocap's own environment wins over the login shell's.
fn codex_home(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME").filter(|v| !cfg!(test) && !v.is_empty()).map(PathBuf::from)
        .or_else(|| login_shell_env().get("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
        .or_else(|| Some(home?.join(".codex")))
}
/// The login in Codex's `auth.json` as a digest, so a switched account can be noticed. Codex rewrites the file whenever
/// it refreshes its tokens, so those are left out in favour of the user the ID token names.
type AuthFingerprint = Option<[u8; 32]>;
fn auth_path(home: Option<&Path>) -> Option<PathBuf> { Some(codex_home(home)?.join("auth.json")) }
/// `Some(None)` means signed out. `None` means the file could not be read whole, which says nothing about the login.
fn auth_fingerprint(path: &Path) -> Option<AuthFingerprint> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(None),
        Err(_) => return None,
    };
    let mut auth: Value = serde_json::from_slice(&bytes).ok()?;
    auth.as_object_mut()?.remove("last_refresh");
    if let Some(tokens) = auth.get_mut("tokens").and_then(Value::as_object_mut) {
        let user = tokens.get("id_token").and_then(Value::as_str).and_then(|jwt| jwt.split('.').nth(1))
            .and_then(|claims| URL_SAFE_NO_PAD.decode(claims.trim_end_matches('=')).ok())
            .and_then(|claims| string(&serde_json::from_slice(&claims).ok()?, "sub"));
        for secret in ["id_token", "access_token", "refresh_token"] { tokens.remove(secret); }
        tokens.insert("sub".into(), json!(user));
    }
    Some(Some(Sha256::digest(auth.to_string().as_bytes()).into()))
}

/// The models one `codex` binary listed for one login, so a restarted nocap can offer them without an `app-server`.
#[derive(serde::Serialize, serde::Deserialize)]
struct CodexModelsCache { version: u32, key: String, probed_at_unix: i64, models: Vec<ModelOption> }
impl CodexModelsCache { fn age(&self) -> i64 { Utc::now().timestamp().saturating_sub(self.probed_at_unix) } }

/// `None` unless both the binary and the login are known. No `auth.json` can also mean a keyring login, so that is
/// `None` too.
fn cache_key(bin: Option<&BinaryFingerprint>, login: Option<AuthFingerprint>) -> Option<String> {
    use sha2::{Digest, Sha256};
    let (bin, login) = (bin?, login??);
    let mut hash = Sha256::new();
    hash.update(login);
    hash.update(bin.len.to_le_bytes());
    hash.update(bin.modified?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos().to_le_bytes());
    hash.update(bin.path.as_os_str().as_encoded_bytes());
    Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Clone, Debug)]
struct ChildLink {
    parent_thread: String,
    parent_item_id: Option<String>,
    parent_turn_id: Option<String>,
}

type LiveSkillsEntry = (Vec<SlashCommandInfo>, HashSet<String>);
type LiveSkillsMap = HashMap<String, LiveSkillsEntry>;

fn pipe_skills_registry() -> &'static Mutex<HashMap<String, std::sync::Weak<Mutex<LiveSkillsMap>>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, std::sync::Weak<Mutex<LiveSkillsMap>>>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}
fn register_pipe_skills(generation: &str, skills: &Arc<Mutex<LiveSkillsMap>>) {
    let mut reg = lock(pipe_skills_registry());
    reg.retain(|_, w| w.strong_count() > 0);
    reg.insert(generation.to_owned(), Arc::downgrade(skills));
}
fn unregister_pipe_skills(generation: &str) {
    lock(pipe_skills_registry()).remove(generation);
}
fn pipe_skills_cache(generation: &str) -> Option<Arc<Mutex<LiveSkillsMap>>> {
    lock(pipe_skills_registry()).get(generation).and_then(std::sync::Weak::upgrade)
}

/// `current`, `catalog`, `spawned_auth`, `cached`, `live_skills` and `last_used` are each locked alone. `ephemeral`
/// and `child_threads` may be taken under `threads`.
pub(super) struct CodexSupervisor {
    bin: PathBuf,
    current: Mutex<Connection>,
    /// What `model/list` last advertised, for [`resolve_effort`].
    catalog: Mutex<Vec<ModelOption>>,
    /// The login the live `app-server` was spawned with.
    spawned_auth: Mutex<Option<AuthFingerprint>>,
    cache_path: OnceLock<PathBuf>,
    cached: Mutex<Option<CodexModelsCache>>,
    /// Live `skills/list` entries and disabled skill names per workspace `cwd`.
    live_skills: Arc<Mutex<LiveSkillsMap>>,
    /// When the `app-server` was last asked for or heard from.
    last_used: Mutex<Instant>,
    /// Side threads, which Codex keeps in memory only and could not resume.
    pub(super) ephemeral: Mutex<HashSet<String>>,
    /// The chat each subagent thread works for, as Codex asks for approvals and streams items under the subagent's own thread.
    child_threads: Mutex<HashMap<String, ChildLink>>,
    pub(super) lifecycle: tokio::sync::RwLock<()>,
}
impl CodexSupervisor {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self {
            bin, current: Mutex::default(), catalog: Mutex::default(), spawned_auth: Mutex::default(),
            cache_path: OnceLock::new(), cached: Mutex::default(), live_skills: Arc::default(),
            last_used: Mutex::new(Instant::now()), ephemeral: Mutex::default(),
            child_threads: Mutex::default(), lifecycle: Default::default(),
        }
    }
    fn touch(&self) { *lock(&self.last_used) = Instant::now(); }
    fn live(&self) -> Option<Arc<Pipe>> {
        lock(&self.current).get().and_then(|r| r.as_ref().ok().cloned()).filter(|p| p.alive())
    }
    /// Points the model cache at `path` and loads what it holds. Later calls change nothing.
    fn configure_cache_path(&self, path: PathBuf) {
        let read = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<CodexModelsCache>(&b).ok())
            .filter(|c| c.version == MODELS_CACHE_VERSION && !c.models.is_empty() && c.models.iter().all(|m| !m.id.trim().is_empty()));
        let mut cached = lock(&self.cached);
        if self.cache_path.set(path).is_ok() { *cached = read; }
    }
    /// The cache sits next to the saved chats. `None` when nothing is saved to disk.
    fn cache_file(&self, m: &HarnessManager) -> Option<&Path> {
        if self.cache_path.get().is_none() {
            self.configure_cache_path(m.inner.persistence.get()?.path.with_file_name("codex-models-cache.json"));
        }
        self.cache_path.get().map(PathBuf::as_path)
    }
    fn current_key(&self, m: &HarnessManager) -> Option<String> {
        cache_key(binary_fingerprint(&self.bin).as_ref(), self.login(m))
    }
    fn cached_models(&self, m: &HarnessManager, allow_expired: bool) -> Option<Vec<ModelOption>> {
        self.cache_file(m)?;
        let key = self.current_key(m)?;
        let models = lock(&self.cached).as_ref().filter(|c| {
            let age = c.age();
            c.key == key && age >= 0 && (allow_expired || age < MODELS_TTL_SECS)
        })?.models.clone();
        lock(&self.catalog).clone_from(&models);
        Some(models)
    }
    fn remember(&self, m: &HarnessManager, key: String, models: &[ModelOption]) {
        let Some(path) = self.cache_file(m).filter(|_| !models.is_empty()) else { return };
        let mut cached = lock(&self.cached); // Held over the write, so an older list never replaces a newer one.
        if cached.as_ref().is_some_and(|c| c.key == key && c.models == models && (0..MODELS_REWRITE_SECS).contains(&c.age())) { return; }
        let entry = CodexModelsCache { version: MODELS_CACHE_VERSION, key, probed_at_unix: Utc::now().timestamp(), models: models.to_vec() };
        if let Ok(bytes) = serde_json::to_vec(&entry) { let _ = write_private_file(path, &bytes); }
        *cached = Some(entry);
    }
    /// Codex just failed, so an unchanged binary no longer proves that it works.
    fn forget_models(&self, m: &HarnessManager) {
        if m.inner.closed.load(Ordering::Acquire) { return; }
        let Some(path) = self.cache_file(m) else { return };
        let mut cached = lock(&self.cached); // Held over the removal, so a list saved meanwhile is not the one deleted.
        if cached.take().is_some() { let _ = std::fs::remove_file(path); }
    }
    fn login(&self, m: &HarnessManager) -> Option<AuthFingerprint> {
        auth_fingerprint(&auth_path(m.inner.workspace_home.as_deref())?)
    }
    /// Whether the live `app-server` should be replaced: at once when the login changed, and when idle if only the
    /// on-disk `codex` did.
    fn outdated(&self, m: &HarnessManager) -> bool {
        let Some(p) = self.live().filter(|p| !p.old_login()) else { return false };
        let spawned = *lock(&self.spawned_auth);
        spawned.zip(self.login(m)).is_some_and(|(ran, now)| ran != now) || (p.outdated(&self.bin) && idle(m, &p))
    }
    /// Retires an `app-server` whose `codex` binary has since been replaced (e.g. by an upgrade) or whose login has
    /// changed, so the next request spawns a current one without restarting nocap. Running turns finish on the old one.
    ///
    /// Takes `lifecycle` exclusively: a request that already holds the pipe (under a read guard) but has not yet
    /// marked its turn active would otherwise look idle and be closed mid-flight. Callers must not hold a
    /// `lifecycle` guard themselves.
    pub(super) async fn retire_if_updated(&self, m: &HarnessManager) {
        if !self.outdated(m) { return; }
        let _exclusive = self.lifecycle.write().await;
        if self.outdated(m) { self.retire(m).await; }
    }
    pub(super) async fn retire(&self, m: &HarnessManager) {
        lock(&self.live_skills).clear();
        let old = std::mem::take(&mut *lock(&self.current));
        if let Some(Ok(p)) = old.get() {
            unregister_pipe_skills(&p.generation);
            p.retired.store(true, Ordering::Release);
            if idle(m, p) { p.close().await; }
        }
    }
    pub(super) fn retire_old_login(&self, m: &HarnessManager) {
        let mut slot = lock(&self.current);
        let Some(Ok(p)) = slot.get() else { return };
        if !p.old_login() { return; }
        let p = p.clone();
        *slot = Arc::default();
        drop(slot);
        lock(&self.live_skills).clear();
        unregister_pipe_skills(&p.generation);
        p.retired.store(true, Ordering::Release);
        stop_if_retired(m, &p);
    }
    #[allow(dead_code)]
    pub(crate) fn record_skills_reply(&self, cwd: Option<&str>, reply: &Value) {
        record_skills_into(&mut lock(&self.live_skills), cwd, reply);
    }
    #[allow(dead_code)]
    pub(crate) fn cached_live_commands(&self, cwd: Option<&str>) -> (Vec<SlashCommandInfo>, HashSet<String>) {
        let key = normalize_skill_cwd(cwd);
        let cache = lock(&self.live_skills);
        cache
            .get(&key)
            .or_else(|| cwd.map(str::trim).and_then(|raw| cache.get(raw)))
            .cloned()
            .unwrap_or_default()
    }
    #[allow(dead_code)]
    pub(crate) async fn refresh_live_skills(&self, cwd: Option<&str>) {
        let Some(c) = cwd.map(str::trim).filter(|s| !s.is_empty()) else { return };
        let Some(pipe) = self.live() else { return };
        if let Ok(reply) = call(&pipe, "skills/list", skills_params(Some(c))).await {
            self.record_skills_reply(Some(c), &reply);
        }
    }
    /// Marks a side thread, whose `app-server` stays up for as long as the thread is open.
    pub(super) fn note_ephemeral(&self, id: &str) { lock(&self.ephemeral).insert(id.to_owned()); }
    /// Lets Codex unload a thread nocap no longer shows. Does nothing while a chat still uses it, and never fails: at
    /// worst the thread stays loaded until the `app-server` goes.
    pub(super) async fn unsubscribe_thread(&self, m: &HarnessManager, p: &Pipe, native_id: &str) {
        // A chat being created may be resuming this very thread, and is not in `threads` until that is done.
        let Ok(_creating) = m.inner.codex_create.try_lock() else { return };
        let in_use = m.threads().values().any(|r| {
            let s = &r.state.snapshot;
            r.generation == p.generation && (s.thread.thread_id == native_id || s.thread.native_resume_id.as_deref() == Some(native_id))
                && (!r.closing || s.thread.active_turn_id.is_some() || !s.pending_approvals.is_empty())
        });
        if in_use || !p.alive() { return; }
        let id = p.next.fetch_add(1, Ordering::Relaxed);
        let _ = p.rpc_within(id.to_string(), json!({"id":id,"method":"thread/unsubscribe","params":{"threadId":native_id}}), UNSUBSCRIBE_TIMEOUT).await;
        lock(&self.ephemeral).remove(native_id);
    }
    /// Whether nothing would be lost with `p`: no request, approval or turn is open, and Codex can resume every thread
    /// on it. One that never had a turn, or a side thread, it could not.
    fn reapable(&self, m: &HarnessManager, p: &Pipe) -> bool {
        if p.in_flight() || !lock(&p.native_work).is_empty() { return false; }
        if lock(&m.inner.approvals.pending).values().any(|a| a.generation == p.generation) { return false; }
        let threads = m.threads();
        let mut ephemeral = lock(&self.ephemeral);
        ephemeral.retain(|id| threads.contains_key(id));
        // Even one that another CLI carries on for now, as it may come back.
        if !ephemeral.is_empty() { return false; }
        !threads.values().filter(|r| r.generation == p.generation).any(|r| {
            let s = &r.state.snapshot;
            // With a preamble waiting, the items may all come from another CLI.
            let started = r.last_started.is_some() || (r.preamble.is_none() && s.items.iter().any(|i| i.turn_id.is_some()));
            s.thread.active_turn_id.is_some() || !started
        })
    }
    /// Stops an `app-server` that has been quiet for `max_idle`. The next request spawns one and resumes its thread.
    /// Never waits for `lifecycle`: whoever holds it is using the `app-server`.
    pub(super) async fn reap_if_idle(&self, m: &HarnessManager, max_idle: Duration) -> bool {
        let Ok(_exclusive) = self.lifecycle.try_write() else { return false };
        let Some(p) = self.live() else { return false };
        let quiet = lock(&self.last_used).elapsed();
        if quiet < max_idle || !self.reapable(m, &p) { return false; }
        self.retire(m).await; // Checks for turns again: one that starts right now finishes on the retired process.
        !p.alive()
    }
    pub(super) async fn connection(&self, m: &HarnessManager) -> Result<Arc<Pipe>> {
        self.retire_old_login(m);
        let cell = {
            let mut slot = lock(&self.current);
            if slot.get().is_some_and(|r| r.as_ref().is_err() || r.as_ref().is_ok_and(|p| !p.alive())) {
                *slot = Arc::default();
            }
            slot.clone()
        };
        let result = cell.get_or_init(|| async {
            let login = self.login(m);
            let mut cmd = cli_command(&self.bin);
            cmd.args(["app-server", "--listen", "stdio://"])
                .env_remove("OPENAI_BASE_URL").env_remove("OPENAI_API_KEY").env_remove("CODEX_API_KEY");
            let p = Pipe::spawn(cmd, m, PipeOwner::Codex, frame)?;
            let mut hs = Handshake { pipe: &p, complete: false };
            let init = async {
                call(&p, "initialize", json!({"clientInfo":{"name":"nocap","title":"nocap","version":"1.7.0"},"capabilities":{"experimentalApi":true}})).await?;
                p.send(json!({"method":"initialized"})).await
            }.await;
            if let Err(e) = init { p.close().await; return Err(e); }
            hs.complete = true;
            drop(hs);
            register_pipe_skills(&p.generation, &self.live_skills);
            *lock(&self.spawned_auth) = login;
            Ok(p)
        }).await.clone();
        match &result {
            Ok(_) => self.touch(),
            Err(e) if matches!(e.as_str(), "rpc_timeout" | "write_timeout") => {}
            Err(_) => self.forget_models(m),
        }
        result
    }
    async fn models(&self, m: &HarnessManager) -> Result<Vec<ModelOption>> {
        let p = self.connection(m).await?;
        let ran = cache_key(p.binary.as_ref(), *lock(&self.spawned_auth));
        let (mut params, mut models, mut seen) = (json!({}), vec![], HashSet::new());
        loop {
            let page = call(&p, "model/list", params).await?;
            for v in page["data"].as_array().ok_or("invalid model list")? {
                let id = string(v, "model").filter(|s| !s.trim().is_empty()).or_else(|| string(v, "id")).ok_or("missing model id")?;
                models.push(ModelOption {
                    display_name: string(v, "displayName").unwrap_or_else(|| id.clone()), id,
                    description: string(v, "description"), default_effort: string(v, "defaultReasoningEffort"),
                    supported_efforts: array(&v["supportedReasoningEfforts"]).filter_map(|e| string(e, "reasoningEffort")).collect(),
                    service_tiers: serde_json::from_value(v["serviceTiers"].clone()).unwrap_or_default(),
                    is_default: v["isDefault"].as_bool() == Some(true),
                });
            }
            let Some(cursor) = string(&page, "nextCursor") else { break };
            if !seen.insert(cursor.clone()) { return Err("repeated model cursor".into()); }
            params = json!({"cursor":cursor});
        }
        lock(&self.catalog).clone_from(&models);
        // A login or binary that changed meanwhile may offer other models than the ones just listed.
        if let Some(key) = ran.filter(|k| self.current_key(m).as_ref() == Some(k)) { self.remember(m, key, &models); }
        Ok(models)
    }
    fn effort(&self, model: Option<&str>, wanted: Option<&str>) -> Option<String> { resolve_effort(&lock(&self.catalog), model, wanted) }
    /// Without `force`, saved models answer while no `app-server` runs.
    ///
    /// Callers hold a `lifecycle` read guard and run [`Self::retire_if_updated`] beforehand (without a guard).
    pub(super) async fn probe_with_force(&self, m: &HarnessManager, force: bool) -> ProviderCapabilities {
        let mut cap = capability(Provider::Codex, HarnessSurface::CodexAppServer);
        (cap.slash_commands, cap.slash_command_entries) =
            command_catalog(Provider::Codex, m.inner.workspace_home.clone(), Vec::new()).await;
        offer_side(&mut cap);
        // After a failed handshake an unforced probe must also retry, even if the saved list is recent.
        let retry = lock(&self.current).get().is_some_and(|r| r.is_err());
        let cached = if force || retry || self.live().is_some() { None } else { self.cached_models(m, false) };
        let models = match cached { Some(models) => Ok(models), None => self.models(m).await };
        cap.models = match models {
            Ok(models) => models,
            Err(e) if matches!(e.as_str(), "rpc_timeout" | "write_timeout") => {
                // A slow process says nothing about the saved list. Still require the same binary and login.
                cap.models_stale = true;
                match self.cached_models(m, true) {
                    Some(saved) => saved,
                    // A slow model/list need not disable a working app-server, even on first use.
                    None if self.live().is_some() => Vec::new(),
                    None => return unavailable(cap, e),
                }
            }
            Err(e) => { self.forget_models(m); return unavailable(cap, e); }
        };
        cap.approval_policies = APPROVAL_POLICIES.map(String::from).to_vec();
        cap.sandbox_modes = SANDBOX_MODES.map(String::from).to_vec();
        cap
    }
}
fn offer_side(cap: &mut ProviderCapabilities) {
    cap.slash_commands.retain(|n| n != "btw");
    if !cap.slash_commands.iter().any(|n| n == SIDE) { cap.slash_commands.insert(0, SIDE.into()); }
    let entries = &mut cap.slash_command_entries;
    entries.retain(|e| e.name != "btw");
    if !entries.iter().any(|e| e.name == SIDE) {
        let at = entries.iter().position(|e| e.source != "builtin" || e.name.as_str() > SIDE).unwrap_or(entries.len());
        entries.insert(at, SlashCommandInfo {
            name: SIDE.into(), description: "Ask a side question in a temporary copy of this thread".into(),
            source: "builtin".into(), trigger: "/".into(), argument_hint: None, aliases: Vec::new(), execution: None,
        });
    }
}
pub(super) async fn call(p: &Pipe, method: &str, params: Value) -> Result<Value> {
    let id = p.next.fetch_add(1, Ordering::Relaxed);
    p.rpc(id.to_string(), json!({"id":id,"method":method,"params":params})).await
}
// Naming is metadata only. A failed rename must never make an accepted turn look unsent.
pub(super) async fn set_name(p: &Pipe, thread_id: &str, name: &str) {
    if name.trim().is_empty() { return; }
    let id = p.next.fetch_add(1, Ordering::Relaxed);
    let msg = json!({"id":id,"method":"thread/name/set","params":{"threadId":thread_id,"name":name}});
    let _ = p.rpc_within(id.to_string(), msg, Duration::from_secs(2)).await;
}
pub(super) fn sandbox(s: &CodexSettings) -> Result<Option<&'static str>> {
    match s.sandbox_mode.as_deref() {
        None => Ok(None),
        Some("read-only") => Ok(Some("readOnly")),
        Some("workspace-write") => Ok(Some("workspaceWrite")),
        Some("danger-full-access") => Ok(Some("dangerFullAccess")),
        _ => Err("invalid sandbox mode".into()),
    }
}
fn set_opts(v: &mut Value, pairs: &[(&str, Option<&str>)]) {
    for &(k, val) in pairs { if let Some(val) = val { v[k] = json!(val); } }
}
fn params(cwd: Option<&str>, s: &CodexSettings) -> Value {
    let mut v = json!({});
    set_opts(
        &mut v,
        &[
            ("cwd", cwd),
            ("model", s.model.as_deref()),
            ("serviceTier", s.service_tier.as_deref()),
            ("approvalPolicy", s.approval_policy.as_deref()),
            ("approvalsReviewer", s.approval_policy.as_deref().map(|_| "user")),
        ],
    );
    v
}
/// `running` is the model a resumed thread last ran, if known. It decides the effort when no model is chosen.
pub(super) async fn open(
    m: &HarnessManager, p: &Pipe, cwd: Option<&str>, resume: Option<&str>, running: Option<&str>, s: &CodexSettings, ephemeral: bool,
) -> Result<Value> {
    sandbox(s)?;
    let mut v = params(cwd, s);
    if ephemeral { v["ephemeral"] = json!(true); }
    set_opts(&mut v, &[("sandbox", s.sandbox_mode.as_deref()), ("threadId", resume)]);
    let model = s.model.as_deref().or(running);
    let effort = if model.is_none() && resume.is_some() { s.effort.clone() } else { m.inner.codex.effort(model, s.effort.as_deref()) };
    if let Some(e) = effort { v["config"] = json!({"model_reasoning_effort":e}); }
    let mut result = call(p, if resume.is_some() { "thread/resume" } else { "thread/start" }, v).await?;
    if resume.is_some() { carry_resumed(&mut result); }
    Ok(result)
}
fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| v.get(k)).find(|v| !v.is_null())
}
fn title(v: Option<&Value>) -> Option<String> {
    Some(v?.as_str()?.lines().map(str::trim).find(|l| !l.is_empty())?.chars().take(80).collect())
}
fn fold_ascii(s: &str) -> impl Iterator<Item = u8> + '_ {
    s.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase())
}
fn setting(known: &[&'static str], v: Option<&Value>) -> Option<&'static str> {
    let val = v?.as_str()?;
    known.iter().copied().find(|k| fold_ascii(k).eq(fold_ascii(val)))
}
fn reported_effort(r: &Value) -> Option<&str> {
    let keys = &["reasoningEffort", "reasoning_effort"];
    field(r, keys).or_else(|| field(&r["thread"], keys)).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}
fn reported_tier(r: &Value) -> Option<&'static str> {
    let keys = &["serviceTier", "service_tier"];
    setting(&["priority", "fast", "ultrafast", "flex"], field(r, keys).or_else(|| field(&r["thread"], keys)))
}
pub(super) fn hydrate_started(result: &Value, s: &mut CodexSettings) {
    if s.effort.is_none() && let Some(e) = reported_effort(result) { s.effort = Some(e.to_owned()); }
    if s.service_tier.is_none() && let Some(t) = reported_tier(result) { s.service_tier = Some(t.to_owned()); }
}
fn resumed(result: &Value) -> Value {
    let thread = &result["thread"];
    let sb = match field(result, &["sandbox", "sandboxPolicy", "sandbox_policy"]) {
        Some(p) if p.is_object() => field(p, &["type", "mode"]),
        mode => mode,
    };
    json!({
        "cwd": field(result, &["cwd"]).or_else(|| field(thread, &["cwd"])).and_then(Value::as_str).filter(|s| !s.trim().is_empty()),
        "name": title(field(thread, &["name", "threadName", "thread_name"])),
        "preview": title(field(thread, &["preview"])),
        "effort": reported_effort(result),
        "serviceTier": reported_tier(result),
        "approvalPolicy": setting(&["untrusted", "on-request", "on-failure", "never"], field(result, &["approvalPolicy", "approval_policy"])),
        "sandboxMode": setting(&SANDBOX_MODES, sb),
    })
}
fn carry_resumed(result: &mut Value) {
    let meta = resumed(result);
    let Some(thread) = result.get_mut("thread").and_then(Value::as_object_mut) else { return };
    let turns = thread.entry("turns").or_insert(Value::Null);
    if !turns.is_array() { *turns = json!([]); }
    if let Some(turns) = turns.as_array_mut() { turns.insert(0, json!({ RESUMED: meta })); }
}
fn hydrate(m: &HarnessManager, id: &str, meta: &Value) {
    m.publish(id, None, |r| {
        let mut thread = r.state.snapshot.thread.clone();
        let untitled = thread.title == thread.provider.display_name();
        if let Some(t) = string(meta, "name").or_else(|| string(meta, "preview").filter(|_| untitled)) { thread.title = t; }
        if thread.cwd.is_none() { thread.cwd = string(meta, "cwd"); }
        if let ProviderSettings::Codex(s) = &mut thread.settings {
            let applied = r.codex_applied.get_or_insert_with(Default::default);
            for (slot, run, key) in [
                (&mut s.effort, &mut applied.effort, "effort"),
                (&mut s.service_tier, &mut applied.service_tier, "serviceTier"),
                (&mut s.approval_policy, &mut applied.approval_policy, "approvalPolicy"),
                (&mut s.sandbox_mode, &mut applied.sandbox_mode, "sandboxMode"),
            ] {
                if slot.is_none() && let Some(v) = string(meta, key) { *run = Some(v.clone()); *slot = Some(v); }
            }
        }
        if thread == r.state.snapshot.thread { return None; }
        thread.updated_at = now();
        Some(Payload::ThreadUpdated { thread })
    });
}
pub(super) fn skills_params(cwd: Option<&str>) -> Value { cwd.map_or_else(|| json!({}), |c| json!({"cwds":[c]})) }
fn listed_skills(reply: &Value) -> impl Iterator<Item = &Value> {
    array(&reply["data"]).flat_map(|f| array(&f["skills"])).chain(array(&reply["skills"]))
}
fn names_skill(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    text.match_indices('$').any(|(at, _)| {
        let Some(rest) = text[at + 1..].strip_prefix(name) else { return false };
        let mut after = rest.chars();
        let continues = match after.next() {
            Some(':') => after.next().is_some_and(|c| c.is_ascii_alphanumeric()),
            Some(c) => word(c),
            None => false,
        };
        !continues && !text[..at].ends_with(word)
    })
}
/// `text` with Markdown code left out: a `$name` in a pasted script is a shell variable, not a skill.
fn without_code(text: &str) -> String {
    fn strip_containers(mut s: &str) -> &str {
        loop {
            s = s.trim_start_matches([' ', '\t']);
            if let Some(rest) = s.strip_prefix('>') {
                s = rest;
                continue;
            }
            if let Some(rest) = s.strip_prefix(['-', '*', '+'])
                && rest.starts_with([' ', '\t'])
            {
                s = rest;
                continue;
            }
            let digits = s.bytes().take_while(u8::is_ascii_digit).count();
            if (1..=9).contains(&digits)
                && let Some(rest) = s[digits..].strip_prefix(['.', ')'])
                && rest.starts_with([' ', '\t'])
            {
                s = rest;
                continue;
            }
            return s;
        }
    }
    fn fence(line: &str) -> Option<(char, usize, &str)> {
        let line = strip_containers(line);
        let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let rest = line.trim_start_matches(mark);
        let len = line.len() - rest.len();
        (len >= 3 && !(mark == '`' && rest.contains('`'))).then_some((mark, len, rest))
    }
    fn push_prose(out: &mut String, mut prose: &str) {
        while let Some(at) = prose.find('`') {
            let ticks = |s: &str| s.len() - s.trim_start_matches('`').len();
            let (before, code) = prose.split_at(at);
            let open = ticks(code);
            let (mut end, body) = (None, &code[open..]);
            let mut from = 0;
            while let Some(next) = body[from..].find('`').map(|i| from + i) {
                let close = ticks(&body[next..]);
                if close == open { end = Some(next + close); break; }
                from = next + close;
            }
            out.push_str(before);
            // A run of backticks that nothing closes is ordinary text.
            out.push_str(if end.is_some() { " ` " } else { &code[..open] });
            prose = &body[end.unwrap_or(0)..];
        }
        out.push_str(prose);
    }
    let (mut out, mut prose, mut open) = (String::with_capacity(text.len()), String::new(), None);
    for line in text.split_inclusive('\n') {
        let found = fence(line);
        match (open, found) {
            (Some((mark, len)), Some((m, n, rest))) if m == mark && n >= len && rest.trim().is_empty() => open = None,
            (Some(_), _) => {}
            (None, Some((mark, len, _))) => {
                push_prose(&mut out, &std::mem::take(&mut prose));
                open = Some((mark, len));
            }
            (None, None) => {
                prose.push_str(line);
                // A code span ends with its paragraph at the latest.
                if strip_containers(line).trim().is_empty() { push_prose(&mut out, &std::mem::take(&mut prose)); }
            }
        }
    }
    push_prose(&mut out, &prose);
    out
}
fn named_skills(prompt: &str, reply: &Value) -> Vec<(String, String)> {
    let prompt = without_code(prompt);
    let mut named: Vec<(String, String)> = Vec::new();
    for skill in listed_skills(reply) {
        let (Some(name), Some(path)) = (string(skill, "name"), string(skill, "path")) else { continue };
        if skill["enabled"] != false && !name.is_empty() && !named.iter().any(|(k, _)| *k == name) && names_skill(&prompt, &name) {
            named.push((name, path));
        }
    }
    named
}
fn normalize_skill_cwd(cwd: Option<&str>) -> String {
    let Some(raw) = cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    std::fs::canonicalize(raw)
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .unwrap_or_else(|| raw.to_owned())
}
fn parse_skills_bucket(skills: &Value) -> LiveSkillsEntry {
    let mut entries = Vec::new();
    let mut disabled = HashSet::new();
    let mut seen = HashSet::new();
    for skill in array(skills) {
        let Some(raw_name) = string(skill, "name") else { continue };
        let name = raw_name.trim().trim_start_matches(['$', '/']).to_owned();
        if name.is_empty()
            || name.contains(char::is_whitespace)
            || commands::is_blocked_cloud_slash(Provider::Codex, &name)
            || !seen.insert(name.clone())
        {
            continue;
        }
        if skill.get("enabled").and_then(Value::as_bool) == Some(false) {
            disabled.insert(name);
            continue;
        }
        let description = field(skill, &["shortDescription", "short_description", "description"])
            .or_else(|| field(&skill["interface"], &["shortDescription", "short_description"]))
            .and_then(Value::as_str)
            .and_then(|a| a.lines().map(str::trim).find(|l| !l.is_empty()))
            .map(|s| s.chars().take(140).collect())
            .unwrap_or_default();
        entries.push(SlashCommandInfo {
            name,
            description,
            argument_hint: None,
            source: "skill".into(),
            trigger: "$".into(),
            aliases: Vec::new(),
            execution: Some("passthrough".into()),
        });
    }
    (entries, disabled)
}
fn record_skills_into(cache: &mut LiveSkillsMap, cwd: Option<&str>, reply: &Value) {
    let req_key = cwd.map(str::trim).filter(|s| !s.is_empty()).map(|c| normalize_skill_cwd(Some(c)));
    let mut recorded_req = false;
    if let Some(buckets) = reply["data"].as_array() {
        let single_bucket = buckets.len() == 1;
        for bucket in buckets {
            let bucket_cwd = bucket["cwd"].as_str().map(str::trim).filter(|s| !s.is_empty());
            let key = normalize_skill_cwd(bucket_cwd.or(cwd));
            let parsed = parse_skills_bucket(&bucket["skills"]);
            if cache.len() >= 64 && !cache.contains_key(&key) {
                cache.clear();
            }
            if req_key.as_deref() == Some(key.as_str()) {
                recorded_req = true;
            } else if single_bucket && let Some(ref rk) = req_key {
                cache.insert(rk.clone(), parsed.clone());
                recorded_req = true;
            }
            cache.insert(key, parsed);
        }
        if buckets.is_empty() && let Some(rk) = req_key {
            cache.insert(rk, (Vec::new(), HashSet::new()));
        } else if !recorded_req && buckets.is_empty() && cwd.is_none() {
            cache.insert(String::new(), (Vec::new(), HashSet::new()));
        }
    } else if reply["skills"].is_array() {
        let key = normalize_skill_cwd(cwd);
        if cache.len() >= 64 && !cache.contains_key(&key) {
            cache.clear();
        }
        cache.insert(key, parse_skills_bucket(&reply["skills"]));
    }
}
pub(super) async fn mentioned_skills(p: &Pipe, cwd: Option<&str>, prompt: &str) -> Vec<(String, String)> {
    if !prompt.split('$').skip(1).any(|r| r.starts_with(char::is_alphanumeric)) { return Vec::new(); }
    call(p, "skills/list", skills_params(cwd))
        .await
        .map(|listed| {
            if let Some(cache) = pipe_skills_cache(&p.generation) {
                record_skills_into(&mut lock(&cache), cwd, &listed);
            }
            named_skills(prompt, &listed)
        })
        .unwrap_or_default()
}
/// The wire input and the exact file-note prefix to remove from its echo.
pub(super) fn input(prompt: &str, attachments: &[Attachment], skills: &[(String, String)]) -> (Value, String) {
    let mut out = Vec::with_capacity(attachments.len() + skills.len() + 1);
    let mut notes = Vec::new();
    for a in attachments {
        if a.is_raster_image() {
            out.push(json!({"type":"localImage","path":a.path}));
        } else {
            notes.push(a.text_note());
        }
    }
    let text = with_attachment_notes(prompt, &notes);
    let prefix = text[..text.len() - prompt.len()].to_owned();
    out.push(json!({"type":"text","text":text}));
    out.extend(skills.iter().map(|(n, p)| json!({"type":"skill","name":n,"path":p})));
    (Value::Array(out), prefix)
}
pub(super) fn review_target(argument: Option<&str>) -> (Value, String) {
    let arg = argument.map(str::trim).filter(|a| !a.is_empty());
    let named = |pfx: &str| arg.and_then(|a| a.strip_prefix(pfx)).map(str::trim).filter(|r| !r.is_empty());
    if let Some(branch) = named("base:") { (json!({"type":"baseBranch","branch":branch}), format!("changes against {branch}")) }
    else if let Some(sha) = named("commit:") { (json!({"type":"commit","sha":sha}), format!("commit {sha}")) }
    else if let Some(instructions) = arg { (json!({"type":"custom","instructions":instructions}), "the given instructions".into()) }
    else { (json!({"type":"uncommittedChanges"}), "uncommitted changes".into()) }
}
pub(super) fn fork_params(id: &str, ephemeral: bool, cwd: Option<&str>, s: &CodexSettings) -> Result<Value> {
    sandbox(s)?;
    let mut v = json!({"threadId":id,"ephemeral":ephemeral});
    set_opts(&mut v, &[
        ("cwd", cwd), ("model", s.model.as_deref()), ("approvalPolicy", s.approval_policy.as_deref()),
        ("sandbox", s.sandbox_mode.as_deref()), ("serviceTier", s.service_tier.as_deref()),
    ]);
    Ok(v)
}
fn count(v: &Value) -> Option<usize> { v.as_array().map(Vec::len).or_else(|| v.as_object().map(serde_json::Map::len)) }
pub(super) fn mcp_summary(reply: &Value) -> String {
    let lines: Vec<String> = array(field(reply, &["data", "servers"]).unwrap_or(reply)).filter_map(|s| {
        let mut line = format!("• {}", string(s, "name")?);
        let mut details = Vec::new();
        if let Some(n) = count(&s["tools"]) { details.push(format!("{n} tool{}", if n == 1 { "" } else { "s" })); }
        if let Some(auth) = field(s, &["authStatus", "auth_status"]).and_then(|a| a.as_str().or_else(|| a["status"].as_str())) {
            details.push(format!("auth: {auth}"));
        }
        if !details.is_empty() { let _ = write!(line, " — {}", details.join(" · ")); }
        Some(line)
    }).collect();
    if lines.is_empty() { "No MCP servers are configured.".into() } else { format!("MCP servers ({})\n{}", lines.len(), lines.join("\n")) }
}
pub(super) fn skills_summary(reply: &Value) -> String {
    let (mut lines, mut seen) = (Vec::new(), HashSet::new());
    for skill in listed_skills(reply) {
        let Some(name) = string(skill, "name").filter(|n| !n.is_empty() && seen.insert(n.clone())) else { continue };
        let mut line = format!("• ${name}");
        if let Some(about) = field(skill, &["shortDescription", "short_description", "description"])
            .and_then(Value::as_str).and_then(|a| a.lines().map(str::trim).find(|l| !l.is_empty()))
        {
            line.push_str(" — ");
            line.extend(about.chars().take(140));
        }
        if skill["enabled"] == false { line.push_str(" (disabled)"); }
        lines.push(line);
    }
    if lines.is_empty() { "No skills are installed.".into() } else { format!("Skills ({})\n{}", lines.len(), lines.join("\n")) }
}
async fn thread_defaults(p: &Pipe, id: &str, native_id: Option<&str>, params: Value) -> Result<Value> {
    let defaults = call(p, "thread/start", params).await?;
    let temp_id = defaults["thread"]["id"].as_str().filter(|s| !s.trim().is_empty()).ok_or("missing ephemeral thread.id")?;
    if temp_id == id || Some(temp_id) == native_id { return Err("expected a new ephemeral thread".into()); }
    call(p, "thread/unsubscribe", json!({"threadId": temp_id})).await?;
    Ok(defaults)
}
pub(super) async fn start(
    manager: &HarnessManager, p: &Pipe, id: &str, input: Value, cwd: Option<&str>, s: &CodexSettings, previous: &CodexSettings,
) -> Result<String> {
    let mut v = params(cwd, s);
    (v["threadId"], v["input"]) = (json!(id), input);
    let sb_mode = sandbox(s)?;
    if previous.service_tier.is_some() && s.service_tier.is_none() { v["serviceTier"] = Value::Null; }
    let thread = manager.summary(id)?;
    let mut ws_write_transition = false;
    if let Some(mode) = sb_mode && s.sandbox_mode != previous.sandbox_mode {
        if mode == "workspaceWrite" {
            ws_write_transition = true;
            v["sandboxPolicy"] = json!({"type": "workspaceWrite"});
        } else {
            v["sandboxPolicy"] = json!({"type": mode});
        }
    }
    let running = thread.model;
    let (r_sb, r_pol, r_mod, r_eff) = (
        previous.sandbox_mode.is_some() && s.sandbox_mode.is_none(),
        previous.approval_policy.is_some() && s.approval_policy.is_none(),
        s.model.is_none() && (previous.model.is_some() || running.is_none()),
        previous.effort.is_some() && s.effort.is_none(),
    );
    if r_sb || r_pol || r_mod || r_eff || ws_write_transition {
        let mut ep = json!({"ephemeral": true, "cwd": cwd});
        if ws_write_transition {
            ep["sandbox"] = json!("workspace-write");
        }
        // A resumed model can have a different default effort from a new thread.
        let effort_model = if r_eff && !r_mod { running.as_ref() } else { None };
        if let Some(model) = s.model.as_ref().or(effort_model) { ep["model"] = json!(model); }
        let defaults = match thread_defaults(p, id, thread.native_resume_id.as_deref(), ep).await {
            // Codex can choose the model itself. Clearing an applied override still needs its default.
            Err(_) if !r_sb && !r_pol && !r_eff && (!r_mod || previous.model.is_none()) => Value::Null,
            result => result?,
        };
        if ws_write_transition && defaults["sandbox"]["type"].as_str() == Some("workspaceWrite") {
            v["sandboxPolicy"] = defaults["sandbox"].clone();
        }
        for (reset, src, dst) in [(r_sb, "sandbox", "sandboxPolicy"), (r_pol, "approvalPolicy", "approvalPolicy")] {
            if reset { v[dst] = defaults.get(src).filter(|val| !val.is_null()).ok_or_else(|| format!("Codex did not resolve {src}"))?.clone(); }
        }
        if r_pol && let Some(reviewer) = defaults.get("approvalsReviewer").filter(|val| val.is_string()) {
            v["approvalsReviewer"] = reviewer.clone();
        }
        if r_mod {
            if defaults["model"].is_string() { v["model"] = defaults["model"].clone(); }
            else if previous.model.is_some() { return Err("Codex did not resolve model".into()); }
        }
        if r_eff {
            let effort = match string(&defaults, "reasoningEffort") {
                Some(e) => Some(e),
                None => manager.inner.codex.models(manager).await.unwrap_or_default().into_iter()
                    .find(|m| defaults["model"] == m.id).and_then(|m| m.default_effort),
            };
            // A model without reasoning has no default to go back to.
            if let Some(e) = effort { v["effort"] = json!(e); }
        }
    }
    if let Some(e) = manager.inner.codex.effort(v["model"].as_str().or(running.as_deref()), s.effort.as_deref()) { v["effort"] = json!(e); }
    let default_model = if r_mod { string(&v, "model") } else { None };
    manager.ensure_visible(id)?;
    let fresh;
    let p = if p.old_login() && !lock(&manager.inner.codex.ephemeral).contains(id) {
        fresh = manager.codex_pipe(id, cwd, s).await?;
        if fresh.old_login() { return Err("turn_in_progress".into()); }
        &fresh
    } else { p };
    // A copied conversation becomes durable on its first turn. Capture this before
    // turn/started clears native_unstarted. Never rename an existing resumed chat.
    let copied = manager.threads().get(id).is_some_and(|r| r.native_unstarted && r.preamble.is_some())
        && !lock(&manager.inner.codex.ephemeral).contains(id);
    let turn = string(&call(p, "turn/start", v).await?["turn"], "id").ok_or("missing turn.id")?;
    if copied { set_name(p, id, &thread.title).await; }
    if let Some(model) = default_model {
        manager.modify_summary(id, |t| { t.model.get_or_insert(model); });
    }
    Ok(turn)
}
fn text_parts(v: &Value) -> String {
    array(v).filter_map(|b| b.as_str().or_else(|| b["text"].as_str())).collect::<Vec<_>>().join("\n")
}
/// The patch that adds or deletes a whole file with this `content`.
fn push_whole_file(out: &mut String, path: &str, content: &str, added: bool) {
    let count = content.lines().count();
    let _ = if added { writeln!(out, "--- /dev/null\n+++ b/{path}") } else { writeln!(out, "--- a/{path}\n+++ /dev/null") };
    if count == 0 { return; }
    let _ = if added { writeln!(out, "@@ -0,0 +1,{count} @@") } else { writeln!(out, "@@ -1,{count} +0,0 @@") };
    let sign = if added { '+' } else { '-' };
    for line in content.lines() { let _ = writeln!(out, "{sign}{line}"); }
}
fn changes(v: &Value) -> String {
    let several = array(v).filter(|c| c["diff"].is_string()).count() > 1;
    let mut out = String::new();
    for c in array(v) {
        let Some(diff) = c["diff"].as_str() else { continue };
        if !out.is_empty() && !out.ends_with('\n') { out.push('\n'); }
        let path = c["path"].as_str().filter(|p| !p.is_empty());
        let named = diff.starts_with("--- ") || diff.starts_with("diff --git ");
        // Codex sends an added or deleted file as its plain content.
        if let Some(path) = path && !named && !diff.starts_with("@@") {
            let signed = !diff.is_empty() && diff.lines().all(|l| l.starts_with('+'));
            match c["kind"]["type"].as_str().or_else(|| c["type"].as_str()) {
                Some("add") if !signed => { push_whole_file(&mut out, path, diff, true); continue; }
                Some("delete") => { push_whole_file(&mut out, path, diff, false); continue; }
                _ => {}
            }
        }
        if several && !named && let Some(path) = path {
            let _ = write!(out, "--- {path}\n+++ {path}\n");
        }
        out.push_str(diff);
    }
    out
}
fn plain(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Array(a) if a.is_empty() => None,
        Value::Object(o) if o.is_empty() => None,
        other => Some(other.to_string()),
    }.filter(|s| !s.trim().is_empty())
}
fn tool_text(v: &Value) -> String {
    let (act, res) = (&v["action"], &v["result"]);
    let non_empty = |s: String| (!s.is_empty()).then_some(s);
    let query = plain(&v["query"]).or_else(|| plain(&act["query"]))
        .or_else(|| non_empty(text_parts(&act["queries"]))).or_else(|| plain(&act["url"])).or_else(|| plain(&act["pattern"]));
    let output = match res {
        Value::Object(o) if o.contains_key("content") || o.contains_key("structuredContent") => {
            non_empty(text_parts(&res["content"])).or_else(|| plain(&res["structuredContent"]))
        }
        other => plain(other),
    }.or_else(|| non_empty(text_parts(&v["contentItems"])));
    let error = string(&v["error"], "message").or_else(|| string(v, "error"));
    [query, plain(&v["arguments"]), output, error].into_iter().flatten().collect::<Vec<_>>().join("\n\n")
}
fn tool_name(v: &Value) -> Option<String> {
    let named = |keys: &[&str]| field(v, keys).and_then(Value::as_str).filter(|s| !s.is_empty());
    match (named(&["server", "namespace"]), named(&["tool"])) {
        (Some(scope), Some(tool)) => Some(format!("{scope}/{tool}")),
        (_, Some(tool)) => Some(tool.into()),
        _ => match v["type"].as_str() {
            Some("webSearch") => Some("web_search".into()),
            Some("imageView") => Some("image_view".into()),
            Some("imageGeneration") => Some("image_generation".into()),
            _ => None,
        },
    }
}
fn image_generation_text(v: &Value) -> String {
    let non_empty = |keys: &[&str]| {
        field(v, keys)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let prompt = non_empty(&["revisedPrompt", "revised_prompt"]);
    let saved = non_empty(&["savedPath", "saved_path"]).map(|p| format!("Saved to: {p}"));
    let err = error_message(&v["error"])
        .or_else(|| string(&v["error"], "message"))
        .or_else(|| string(v, "error"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    [prompt, saved, err].into_iter().flatten().collect::<Vec<_>>().join("\n\n")
}
fn subagent_text(v: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(prompt) = string(v, "prompt").filter(|s| !s.trim().is_empty()) {
        parts.push(prompt);
    }
    if let Some(states) = v["agentsStates"].as_object() {
        for (agent_id, st) in states {
            let msg = string(st, "message").filter(|s| !s.trim().is_empty());
            let status = string(st, "status").filter(|s| !s.trim().is_empty());
            match (msg, status) {
                (Some(m), Some(s)) => parts.push(format!("[{agent_id} · {s}] {m}")),
                (Some(m), None) => parts.push(format!("[{agent_id}] {m}")),
                (None, Some(s)) =>parts.push(format!("{agent_id}: {s}")),
                _ => {}
            }
        }
    }
    if parts.is_empty() {
        for key in ["message", "summary"] {
            if let Some(s) = plain(&v[key]) {
                parts.push(s);
                break;
            }
        }
    }
    if parts.is_empty() {
        let meta: Vec<String> = [plain(&v["kind"]), string(v, "model"), string(v, "reasoningEffort")]
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .collect();
        if !meta.is_empty() {
            parts.push(meta.join(" · "));
        }
    }
    parts.join("\n\n")
}

fn native_item(v: &Value, turn: Option<&str>) -> Option<ChatItem> {
    let native = v["type"].as_str()?;
    let kind = match native {
        "agentMessage" | "userMessage" => ChatItemKind::Message,
        "reasoning" => ChatItemKind::Reasoning,
        "commandExecution" => ChatItemKind::Command,
        "fileChange" => ChatItemKind::FileChange,
        "plan" => ChatItemKind::Plan,
        "collabAgentToolCall" | "subAgentActivity" => ChatItemKind::Subagent,
        "mcpToolCall" | "dynamicToolCall" | "webSearch" | "imageGeneration" => ChatItemKind::ToolCall,
        _ => ChatItemKind::Artifact,
    };
    let meta = if native == "imageGeneration"
        && let Some(obj) = v.as_object()
        && let Some(len) = obj.get("result").and_then(Value::as_str).map(str::len).filter(|&len| len > 4096)
    {
        let mut copy = serde_json::Map::with_capacity(obj.len());
        for (k, val) in obj {
            copy.insert(k.clone(), if k == "result" { json!(format!("<{len} bytes>")) } else { val.clone() });
        }
        Value::Object(copy)
    } else {
        v.clone()
    };
    let mut i = item(string(v, "id")?, turn, kind, meta);
    i.role = match (native, kind) {
        ("userMessage", _) => ChatRole::User,
        (_, ChatItemKind::Command | ChatItemKind::FileChange | ChatItemKind::ToolCall) => ChatRole::Tool,
        _ => ChatRole::Assistant,
    };
    i.text = if native == "imageGeneration" {
        image_generation_text(v)
    } else if kind == ChatItemKind::ToolCall {
        tool_text(v)
    } else {
        string(v, "text").or_else(|| string(v, "aggregatedOutput")).unwrap_or_else(|| {
            [text_parts(&v["summary"]), text_parts(&v["content"])].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
        })
    };
    if kind == ChatItemKind::Subagent && i.text.trim().is_empty() {
        i.text = subagent_text(v);
    }
    if kind == ChatItemKind::Artifact {
        if i.text.trim().is_empty() {
            i.text = field(v, &["review", "revisedPrompt", "savedPath", "path"]).and_then(plain).unwrap_or_default();
        }
        if i.text.trim().is_empty() { return None; }
    }
    (i.command, i.cwd, i.tool_name, i.status) = (string(v, "command"), string(v, "cwd"), tool_name(v), string(v, "status"));
    match native {
        "imageView" => i.title = Some("Viewed image".into()),
        "imageGeneration" => i.title = Some("Image generation".into()),
        _ => {}
    }
    if native == "subAgentActivity" {
        match v["kind"].as_str() {
            Some("started" | "running") => i.status = Some("inProgress".into()),
            Some("failed" | "error") => i.status = Some("failed".into()),
            _ => {}
        }
    }
    if kind == ChatItemKind::Subagent {
        if i.title.is_none() {
            i.title = string(v, "agentPath")
                .filter(|s| !s.trim().is_empty())
                .or_else(|| string(v, "tool"))
                .or_else(|| string(v, "agentThreadId"));
        }
        if i.tool_name.is_none() {
            i.tool_name = plain(&v["kind"]).or_else(|| Some("subagent".into()));
        }
    }
    if kind == ChatItemKind::FileChange { i.diff = Some(changes(&v["changes"])); }
    Some(i)
}
fn restore_turns(m: &HarnessManager, id: &str, turns: &Value, forked: bool) {
    for t in array(turns) {
        if let Some(meta) = t.get(RESUMED) { hydrate(m, id, meta); continue; }
        let tid = t["id"].as_str();
        for v in array(&t["items"]) {
            if let Some(mut item) = native_item(v, tid) {
                if forked && item.status.as_deref() == Some("inProgress") {
                    item.status = Some("interrupted".into());
                    if item.metadata["status"] == "inProgress" { item.metadata["status"] = json!("interrupted"); }
                }
                m.publish_event(id, tid, Payload::ItemUpserted { item });
            }
        }
        if !forked && t["status"] == "inProgress" && let Some(turn) = tid {
            m.publish_event(id, tid, Payload::TurnStarted { turn_id: turn.into(), model: None });
        }
    }
}
pub(super) fn restore(m: &HarnessManager, id: &str, turns: &Value) { restore_turns(m, id, turns, false); }
pub(super) fn restore_forked(m: &HarnessManager, id: &str, turns: &Value) { restore_turns(m, id, turns, true); }
fn idle(m: &HarnessManager, p: &Pipe) -> bool {
    if p.in_flight() || !lock(&p.native_work).is_empty()
        || lock(&m.inner.approvals.pending).values().any(|a| a.generation == p.generation) { return false; }
    let threads = m.threads();
    let ephemeral = lock(&m.inner.codex.ephemeral);
    !threads.iter().any(|(id, t)| t.generation == p.generation && !t.closing &&
        (t.state.snapshot.thread.active_turn_id.is_some() || !t.state.snapshot.pending_approvals.is_empty() || ephemeral.contains(id)))
}
#[optimize(speed)]
fn frame(m: &HarnessManager, p: &Arc<Pipe>, mut v: Value) {
    m.inner.codex.touch();
    if let Some(method) = v["method"].as_str() {
        if let Some(id) = v.get("id") { approval(m, p, id, method, &v["params"]); }
        else { notify(m, p, method, &v["params"]); }
    } else if let Some(obj) = v.as_object_mut() && let Some(id) = obj.remove("id") {
        let key = id.to_string();
        let res = if let Some(err) = obj.remove("error") {
            let start = lock(&p.pending).get(&key).and_then(|r| r.starting_thread.clone());
            if let Some(id) = start && codex_usage_limit(&err) {
                let model = m.thread_model(&id);
                if let Some(r) = m.threads_mut().get_mut(&id).filter(|r| r.generation == p.generation) {
                    m.note_login_turn(r, model.clone());
                }
                p.report_login_meter(None, model.as_deref(), None);
            }
            Err(error_message(&err).unwrap_or_else(|| "rpc_error".into()))
        } else {
            obj.remove("result").ok_or_else(|| "missing rpc result".into())
        };
        p.reply(&key, res, m);
        stop_if_retired(m, p);
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
enum Update { Event(Payload), Title(String), Retrying(String), Rerouted(String, ChatItem), SystemError, NotLoaded, Idle, Active }
fn notice(turn: Option<&str>, title: &str, text: String, native: &Value) -> ChatItem {
    let mut i = item(uid(), turn, ChatItemKind::Artifact, native.clone());
    (i.title, i.text, i.status) = (Some(title.into()), text, Some("completed".into()));
    i
}
trait Lookup { fn with<R>(&self, id: &str, f: impl FnOnce(Option<&ChatItem>) -> R) -> R; }
struct ThreadLookup<'a>(&'a HarnessManager, &'a str);
impl Lookup for ThreadLookup<'_> {
    fn with<R>(&self, item_id: &str, f: impl FnOnce(Option<&ChatItem>) -> R) -> R {
        let threads = self.0.threads();
        f(threads.get(self.1).and_then(|r| r.state.snapshot.items.iter().rev().find(|i| i.id == item_id)))
    }
}
/// What a notification warns about, or `None` if it is no warning.
fn warning_text(method: &str, v: &Value) -> Option<String> {
    match method {
        "warning" | "configWarning" | "guardianWarning" => {}
        "mcpServer/startupStatus/updated" if v["status"] == "failed" => {
            let name = string(v, "name").filter(|s| !s.trim().is_empty())?;
            let error = string(&v["error"], "message").or_else(|| string(v, "error")).filter(|s| !s.trim().is_empty());
            return Some(match error {
                Some(error) => format!("MCP server {name} failed to start: {error}"),
                None => format!("MCP server {name} failed to start"),
            });
        }
        _ => return None,
    }
    let parts: Vec<String> = ["message", "summary", "details"].into_iter().filter_map(|k| string(v, k)).filter(|s| !s.trim().is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn hook_warning_text(run: &Value) -> Option<String> {
    let status = run["status"].as_str().unwrap_or_default();
    let bad_status = matches!(status, "failed" | "blocked" | "stopped");
    let entries: Vec<&str> = array(&run["entries"])
        .filter(|e| matches!(e["kind"].as_str(), Some("warning" | "error" | "stop" | "feedback")))
        .filter_map(|e| e["text"].as_str().map(str::trim).filter(|s| !s.is_empty()))
        .collect();
    if !bad_status && entries.is_empty() {
        return None;
    }
    let event = run["eventName"].as_str().unwrap_or("hook");
    let detail = if !entries.is_empty() {
        Some(entries.join("\n"))
    } else {
        run["statusMessage"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
    };
    Some(match detail {
        Some(d) if !status.is_empty() => format!("Hook {event} ({status}): {d}"),
        Some(d) => format!("Hook {event}: {d}"),
        None if !status.is_empty() => format!("Hook {event} ({status})"),
        None => format!("Hook {event} warning"),
    })
}
#[optimize(speed)]
fn update(method: &str, v: &Value, turn: Option<&str>, existing: &impl Lookup) -> Option<Update> {
    let delta = || Some((string(v, "itemId")?, string(v, "delta")?));
    let running = |id: String, kind: ChatItemKind, native: Value| {
        let mut i = item(id, turn, kind, native);
        i.status = Some("inProgress".into());
        i
    };
    let tool_or = |id: &str, kind: ChatItemKind, ty: &str| {
        existing.with(id, |i| i.cloned()).unwrap_or_else(|| {
            let mut i = running(id.into(), kind, json!({"type":ty,"id":id}));
            i.role = ChatRole::Tool;
            i
        })
    };
    Some(Update::Event(match method {
        "turn/started" => Payload::TurnStarted { turn_id: turn?.into(), model: string(v, "model") },
        "turn/completed" => Payload::TurnCompleted {
            turn_id: turn?.into(), status: string(&v["turn"], "status")?,
            error: error_message(&v["turn"]["error"]),
        },
        "item/started" | "item/completed" => {
            let mut item = native_item(&v["item"], turn)?;
            item.status.get_or_insert_with(|| if method == "item/started" { "inProgress" } else { "completed" }.into());
            Payload::ItemUpserted { item }
        }
        "item/agentMessage/delta" => { let (item_id, delta) = delta()?; Payload::TextDelta { item_id, delta } }
        "item/plan/delta" => {
            let (item_id, delta) = delta()?;
            if existing.with(&item_id, |i| i.is_some()) { Payload::TextDelta { item_id, delta } } else {
                let mut i = running(item_id, ChatItemKind::Plan, json!({"type":"plan"}));
                i.text = delta;
                Payload::ItemUpserted { item: i }
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => { let (item_id, delta) = delta()?; Payload::ReasoningDelta { item_id, delta } }
        "item/reasoning/summaryPartAdded" => {
            let item_id = string(v, "itemId")?;
            if !existing.with(&item_id, |i| i.is_some_and(|i| !i.text.is_empty() && !i.text.ends_with("\n\n"))) { return None; }
            Payload::ReasoningDelta { item_id, delta: "\n\n".into() }
        }
        "item/commandExecution/outputDelta" => { let (item_id, delta) = delta()?; Payload::CommandOutputDelta { item_id, delta } }
        "item/fileChange/patchUpdated" => {
            let mut i = tool_or(&string(v, "itemId")?, ChatItemKind::FileChange, "fileChange");
            i.diff = Some(changes(&v["changes"]));
            if i.metadata.is_object() { i.metadata["changes"] = v["changes"].clone(); }
            if i.turn_id.is_none() { i.turn_id = turn.map(str::to_owned); }
            Payload::ItemUpserted { item: i }
        }
        "item/mcpToolCall/progress" => {
            let msg = string(v, "message").filter(|s| !s.trim().is_empty())?;
            let mut i = tool_or(&string(v, "itemId")?, ChatItemKind::ToolCall, "mcpToolCall");
            if !i.text.is_empty() && !i.text.ends_with('\n') { i.text.push('\n'); }
            i.text.push_str(&msg);
            Payload::ItemUpserted { item: i }
        }
        "turn/plan/updated" => Payload::PlanUpdated { explanation: string(v, "explanation"), steps: serde_json::from_value(v["plan"].clone()).ok()? },
        "turn/diff/updated" => Payload::DiffUpdated { diff: string(v, "diff")? },
        "thread/tokenUsage/updated" => {
            let u = &v["tokenUsage"];
            let mut usage = usage(u.get("last").unwrap_or(&u["total"]));
            usage.model_context_window = u["modelContextWindow"].as_u64();
            Payload::TokenUsageUpdated { usage }
        }
        "thread/name/updated" => return title(field(v, &["threadName", "thread_name", "name"])).map(Update::Title),
        "thread/compacted" => Payload::ItemUpserted { item: notice(turn, "compact_boundary", "Conversation compacted".into(), v) },
        "thread/status/changed" => {
            let s = &v["status"];
            return match s["type"].as_str().or_else(|| s.as_str())? {
                "systemError" => Some(Update::SystemError),
                "notLoaded" => Some(Update::NotLoaded),
                "idle" => Some(Update::Idle),
                "active" => Some(Update::Active),
                _ => None,
            };
        }
        "model/rerouted" => {
            let model = |keys: &[&str]| field(v, keys).and_then(Value::as_str).filter(|m| !m.trim().is_empty());
            let to = model(&["toModel", "to_model"])?;
            let mut text = match model(&["fromModel", "from_model"]) {
                Some(from) => format!("Model rerouted from {from} to {to}"),
                None => format!("Model rerouted to {to}"),
            };
            if let Some(reason) = plain(&v["reason"]) { let _ = write!(text, " ({reason})"); }
            return Some(Update::Rerouted(to.into(), notice(turn, "model_rerouted", text, v)));
        }
        "warning" | "configWarning" | "guardianWarning" | "mcpServer/startupStatus/updated" =>
            Payload::ItemUpserted { item: notice(turn, "warning", warning_text(method, v)?, v) },
        "hook/completed" => Payload::ItemUpserted { item: notice(turn, "warning", hook_warning_text(&v["run"])?, v) },
        "error" => {
            let msg = error_message(&v["error"]).or_else(|| string(v, "message").filter(|s| !s.trim().is_empty()))?;
            if field(v, &["willRetry", "will_retry"]).and_then(Value::as_bool) == Some(true) { return Some(Update::Retrying(msg)); }
            Payload::Error { code: "codex_error".into(), message: msg }
        }
        _ => return None,
    }))
}
fn is_retrying(last: &Option<String>) -> bool { last.as_deref().is_some_and(|e| e.starts_with(RETRYING)) }
fn updated_thread(r: &ThreadRuntime, edit: impl FnOnce(&mut HarnessThreadSummary)) -> Option<Payload> {
    let mut thread = r.state.snapshot.thread.clone();
    edit(&mut thread);
    thread.updated_at = now();
    Some(Payload::ThreadUpdated { thread })
}
fn apply_inner(m: &HarnessManager, id: &str, turn: Option<&str>, upd: Update, known_retrying: Option<bool>) {
    match upd {
        Update::Title(title) => m.publish(id, None, |r| (r.state.snapshot.thread.title != title).then(|| updated_thread(r, |t| t.title = title)).flatten()),
        Update::Retrying(msg) => m.modify_summary(id, |t| t.last_error = Some(format!("{RETRYING}{msg}"))),
        Update::Rerouted(model, item) => { m.modify_summary(id, |t| t.model = Some(model)); m.publish_event(id, turn, Payload::ItemUpserted { item }); }
        Update::SystemError => m.publish(id, None, |r| {
            let last = &r.state.snapshot.thread.last_error;
            (last.is_none() || is_retrying(last)).then(|| updated_thread(r, |t| t.last_error = Some("codex_system_error".into()))).flatten()
        }),
        Update::NotLoaded | Update::Idle | Update::Active => {}
        Update::Event(payload) => {
            let moved = !matches!(payload, Payload::TurnStarted { .. } | Payload::TurnCompleted { .. } | Payload::Error { .. });
            let clear = moved && known_retrying.unwrap_or_else(|| m.threads().get(id).is_some_and(|r| is_retrying(&r.state.snapshot.thread.last_error)));
            if clear { m.modify_summary(id, |t| if is_retrying(&t.last_error) { t.last_error = None; }); }
            m.publish_event(id, turn, payload);
        }
    }
}
pub(super) fn stop_if_retired(m: &HarnessManager, p: &Pipe) {
    if p.retired.load(Ordering::Acquire) && idle(m, p) { p.stop.send_replace(true); }
}
/// Ends `turn` in place of a `turn/completed` that Codex never sent. A no-op once the turn has ended or moved on.
fn settle(m: &HarnessManager, p: &Pipe, id: &str, turn: &str) {
    if !m.threads().get(id).is_some_and(|r| r.generation == p.generation && r.state.snapshot.thread.active_turn_id.as_deref() == Some(turn)) { return; }
    m.cancel_approvals(p, id);
    m.publish(id, Some(turn), |r| {
        let snap = &r.state.snapshot;
        if r.generation != p.generation || snap.thread.active_turn_id.as_deref() != Some(turn) { return None; }
        let failure = snap.thread.last_error.clone().filter(|e| !e.starts_with(RETRYING));
        let of_turn = || snap.items.iter().rev().filter(|i| i.turn_id.as_deref() == Some(turn));
        let running = |s: &Option<String>| matches!(s.as_deref(), Some("inProgress" | "in_progress"));
        let answered = !of_turn().any(|i| running(&i.status))
            && of_turn().next().is_some_and(|i| i.kind == ChatItemKind::Message && i.role == ChatRole::Assistant);
        let (status, error) = match failure {
            _ if snap.thread.status == ThreadRunStatus::Stopping => ("interrupted", None),
            Some(e) => ("failed", Some(e)),
            None => (if answered { "completed" } else { "interrupted" }, None),
        };
        if !r.codex_settled.iter().any(|t| t == turn) {
            if r.codex_settled.len() >= 8 { r.codex_settled.pop_front(); }
            r.codex_settled.push_back(turn.to_owned());
        }
        Some(Payload::TurnCompleted { turn_id: turn.into(), status: status.into(), error })
    });
    stop_if_retired(m, p);
}
pub(super) struct Settling {
    turn: String,
    due: Instant,
    /// Codex said the thread itself stopped, so output that still trickles in only moves the deadline.
    stopped: bool,
}
/// Settles the running turn once the grace period is over, see [`Settling`].
fn settle_after_grace(m: &HarnessManager, p: &Arc<Pipe>, id: &str, turn: String, stopped: bool) {
    let mut due = Instant::now() + SETTLE_GRACE;
    if let Some(r) = m.threads_mut().get_mut(id) {
        let stopped = stopped || r.codex_settling.as_ref().is_some_and(|s| s.turn == turn && s.stopped);
        r.codex_settling = Some(Settling { turn: turn.clone(), due, stopped });
    }
    let (owner, p, id) = (Arc::downgrade(&m.inner), p.clone(), id.to_owned());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep_until(due).await;
            let Some(inner) = owner.upgrade() else { return };
            let m = HarnessManager::local(inner);
            {
                let mut threads = m.threads_mut();
                let Some(r) = threads.get_mut(&id) else { return };
                let Some(s) = r.codex_settling.as_ref().filter(|s| s.turn == turn) else { return };
                if s.due > due { due = s.due; continue; }
                r.codex_settling = None;
            }
            return settle(&m, &p, &id, &turn);
        }
    });
}
fn login_limit_reached(method: &str, v: &Value) -> bool {
    let error = match method {
        "error" if v["willRetry"] != true && v["will_retry"] != true => &v["error"],
        "turn/completed" if v["turn"]["status"] == "failed" => &v["turn"]["error"],
        _ => return false,
    };
    codex_usage_limit(error)
}

fn error_message(error: &Value) -> Option<String> {
    let message = error["message"].as_str().or_else(|| error.as_str()).filter(|s| !s.trim().is_empty());
    if codex_usage_limit(error) && !message.is_some_and(usage_limit_message) {
        return Some("subscription_limit".into());
    }
    message.map(str::to_owned)
}

fn codex_usage_limit(error: &Value) -> bool {
    match error["codexErrorInfo"].as_str().or_else(|| error["data"]["codexErrorInfo"].as_str()) {
        Some("usageLimitExceeded") => true,
        None => error["code"] == "usage_limit_exceeded" || error["data"]["code"] == "usage_limit_exceeded"
            || error["codexErrorInfo"].is_null() && error["data"]["codexErrorInfo"].is_null() && usage_limit_error(error),
        _ => false,
    }
}

fn resolve_child_link(m: &HarnessManager, p: &Pipe, thread: &str) -> Option<ChildLink> {
    let threads = m.threads();
    let belongs = |id: &str| threads.get(id).is_some_and(|r| r.generation == p.generation);
    let alias_of = |native: &str| -> Option<String> {
        lock(&p.codex_aliases).iter().find(|(_, n)| n.as_str() == native).map(|(id, _)| id.clone())
    };
    let children = lock(&m.inner.codex.child_threads);
    let first = children.get(thread)?;
    let mut parent_item_id = first.parent_item_id.clone();
    let mut parent_turn_id = first.parent_turn_id.clone();
    let mut cur = first.parent_thread.as_str();
    for _ in 0..16 {
        if belongs(cur) {
            return Some(ChildLink { parent_thread: cur.to_owned(), parent_item_id, parent_turn_id });
        }
        if let Some(public) = alias_of(cur) && belongs(&public) {
            return Some(ChildLink { parent_thread: public, parent_item_id, parent_turn_id });
        }
        let next = children.get(cur)?;
        if parent_item_id.is_none() { parent_item_id = next.parent_item_id.clone(); }
        if parent_turn_id.is_none() { parent_turn_id = next.parent_turn_id.clone(); }
        cur = next.parent_thread.as_str();
    }
    None
}

/// The chat on `p` that a Codex thread belongs to: its own, or the one whose subagent it is.
fn owning_thread(m: &HarnessManager, p: &Pipe, thread: &str) -> Option<String> {
    if m.belongs(thread, p) { return Some(thread.to_owned()); }
    if let Some(alias) = lock(&p.codex_aliases).iter().find(|(_, native)| native.as_str() == thread).map(|(id, _)| id.clone())
        && m.belongs(&alias, p)
    {
        return Some(alias);
    }
    resolve_child_link(m, p, thread).map(|l| l.parent_thread)
}
fn note_child_link(m: &HarnessManager, child: &str, mut link: ChildLink) {
    if child.is_empty() || child == link.parent_thread { return; }
    let threads = m.threads();
    let mut children = lock(&m.inner.codex.child_threads);
    if let Some(prev) = children.get(child) && prev.parent_thread == link.parent_thread {
        if link.parent_item_id.is_none() { link.parent_item_id = prev.parent_item_id.clone(); }
        if link.parent_turn_id.is_none() { link.parent_turn_id = prev.parent_turn_id.clone(); }
    }
    if children.len() >= MAX_CHILD_THREADS && !children.contains_key(child) {
        children.retain(|_, existing| threads.contains_key(&existing.parent_thread));
        if children.len() >= MAX_CHILD_THREADS && let Some(any) = children.keys().next().cloned() {
            children.remove(&any);
        }
    }
    children.insert(child.to_owned(), link);
}
#[cfg(test)]
fn note_child(m: &HarnessManager, child: &str, parent: &str) {
    note_child_link(m, child, ChildLink { parent_thread: parent.to_owned(), parent_item_id: None, parent_turn_id: None });
}
/// Remembers the subagent threads an item of thread `id` names. That thread may be a subagent itself.
fn note_children(m: &HarnessManager, p: &Pipe, id: &str, turn: Option<&str>, item: &Value) {
    if !matches!(item["type"].as_str(), Some("collabAgentToolCall" | "subAgentActivity")) {
        return;
    }
    let mut children: Vec<String> = Vec::new();
    let mut push = |cid: &str| {
        let cid = cid.trim();
        if !cid.is_empty() && !children.iter().any(|c| c == cid) {
            children.push(cid.to_owned());
        }
    };
    for v in array(&item["receiverThreadIds"]) {
        if let Some(s) = v.as_str() { push(s); }
    }
    for key in ["receiverThreadId", "receiver_thread_id", "newThreadId", "new_thread_id", "agentThreadId", "agent_thread_id"] {
        if let Some(s) = item[key].as_str() { push(s); }
    }
    if let Some(states) = item["agentsStates"].as_object().or_else(|| item["agents_states"].as_object()) {
        for k in states.keys() { push(k); }
    }
    if children.is_empty() { return; }

    let raw_item_id = string(item, "id").filter(|s| !s.is_empty());
    let direct_owner = if m.belongs(id, p) {
        Some(id.to_owned())
    } else {
        lock(&p.codex_aliases)
            .iter()
            .find(|(_, native)| native.as_str() == id)
            .map(|(public, _)| public.clone())
            .filter(|public| m.belongs(public, p))
    };
    let (parent_thread, parent_item_id, parent_turn_id) = if let Some(owner) = direct_owner {
        let turn_id = turn.map(str::to_owned).or_else(|| {
            m.threads().get(&owner).and_then(|r| r.state.snapshot.thread.active_turn_id.clone())
        });
        (owner, raw_item_id, turn_id)
    } else if let Some(via) = resolve_child_link(m, p, id) {
        let item_id = raw_item_id.map(|raw| format!("sub:{id}:{raw}")).or(via.parent_item_id);
        let turn_id = via.parent_turn_id.or_else(|| {
            m.threads().get(&via.parent_thread).and_then(|r| r.state.snapshot.thread.active_turn_id.clone())
        });
        (via.parent_thread, item_id, turn_id)
    } else {
        return;
    };

    for child in &children {
        note_child_link(
            m,
            child,
            ChildLink {
                parent_thread: parent_thread.clone(),
                parent_item_id: parent_item_id.clone(),
                parent_turn_id: parent_turn_id.clone(),
            },
        );
        if let Some(ref collab_id) = parent_item_id {
            let placeholder = format!("codex-sub:{child}");
            let early: Vec<(Option<String>, ChatItem)> = m
                .threads()
                .get(&parent_thread)
                .map(|r| {
                    r.state
                        .snapshot
                        .items
                        .iter()
                        .filter(|i| i.parent_tool_use_id.as_deref() == Some(placeholder.as_str()))
                        .map(|i| {
                            let mut updated = i.clone();
                            updated.parent_tool_use_id = Some(collab_id.clone());
                            if updated.turn_id.is_none() {
                                updated.turn_id = parent_turn_id.clone();
                            }
                            let ev_turn = updated.turn_id.clone();
                            (ev_turn, updated)
                        })
                        .collect()
                })
                .unwrap_or_default();
            for (ev_turn, item) in early {
                m.publish_event(&parent_thread, ev_turn.as_deref(), Payload::ItemUpserted { item });
            }
        }
    }
}

fn stamp_child_item(item: &mut ChatItem, child_id: &str, parent_tool_use_id: Option<String>) {
    item.parent_tool_use_id = parent_tool_use_id;
    if !item.metadata.is_object() {
        item.metadata = json!({});
    }
    item.metadata["agent_id"] = json!(child_id);
}

fn forward_child_notify(m: &HarnessManager, id: &str, link: ChildLink, method: &str, v: &Value) {
    if matches!(
        method,
        "turn/started" | "turn/completed" | "thread/status/changed" | "thread/closed" | "serverRequest/resolved"
    ) {
        return;
    }
    let parent_thread = link.parent_thread;
    let parent_turn = link.parent_turn_id.or_else(|| {
        m.threads().get(&parent_thread).and_then(|r| r.state.snapshot.thread.active_turn_id.clone())
    });
    let parent_tool_use_id = link.parent_item_id.or_else(|| Some(format!("codex-sub:{id}")));

    match method {
        "item/started" | "item/completed" => {
            if v["item"]["type"].as_str() == Some("userMessage") {
                return;
            }
            let Some(mut item) = native_item(&v["item"], parent_turn.as_deref()) else { return };
            item.id = format!("sub:{id}:{}", item.id);
            item.status.get_or_insert_with(|| {
                if method == "item/started" { "inProgress" } else { "completed" }.into()
            });
            stamp_child_item(&mut item, id, parent_tool_use_id);
            let turn_ref = parent_turn.as_deref();
            m.publish(&parent_thread, turn_ref, |r| {
                if item.text.is_empty()
                    && let Some(prev) = r.state.snapshot.items.iter().rev().find(|i| i.id == item.id)
                    && !prev.text.is_empty()
                {
                    item.text.clone_from(&prev.text);
                }
                Some(Payload::ItemUpserted { item })
            });
        }
        "item/agentMessage/delta"
        | "item/plan/delta"
        | "item/reasoning/summaryTextDelta"
        | "item/reasoning/textDelta"
        | "item/commandExecution/outputDelta" => {
            let (Some(raw_id), Some(delta)) = (string(v, "itemId"), string(v, "delta")) else { return };
            let item_id = format!("sub:{id}:{raw_id}");
            let (kind, role) = match method {
                "item/plan/delta" => (ChatItemKind::Plan, ChatRole::Assistant),
                "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                    (ChatItemKind::Reasoning, ChatRole::Assistant)
                }
                "item/commandExecution/outputDelta" => (ChatItemKind::Command, ChatRole::Tool),
                _ => (ChatItemKind::Message, ChatRole::Assistant),
            };
            let turn_ref = parent_turn.as_deref();
            m.publish(&parent_thread, turn_ref, |r| {
                if r.state.snapshot.items.iter().rev().any(|i| i.id == item_id) {
                    Some(match method {
                        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                            Payload::ReasoningDelta { item_id, delta }
                        }
                        "item/commandExecution/outputDelta" => Payload::CommandOutputDelta { item_id, delta },
                        _ => Payload::TextDelta { item_id, delta },
                    })
                } else {
                    let mut i = item(item_id, turn_ref, kind, json!({"agent_id": id}));
                    i.role = role;
                    i.status = Some("inProgress".into());
                    i.text = delta;
                    i.parent_tool_use_id = parent_tool_use_id;
                    Some(Payload::ItemUpserted { item: i })
                }
            });
        }
        "item/reasoning/summaryPartAdded" => {
            let Some(raw_id) = string(v, "itemId") else { return };
            let item_id = format!("sub:{id}:{raw_id}");
            m.publish(&parent_thread, parent_turn.as_deref(), |r| {
                let ok = r
                    .state
                    .snapshot
                    .items
                    .iter()
                    .rev()
                    .find(|i| i.id == item_id)
                    .is_some_and(|i| !i.text.is_empty() && !i.text.ends_with("\n\n"));
                ok.then(|| Payload::ReasoningDelta { item_id, delta: "\n\n".into() })
            });
        }
        "item/fileChange/patchUpdated" => {
            let Some(raw_id) = string(v, "itemId") else { return };
            let item_id = format!("sub:{id}:{raw_id}");
            let diff = changes(&v["changes"]);
            let turn_ref = parent_turn.as_deref();
            m.publish(&parent_thread, turn_ref, |r| {
                let mut i = r
                    .state
                    .snapshot
                    .items
                    .iter()
                    .rev()
                    .find(|i| i.id == item_id)
                    .cloned()
                    .unwrap_or_else(|| {
                        let mut fresh = item(item_id, turn_ref, ChatItemKind::FileChange, json!({"type": "fileChange"}));
                        fresh.role = ChatRole::Tool;
                        fresh.status = Some("inProgress".into());
                        fresh
                    });
                i.diff = Some(diff);
                stamp_child_item(&mut i, id, parent_tool_use_id);
                i.metadata["changes"] = v["changes"].clone();
                if i.turn_id.is_none() {
                    i.turn_id = parent_turn.clone();
                }
                Some(Payload::ItemUpserted { item: i })
            });
        }
        "item/mcpToolCall/progress" => {
            let (Some(raw_id), Some(msg)) = (string(v, "itemId"), string(v, "message").filter(|s| !s.trim().is_empty())) else {
                return;
            };
            let item_id = format!("sub:{id}:{raw_id}");
            let turn_ref = parent_turn.as_deref();
            m.publish(&parent_thread, turn_ref, |r| {
                let mut i = r
                    .state
                    .snapshot
                    .items
                    .iter()
                    .rev()
                    .find(|i| i.id == item_id)
                    .cloned()
                    .unwrap_or_else(|| {
                        let mut fresh = item(item_id, turn_ref, ChatItemKind::ToolCall, json!({"type": "mcpToolCall"}));
                        fresh.role = ChatRole::Tool;
                        fresh.status = Some("inProgress".into());
                        fresh
                    });
                if !i.text.is_empty() && !i.text.ends_with('\n') {
                    i.text.push('\n');
                }
                i.text.push_str(&msg);
                stamp_child_item(&mut i, id, parent_tool_use_id);
                if i.turn_id.is_none() {
                    i.turn_id = parent_turn.clone();
                }
                Some(Payload::ItemUpserted { item: i })
            });
        }
        _ => {}
    }
}

fn notify(m: &HarnessManager, p: &Arc<Pipe>, method: &str, v: &Value) {
    if method == "account/rateLimits/updated" {
        let limits = &v["rateLimits"];
        let scope = limits["limitId"].as_str().unwrap_or("codex");
        if !matches!(scope, "codex" | "codex_spark" | "codex-spark") { return; }
        let windows = [&limits["primary"], &limits["secondary"]];
        let used = windows.iter().filter_map(|w| w["usedPercent"].as_f64()).max_by(f64::total_cmp);
        if used.is_some_and(|n| n >= 100.0) || matches!(limits["rateLimitReachedType"].as_str(), Some("rate_limit_reached"
            | "workspace_owner_usage_limit_reached" | "workspace_member_usage_limit_reached" | "workspace_owner_credits_depleted" | "workspace_member_credits_depleted")) {
            let reset = windows.into_iter().filter(|w| w["usedPercent"].as_f64().is_some_and(|n| n >= 100.0)).filter_map(limit_reset).max();
            p.report_login_meter(None, Some(scope), reset);
        } else if let Some(used) = used.filter(|n| *n >= 0.0) {
            p.report_login_meter(Some(100.0 - used), Some(scope), None);
        }
        return;
    }
    if method == "thread/goal/updated" {
        if v["goal"]["status"] == "usageLimited" {
            p.report_login_meter(None, v["threadId"].as_str().and_then(|id| m.thread_model(id)).as_deref(), None);
        }
        return;
    }
    if method == "thread/started" {
        let (thread, sub, sub_snake) = (
            &v["thread"],
            &v["thread"]["source"]["subAgent"],
            &v["thread"]["source"]["sub_agent"],
        );
        let parent = [
            &sub["parentThreadId"],
            &sub["parent_thread_id"],
            &sub["threadSpawn"]["parentThreadId"],
            &sub["threadSpawn"]["parent_thread_id"],
            &sub["thread_spawn"]["parent_thread_id"],
            &sub["thread_spawn"]["parentThreadId"],
            &sub_snake["parentThreadId"],
            &sub_snake["parent_thread_id"],
            &sub_snake["threadSpawn"]["parentThreadId"],
            &sub_snake["threadSpawn"]["parent_thread_id"],
            &sub_snake["thread_spawn"]["parent_thread_id"],
            &sub_snake["thread_spawn"]["parentThreadId"],
            &thread["parentThreadId"],
            &thread["parent_thread_id"],
            &v["parentThreadId"],
            &v["parent_thread_id"],
        ]
        .into_iter()
        .find_map(Value::as_str)
        .filter(|s| !s.is_empty());
        if let Some(child) = thread["id"].as_str()
            && !child.is_empty()
            && let Some(raw_parent) = parent
        {
            let link = if let Some(via) = (!m.belongs(raw_parent, p)).then(|| resolve_child_link(m, p, raw_parent)).flatten() {
                let turn_id = via.parent_turn_id.or_else(|| {
                    m.threads().get(&via.parent_thread).and_then(|r| r.state.snapshot.thread.active_turn_id.clone())
                });
                Some(ChildLink {
                    parent_thread: via.parent_thread,
                    parent_item_id: via.parent_item_id,
                    parent_turn_id: turn_id,
                })
            } else if let Some(owner) = owning_thread(m, p, raw_parent) {
                let wire_turn = [
                    &sub["threadSpawn"]["parentTurnId"],
                    &sub["threadSpawn"]["parent_turn_id"],
                    &sub["thread_spawn"]["parent_turn_id"],
                    &sub["thread_spawn"]["parentTurnId"],
                    &sub["parentTurnId"],
                    &sub["parent_turn_id"],
                    &sub_snake["threadSpawn"]["parentTurnId"],
                    &sub_snake["threadSpawn"]["parent_turn_id"],
                    &sub_snake["thread_spawn"]["parent_turn_id"],
                    &sub_snake["thread_spawn"]["parentTurnId"],
                    &sub_snake["parentTurnId"],
                    &sub_snake["parent_turn_id"],
                    &thread["parentTurnId"],
                    &thread["parent_turn_id"],
                    &v["parentTurnId"],
                    &v["parent_turn_id"],
                ]
                .into_iter()
                .find_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
                let turn_id = wire_turn.or_else(|| {
                    m.threads().get(&owner).and_then(|r| r.state.snapshot.thread.active_turn_id.clone())
                });
                Some(ChildLink {
                    parent_thread: owner,
                    parent_item_id: None,
                    parent_turn_id: turn_id,
                })
            } else {
                None
            };
            if let Some(link) = link {
                note_child_link(m, child, link);
            }
        }
    }
    let Some(id) = v["threadId"].as_str() else {
        if let Some(text) = warning_text(method, v) {
            let served: Vec<String> = m.threads().iter().filter(|(_, r)| r.generation == p.generation).map(|(id, _)| id.clone()).collect();
            for id in served { apply_inner(m, &id, None, Update::Event(Payload::ItemUpserted { item: notice(None, "warning", text.clone(), v) }), None); }
        }
        return;
    };
    let turn = v["turnId"].as_str().or_else(|| v["turn"]["id"].as_str());
    if matches!(method, "item/started" | "item/completed") { note_children(m, p, id, turn, &v["item"]); }
    let limited = login_limit_reached(method, v);
    if limited { p.report_login_meter(None, m.thread_model(id).as_deref(), None); }
    let (was_retrying, settling, settled) = {
        let threads = m.threads();
        let Some(r) = threads.get(id).filter(|r| r.generation == p.generation) else {
            drop(threads);
            if method == "serverRequest/resolved" && let Some(parent) = owning_thread(m, p, id) {
                m.cancel_native(p, &v["requestId"], Some(&parent));
                stop_if_retired(m, p);
            }
            if method == "turn/started" { lock(&p.native_work).insert(id.to_owned()); }
            if matches!(method, "turn/completed" | "thread/closed") || method == "thread/status/changed"
                && matches!(v["status"]["type"].as_str(), Some("idle" | "notLoaded" | "systemError")) {
                lock(&p.native_work).remove(id);
                stop_if_retired(m, p);
            }
            if let Some(link) = resolve_child_link(m, p, id) {
                forward_child_notify(m, id, link, method, v);
            }
            return;
        };
        (is_retrying(&r.state.snapshot.thread.last_error), r.codex_settling.is_some(), turn.is_some_and(|t| r.codex_settled.iter().any(|s| s == t)))
    };
    if method == "serverRequest/resolved" {
        m.cancel_native(p, &v["requestId"], Some(id));
        stop_if_retired(m, p);
        return;
    }
    if method == "turn/started" && let Some(t) = turn && let Some(r) = m.threads_mut().get_mut(id) {
        r.codex_settled.retain(|s| s != t);
    }
    if settled && method != "turn/started" {
        if method == "turn/completed" { stop_if_retired(m, p); }
        return;
    }
    let Some(upd) = update(method, v, turn, &ThreadLookup(m, id)) else { return };
    let stopped = matches!(upd, Update::SystemError | Update::NotLoaded | Update::Idle);
    let ends = stopped || matches!(upd, Update::Event(Payload::Error { .. }));
    if settling && let Some(r) = m.threads_mut().get_mut(id) {
        let resumed = matches!(upd, Update::Active | Update::Retrying(_) | Update::Event(Payload::TurnStarted { .. }));
        let output = method == "item/started" || matches!(upd, Update::Event(Payload::TextDelta { .. } | Payload::ReasoningDelta { .. } | Payload::CommandOutputDelta { .. }));
        match &mut r.codex_settling {
            Some(s) if output && s.stopped => s.due = Instant::now() + SETTLE_GRACE,
            s if output || resumed => *s = None,
            _ => {}
        }
    }
    if limited || matches!(&upd, Update::Event(Payload::TurnCompleted { status, .. }) if status == "failed") {
        m.recover_codex_prompt(id, turn);
    }
    apply_inner(m, id, turn, upd, Some(was_retrying));
    if ends {
        let active = m.threads().get(id).and_then(|r| r.state.snapshot.thread.active_turn_id.clone());
        if let Some(active) = active.filter(|a| turn.is_none_or(|t| t == a)) { settle_after_grace(m, p, id, active, stopped); }
    }
    if method == "turn/completed" { stop_if_retired(m, p); }
}
fn legacy_file_changes_diff(changes_map: &Value) -> Option<String> {
    let obj = changes_map.as_object()?;
    let mut out = String::new();
    for (path, change) in obj {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        match change["type"].as_str() {
            Some("update") => {
                if let Some(diff) = change["unified_diff"].as_str() {
                    if !diff.starts_with("--- ") && !diff.starts_with("diff --git ") {
                        let _ = writeln!(out, "--- a/{path}\n+++ b/{path}");
                    }
                    out.push_str(diff);
                }
            }
            Some("add") => {
                if let Some(content) = change["content"].as_str() { push_whole_file(&mut out, path, content, true); }
            }
            Some("delete") => {
                if let Some(content) = change["content"].as_str() { push_whole_file(&mut out, path, content, false); }
            }
            _ => {}
        }
    }
    (!out.trim().is_empty()).then_some(out)
}

/// One question for each field of the form an MCP server asks to fill in.
fn form_questions(fields: &Value) -> Vec<UserInputQuestion> {
    fields.as_object().into_iter().flatten().map(|(key, field)| {
        let text = |k: &str| string(field, k).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| key.clone());
        let several = field["type"] == "array";
        let labels: Vec<&str> = if field["type"] == "boolean" { vec!["true", "false"] } else {
            array(if several { &field["items"]["enum"] } else { &field["enum"] }).filter_map(Value::as_str).collect()
        };
        UserInputQuestion {
            id: key.clone(), header: text("title"), question: text("description"), is_secret: false, multi_select: several,
            options: labels.into_iter().map(|l| UserInputOption { label: l.into(), description: None }).collect(),
        }
    }).collect()
}
/// The answers in the types the form's schema asks for. One that does not fit its type is passed on as written, for the
/// server to refuse, and an unanswered field is left out.
fn form_content(fields: &Value, answers: &std::collections::BTreeMap<String, Vec<String>>) -> Value {
    let mut content = json!({});
    for (key, field) in fields.as_object().into_iter().flatten() {
        let Some(given) = answers.get(key) else { continue };
        let Some(first) = given.iter().find(|s| !s.trim().is_empty()) else { continue };
        let typed = match field["type"].as_str() {
            Some("boolean") => first.trim().parse::<bool>().ok().map(Value::from),
            Some("integer") => first.trim().parse::<i64>().ok().map(Value::from),
            Some("number") => serde_json::from_str::<serde_json::Number>(first.trim()).ok().map(Value::Number),
            Some("array") => Some(json!(given)),
            _ => None,
        };
        content[key.as_str()] = typed.unwrap_or_else(|| json!(first));
    }
    content
}

fn amendment_tokens(v: &Value) -> Vec<&str> {
    match v {
        Value::Array(arr) => arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).collect(),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() { Vec::new() } else { vec![trimmed] }
        }
        Value::Object(obj) => [
            "execpolicy_amendment",
            "execpolicyAmendment",
            "command",
            "prefix",
            "tokens",
            "argv",
            "rule",
        ]
        .into_iter()
        .filter_map(|k| obj.get(k))
        .map(amendment_tokens)
        .find(|t| !t.is_empty())
        .unwrap_or_default(),
        _ => Vec::new(),
    }
}
fn execpolicy_label(wire: &Value, proposed: Option<&Value>) -> String {
    let mut tokens = amendment_tokens(&wire["acceptWithExecpolicyAmendment"]);
    if tokens.is_empty() && let Some(p) = proposed {
        tokens = amendment_tokens(p);
    }
    if tokens.is_empty() {
        "Always allow command".into()
    } else {
        let prefix = clip(&tokens.join(" "), 60);
        format!("Always allow `{prefix}`")
    }
}

fn approval(m: &HarnessManager, p: &Arc<Pipe>, rpc_id: &Value, method: &str, v: &Value) {
    let legacy_review = matches!(method, "execCommandApproval" | "applyPatchApproval");
    let kind = match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => ApprovalKind::CommandExecution,
        "item/fileChange/requestApproval" | "applyPatchApproval" => ApprovalKind::FileChange,
        "item/permissions/requestApproval" => ApprovalKind::Permissions,
        "item/tool/requestUserInput" => ApprovalKind::UserInput,
        "mcpServer/elicitation/request" => ApprovalKind::McpElicitation,
        _ => {
            let (reply, p) = (json!({"id":rpc_id,"error":{"code":-32601,"message":"Unsupported request"}}), p.clone());
            tokio::spawn(async move { let _ = p.send(reply).await; });
            return;
        }
    };
    let asking = v["threadId"].as_str().or_else(|| v["conversationId"].as_str()).unwrap_or_default();
    // A subagent asks under its own thread and turn, which no chat shows. Its parent's chat asks instead.
    let parent = if m.threads().contains_key(asking) { None } else { owning_thread(m, p, asking) };
    let thread = parent.as_deref().unwrap_or(asking);
    let turn = if parent.is_none() { string(v, "turnId") } else {
        m.threads().get(thread).and_then(|r| r.state.snapshot.thread.active_turn_id.clone())
    };
    let mut a = request(thread, turn, Provider::Codex, kind, method);
    if v["suppressAlwaysAllowRule"].as_bool() == Some(true) || v["suppress_always_allow_rule"].as_bool() == Some(true) {
        a.suppress_always_allow_rule = true;
    }
    let command = string(v, "command").or_else(|| {
        v["command"]
            .as_array()
            .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
    });
    (a.description, a.item_id, a.command, a.cwd) = (
        string(v, "reason"),
        string(v, "itemId").or_else(|| string(v, "callId")),
        command,
        string(v, "cwd"),
    );
    if kind == ApprovalKind::FileChange {
        let sub_item_id = parent
            .as_ref()
            .and_then(|_| a.item_id.as_deref().map(|raw| format!("sub:{asking}:{raw}")));
        a.diff = m
            .threads()
            .get(thread)
            .and_then(|r| {
                r.state
                    .snapshot
                    .items
                    .iter()
                    .rev()
                    .find(|i| Some(&i.id) == a.item_id.as_ref() || Some(&i.id) == sub_item_id.as_ref())
                    .and_then(|i| i.diff.clone())
            })
            .or_else(|| legacy_file_changes_diff(&v["fileChanges"]));
    }
    if v["kind"] == "humanCommand" { a.options.retain(|o| o.id != "accept_session"); }
    let mut execpolicy_wire: Option<Value> = None;
    if kind == ApprovalKind::CommandExecution && !legacy_review {
        let available = v.get("availableDecisions").and_then(Value::as_array);
        let proposed = v.get("proposedExecpolicyAmendment").filter(|x| !x.is_null());
        execpolicy_wire = match available {
            Some(list) => list
                .iter()
                .find(|e| e.as_object().is_some_and(|o| o.contains_key("acceptWithExecpolicyAmendment")))
                .cloned(),
            None => proposed
                .filter(|amend| {
                    amend.as_array().is_some_and(|arr| !arr.is_empty())
                        || amend.as_object().is_some_and(|obj| !obj.is_empty())
                })
                .map(|amend| json!({"acceptWithExecpolicyAmendment": {"execpolicy_amendment": amend}})),
        };
        if let Some(list) = available && !list.is_empty() {
            a.options.retain(|o| {
                list.iter().any(|entry| {
                    matches!(
                        (o.id.as_str(), entry.as_str()),
                        ("accept", Some("accept"))
                            | ("accept_session", Some("acceptForSession" | "accept_session"))
                            | ("decline", Some("decline"))
                            | ("cancel", Some("cancel"))
                    )
                })
            });
        }
        if let Some(ref wire) = execpolicy_wire && !a.suppress_always_allow_rule {
            let label = execpolicy_label(wire, proposed);
            let pos = a
                .options
                .iter()
                .position(|o| matches!(o.id.as_str(), "decline" | "cancel"))
                .unwrap_or(a.options.len());
            a.options.insert(
                pos,
                ApprovalOption {
                    id: "accept_execpolicy".into(),
                    label,
                    style: "secondary".into(),
                },
            );
        }
        if a.options.is_empty() {
            a.options.push(ApprovalOption { id: "decline".into(), label: "decline".into(), style: "secondary".into() });
        }
    }
    match kind {
        ApprovalKind::Permissions => a.tool_input = v.get("permissions").cloned(),
        ApprovalKind::CommandExecution => a.tool_input = Some(v.clone()),
        ApprovalKind::McpElicitation => {
            a.tool_name = string(v, "serverName");
            a.description = Some(["message", "url"].iter().filter_map(|k| v[k].as_str()).collect::<Vec<_>>().join("\n")).filter(|s| !s.is_empty());
        }
        _ => {}
    }
    let fields = if kind == ApprovalKind::McpElicitation { v["requestedSchema"]["properties"].clone() } else { Value::Null };
    a.questions = if fields.is_object() { form_questions(&fields) } else {
        array(&v["questions"]).filter_map(|q| Some(UserInputQuestion {
            id: string(q, "id")?, header: string(q, "header")?, question: string(q, "question")?,
            multi_select: false, is_secret: q["isSecret"].as_bool().unwrap_or(false),
            options: serde_json::from_value(q["options"].clone()).unwrap_or_default(),
        })).collect()
    };
    let (permissions, id, auto_res) = (v["permissions"].clone(), rpc_id.clone(), v["autoResolutionMs"].as_u64().map(Duration::from_millis));
    m.approval(p, id.clone(), a, auto_res.unwrap_or(Duration::MAX), move |d| {
        if d.as_ref().is_some_and(|r| r.decision == "accept_execpolicy")
            && let Some(wire) = execpolicy_wire.clone()
        {
            return json!({"id":id,"result":{"decision":wire}});
        }
        let decision = match d.as_ref().map(|r| r.decision.as_str()) {
            Some("accept") => "accept",
            Some("accept_session") => "acceptForSession",
            Some("cancel") => "cancel",
            Some(TIMEOUT_DECISION) if auto_res.is_none() => "cancel",
            _ => "decline",
        };
        let accept = matches!(decision, "accept" | "acceptForSession");
        let result = match kind {
            ApprovalKind::Permissions => {
                let grant = if accept && permissions.is_object() { d.and_then(|r| r.updated_input).unwrap_or(permissions) } else { json!({}) };
                let mut res = json!({"permissions":grant});
                if decision == "acceptForSession" { res["scope"] = json!("session"); }
                res
            }
            ApprovalKind::UserInput => {
                let mut answers = json!({});
                if accept && let Some(map) = d.and_then(|r| r.answers) {
                    for (k, val) in map { answers[k] = json!({"answers":val}); }
                }
                json!({"answers":answers})
            }
            ApprovalKind::McpElicitation => {
                let mut res = json!({"action":decision});
                if accept {
                    let filled = |r: ApprovalResolution| {
                        let answers = r.answers.filter(|_| fields.is_object());
                        r.updated_input.or_else(|| Some(form_content(&fields, &answers?)))
                    };
                    res["content"] = d.and_then(filled).unwrap_or(Value::Null);
                }
                res
            }
            _ if legacy_review => {
                let review = match decision {
                    "accept" => "approved",
                    "acceptForSession" => "approved_for_session",
                    "cancel" => "abort",
                    _ => "denied",
                };
                json!({"decision":review})
            }
            _ => json!({"decision":decision}),
        };
        json!({"id":id,"result":result})
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FnLookup<F>(F);
    impl<F: Fn(&str) -> Option<ChatItem>> Lookup for FnLookup<F> {
        fn with<R>(&self, id: &str, f: impl FnOnce(Option<&ChatItem>) -> R) -> R { f((self.0)(id).as_ref()) }
    }
    fn none(_: &str) -> Option<ChatItem> { None }
    fn upd(method: &str, v: &Value, turn: Option<&str>, existing: impl Fn(&str) -> Option<ChatItem>) -> Option<Update> {
        update(method, v, turn, &FnLookup(existing))
    }
    fn event(method: &str, v: Value, existing: impl Fn(&str) -> Option<ChatItem>) -> Payload {
        match upd(method, &v, Some("turn"), existing) { Some(Update::Event(p)) => p, other => panic!("{method} gave {other:?}") }
    }
    fn upserted(method: &str, v: Value, existing: impl Fn(&str) -> Option<ChatItem>) -> ChatItem {
        match event(method, v, existing) { Payload::ItemUpserted { item } => item, other => panic!("{method} gave {other:?}") }
    }
    fn apply(m: &HarnessManager, id: &str, turn: Option<&str>, u: Update) { apply_inner(m, id, turn, u, None); }
    fn open_thread(m: &HarnessManager, settings: CodexSettings) -> String {
        let id = uid();
        m.insert(HarnessThreadSummary {
            thread_id: id.clone(), native_resume_id: Some(id.clone()), provider: Provider::Codex,
            title: Provider::Codex.display_name().into(), cwd: None, status: ThreadRunStatus::Idle,
            active_turn_id: None, settings: ProviderSettings::Codex(settings), pending_approval_count: 0,
            epoch: m.inner.epoch.clone(), last_seq: 0, last_completed_seq: None, last_completed_turn_id: None, updated_at: now(),
            model: None, last_error: None, remote_shared: true, api_credit_route: None, parent_thread_id: None,
            interrupted_reason: None, native_synced_at: None, native_synced_message_count: None,
            detached_from_native: false, cli_sessions: vec![], checkout_root: None,
        }, String::new()).unwrap();
        id
    }
    fn manager() -> HarnessManager { HarnessManager::with_binaries("no-codex", "no-claude", "no-agy") }
    async fn probe(m: &HarnessManager) -> ProviderCapabilities { probe_with(m, true).await }
    /// Mirrors `refresh_capabilities`: retire a stale app-server exclusively, then probe under a read guard.
    async fn probe_with(m: &HarnessManager, force: bool) -> ProviderCapabilities {
        m.inner.codex.retire_if_updated(m).await;
        let _guard = m.inner.codex.lifecycle.read().await;
        m.inner.codex.probe_with_force(m, force).await
    }

    #[tokio::test]
    async fn an_updated_codex_binary_retires_the_idle_app_server_on_probe() {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::env::temp_dir().join(format!("nocap-codex-{}", uid()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let install = |model: &str| {
            let script = format!(r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"model/list"'*) printf '{{"id":%s,"result":{{"data":[{{"id":"{model}","model":"{model}","displayName":"{model}","isDefault":true}}]}}}}\n' "$id" ;;
    *) printf '{{"id":%s,"result":{{}}}}\n' "$id" ;;
  esac
done
"#);
            let staged = dir.join(".codex.staged");
            std::fs::write(&staged, script).unwrap();
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::rename(&staged, dir.join("codex")).unwrap();
        };
        let ids = |cap: ProviderCapabilities| cap.models.into_iter().map(|m| m.id).collect::<Vec<_>>();
        install("gpt-fixture-old");
        let m = HarnessManager::with_binaries(dir.join("codex"), dir.join("no-claude"), dir.join("no-agy"));
        let codex = &m.inner.codex;
        assert_eq!(ids(probe(&m).await), ["gpt-fixture-old"]);
        let first = codex.connection(&m).await.unwrap();
        assert_eq!(ids(probe(&m).await), ["gpt-fixture-old"]);
        assert!(Arc::ptr_eq(&first, &codex.connection(&m).await.unwrap()), "an unchanged binary keeps its app-server");
        install("gpt-fixture-new-build");
        assert_eq!(ids(probe(&m).await), ["gpt-fixture-new-build"]);
        assert!(!first.alive(), "the stale app-server was retired");
        let second = codex.connection(&m).await.unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(ids(probe(&m).await), ["gpt-fixture-new-build"]);
        assert!(Arc::ptr_eq(&second, &codex.connection(&m).await.unwrap()));
        m.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `codex app-server` that logs each request to `wire` and answers with fixed replies, or not at all while there is
    /// a file `mute`.
    struct FakeCodex { dir: PathBuf, m: HarnessManager }
    impl FakeCodex {
        fn new() -> Self {
            use std::os::unix::fs::DirBuilderExt;
            let dir = std::env::temp_dir().join(format!("nocap-codex-{}", uid()));
            std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let levels = |of: &[&str]| of.iter().map(|e| json!({"reasoningEffort":e})).collect::<Vec<_>>();
            let models = json!({"data":[
                {"model":"m","isDefault":true,"defaultReasoningEffort":"medium","supportedReasoningEfforts":levels(&["low", "medium", "high"])},
                {"model":"plain","supportedReasoningEfforts":[]},
            ]});
            let body = format!(r#"#!/bin/sh
root=${{0%/*}}
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$root/wire"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  [ -f "$root/mute" ] && continue
  case "$line" in
    *'"model/list"'*) r='{models}' ;;
    *'"thread/start"'*)
      if [ -f "$root/defaults" ]; then
        IFS= read -r fields < "$root/defaults"
        printf '{{"id":%s,%s}}\n' "$id" "$fields"
        continue
      fi
      r='{{"model":"plain","thread":{{"id":"fresh"}}}}' ;;
    *'"thread/resume"'*)
      if [ -f "$root/resume-error" ]; then
        printf '{{"id":%s,"error":{{"message":"%s"}}}}\n' "$id" "$(cat "$root/resume-error")"
        continue
      fi
      r='{{"thread":{{"id":"native"}}}}' ;;
    *'"thread/fork"'*) r='{{"thread":{{"id":"side"}}}}' ;;
    *'"skills/list"'*)
      if [ -f "$root/skills" ]; then
        IFS= read -r r < "$root/skills"
      else
        r='{{}}'
      fi ;;
    *'"turn/start"'*)
      cat "$root/echo" 2>/dev/null
      [ -f "$root/refuse" ] && printf '{{"id":%s,"error":{{"codexErrorInfo":"usageLimitExceeded"}}}}\n' "$id" && continue
      r='{{"turn":{{"id":"started"}}}}' ;;
    *) r='{{}}' ;;
  esac
  printf '{{"id":%s,"result":%s}}\n' "$id" "$r"
done
"#);
            std::fs::write(dir.join("codex"), body).unwrap();
            std::fs::set_permissions(dir.join("codex"), std::fs::Permissions::from_mode(0o700)).unwrap();
            let m = HarnessManager::with_binaries(dir.join("codex"), dir.join("no-claude"), dir.join("no-agy")).with_workspace_home(dir.clone());
            Self { dir, m }
        }
        /// A thread bound to the live app-server.
        async fn thread(&self, settings: CodexSettings) -> (Arc<Pipe>, String) {
            let (p, id) = (self.m.inner.codex.connection(&self.m).await.unwrap(), open_thread(&self.m, settings));
            let mut threads = self.m.threads_mut();
            let r = threads.get_mut(&id).unwrap();
            (r.generation, r.ready) = (p.generation.clone(), true);
            drop(threads);
            (p, id)
        }
        fn sent(&self, method: &str) -> Vec<Value> {
            let wire = std::fs::read_to_string(self.dir.join("wire")).unwrap();
            wire.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).filter(|v| v["method"] == method).map(|v| v["params"].clone()).collect()
        }
        fn log_in(&self, account: &str, token: &str) {
            std::fs::create_dir_all(self.dir.join(".codex")).unwrap();
            let auth = json!({"tokens":{"account_id":account,"access_token":token,"refresh_token":token},"last_refresh":token});
            std::fs::write(self.dir.join(".codex/auth.json"), auth.to_string()).unwrap();
        }
        /// nocap started anew on the state its earlier runs saved. `m` saves nothing.
        fn restarted(&self) -> HarnessManager {
            HarnessManager::with_binaries(self.dir.join("codex"), self.dir.join("no-claude"), self.dir.join("no-agy"))
                .with_workspace_home(self.dir.clone()).with_persistence(self.dir.join("state/harness-threads.json"))
        }
        fn saved_models(&self) -> PathBuf { self.dir.join("state/codex-models-cache.json") }
        /// How many app-servers were started so far.
        fn spawned(&self) -> usize {
            std::fs::read_to_string(self.dir.join("wire")).unwrap_or_default().matches("\"initialize\"").count()
        }
        /// Whether a restarted nocap needs an app-server to list the models.
        async fn goes_live(&self, force: bool) -> bool {
            let (before, m) = (self.spawned(), self.restarted());
            let cap = probe_with(&m, force).await;
            m.shutdown().await;
            assert_eq!((cap.unavailable_reason, cap.models.len()), (None, 2));
            self.spawned() > before
        }
    }
    impl Drop for FakeCodex { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.dir); } }

    fn completions(events: &mut broadcast::Receiver<HarnessEvent>) -> Vec<(String, String, Option<String>)> {
        std::iter::from_fn(|| events.try_recv().ok()).filter_map(|e| match &e.payload {
            Payload::TurnCompleted { turn_id, status, error } => Some((turn_id.clone(), status.clone(), error.clone())),
            _ => None,
        }).collect()
    }

    #[tokio::test]
    async fn missing_rollout_recovers_completed_chat_once_and_keeps_the_same_row() {
        let f = FakeCodex::new();
        let id = open_thread(&f.m, Default::default());
        f.m.threads_mut().get_mut(&id).unwrap().ready = true;
        f.m.publish_event(&id, Some("old"), HarnessManager::steer_item("old", "previous request"));
        f.m.modify_summary(&id, |t| t.last_completed_seq = Some(1));
        let error = f.dir.join("resume-error");
        std::fs::write(&error, "rpc_timeout").unwrap();
        assert_eq!(f.m.send_turn(&id, "new request", None, "timeout").await.unwrap_err(), "rpc_timeout");
        assert!(f.sent("thread/start").is_empty());
        assert_eq!(f.m.native_id(&id).as_ref(), Some(&id));
        std::fs::write(error, format!("no rollout found for thread id {id}")).unwrap();
        f.m.send_turn(&id, "new request", None, "send").await.unwrap();
        assert_eq!(f.sent("thread/start").len(), 1);
        let sent = f.sent("turn/start");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["threadId"], "fresh");
        let text = sent[0]["input"][0]["text"].as_str().unwrap();
        assert!(text.contains("previous request") && text.ends_with("new request"));
        assert_eq!(f.m.summary(&id).unwrap().native_resume_id.as_deref(), Some("fresh"));
        assert_eq!(f.m.list_threads().len(), 1);
        assert!(f.m.threads()[&id].preamble.is_none());
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn switched_codex_keeps_its_native_route_while_steering() {
        let f = FakeCodex::new();
        let id = open_thread(&f.m, Default::default());
        f.m.threads_mut().get_mut(&id).unwrap().ready = true;
        f.m.modify_summary(&id, |t| {
            t.native_resume_id = Some("native".into());
            t.native_synced_at = Some("2026-01-01T00:00:00Z".into());
            t.native_synced_message_count = Some(1);
        });
        f.m.send_turn(&id, "first", None, "send").await.unwrap();
        for active in [true, false] {
            let disk = ObservedNativeSession {
                provider: Provider::Codex, id: "rollout".into(), resume_id: Some("native".into()),
                updated_at: Utc::now(), message_count: 6, active,
            };
            assert_eq!(f.m.reconcile_external_sessions(&[disk]).await, 0);
            assert!(f.m.running_native_session(Provider::Codex, "rollout", Some("native")));
        }
        assert!(!f.m.summary(&id).unwrap().detached_from_native);
        let reopen = f.m.create_thread(Provider::Codex, Some(f.dir.to_string_lossy().into_owned()),
            Some("native".into()), None, None, "reopen").await;
        assert_eq!(reopen.unwrap_err(), "thread_already_open");
        assert_eq!(f.sent("thread/resume").len(), 1);
        f.m.steer_turn(&id, "started", "more", "follow-up").await.unwrap();
        let sent = f.sent("turn/steer");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["threadId"], "native");
        assert_eq!(sent[0]["expectedTurnId"], "started");
        assert_eq!(f.sent("turn/start").len(), 1);
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn login_change_does_not_wait_for_goals_or_dispatch_work() {
        let f = FakeCodex::new();
        let (before, id) = f.thread(Default::default()).await;
        f.m.modify_summary(&id, |t| t.native_resume_id = Some("native".into()));
        let dispatch = f.m.inner.codex.lifecycle.read().await;
        let change = f.m.begin_login_change(Provider::Codex).await;
        timeout(Duration::from_secs(1), f.m.retire_provider_pipes(Provider::Codex)).await.unwrap();
        drop(dispatch);
        let during = timeout(Duration::from_secs(5), f.m.inner.codex.connection(&f.m)).await.unwrap().unwrap();
        change.done();
        assert!(during.old_login() && !before.alive());
        for method in ["thread/goal/get", "thread/queue/list", "turn/start"] {
            assert!(f.sent(method).is_empty());
        }
        f.m.send_turn(&id, "next", None, "send").await.unwrap();
        assert!(!during.alive() && f.sent("turn/start").len() == 1);
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn login_limit_checks_account_updates_and_final_turn_errors_without_replaying_a_turn() {
        let f = FakeCodex::new();
        let mut signals = watch_login_limits(&f.m);
        let (p, id) = f.thread(CodexSettings { model: Some("main".into()), ..Default::default() }).await;
        let send = |method: &str, v: Value| notify(&f.m, &p, method, &v);
        send("turn/started", json!({"threadId":id,"turn":{"id":"t"}}));
        let (_, side) = f.thread(CodexSettings { model: Some("spark".into()), ..Default::default() }).await;
        f.m.inner.codex.note_ephemeral(&side);
        send("turn/started", json!({"threadId":side,"turn":{"id":"s"}}));
        assert_eq!(f.m.login_model(Provider::Codex).as_deref(), Some("main"));
        f.m.close_thread(&side).await.unwrap();
        send("item/agentMessage/delta", json!({"threadId":id,"turnId":"t","itemId":"m","delta":"usage limit reached"}));
        send("error", json!({"threadId":id,"willRetry":true,"error":{"codexErrorInfo":"usageLimitExceeded"}}));
        send("account/rateLimits/updated", json!({"rateLimits":{"primary":{"usedPercent":99}}}));
        assert_eq!(signals.try_recv().unwrap(), (Provider::Codex, Some(1.0), None));
        for (update, reset) in [
            (json!({"primary":{"usedPercent":95,"resetsAt":1900000000},"secondary":{"usedPercent":100,"resetsAt":1800000000}}), Some(1800000000)),
            (json!({"rateLimitReachedType":"rate_limit_reached"}), None),
        ] {
            send("account/rateLimits/updated", json!({"rateLimits":update}));
            assert_eq!(signals.try_recv().unwrap(), (Provider::Codex, None, reset));
        }
        send("error", json!({"threadId":id,"turnId":"t","willRetry":false,"error":{"codexErrorInfo":"usageLimitExceeded"}}));
        assert_eq!(signals.try_recv().unwrap(), (Provider::Codex, None, None));
        send("turn/started", json!({"threadId":"child","turn":{"id":"child-turn"}}));
        send("account/rateLimits/updated", json!({"rateLimits":{"limitId":"reviews","primary":{"usedPercent":100}}}));
        assert!(signals.try_recv().is_err());
        send("thread/goal/updated", json!({"goal":{"status":"usageLimited"}}));
        assert_eq!(signals.try_recv().unwrap(), (Provider::Codex, None, None));
        let change = f.m.begin_login_change(Provider::Codex).await;
        f.m.retire_provider_pipes(Provider::Codex).await;
        change.done();
        assert_eq!(f.m.login_model(Provider::Codex), None);
        let ended = lock(&f.m.inner.children).remove(&p.generation);
        assert_eq!(f.m.login_model(Provider::Codex), None, "the old process has ended");
        lock(&f.m.inner.children).extend(ended.map(|p| (p.generation.clone(), p)));
        assert!(!f.m.threads()[&id].state.account_switched());
        f.m.login_verified(Provider::Codex);
        assert!(f.m.threads()[&id].state.account_switched());
        assert!(p.alive());
        send("turn/completed", json!({"threadId":id,"turn":{"id":"t","status":"failed","error":{"codexErrorInfo":"usageLimitExceeded","message":"limit"}}}));
        let snap = f.m.get_snapshot(&id).unwrap();
        assert_eq!(snap.thread.last_error.as_deref(), Some("subscription_limit"));
        assert!(snap.rate_limit.is_none() && !f.m.format_status_markdown(&id, &snap.thread, false).contains("account_switched"));
        assert!(signals.try_recv().is_err(), "retired login");
        assert!(p.alive());
        send("thread/status/changed", json!({"threadId":"child","status":{"type":"idle"}}));
        assert!(signals.try_recv().is_err() && !p.alive());
        assert!(f.sent("turn/start").is_empty());
        assert!(codex_usage_limit(&json!({"codexErrorInfo":null,"message":"usage limit reached"})));
        assert!(login_limit_reached("error", &json!({"error":{"codexErrorInfo":"usageLimitExceeded"}})));
        assert!(!login_limit_reached("error", &json!({"error":{"codexErrorInfo":"apiKeySpendLimitExceeded","message":"quota exceeded"}})));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn active_turn_stays_on_retired_pipe_until_completion_or_discard() {
        let f = FakeCodex::new();
        for discard in [false, true] {
            let (p, id) = f.thread(CodexSettings::default()).await;
            notify(&f.m, &p, "turn/started", &json!({"threadId":id,"turn":{"id":"running"}}));
            f.m.reset_codex_runtime().await;
            assert!(p.retired.load(Ordering::Acquire) && p.alive());
            assert_eq!(f.m.run_thread_command(&id, "/side", None).await.unwrap_err(), "turn_in_progress");
            f.m.run_thread_command(&id, "skills", None).await.unwrap();
            assert!(Arc::ptr_eq(&f.m.pipe(&id).unwrap(), &p));
            assert!(f.sent("thread/resume").is_empty() && f.sent("thread/fork").is_empty());
            let complete = || notify(&f.m, &p, "turn/completed", &json!({"threadId":id,"turn":{"id":"running","status":"completed"}}));
            if discard {
                f.m.close_thread(&id).await.unwrap();
            } else {
                complete();
                assert!(f.m.summary(&id).unwrap().active_turn_id.is_none());
            }
            assert!(!p.alive());
        }
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn a_request_of_an_mcp_server_says_who_asks_and_for_what() {
        let f = FakeCodex::new();
        let (p, id) = f.thread(Default::default()).await;
        approval(&f.m, &p, &json!(7), "mcpServer/elicitation/request", &json!({
            "threadId":id,"serverName":"calendar","mode":"url","message":"Sign in to go on","url":"https://example.com/in","elicitationId":"e",
        }));
        let a = &f.m.get_snapshot(&id).unwrap().pending_approvals[0];
        assert_eq!((a.tool_name.as_deref(), a.description.as_deref()), (Some("calendar"), Some("Sign in to go on\nhttps://example.com/in")));
        f.m.shutdown().await;
    }

    /// What nocap answered to the request `id`.
    async fn answer_to(f: &FakeCodex, id: i64) -> Value {
        for _ in 0..200 {
            let wire = std::fs::read_to_string(f.dir.join("wire")).unwrap_or_default();
            let sent = wire.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["id"] == id && v.get("result").is_some());
            if let Some(v) = sent { return v["result"].clone(); }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no answer to {id}");
    }

    #[tokio::test]
    async fn an_mcp_form_is_asked_as_questions_and_answered_in_its_types() {
        let f = FakeCodex::new();
        let (p, id) = f.thread(Default::default()).await;
        approval(&f.m, &p, &json!(701), "mcpServer/elicitation/request", &json!({
            "threadId":id,"serverName":"calendar","mode":"form","message":"Book it","requestedSchema":{"type":"object","properties":{
                "who":{"type":"string","title":"Name","description":"Who comes?"},
                "size":{"type":"string","enum":["small","large"]},
                "sure":{"type":"boolean"}, "seats":{"type":"integer"}, "price":{"type":"number"}, "note":{"type":"string"},
            }},
        }));
        let a = f.m.get_snapshot(&id).unwrap().pending_approvals[0].clone();
        let question = |key: &str| a.questions.iter().find(|q| q.id == key).unwrap();
        let labels = |key: &str| question(key).options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>();
        assert_eq!((a.questions.len(), question("who").header.as_str(), question("who").question.as_str()), (6, "Name", "Who comes?"));
        assert_eq!((question("size").header.as_str(), labels("size"), labels("sure"), labels("seats")), ("size", vec!["small", "large"], vec!["true", "false"], vec![]));
        let answers = [("who", "Alex"), ("size", "large"), ("sure", "true"), ("seats", "3"), ("price", "2.5"), ("note", " ")];
        f.m.resolve_approval(&a.approval_id, ApprovalResolution {
            decision: "accept".into(), revision: Some(a.revision), updated_input: None,
            answers: Some(answers.into_iter().map(|(k, v)| (k.to_owned(), vec![v.to_owned()])).collect()),
        }).unwrap();
        assert_eq!(answer_to(&f, 701).await, json!({"action":"accept","content":{"who":"Alex","size":"large","sure":true,"seats":3,"price":2.5}}));
        let odd = form_content(&json!({"n":{"type":"integer"},"tags":{"type":"array"}}), &[("n".into(), vec!["many".into()]), ("tags".into(), vec!["a".into(), "b".into()])].into());
        assert_eq!(odd, json!({"n":"many","tags":["a","b"]}));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn a_subagent_asks_for_approval_in_the_chat_it_works_for() {
        let f = FakeCodex::new();
        let (p, id) = f.thread(Default::default()).await;
        let send = |method: &str, v: Value| notify(&f.m, &p, method, &v);
        send("turn/started", json!({"threadId":id,"turn":{"id":"main"}}));
        send("item/started", json!({"threadId":id,"turnId":"main","item":{"type":"collabAgentToolCall","id":"c","tool":"spawnAgent","receiverThreadIds":["kid","twin"]}}));
        send("item/completed", json!({"threadId":id,"turnId":"main","item":{"type":"subAgentActivity","id":"s","kind":"started","agentThreadId":"worker"}}));
        send("item/started", json!({"threadId":"kid","turnId":"k","item":{"type":"collabAgentToolCall","id":"g","receiverThreadIds":["grandkid"]}}));
        send("thread/started", json!({"thread":{"id":"spawned","source":{"subAgent":{"parentThreadId":id}}}}));
        send("thread/started", json!({"thread":{"id":"spawned2","source":{"subAgent":{"thread_spawn":{"parent_thread_id":id,"depth":1}}}}}));
        send("thread/started", json!({"thread":{"id":"stranger","source":{"subAgent":{"parentThreadId":"unknown"}}}}));
        let pending = || f.m.get_snapshot(&id).unwrap().pending_approvals;
        for (n, child) in ["kid", "twin", "worker", "grandkid", "spawned", "spawned2"].into_iter().enumerate() {
            let rpc = json!(800 + n);
            approval(&f.m, &p, &rpc, "item/commandExecution/requestApproval", &json!({"threadId":child,"turnId":"of-child","command":"ls"}));
            let open = pending();
            assert_eq!(open.len(), 1, "{child}");
            assert_eq!((open[0].thread_id.as_str(), open[0].turn_id.as_deref(), open[0].command.as_deref()), (id.as_str(), Some("main"), Some("ls")));
            send("serverRequest/resolved", json!({"threadId":child,"requestId":rpc}));
            assert!(pending().is_empty(), "{child}");
        }
        approval(&f.m, &p, &json!(820), "item/commandExecution/requestApproval", &json!({"threadId":"kid","turnId":"of-child","command":"ls"}));
        let a = pending().remove(0);
        f.m.resolve_approval(&a.approval_id, ApprovalResolution { decision: "accept".into(), revision: Some(a.revision), answers: None, updated_input: None }).unwrap();
        assert_eq!(answer_to(&f, 820).await, json!({"decision":"accept"}));
        approval(&f.m, &p, &json!(821), "item/commandExecution/requestApproval", &json!({"threadId":"stranger","command":"ls"}));
        assert!(pending().is_empty());
        assert_eq!(answer_to(&f, 821).await, json!({"decision":"decline"}));

        for n in 0..MAX_CHILD_THREADS + 8 { note_child(&f.m, &format!("n{n}"), &id); }
        assert_eq!(lock(&f.m.inner.codex.child_threads).len(), MAX_CHILD_THREADS);
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn an_mcp_server_that_fails_to_start_is_reported_in_every_chat_it_serves() {
        let f = FakeCodex::new();
        let (p, id) = f.thread(Default::default()).await;
        let elsewhere = open_thread(&f.m, Default::default());
        let method = "mcpServer/startupStatus/updated";
        notify(&f.m, &p, method, &json!({"name":"github","status":"ready","error":null}));
        notify(&f.m, &p, method, &json!({"name":"github","status":"failed","error":"no such file"}));
        let items = f.m.get_snapshot(&id).unwrap().items;
        assert_eq!(items.iter().map(|i| (i.title.as_deref(), i.text.as_str())).collect::<Vec<_>>(), [(Some("warning"), "MCP server github failed to start: no such file")]);
        assert!(f.m.get_snapshot(&elsewhere).unwrap().items.is_empty());
        assert_eq!(upserted(method, json!({"threadId":"t","name":"x","status":"failed","error":null}), none).text, "MCP server x failed to start");
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn last_approval_releases_a_retired_server() {
        let f = FakeCodex::new();
        for withdrawn in [false, true] {
            let (p, id) = f.thread(Default::default()).await;
            approval(&f.m, &p, &json!(7), "item/commandExecution/requestApproval", &json!({"threadId":id,"command":"ls"}));
            f.m.retire_provider_pipes(Provider::Codex).await;
            assert!(p.alive());
            if withdrawn {
                notify(&f.m, &p, "serverRequest/resolved", &json!({"threadId":id,"requestId":7}));
            } else {
                let a = &f.m.get_snapshot(&id).unwrap().pending_approvals[0];
                f.m.resolve_approval(&a.approval_id, ApprovalResolution {
                    decision: "decline".into(), revision: Some(a.revision), answers: None, updated_input: None,
                }).unwrap();
            }
            timeout(Duration::from_secs(2), p.reaped.clone().wait_for(|done| *done)).await.unwrap().unwrap();
        }
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn late_completion_reaps_a_retired_pipe_only_when_idle() {
        let f = FakeCodex::new();
        let (p, id) = f.thread(CodexSettings::default()).await;
        notify(&f.m, &p, "turn/started", &json!({"threadId":id,"turn":{"id":"running"}}));
        f.m.reset_codex_runtime().await;
        let late = || notify(&f.m, &p, "turn/completed", &json!({"threadId":"gone","turn":{"id":"old"}}));
        late();
        assert!(p.alive());
        f.m.threads_mut().remove(&id);
        late();
        assert!(!p.alive());
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn a_turn_ends_exactly_once_with_or_without_its_completion() {
        type Frame = (&'static str, Value);
        let f = FakeCodex::new();
        let status = |s: &str| -> Frame { ("thread/status/changed", json!({"status":{"type":s}})) };
        let error = |msg: &str, retry: bool| -> Frame { ("error", json!({"turnId":"t1","willRetry":retry,"error":{"message":msg}})) };
        let done = |s: &str, msg: Option<&str>| -> Frame { ("turn/completed", json!({"turn":{"id":"t1","status":s,"error":msg.map(|m| json!({"message":m}))}})) };
        let answer = || -> Frame { ("item/completed", json!({"turnId":"t1","item":{"type":"agentMessage","id":"a","text":"Done."}})) };
        let command = || -> Frame { ("item/started", json!({"turnId":"t1","item":{"type":"commandExecution","id":"c","command":"sleep 9","status":"inProgress"}})) };
        let delta = || -> Frame { ("item/agentMessage/delta", json!({"turnId":"t1","itemId":"a","delta":"…"})) };
        let limit = Some("usage limit");
        for (case, frames, ended, reason) in [
            ("completion after idle", vec![answer(), status("idle"), done("completed", None)], "completed", None),
            ("completion before idle", vec![answer(), done("completed", None), status("idle")], "completed", None),
            ("completion after idle, no answer", vec![command(), status("idle"), done("completed", None)], "completed", None),
            ("the real error wins", vec![status("systemError"), error("usage limit", false), done("failed", limit)], "failed", limit),
            ("idle only, answered", vec![answer(), status("idle")], "completed", None),
            ("idle only, still working", vec![command(), status("idle")], "interrupted", None),
            ("unloaded", vec![command(), status("notLoaded")], "interrupted", None),
            ("output after the thread stopped", vec![status("idle"), delta(), command()], "interrupted", None),
            ("system error only", vec![command(), status("systemError")], "failed", Some("codex_system_error")),
            ("system error while retrying", vec![error("reconnecting", true), status("systemError")], "failed", Some("codex_system_error")),
            ("fatal error only", vec![error("usage limit", false)], "failed", Some("codex_error: usage limit")),
        ] {
            let (p, id) = f.thread(CodexSettings::default()).await;
            let mut events = f.m.subscribe_thread(&id).unwrap();
            let send = |(method, mut v): Frame| { v["threadId"] = json!(id); notify(&f.m, &p, method, &v) };
            send(("turn/started", json!({"turn":{"id":"t1"}})));
            f.m.publish_event(&id, None, Payload::ItemUpserted { item: { let mut i = item("unclaimed".into(), None, ChatItemKind::ToolCall, Value::Null); i.status = Some("in_progress".into()); i } });
            let settled = !frames.iter().any(|f| f.0 == "turn/completed");
            for frame in frames { send(frame); }
            let snap = timeout(Duration::from_secs(5), async {
                loop {
                    let snap = f.m.get_snapshot(&id).unwrap();
                    if snap.thread.active_turn_id.is_none() { return snap; }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.unwrap_or_else(|_| panic!("{case}: the turn never ended"));
            assert!(snap.items.iter().all(|i| !matches!(i.status.as_deref(), Some("inProgress" | "in_progress"))), "{case}: {:?}", snap.items);
            tokio::time::sleep(SETTLE_GRACE + Duration::from_millis(50)).await;
            if settled { send(done("completed", None)); } // Late, and maybe unlike how the turn was settled.
            assert_eq!(completions(&mut events), [("t1".into(), ended.to_owned(), reason.map(str::to_owned))], "{case}");
            assert_eq!(f.m.get_snapshot(&id).unwrap().thread.last_error.as_deref(), reason, "{case}");
        }
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn a_turn_that_goes_on_is_not_settled_and_a_settled_one_leaves_nothing_behind() {
        let f = FakeCodex::new();
        let (p, id) = f.thread(CodexSettings::default()).await;
        let send = |method: &str, mut v: Value| { v["threadId"] = json!(id); notify(&f.m, &p, method, &v) };
        let mut events = f.m.subscribe_thread(&id).unwrap();
        let grace = || tokio::time::sleep(SETTLE_GRACE * 2);
        let status = |s: &str| json!({"status":{"type":s}});
        send("turn/started", json!({"turn":{"id":"t1"}}));
        send("thread/status/changed", status("idle"));
        send("thread/status/changed", status("active"));
        grace().await;
        send("error", json!({"turnId":"t1","willRetry":false,"error":{"message":"a tool failed"}}));
        send("item/agentMessage/delta", json!({"turnId":"t1","itemId":"a","delta":"Going on"}));
        grace().await;
        assert_eq!((completions(&mut events), f.m.get_snapshot(&id).unwrap().thread.active_turn_id.as_deref()), (vec![], Some("t1")));

        // A pending settlement never reaches into the next turn.
        send("thread/status/changed", status("idle"));
        send("turn/completed", json!({"turn":{"id":"t1","status":"completed"}}));
        send("turn/started", json!({"turn":{"id":"t2"}}));
        grace().await;
        assert_eq!((completions(&mut events).len(), f.m.get_snapshot(&id).unwrap().thread.active_turn_id.as_deref()), (1, Some("t2")));

        // Settling withdraws open approvals and lets a retired app-server go.
        approval(&f.m, &p, &json!(7), "item/commandExecution/requestApproval", &json!({"threadId":id,"turnId":"t2","itemId":"c","command":"ls"}));
        assert_eq!(f.m.get_snapshot(&id).unwrap().pending_approvals.len(), 1);
        f.m.reset_codex_runtime().await;
        assert!(p.alive(), "a running turn finishes on the app-server it started on");
        send("thread/status/changed", status("systemError"));
        grace().await;
        let snap = f.m.get_snapshot(&id).unwrap();
        assert_eq!((snap.pending_approvals.len(), snap.thread.pending_approval_count, snap.thread.status), (0, 0, ThreadRunStatus::Error));
        assert!(lock(&f.m.inner.approvals.pending).is_empty() && !p.alive());
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn attachments_reach_a_user_message_echoed_before_the_turn_reply() {
        use std::os::unix::fs::DirBuilderExt;
        let f = FakeCodex::new();
        let (_p, id) = f.thread(CodexSettings::default()).await;
        let uploads = std::env::temp_dir().join(ATTACHMENT_DIR);
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&uploads);
        let png = uploads.join(format!("{}.png", uid()));
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        let image = AttachmentRef { path: png.display().to_string(), mime: None };
        let pending = || f.m.threads()[&id].pending_codex_attachments.is_some();

        std::fs::write(f.dir.join("refuse"), "").unwrap();
        let spark = ProviderSettings::Codex(CodexSettings { model: Some("spark".into()), ..Default::default() });
        assert_eq!(f.m.send_turn_with_attachments(&id, "look", Some(spark), std::slice::from_ref(&image), "refused").await.unwrap_err(), "subscription_limit");
        assert_eq!(f.m.login_model(Provider::Codex).as_deref(), Some("spark"));
        assert!(!pending(), "a refused turn leaves no attachments for the next one");
        std::fs::remove_file(f.dir.join("refuse")).unwrap();

        let echo = [
            json!({"method":"turn/started","params":{"threadId":id,"turn":{"id":"started"}}}),
            json!({"method":"item/completed","params":{"threadId":id,"turnId":"started","item":{"type":"userMessage","id":"u","content":[{"type":"text","text":"look"}]}}}),
        ];
        std::fs::write(f.dir.join("echo"), echo.map(|e| e.to_string() + "\n").concat()).unwrap();
        f.m.send_turn_with_attachments(&id, "look", None, std::slice::from_ref(&image), "sent").await.unwrap();
        let snap = f.m.get_snapshot(&id).unwrap();
        let user = snap.items.iter().find(|i| i.id == "u").expect("the echo came before the reply");
        assert_eq!(user.metadata["attachments"][0]["mime"], "image/png");
        notify(&f.m, &f.m.pipe(&id).unwrap(), "turn/completed", &json!({"threadId":id,"turn":{"id":"started","status":"completed"}}));
        assert!(!pending());
        std::fs::remove_file(f.dir.join("echo")).unwrap();
        let file = uploads.join(format!("{}.txt", uid()));
        std::fs::write(&file, b"note").unwrap();
        let attachment = AttachmentRef { path: file.display().to_string(), mime: None };
        for (method, mut error) in [("error", json!({"turnId":"started","error":{"codexErrorInfo":"usageLimitExceeded"}})),
            ("turn/completed", json!({"turn":{"id":"started","status":"failed","error":{"codexErrorInfo":"usageLimitExceeded"}}}))] {
            let (p, id) = f.thread(Default::default()).await;
            let file = if method == "error" { &attachment } else {
                f.m.threads_mut().get_mut(&id).unwrap().preamble = Some("prior conversation\n".into());
                &image
            };
            f.m.send_turn_with_attachments(&id, method, None, std::slice::from_ref(file), method).await.unwrap();
            error["threadId"] = json!(id);
            notify(&f.m, &p, method, &error);
            if method == "error" { tokio::time::sleep(SETTLE_GRACE * 2).await; }
            let snap = f.m.get_snapshot(&id).unwrap();
            assert!(snap.thread.active_turn_id.is_none() && snap.thread.last_error.unwrap().contains("subscription_limit"));
            assert!(snap.items.iter().any(|i| i.text == method && i.metadata["attachments"][0]["mime"] == if method == "error" { "text/plain" } else { "image/png" }));
            let content = f.sent("turn/start").pop().unwrap()["input"].take();
            notify(&f.m, &p, "item/completed", &json!({"threadId":id,"turnId":"started","item":{"id":"late","type":"userMessage","content":content}}));
            assert_eq!(f.m.get_snapshot(&id).unwrap().items.len(), snap.items.len());
        }
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_file(&png).unwrap();
        f.m.shutdown().await;
    }

    #[test]
    fn the_login_digest_ignores_refreshed_tokens_but_not_another_account() {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let path = std::env::temp_dir().join(format!("nocap-auth-{}.json", uid()));
        let digest = |auth: Value| { std::fs::write(&path, auth.to_string()).unwrap(); auth_fingerprint(&path) };
        let login = |account: &str, user: &str, n: u32| json!({"auth_mode":"chatgpt","last_refresh":n,"tokens":{
            "account_id":account,"access_token":format!("access-{n}"),"refresh_token":format!("refresh-{n}"),
            "id_token":format!("h.{}.s{n}", URL_SAFE_NO_PAD.encode(json!({"sub":user,"exp":n}).to_string()))}});
        let first = digest(login("team", "ann", 1));
        assert!(matches!(first, Some(Some(_))));
        assert_eq!(digest(login("team", "ann", 2)), first, "a token refresh is the same login");
        assert_ne!(digest(login("home", "ann", 2)), first);
        assert_ne!(digest(login("team", "bob", 2)), first, "two people can share one workspace account");
        assert_ne!(digest(json!({"OPENAI_API_KEY":"one"})), digest(json!({"OPENAI_API_KEY":"two"})));
        std::fs::write(&path, "{\"tokens\":").unwrap();
        assert_eq!(auth_fingerprint(&path), None, "a half-written file says nothing");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(auth_fingerprint(&path), Some(None), "signed out");
    }

    #[tokio::test]
    async fn a_new_login_replaces_the_app_server_and_keeps_its_threads() {
        let f = FakeCodex::new();
        let server = || async { f.m.inner.codex.connection(&f.m).await.unwrap() };
        f.log_in("a", "1");
        let (first, id) = f.thread(CodexSettings::default()).await;
        f.m.modify_summary(&id, |t| t.native_resume_id = Some("native".into()));
        f.log_in("a", "2");
        f.m.inner.codex.retire_if_updated(&f.m).await;
        assert!(Arc::ptr_eq(&first, &server().await), "a token refresh changes nothing");

        notify(&f.m, &first, "turn/started", &json!({"threadId":id,"turn":{"id":"t1"}}));
        f.log_in("b", "3");
        f.m.inner.codex.retire_if_updated(&f.m).await;
        let second = server().await;
        assert!(!Arc::ptr_eq(&first, &second) && first.alive() && second.alive(), "new requests use the new login at once");
        notify(&f.m, &first, "turn/completed", &json!({"threadId":id,"turn":{"id":"t1","status":"completed"}}));
        assert!(!first.alive(), "the old login is dropped with its last turn");

        f.log_in("c", "4");
        let turn = f.m.send_turn(&id, "again", None, "again").await.unwrap().turn_id;
        assert_eq!(turn, "started");
        assert!(!second.alive(), "starting a turn checks the login");
        assert_eq!(f.sent("thread/resume")[0]["threadId"], "native");
        assert_eq!(f.m.get_snapshot(&id).unwrap().thread.native_resume_id.as_deref(), Some("native"));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn saved_models_answer_after_a_restart_without_an_app_server() {
        let f = FakeCodex::new();
        f.log_in("secret-account", "secret-token");
        let first = f.restarted();
        let listed = probe_with(&first, false).await;
        first.shutdown().await;
        assert_eq!((listed.models.len(), f.spawned()), (2, 1));

        let second = f.restarted();
        let codex = &second.inner.codex;
        let saved = probe_with(&second, false).await;
        assert!(saved.available && codex.live().is_none());
        assert_eq!((&saved.models, &saved.approval_policies, &saved.sandbox_modes), (&listed.models, &listed.approval_policies, &listed.sandbox_modes));
        assert_eq!(f.spawned(), 1);
        assert_eq!((codex.effort(Some("m"), Some("max")).as_deref(), codex.effort(Some("plain"), Some("high"))), (Some("high"), None));
        assert_eq!(std::fs::metadata(f.saved_models()).unwrap().permissions().mode() & 0o777, 0o600);
        let text = std::fs::read_to_string(f.saved_models()).unwrap();
        assert!(!text.contains("secret"), "{text}");
        second.shutdown().await;
    }

    #[tokio::test]
    async fn saved_models_only_answer_for_the_same_login_and_binary() {
        let f = FakeCodex::new();
        f.log_in("a", "1");
        assert!(f.goes_live(false).await && !f.goes_live(false).await);
        assert!(f.goes_live(true).await, "`force` asks Codex itself");
        f.log_in("a", "2");
        assert!(!f.goes_live(false).await, "a token refresh is the same login");
        f.log_in("b", "3");
        assert!(f.goes_live(false).await && !f.goes_live(false).await, "another account has models of its own");

        let auth = f.dir.join(".codex/auth.json");
        std::fs::write(&auth, "{\"tokens\":").unwrap();
        assert!(f.goes_live(false).await && f.goes_live(false).await, "a half-written login matches nothing");
        std::fs::remove_file(&auth).unwrap();
        assert!(f.goes_live(false).await && f.goes_live(false).await, "nor does a missing one, which may be in the keyring");
        f.log_in("b", "4");
        assert!(!f.goes_live(false).await, "an unknown login saves nothing over what is known");

        let bin = f.dir.join("codex");
        let script = std::fs::read_to_string(&bin).unwrap() + "# A later version.\n";
        std::fs::write(&bin, script).unwrap();
        assert!(f.goes_live(false).await && !f.goes_live(false).await);
    }

    #[tokio::test]
    async fn stale_or_damaged_saved_models_are_listed_again() {
        let f = FakeCodex::new();
        f.log_in("a", "1");
        assert!(f.goes_live(false).await);
        let good: Value = serde_json::from_slice(&std::fs::read(f.saved_models()).unwrap()).unwrap();
        let with = |k: &str, v: Value| { let mut c = good.clone(); c[k] = v; c.to_string() };
        let now = Utc::now().timestamp();
        std::fs::write(f.saved_models(), with("probed_at_unix", json!(now - MODELS_TTL_SECS + 600))).unwrap();
        assert!(!f.goes_live(false).await, "old, but not too old");
        for (case, saved) in [
            ("expired", with("probed_at_unix", json!(now - MODELS_TTL_SECS))),
            ("from the future", with("probed_at_unix", json!(now + 3600))),
            ("another version", with("version", json!(MODELS_CACHE_VERSION + 1))),
            ("empty", with("models", json!([]))),
            ("cut off", good.to_string()[..40].to_owned()),
            ("junk", "\0junk".to_owned()),
        ] {
            std::fs::write(f.saved_models(), saved).unwrap();
            assert!(f.goes_live(false).await, "{case}");
            assert!(!f.goes_live(false).await, "{case}: the new list was saved");
        }
    }

    #[tokio::test]
    async fn a_slow_model_list_does_not_disable_an_initialized_codex() {
        let f = FakeCodex::new();
        let p = f.m.inner.codex.connection(&f.m).await.unwrap();
        std::fs::write(f.dir.join("mute"), "").unwrap();
        f.m.set_rpc_timeout(Duration::from_millis(300));
        let cap = probe_with(&f.m, false).await;
        assert!(cap.available && cap.models_stale && cap.models.is_empty());
        std::fs::remove_file(f.dir.join("mute")).unwrap();
        f.m.set_rpc_timeout(RPC_TIMEOUT);
        let fresh = probe_with(&f.m, false).await;
        assert!(fresh.available && !fresh.models_stale && fresh.models.len() == 2);
        assert!(Arc::ptr_eq(&p, &f.m.inner.codex.live().unwrap()));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn timeout_keeps_saved_models_only_for_the_same_codex_login() {
        let f = FakeCodex::new();
        f.log_in("a", "1");
        assert!(f.goes_live(false).await);
        let m = f.restarted();
        m.set_rpc_timeout(Duration::from_millis(300));
        std::fs::write(f.dir.join("mute"), "").unwrap();
        let slow = probe_with(&m, true).await;
        assert!(slow.available && slow.models_stale && f.saved_models().exists());
        assert_eq!(slow.models.len(), 2);
        f.log_in("b", "2");
        let changed = probe_with(&m, true).await;
        assert!(!changed.available && changed.models.is_empty() && changed.models_stale);
        std::fs::remove_file(f.dir.join("mute")).unwrap();
        m.set_rpc_timeout(RPC_TIMEOUT);
        f.log_in("a", "3");
        let fresh = probe_with(&m, false).await;
        assert!(fresh.available && !fresh.models_stale && m.inner.codex.live().is_some());
        m.shutdown().await;
    }

    #[tokio::test]
    async fn a_failing_codex_loses_its_saved_models() {
        let f = FakeCodex::new();
        f.log_in("a", "1");
        assert!(f.goes_live(false).await);
        let m = f.restarted();
        assert!(probe_with(&m, false).await.available);
        m.shutdown().await;
        assert!(!probe_with(&m, true).await.available && f.saved_models().exists(), "nocap quitting is not a failure of Codex");

        std::fs::remove_file(f.dir.join("codex")).unwrap();
        let m = f.restarted();
        let cap = probe_with(&m, false).await;
        assert!(!cap.available && cap.unavailable_reason.is_some() && cap.models.is_empty());
        assert!(!f.saved_models().exists());
        m.shutdown().await;
    }

    #[tokio::test]
    async fn models_are_not_saved_for_a_login_that_changed_since_the_spawn() {
        let f = FakeCodex::new();
        f.log_in("a", "1");
        let m = f.restarted();
        m.inner.codex.connection(&m).await.unwrap();
        for (account, saved) in [("b", false), ("a", true)] {
            f.log_in(account, "2");
            assert_eq!(m.inner.codex.models(&m).await.unwrap().len(), 2);
            assert_eq!(f.saved_models().exists(), saved, "{account}");
        }
        assert_eq!(f.spawned(), 1);
        m.shutdown().await;
    }

    #[tokio::test]
    async fn an_app_server_in_use_is_not_reaped() {
        let f = FakeCodex::new();
        let codex = &f.m.inner.codex;
        let reap = || codex.reap_if_idle(&f.m, Duration::ZERO);
        assert!(!reap().await, "nothing to reap yet");
        let (p, id) = f.thread(CodexSettings::default()).await;
        let free = || codex.reapable(&f.m, &p);
        assert!(!reap().await, "Codex cannot resume a thread that never had a turn");
        f.m.publish_event(&id, None, Payload::ItemUpserted { item: item("theirs".into(), Some("claude-turn"), ChatItemKind::ToolCall, Value::Null) });
        f.m.threads_mut().get_mut(&id).unwrap().preamble = Some("untold".into());
        assert!(!reap().await, "another CLI's turns do not make the Codex thread resumable");
        notify(&f.m, &p, "turn/started", &json!({"threadId":id,"turn":{"id":"t1"}}));
        assert!(!reap().await, "a turn is running");
        notify(&f.m, &p, "turn/completed", &json!({"threadId":id,"turn":{"id":"t1","status":"completed"}}));
        assert!(free());

        approval(&f.m, &p, &json!(7), "item/commandExecution/requestApproval", &json!({"threadId":id,"command":"ls"}));
        assert!(!reap().await, "an approval outside a turn is open");
        assert!(!idle(&f.m, &p));
        f.m.cancel_native(&p, &json!(7), None);
        assert!(free());

        let (sender, reply) = oneshot::channel();
        lock(&p.pending).insert("request".into(), Reply { sender, starting_thread: None, side_question: false });
        assert!(!reap().await, "a request awaits its reply");
        drop(reply);
        assert!(free(), "nobody awaits it any more");

        codex.note_ephemeral(&id);
        assert!(!reap().await, "a side thread lives in memory only");
        assert!(!idle(&f.m, &p));
        lock(&codex.ephemeral).clear();
        let away = open_thread(&f.m, CodexSettings::default());
        codex.note_ephemeral(&away);
        assert!(!reap().await, "a side thread left for another CLI may be returned to");
        lock(&codex.ephemeral).clear();
        assert!(free());

        let guard = codex.lifecycle.read().await;
        assert!(!reap().await, "someone holds the pipe");
        drop(guard);
        assert!(p.alive() && reap().await && !p.alive());
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn the_turn_after_a_reap_resumes_its_thread_on_a_new_app_server() {
        let f = FakeCodex::new();
        let (first, id) = f.thread(CodexSettings::default()).await;
        f.m.modify_summary(&id, |t| t.native_resume_id = Some("native".into()));
        notify(&f.m, &first, "turn/started", &json!({"threadId":id,"turn":{"id":"t1"}}));
        notify(&f.m, &first, "turn/completed", &json!({"threadId":id,"turn":{"id":"t1","status":"completed"}}));
        assert!(f.m.inner.codex.reap_if_idle(&f.m, Duration::ZERO).await && !first.alive());
        assert_eq!(f.m.get_snapshot(&id).unwrap().thread.last_error, None);

        assert_eq!(f.m.send_turn(&id, "again", None, "again").await.unwrap().turn_id, "started");
        let resumed = f.sent("thread/resume");
        assert_eq!((f.spawned(), resumed.len(), &resumed[0]["threadId"]), (2, 1, &json!("native")));
        assert_eq!(f.sent("turn/start")[0]["threadId"], "native");
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn activity_postpones_reaping() {
        let f = FakeCodex::new();
        let codex = &f.m.inner.codex;
        let limit = Duration::from_secs(1);
        let p = codex.connection(&f.m).await.unwrap();
        // Each step sleeps past the limit, so only the activity right before the check can hold it off.
        tokio::time::sleep(limit).await;
        frame(&f.m, &p, json!({"method":"thread/status/changed","params":{}}));
        assert!(!codex.reap_if_idle(&f.m, limit).await, "Codex just said something");
        tokio::time::sleep(limit).await;
        codex.connection(&f.m).await.unwrap();
        assert!(!codex.reap_if_idle(&f.m, limit).await, "Codex was just asked for");
        tokio::time::sleep(limit).await;
        assert!(codex.reap_if_idle(&f.m, limit).await && !p.alive());
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn only_a_thread_no_chat_uses_is_unsubscribed() {
        let f = FakeCodex::new();
        let codex = &f.m.inner.codex;
        let (p, id) = f.thread(CodexSettings::default()).await;
        f.m.modify_summary(&id, |t| t.native_resume_id = Some("native".into()));
        for native in ["native", id.as_str()] { codex.unsubscribe_thread(&f.m, &p, native).await; }
        notify(&f.m, &p, "turn/started", &json!({"threadId":id,"turn":{"id":"t1"}}));
        f.m.threads_mut().get_mut(&id).unwrap().closing = true;
        codex.unsubscribe_thread(&f.m, &p, "native").await;
        assert!(f.sent("thread/unsubscribe").is_empty(), "the chat is open, then closing with its turn still running");

        f.m.threads_mut().remove(&id);
        codex.note_ephemeral("native");
        let creating = f.m.inner.codex_create.lock().await;
        codex.unsubscribe_thread(&f.m, &p, "native").await;
        assert!(f.sent("thread/unsubscribe").is_empty(), "a chat being created may be resuming it");
        drop(creating);
        codex.unsubscribe_thread(&f.m, &p, "native").await;
        timeout(Duration::from_secs(5), async {
            while f.sent("thread/unsubscribe").is_empty() { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.unwrap();
        assert_eq!(f.sent("thread/unsubscribe"), [json!({"threadId":"native"})]);
        assert!(lock(&codex.ephemeral).is_empty());

        std::fs::write(f.dir.join("mute"), "").unwrap();
        let asked = Instant::now();
        codex.unsubscribe_thread(&f.m, &p, "unanswered").await;
        assert!((UNSUBSCRIBE_TIMEOUT..RPC_TIMEOUT).contains(&asked.elapsed()));
        assert!(lock(&p.pending).is_empty() && p.alive(), "a silent Codex costs nothing but the wait");
        std::fs::remove_file(f.dir.join("mute")).unwrap();
        call(&p, "skills/list", json!({})).await.unwrap();
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn closing_a_side_thread_unsubscribes_it_and_keeps_the_app_server() {
        let f = FakeCodex::new();
        let codex = &f.m.inner.codex;
        let (p, id) = f.thread(CodexSettings::default()).await;
        let side = f.m.run_thread_command(&id, "side", None).await.unwrap().thread.unwrap();
        assert_eq!(side.thread_id, "side");
        assert!(lock(&codex.ephemeral).contains("side"));

        f.m.close_thread("side").await.unwrap();
        timeout(Duration::from_secs(5), async {
            while f.sent("thread/unsubscribe").is_empty() { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.unwrap();
        assert_eq!(f.sent("thread/unsubscribe"), [json!({"threadId":"side"})]);
        assert!(!lock(&codex.ephemeral).contains("side"));
        assert!(p.alive(), "the parent still uses the app-server");
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn an_unavailable_default_model_only_blocks_an_explicit_reset() {
        let f = FakeCodex::new();
        let none = CodexSettings::default();
        let (p, id) = f.thread(none.clone()).await;
        f.m.modify_summary(&id, |t| t.native_resume_id = Some("native".into()));
        let input = json!([{"type":"text","text":"first message"}]);
        let pinned = CodexSettings { model: Some("m".into()), ..Default::default() };
        let replies = [
            ("error", json!({"code":-1,"message":"refused"})),
            ("result", json!({"model":"wrong","thread":{}})),
            ("result", json!({"model":"wrong","thread":{"id":id}})),
            ("result", json!({"model":"wrong","thread":{"id":"native"}})),
        ];
        for (n, (key, body)) in replies.iter().enumerate() {
            std::fs::write(f.dir.join("defaults"), format!("\"{key}\":{body}\n")).unwrap();
            assert!(start(&f.m, &p, &id, input.clone(), None, &none, &pinned).await.is_err());
            assert_eq!(start(&f.m, &p, &id, input.clone(), None, &none, &none).await.unwrap(), "started");
            let turns = f.sent("turn/start");
            assert_eq!(turns.len(), n + 1);
            assert_eq!(turns[n]["input"], input);
            assert!(turns[n].get("model").is_none());
            assert!(f.sent("thread/unsubscribe").is_empty());
        }
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn efforts_are_clamped_to_the_model_and_the_setting_is_kept() {
        let f = FakeCodex::new();
        let set = |model: Option<&str>, effort: Option<&str>| CodexSettings { model: model.map(str::to_owned), effort: effort.map(str::to_owned), ..Default::default() };
        let (p, id) = f.thread(set(Some("m"), Some("max"))).await;
        let start = async |now: &CodexSettings, before: &CodexSettings| {
            start(&f.m, &p, &id, json!([]), None, now, before).await.unwrap();
            f.sent("turn/start").pop().unwrap().get("effort").cloned()
        };
        let none = set(None, None);
        assert_eq!(start(&set(Some("m"), Some("max")), &none).await, Some(json!("max")), "no catalog yet, so nothing to clamp to");
        f.m.inner.codex.models(&f.m).await.unwrap();
        for (model, effort, sent) in [("m", "max", Some("high")), ("m", "low", Some("low")), ("m", "minimal", Some("low")), ("plain", "high", None), ("unlisted", "ultra", Some("ultra"))] {
            assert_eq!(start(&set(Some(model), Some(effort)), &none).await, sent.map(|e| json!(e)), "{model} {effort}");
            open(&f.m, &p, None, None, None, &set(Some(model), Some(effort)), false).await.unwrap();
            assert_eq!(f.sent("thread/start").pop().unwrap()["config"]["model_reasoning_effort"].as_str(), sent, "{model} {effort}");
        }
        // Back to the defaults, which resolve to a model without reasoning.
        assert_eq!(start(&none, &set(Some("m"), Some("high"))).await, None);
        assert_eq!(f.sent("turn/start").pop().unwrap()["model"], "plain");
        assert_eq!(f.m.summary(&id).unwrap().model.as_deref(), Some("plain"));
        assert_eq!(start(&set(None, Some("high")), &none).await, None, "the following turn uses the resolved model's limits");
        assert_eq!(start(&set(None, Some("high")), &set(Some("m"), Some("high"))).await, None);
        // A resumed thread without a chosen model runs on whichever it had.
        for (running, sent) in [(Some("m"), "high"), (None, "max")] {
            open(&f.m, &p, None, Some("native"), running, &set(None, Some("max")), false).await.unwrap();
            assert_eq!(f.sent("thread/resume").pop().unwrap()["config"]["model_reasoning_effort"], sent);
        }
        assert_eq!(f.m.get_snapshot(&id).unwrap().thread.settings, ProviderSettings::Codex(set(Some("m"), Some("max"))));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn switching_a_home_thread_to_native_api_preserves_subscription_settings() {
        let m = manager();
        let id = open_thread(&m, CodexSettings::default());
        m.modify_summary(&id, |t| t.cwd = Some("~".into()));
        m.threads_mut().get_mut(&id).unwrap().ready = true;
        let before = m.get_snapshot(&id).unwrap();
        let api = CodexSettings { api_credit_account_id: Some("auto".into()), ..Default::default() };
        assert_eq!(m.update_settings(&id, ProviderSettings::Codex(api)).await.unwrap_err(), "workspace_required");
        assert_eq!(m.get_snapshot(&id).unwrap(), before);
    }

    #[test]
    fn native_item_status_defaults_follow_the_notification() {
        let mut frame = json!({"item": {"id": "m", "type": "agentMessage", "text": "hi"}});
        for (method, expected) in [("item/started", "inProgress"), ("item/completed", "completed")] {
            assert_eq!(upserted(method, frame.clone(), none).status.as_deref(), Some(expected));
        }
        frame["item"]["status"] = json!("failed");
        assert_eq!(upserted("item/completed", frame, none).status.as_deref(), Some("failed"));
    }

    #[test]
    fn native_item_renders_mcp_tool_calls() {
        let started = native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"github","tool":"search_issues","status":"inProgress","arguments":{"q":"한글 검색"},"result":null,"error":null}), Some("turn")).unwrap();
        assert_eq!((started.kind, started.role, started.tool_name.as_deref(), started.status.as_deref(), started.turn_id.as_deref(), started.text.as_str()),
            (ChatItemKind::ToolCall, ChatRole::Tool, Some("github/search_issues"), Some("inProgress"), Some("turn"), r#"{"q":"한글 검색"}"#));
        assert_eq!(native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"github","tool":"search_issues","status":"completed","arguments":{"q":"x"},"result":{"content":[{"type":"text","text":"3 issues"},{"type":"image","data":"AAAA"}],"structuredContent":{"count":3}}}), None).unwrap().text, "{\"q\":\"x\"}\n\n3 issues");
        assert_eq!(native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","arguments":"raw","result":{"content":[],"structuredContent":{"count":3}}}), None).unwrap().text, "raw\n\n{\"count\":3}");
        let failed = native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","status":"failed","arguments":{},"result":null,"error":{"message":"server timed out"}}), None).unwrap();
        assert_eq!((failed.text.as_str(), failed.status.as_deref()), ("server timed out", Some("failed")));
    }

    #[test]
    fn native_item_renders_searches_and_dynamic_tools() {
        let search = native_item(&json!({"type":"webSearch","id":"ws","query":"rust let chains","action":{"type":"search","query":"rust let chains","queries":null}}), None).unwrap();
        assert_eq!((search.kind, search.role, search.text.as_str(), search.tool_name.as_deref()), (ChatItemKind::ToolCall, ChatRole::Tool, "rust let chains", Some("web_search")));
        assert_eq!(native_item(&json!({"type":"webSearch","id":"ws","query":"","action":{"type":"search","query":null,"queries":["a","b"]}}), None).unwrap().text, "a\nb");
        assert_eq!(native_item(&json!({"type":"webSearch","id":"ws","query":"","action":{"type":"openPage","url":"https://example.com"}}), None).unwrap().text, "https://example.com");
        let dyn_call = native_item(&json!({"type":"dynamicToolCall","id":"dyn","namespace":"ide","tool":"open_file","status":"completed","success":true,"arguments":{"path":"a.rs"},"contentItems":[{"type":"inputText","text":"opened"}]}), None).unwrap();
        assert_eq!((dyn_call.role, dyn_call.tool_name.as_deref(), dyn_call.text.as_str()), (ChatRole::Tool, Some("ide/open_file"), "{\"path\":\"a.rs\"}\n\nopened"));
        let bare = native_item(&json!({"type":"dynamicToolCall","id":"dyn","namespace":null,"tool":"ping","arguments":null}), None).unwrap();
        assert_eq!((bare.tool_name.as_deref(), bare.text.as_str()), (Some("ping"), ""));
    }

    #[test]
    fn native_item_never_emits_an_empty_artifact() {
        for native in [json!({"type":"contextCompaction","id":"x"}), json!({"type":"sleep","id":"x","durationMs":10}), json!({"type":"hookPrompt","id":"x","fragments":[]}), json!({"type":"somethingNew","id":"x","text":"  "})] {
            assert!(native_item(&native, None).is_none(), "{native}");
        }
        let review = native_item(&json!({"type":"enteredReviewMode","id":"x","review":"current changes"}), None).unwrap();
        assert_eq!((review.kind, review.text.as_str()), (ChatItemKind::Artifact, "current changes"));
        assert_eq!(native_item(&json!({"type":"imageView","id":"x","path":"/tmp/a.png"}), None).unwrap().text, "/tmp/a.png");
        let cmd = native_item(&json!({"type":"commandExecution","id":"c","command":"ls"}), None).unwrap();
        assert_eq!((cmd.role, cmd.text.as_str(), cmd.command.as_deref()), (ChatRole::Tool, "", Some("ls")));
        let user = native_item(&json!({"type":"userMessage","id":"u","content":[{"type":"text","text":"안녕"}]}), None).unwrap();
        assert_eq!((user.role, user.text.as_str()), (ChatRole::User, "안녕"));
    }

    #[test]
    fn changes_name_each_file_of_a_multi_file_patch() {
        let patch = json!([
            {"path":"src/a.rs","kind":{"type":"update"},"diff":"@@ -1 +1 @@\n-a\n+b\n"},
            {"path":"문서/b.md","kind":{"type":"add"},"diff":"+new"},
            {"path":"c.rs","kind":{"type":"update"},"diff":"--- c.rs\n+++ c.rs\n@@ -1 +1 @@\n-c\n+d"},
            {"path":"d.rs","kind":{"type":"update"},"diff":"diff --git a/d.rs b/d.rs\n--- a/d.rs\n+++ b/d.rs\n+e"},
            {"path":"skipped.rs","kind":{"type":"delete"}},
        ]);
        assert_eq!(changes(&patch), "--- src/a.rs\n+++ src/a.rs\n@@ -1 +1 @@\n-a\n+b\n--- 문서/b.md\n+++ 문서/b.md\n+new\n--- c.rs\n+++ c.rs\n@@ -1 +1 @@\n-c\n+d\ndiff --git a/d.rs b/d.rs\n--- a/d.rs\n+++ b/d.rs\n+e");
        assert_eq!((changes(&json!([{"path":"f","diff":"+edit"}])).as_str(), changes(&json!([])).as_str(), changes(&Value::Null).as_str()), ("+edit", "", ""));
        let it = native_item(&json!({"type":"fileChange","id":"f","status":"completed","changes":[{"path":"a","diff":"+1"},{"path":"b","diff":"+2"}]}), None).unwrap();
        assert_eq!((it.diff.as_deref(), it.role), (Some("--- a\n+++ a\n+1\n--- b\n+++ b\n+2"), ChatRole::Tool));
    }

    #[test]
    fn changes_turn_the_plain_content_of_a_whole_file_into_a_patch() {
        let one = |kind: &str, diff: &str| changes(&json!([{"path":"src/n.rs","kind":{"type":kind},"diff":diff}]));
        assert_eq!(one("add", "fn a() {}\n\n+ b\n"), "--- /dev/null\n+++ b/src/n.rs\n@@ -0,0 +1,3 @@\n+fn a() {}\n+\n++ b\n");
        assert_eq!(one("delete", "- item\n- other"), "--- a/src/n.rs\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-- item\n-- other\n");
        assert_eq!(one("add", ""), "--- /dev/null\n+++ b/src/n.rs\n");
        assert_eq!((one("add", "@@ -0,0 +1 @@\n+x"), one("update", "plain")), ("@@ -0,0 +1 @@\n+x".into(), "plain".into()));
        assert_eq!(changes(&json!([{"path":"a","type":"delete","diff":"x\n"},{"path":"b","kind":{"type":"update"},"diff":"@@ -1 +1 @@\n-a\n+b"}])),
            "--- a/a\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-x\n--- b\n+++ b\n@@ -1 +1 @@\n-a\n+b");
    }

    #[test]
    fn subagents_without_a_message_all_show_their_status() {
        let text = subagent_text(&json!({"prompt":"Go","agentsStates":{"a":{"status":"running"},"b":{"status":"completed","message":null}}}));
        assert_eq!(text, "Go\n\na: running\n\nb: completed");
        for (kind, status) in [("started", Some("inProgress")), ("running", Some("inProgress")), ("failed", Some("failed")), ("error", Some("failed")), ("interacted", None)] {
            let it = native_item(&json!({"type":"subAgentActivity","id":"s","kind":kind,"agentThreadId":"t"}), None).unwrap();
            assert_eq!(it.status.as_deref(), status, "{kind}");
        }
    }

    #[test]
    fn notifications_that_used_to_be_dropped_are_parsed() {
        assert_eq!(event("error", json!({"threadId":"t","turnId":"turn","willRetry":false,"error":{"message":"usage limit reached","codexErrorInfo":null}}), none),
            Payload::Error { code: "codex_error".into(), message: "usage limit reached".into() });
        for retry in [json!({"willRetry":true,"error":{"message":"Reconnecting... 1/5"}}), json!({"will_retry":true,"error":{"message":"Reconnecting... 1/5"}})] {
            assert_eq!(upd("error", &retry, None, none), Some(Update::Retrying("Reconnecting... 1/5".into())));
        }
        assert_eq!(upd("error", &json!({"error":{}}), None, none), None);
        assert_eq!(upd("thread/name/updated", &json!({"threadId":"t","threadName":" 로그인 버그 수정 \n"}), None, none), Some(Update::Title("로그인 버그 수정".into())));
        assert_eq!(upd("thread/name/updated", &json!({"threadId":"t","threadName":null}), None, none), None);

        let plan = upserted("item/plan/delta", json!({"itemId":"plan","delta":"1. Read"}), none);
        assert_eq!((plan.kind, plan.text.as_str(), plan.status.as_deref(), plan.turn_id.as_deref()), (ChatItemKind::Plan, "1. Read", Some("inProgress"), Some("turn")));
        assert_eq!(event("item/plan/delta", json!({"itemId":"plan","delta":" files"}), |_| Some(plan.clone())), Payload::TextDelta { item_id: "plan".into(), delta: " files".into() });

        let mut reasoning = item("r".into(), Some("turn"), ChatItemKind::Reasoning, Value::Null);
        let part = json!({"itemId":"r","summaryIndex":1});
        assert_eq!((upd("item/reasoning/summaryPartAdded", &part, None, none), upd("item/reasoning/summaryPartAdded", &part, None, |_| Some(reasoning.clone()))), (None, None));
        reasoning.text = "**First**".into();
        assert_eq!(event("item/reasoning/summaryPartAdded", part.clone(), |_| Some(reasoning.clone())), Payload::ReasoningDelta { item_id: "r".into(), delta: "\n\n".into() });
        reasoning.text.push_str("\n\n");
        assert_eq!(upd("item/reasoning/summaryPartAdded", &part, None, |_| Some(reasoning.clone())), None);

        let call = native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","status":"inProgress","arguments":{"n":1}}), Some("turn")).unwrap();
        let progress = json!({"itemId":"mcp","message":"50%"});
        let shown = upserted("item/mcpToolCall/progress", progress.clone(), |_| Some(call.clone()));
        assert_eq!((shown.text.as_str(), shown.tool_name.as_deref(), shown.status.as_deref()), ("{\"n\":1}\n50%", Some("s/t"), Some("inProgress")));
        let orphan = upserted("item/mcpToolCall/progress", progress, none);
        assert_eq!((orphan.kind, orphan.role, orphan.text.as_str()), (ChatItemKind::ToolCall, ChatRole::Tool, "50%"));
        assert_eq!(upd("item/mcpToolCall/progress", &json!({"itemId":"mcp","message":""}), None, none), None);
        assert_eq!((upd("thread/addedLater", &json!({"threadId":"t"}), None, none), upd("item/agentMessage/delta", &json!({"itemId":"m"}), None, none)), (None, None));
        assert_eq!(event("item/agentMessage/delta", json!({"itemId":"m","delta":"hi"}), none), Payload::TextDelta { item_id: "m".into(), delta: "hi".into() });
    }

    #[test]
    fn compaction_reroutes_and_warnings_become_notices() {
        let c = upserted("thread/compacted", json!({"threadId":"t","turnId":"turn"}), none);
        assert_eq!((c.kind, c.title.as_deref(), c.text.as_str(), c.status.as_deref(), c.turn_id.as_deref(), &c.metadata["turnId"]),
            (ChatItemKind::Artifact, Some("compact_boundary"), "Conversation compacted", Some("completed"), Some("turn"), &json!("turn")));
        let Some(Update::Rerouted(model, card)) = upd("model/rerouted", &json!({"threadId":"t","turnId":"turn","fromModel":"m","toModel":"m-safe","reason":"highRiskCyberActivity"}), None, none) else { panic!("expected reroute") };
        assert_eq!((model.as_str(), card.title.as_deref(), card.text.as_str()), ("m-safe", Some("model_rerouted"), "Model rerouted from m to m-safe (highRiskCyberActivity)"));
        assert!(matches!(upd("model/rerouted", &json!({"to_model":"m2"}), None, none), Some(Update::Rerouted(_, card)) if card.text == "Model rerouted to m2"));
        assert_eq!(upd("model/rerouted", &json!({"fromModel":"m"}), None, none), None);
        let warned = upserted("warning", json!({"threadId":"t","message":"Heads up"}), none);
        assert_eq!((warned.title.as_deref(), warned.text.as_str()), (Some("warning"), "Heads up"));
        assert_eq!(upserted("configWarning", json!({"summary":"Bad config","details":"unknown key","path":"/c.toml"}), none).text, "Bad config\nunknown key");
        assert_eq!((upd("warning", &json!({"message":"  "}), None, none), upd("configWarning", &json!({"details":null}), None, none)), (None, None));
        for status in [json!({"type":"systemError"}), json!("systemError")] {
            assert_eq!(upd("thread/status/changed", &json!({"threadId":"t","status":status}), None, none), Some(Update::SystemError));
        }
        for (status, expected) in [
            (json!({"type":"idle"}), Some(Update::Idle)), (json!({"type":"notLoaded"}), Some(Update::NotLoaded)),
            (json!({"type":"active","activeFlags":[]}), Some(Update::Active)), (json!(null), None),
        ] {
            assert_eq!(upd("thread/status/changed", &json!({"threadId":"t","status":status}), None, none), expected);
        }
    }

    #[tokio::test]
    async fn system_errors_and_reroutes_reach_the_summary() {
        let m = manager();
        let id = open_thread(&m, CodexSettings::default());
        apply(&m, &id, Some("turn"), Update::Rerouted("m2".into(), notice(Some("turn"), "model_rerouted", "Model rerouted to m2".into(), &Value::Null)));
        let snap = m.get_snapshot(&id).unwrap();
        assert_eq!((snap.thread.model.as_deref(), snap.items[0].text.as_str()), (Some("m2"), "Model rerouted to m2"));
        apply(&m, &id, None, Update::SystemError);
        let last_error = || m.get_snapshot(&id).unwrap().thread.last_error;
        assert_eq!(last_error().as_deref(), Some("codex_system_error"));
        m.modify_summary(&id, |t| t.last_error = Some("codex_error: usage limit".into()));
        let seq = m.get_snapshot(&id).unwrap().seq;
        apply(&m, &id, None, Update::SystemError);
        assert_eq!((last_error().as_deref(), m.get_snapshot(&id).unwrap().seq), (Some("codex_error: usage limit"), seq));
    }

    #[test]
    fn side_replaces_btw_in_what_codex_offers() {
        let entry = |name: &str, source: &str| SlashCommandInfo {
            name: name.into(), description: String::new(), source: source.into(), trigger: "/".into(),
            argument_hint: None, aliases: Vec::new(), execution: None,
        };
        let mut cap = capability(Provider::Codex, HarnessSurface::CodexAppServer);
        cap.slash_commands = ["btw", "compact", "status", "deploy"].map(String::from).to_vec();
        cap.slash_command_entries = vec![entry("btw", "builtin"), entry("compact", "builtin"), entry("status", "builtin"), entry("deploy", "skill")];
        offer_side(&mut cap);
        assert_eq!(cap.slash_commands, ["side", "compact", "status", "deploy"]);
        assert_eq!(cap.slash_command_entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["compact", "side", "status", "deploy"]);
        assert_eq!(cap.slash_command_entries[1].source, "builtin");
        let before = cap.clone();
        offer_side(&mut cap);
        assert_eq!(cap, before);
    }

    #[test]
    fn turn_input_carries_images_text_and_named_skills() {
        assert_eq!(input("hi", &[], &[]).0, json!([{"type":"text","text":"hi"}]));
        let images = [Attachment {
            id: "a.png".into(),
            path: "/tmp/nocap-attachments/a.png".into(),
            name: "a.png".into(),
            mime: "image/png",
            size: 10,
            kind: AttachmentKind::Image,
        }];
        let skills = [("deploy".to_string(), "/s/deploy/SKILL.md".to_string())];
        assert_eq!(input("ship $deploy", &images, &skills).0, json!([{"type":"localImage","path":"/tmp/nocap-attachments/a.png"},{"type":"text","text":"ship $deploy"},{"type":"skill","name":"deploy","path":"/s/deploy/SKILL.md"}]));
        let audio = [Attachment {
            id: "m.m4a".into(),
            path: "/tmp/nocap-attachments/m.m4a".into(),
            name: "m.m4a".into(),
            mime: "audio/mp4",
            size: 42,
            kind: AttachmentKind::Audio,
        }];
        assert_eq!(input("transcribe", &audio, &[]).0, json!([{"type":"text","text":format!("{}\ntranscribe", audio[0].text_note())}]));
        let listed = json!({"data":[
            {"cwd":"/w","skills":[{"name":"deploy","path":"/s/deploy/SKILL.md","enabled":true},{"name":"deploy-prod","path":"/s/deploy-prod/SKILL.md"},{"name":"plugin:lint","path":"/p/lint/SKILL.md"},{"name":"off","path":"/s/off/SKILL.md","enabled":false},{"name":"no-path"}]},
            {"cwd":"/other","skills":[{"name":"deploy","path":"/other/deploy/SKILL.md"}]}]});
        let named = |p: &str| named_skills(p, &listed).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert_eq!(named_skills("ship with $deploy.", &listed), [("deploy".into(), "/s/deploy/SKILL.md".into())]);
        assert_eq!(named("$deploy-prod then ($plugin:lint)"), ["deploy-prod", "plugin:lint"]);
        assert_eq!(named("$deploy: now, 그리고 $deploy-prod도"), ["deploy", "deploy-prod"]);
        for prose in ["costs $5", "a$deploy", "$deployment", "$off", "$no-path", "deploy", "$plugin"] { assert!(named(prose).is_empty(), "{prose}"); }
        for code in [
            "run `echo $deploy` please", "``a ` $deploy``", "`$deploy\nstill code`", "```sh\n$deploy\n```\nwhat does this do?",
            "~~~\n$deploy\n```\n$deploy\n~~~", "````\n```\n$deploy\n```\n$deploy\n````", "- item\n    ```\n    $deploy\n    ```", "```\n$deploy",
        ] { assert!(named(code).is_empty(), "{code}"); }
        for prose in [
            "`code` $deploy", "$deploy `$off`", "a ` lone tick $deploy", "`unclosed\n\n$deploy `later`", "```\nx\n```\n$deploy", "```\nx\n`````\n$deploy",
            "```inline``` $deploy", "``a` $deploy",
        ] { assert_eq!(named(prose), ["deploy"], "{prose}"); }
        assert!(named_skills("$deploy", &json!({"data":null})).is_empty());
        assert_eq!((skills_params(Some("/w")), skills_params(None)), (json!({"cwds":["/w"]}), json!({})));
    }

    #[test]
    fn review_targets_and_fork_parameters_match_the_app_server_schema() {
        let target = |arg| review_target(arg).0;
        assert_eq!((target(None), target(Some("  "))), (json!({"type":"uncommittedChanges"}), json!({"type":"uncommittedChanges"})));
        assert_eq!(target(Some("base: main")), json!({"type":"baseBranch","branch":"main"}));
        assert_eq!(target(Some("commit:abc123")), json!({"type":"commit","sha":"abc123"}));
        assert_eq!(target(Some("check the error paths")), json!({"type":"custom","instructions":"check the error paths"}));
        assert_eq!(target(Some("base:")), json!({"type":"custom","instructions":"base:"}));
        assert_eq!(review_target(Some("commit:abc123")).1, "commit abc123");
        let s = CodexSettings { model: Some("m".into()), effort: Some("high".into()), service_tier: Some("fast".into()), approval_policy: Some("on-request".into()), sandbox_mode: Some("workspace-write".into()), api_credit_account_id: None };
        assert_eq!(fork_params("t", true, Some("/w"), &s).unwrap(), json!({"threadId":"t","ephemeral":true,"cwd":"/w","model":"m","approvalPolicy":"on-request","sandbox":"workspace-write","serviceTier":"fast"}));
        assert_eq!(fork_params("t", false, None, &CodexSettings::default()).unwrap(), json!({"threadId":"t","ephemeral":false}));
        assert!(fork_params("t", false, None, &CodexSettings { sandbox_mode: Some("--anything".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn server_and_skill_lists_read_as_text() {
        assert_eq!((mcp_summary(&json!({"data":[]})).as_str(), mcp_summary(&Value::Null).as_str()), ("No MCP servers are configured.", "No MCP servers are configured."));
        let servers = json!({"data":[{"name":"github","tools":{"a":{},"b":{}},"authStatus":"oAuth"},{"name":"files","tools":[{"name":"read"}],"auth_status":{"status":"notLoggedIn"}},{"name":"bare"},{"tools":{}}]});
        assert_eq!(mcp_summary(&servers), "MCP servers (3)\n• github — 2 tools · auth: oAuth\n• files — 1 tool · auth: notLoggedIn\n• bare");
        assert_eq!(skills_summary(&json!({"data":[{"skills":[]}]})), "No skills are installed.");
        let skills = json!({"data":[{"cwd":"/w","skills":[{"name":"deploy","description":"long form","shortDescription":"\n Ship it \nmore"},{"name":"off","description":"가".repeat(200),"enabled":false},{"name":"plain"}]},{"cwd":"/other","skills":[{"name":"deploy","description":"listed twice"}]}]});
        assert_eq!(skills_summary(&skills), format!("Skills (3)\n• $deploy — Ship it\n• $off — {} (disabled)\n• $plain", "가".repeat(140)));
    }

    #[tokio::test]
    async fn a_fork_never_inherits_a_running_turn() {
        let m = manager();
        let id = open_thread(&m, CodexSettings::default());
        let turns = json!([
            {"id":"done","status":"completed","items":[{"type":"userMessage","id":"u","content":[{"type":"text","text":"earlier"}]}]},
            {"id":"live","status":"inProgress","items":[{"type":"commandExecution","id":"cmd","command":"sleep 60","status":"inProgress"},{"type":"agentMessage","id":"a","text":"so far","status":"completed"}]}
        ]);
        restore_forked(&m, &id, &turns);
        let snap = m.get_snapshot(&id).unwrap();
        assert_eq!((snap.thread.active_turn_id, snap.thread.status), (None, ThreadRunStatus::Idle));
        assert_eq!(snap.items.iter().map(|i| (i.id.as_str(), i.status.as_deref())).collect::<Vec<_>>(), [("u", None), ("cmd", Some("interrupted")), ("a", Some("completed"))]);
        let resumed = open_thread(&m, CodexSettings::default());
        restore(&m, &resumed, &turns);
        assert_eq!(m.get_snapshot(&resumed).unwrap().thread.active_turn_id.as_deref(), Some("live"));
    }

    #[test]
    fn patch_updates_keep_the_file_change_item() {
        let started = native_item(&json!({"type":"fileChange","id":"file","status":"inProgress","changes":[{"path":"a","kind":{"type":"update"},"diff":"+old"}]}), Some("turn")).unwrap();
        let params = json!({"threadId":"t","turnId":"turn","itemId":"file","changes":[{"path":"a","kind":{"type":"update"},"diff":"+1"},{"path":"b","kind":{"type":"add"},"diff":"+2"}]});
        let patched = upserted("item/fileChange/patchUpdated", params.clone(), |id| (id == "file").then(|| started.clone()));
        assert_eq!((patched.status.as_deref(), patched.role, patched.kind, &patched.timestamp), (Some("inProgress"), ChatRole::Tool, ChatItemKind::FileChange, &started.timestamp));
        assert_eq!((patched.diff.as_deref(), &patched.metadata["type"], &patched.metadata["changes"]), (Some("--- a\n+++ a\n+1\n--- b\n+++ b\n+2"), &json!("fileChange"), &params["changes"]));
        let fresh = upserted("item/fileChange/patchUpdated", params, none);
        assert_eq!((fresh.kind, fresh.role, fresh.status.as_deref(), fresh.turn_id.as_deref(), fresh.diff.is_some()), (ChatItemKind::FileChange, ChatRole::Tool, Some("inProgress"), Some("turn"), true));
    }

    #[test]
    fn started_settings_use_only_reported_values_and_keep_overrides() {
        let mut s = CodexSettings::default();
        hydrate_started(&json!({"thread":{}, "reasoningEffort":null, "serviceTier":null}), &mut s);
        assert_eq!(s, CodexSettings::default());
        hydrate_started(&json!({"reasoning_effort":"ultra", "thread":{"serviceTier":"priority"}}), &mut s);
        assert_eq!((s.effort.as_deref(), s.service_tier.as_deref()), (Some("ultra"), Some("priority")));
        let chosen = s.clone();
        hydrate_started(&json!({"reasoningEffort":"low", "service_tier":"flex"}), &mut s);
        assert_eq!(s, chosen);
    }

    #[test]
    fn resume_reply_metadata_accepts_both_spellings() {
        let camel = resumed(&json!({"thread":{"id":"t","name":null,"preview":"\n  로그인 버그를 고쳐줘\n자세히","cwd":"/thread/cwd"},"cwd":"/프로젝트/앱","model":"m","reasoningEffort":"ultra","serviceTier":"priority","approvalPolicy":"on-request","sandbox":{"type":"workspaceWrite","writableRoots":["/x"],"networkAccess":true}}));
        assert_eq!(camel, json!({"cwd":"/프로젝트/앱","name":null,"preview":"로그인 버그를 고쳐줘","effort":"ultra","serviceTier":"priority","approvalPolicy":"on-request","sandboxMode":"workspace-write"}));
        let snake = resumed(&json!({"thread":{"id":"t","name":"Fix login","preview":"p","cwd":"/thread/cwd","reasoning_effort":"low","service_tier":"ultrafast"},"approval_policy":"on_request","sandbox_policy":{"mode":"danger_full_access"}}));
        assert_eq!(snake, json!({"cwd":"/thread/cwd","name":"Fix login","preview":"p","effort":"low","serviceTier":"ultrafast","approvalPolicy":"on-request","sandboxMode":"danger-full-access"}));
        assert_eq!(resumed(&json!({"sandbox":"read-only"}))["sandboxMode"], "read-only");
        let foreign = resumed(&json!({"thread":{"id":"t"},"reasoningEffort":null,"serviceTier":"unknown","approvalPolicy":{"granular":{"rules":true}},"sandbox":{"type":"externalSandbox"}}));
        assert!(foreign.as_object().unwrap().values().all(Value::is_null), "{foreign}");
        assert_eq!(resumed(&json!({"thread":{"name":"가".repeat(200)}}))["name"].as_str().unwrap().chars().count(), 80);
    }

    #[test]
    fn resume_reply_carries_its_metadata_in_front_of_the_turns() {
        let mut reply = json!({"thread":{"id":"t","name":"Named","turns":[{"id":"turn-1","items":[]}]},"cwd":"/work","approvalPolicy":"never"});
        carry_resumed(&mut reply);
        let turns = reply["thread"]["turns"].as_array().unwrap();
        assert_eq!((turns.len(), &turns[0][RESUMED]["name"], &turns[0][RESUMED]["cwd"], &turns[0][RESUMED]["approvalPolicy"]), (2, &json!("Named"), &json!("/work"), &json!("never")));
        assert_eq!((&turns[1], &reply["thread"]["id"]), (&json!({"id":"turn-1","items":[]}), &json!("t")));
        let mut bare = json!({"thread":{"id":"t"},"model":"m"});
        carry_resumed(&mut bare);
        assert_eq!((bare["thread"]["turns"].as_array().unwrap().len(), &bare["model"]), (1, &json!("m")));
        for mut odd in [json!({"thread":"t"}), json!({}), json!(null), json!("x")] {
            let before = odd.clone();
            carry_resumed(&mut odd);
            assert_eq!(odd, before);
        }
    }

    #[tokio::test]
    async fn restore_hydrates_what_the_caller_left_unset() {
        let m = manager();
        let meta = json!({"cwd":"/work","name":null,"preview":"first prompt","effort":"ultra","serviceTier":"priority","approvalPolicy":"on-request","sandboxMode":"workspace-write"});
        let turns = json!([{ RESUMED: meta }, {"id":"turn-1","status":"completed","items":[{"type":"userMessage","id":"u","content":[{"type":"text","text":"first prompt"}]},{"type":"contextCompaction","id":"compact"},{"type":"webSearch","id":"ws","query":"q"}]}]);
        let blank = open_thread(&m, CodexSettings::default());
        restore(&m, &blank, &turns);
        let snap = m.get_snapshot(&blank).unwrap();
        assert_eq!((snap.thread.title.as_str(), snap.thread.cwd.as_deref()), ("first prompt", Some("/work")));
        let running = CodexSettings { effort: Some("ultra".into()), service_tier: Some("priority".into()), approval_policy: Some("on-request".into()), sandbox_mode: Some("workspace-write".into()), ..Default::default() };
        assert_eq!((&snap.thread.settings, &m.threads()[&blank].codex_applied), (&ProviderSettings::Codex(running.clone()), &Some(running)));
        assert_eq!((snap.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), snap.thread.active_turn_id), (vec!["u", "ws"], None));

        let asked = CodexSettings { effort: Some("low".into()), service_tier: Some("ultrafast".into()), sandbox_mode: Some("read-only".into()), ..Default::default() };
        let chosen = open_thread(&m, asked.clone());
        m.modify_summary(&chosen, |t| { t.title = "my prompt".into(); t.cwd = Some("/asked".into()); });
        restore(&m, &chosen, &turns);
        let thread = m.get_snapshot(&chosen).unwrap().thread;
        let kept = CodexSettings { approval_policy: Some("on-request".into()), ..asked };
        assert_eq!((thread.title.as_str(), thread.cwd.as_deref(), &thread.settings, &m.threads()[&chosen].codex_applied),
            ("my prompt", Some("/asked"), &ProviderSettings::Codex(kept.clone()), &Some(kept)));
        restore(&m, &chosen, &json!([{ RESUMED: {"name":"Named by Codex"} }]));
        assert_eq!(m.get_snapshot(&chosen).unwrap().thread.title, "Named by Codex");
        let seq = m.get_snapshot(&chosen).unwrap().seq;
        restore(&m, &chosen, &json!([{ RESUMED: resumed(&json!({"thread":{"id":"t"}})) }]));
        assert_eq!(m.get_snapshot(&chosen).unwrap().seq, seq);
    }

    #[tokio::test]
    async fn applied_updates_rename_and_show_retries_until_the_turn_moves() {
        let m = manager();
        let id = open_thread(&m, CodexSettings::default());
        let last_error = || m.get_snapshot(&id).unwrap().thread.last_error;
        apply(&m, &id, None, Update::Title("새 제목".into()));
        assert_eq!(m.get_snapshot(&id).unwrap().thread.title, "새 제목");
        let seq = m.get_snapshot(&id).unwrap().seq;
        apply(&m, &id, None, Update::Title("새 제목".into()));
        assert_eq!(m.get_snapshot(&id).unwrap().seq, seq);
        apply(&m, &id, Some("turn"), Update::Retrying("Reconnecting... 1/5".into()));
        assert_eq!((last_error().as_deref(), m.get_snapshot(&id).unwrap().items.is_empty()), (Some("codex_retry: Reconnecting... 1/5"), true));
        apply(&m, &id, Some("turn"), Update::Event(Payload::TextDelta { item_id: "msg".into(), delta: "back".into() }));
        assert_eq!((last_error(), m.get_snapshot(&id).unwrap().items[0].text.as_str()), (None, "back"));
        apply(&m, &id, Some("turn"), Update::Event(Payload::Error { code: "codex_error".into(), message: "usage limit reached".into() }));
        assert_eq!(last_error().as_deref(), Some("codex_error: usage limit reached"));
        let snap = m.get_snapshot(&id).unwrap();
        let card = snap.items.last().unwrap();
        assert_eq!((card.kind, card.text.as_str()), (ChatItemKind::Error, "usage limit reached"));
        apply(&m, &id, Some("turn"), Update::Event(Payload::TextDelta { item_id: "msg".into(), delta: "!".into() }));
        assert_eq!(last_error().as_deref(), Some("codex_error: usage limit reached"));
    }

    #[test]
    fn subagent_activity_hook_warnings_guardian_and_legacy_patch_diffs_render() {
        let collab = upserted(
            "item/completed",
            json!({
                "item": {
                    "id": "sub-1",
                    "type": "collabAgentToolCall",
                    "tool": "spawnAgent",
                    "prompt": "Audit auth routes",
                    "status": "completed",
                    "agentsStates": { "worker-a": { "status": "completed", "message": "No auth leaks" } }
                }
            }),
            none,
        );
        assert_eq!(collab.kind, ChatItemKind::Subagent);
        assert_eq!(collab.tool_name.as_deref(), Some("spawnAgent"));
        assert!(collab.text.contains("Audit auth routes") && collab.text.contains("No auth leaks"));

        let activity = upserted(
            "item/started",
            json!({
                "item": {
                    "id": "act-1",
                    "type": "subAgentActivity",
                    "agentPath": "researcher",
                    "agentThreadId": "t-sub",
                    "kind": "explore",
                    "model": "gpt-5.4"
                }
            }),
            none,
        );
        assert_eq!((activity.kind, activity.title.as_deref(), activity.tool_name.as_deref()), (ChatItemKind::Subagent, Some("researcher"), Some("explore")));
        assert!(activity.text.contains("gpt-5.4"));

        assert!(upd("hook/completed", &json!({"run": {"eventName": "preToolUse", "status": "completed", "entries": []}}), Some("turn"), none).is_none());
        let blocked = upserted(
            "hook/completed",
            json!({"run": {"eventName": "preToolUse", "status": "blocked", "entries": [{"kind": "stop", "text": "Blocked rm -rf"}]}}),
            none,
        );
        assert_eq!(blocked.title.as_deref(), Some("warning"));
        assert!(blocked.text.contains("Blocked rm -rf"));

        let guardian = upserted("guardianWarning", json!({"message": "Network access flagged"}), none);
        assert_eq!((guardian.title.as_deref(), guardian.text.as_str()), (Some("warning"), "Network access flagged"));

        let diff = legacy_file_changes_diff(&json!({"src/lib.rs": {"type": "add", "content": "pub fn ok() {}\n"}})).unwrap();
        assert!(diff.contains("+++ b/src/lib.rs") && diff.contains("+pub fn ok() {}"));
    }

    #[tokio::test]
    async fn live_child_thread_subagent_streaming_reparents_early_deltas_and_isolates_child_lifecycle() {
        let f = FakeCodex::new();
        let (p, id) = f.thread(Default::default()).await;
        let mut events = f.m.subscribe_thread(&id).unwrap();
        let send = |method: &str, v: Value| notify(&f.m, &p, method, &v);

        send("turn/started", json!({"threadId": id, "turn": {"id": "main-turn"}}));
        send("thread/started", json!({"thread": {"id": "kid-1", "source": {"subAgent": {"threadSpawn": {"parentThreadId": id}}}}}));
        send("thread/started", json!({"thread": {"id": "kid-2", "source": {"sub_agent": {"parent_thread_id": id}}}}));
        send("thread/started", json!({"thread": {"id": "kid-3", "parent_thread_id": id}}));
        send("thread/started", json!({"thread": {"id": "kid-4"}, "parent_thread_id": id}));
        for child in ["kid-1", "kid-2", "kid-3", "kid-4"] {
            assert_eq!(owning_thread(&f.m, &p, child).as_deref(), Some(id.as_str()), "{child}");
        }

        // Child turn/started tracks native_work without overwriting parent's active turn, and child userMessage is dropped.
        send("turn/started", json!({"threadId": "kid-1", "turn": {"id": "kid-turn"}}));
        assert!(lock(&p.native_work).contains("kid-1"));
        assert_eq!(f.m.get_snapshot(&id).unwrap().thread.active_turn_id.as_deref(), Some("main-turn"));
        send("item/completed", json!({"threadId": "kid-1", "turnId": "kid-turn", "item": {"id": "u-sub", "type": "userMessage", "content": [{"type": "text", "text": "subagent prompt"}]}}));
        assert!(f.m.get_snapshot(&id).unwrap().items.is_empty());

        // Early child deltas before collabAgentToolCall get placeholder parent_tool_use_id and O(1) subsequent deltas.
        send("item/agentMessage/delta", json!({"threadId": "kid-1", "turnId": "kid-turn", "itemId": "m1", "delta": "Hel"}));
        send("item/agentMessage/delta", json!({"threadId": "kid-1", "turnId": "kid-turn", "itemId": "m1", "delta": "lo"}));
        send("item/reasoning/summaryTextDelta", json!({"threadId": "kid-1", "turnId": "kid-turn", "itemId": "r1", "delta": "Think"}));
        send("item/reasoning/textDelta", json!({"threadId": "kid-1", "turnId": "kid-turn", "itemId": "r1", "delta": "ing"}));
        send("item/commandExecution/outputDelta", json!({"threadId": "kid-1", "turnId": "kid-turn", "itemId": "c1", "delta": "ok\n"}));

        let early = f.m.get_snapshot(&id).unwrap().items;
        assert_eq!(early.len(), 3);
        let m1 = early.iter().find(|i| i.id == "sub:kid-1:m1").unwrap();
        assert_eq!(
            (m1.kind, m1.role, m1.text.as_str(), m1.status.as_deref(), m1.parent_tool_use_id.as_deref(), m1.turn_id.as_deref(), &m1.metadata["agent_id"]),
            (ChatItemKind::Message, ChatRole::Assistant, "Hello", Some("inProgress"), Some("codex-sub:kid-1"), Some("main-turn"), &json!("kid-1"))
        );
        let r1 = early.iter().find(|i| i.id == "sub:kid-1:r1").unwrap();
        assert_eq!((r1.kind, r1.text.as_str(), r1.parent_tool_use_id.as_deref()), (ChatItemKind::Reasoning, "Thinking", Some("codex-sub:kid-1")));
        let c1 = early.iter().find(|i| i.id == "sub:kid-1:c1").unwrap();
        assert_eq!((c1.kind, c1.role, c1.text.as_str(), c1.parent_tool_use_id.as_deref()), (ChatItemKind::Command, ChatRole::Tool, "ok\n", Some("codex-sub:kid-1")));

        let recorded: Vec<Payload> = std::iter::from_fn(|| events.try_recv().ok()).map(|e| e.payload).collect();
        assert!(recorded.iter().any(|p| matches!(p, Payload::TextDelta { item_id, delta } if item_id == "sub:kid-1:m1" && delta == "lo")));
        assert!(recorded.iter().any(|p| matches!(p, Payload::ReasoningDelta { item_id, delta } if item_id == "sub:kid-1:r1" && delta == "ing")));

        // collabAgentToolCall binds newThreadId, receiverThreadId, and agentsStates keys, and re-parents early items.
        send("item/started", json!({
            "threadId": id,
            "turnId": "main-turn",
            "item": {
                "id": "collab-1",
                "type": "collabAgentToolCall",
                "tool": "spawnAgent",
                "newThreadId": "kid-1",
                "receiverThreadId": "kid-5",
                "agentsStates": { "kid-6": { "status": "running" } }
            }
        }));
        send("item/completed", json!({"threadId": "kid-5", "turnId": "t5", "item": {"id": "m5", "type": "agentMessage", "text": "from 5"}}));
        send("item/completed", json!({"threadId": "kid-6", "turnId": "t6", "item": {"id": "m6", "type": "agentMessage", "text": "from 6"}}));

        let snap = f.m.get_snapshot(&id).unwrap();
        for sub_id in ["sub:kid-1:m1", "sub:kid-1:r1", "sub:kid-1:c1", "sub:kid-5:m5", "sub:kid-6:m6"] {
            let it = snap.items.iter().find(|i| i.id == sub_id).unwrap();
            assert_eq!(it.parent_tool_use_id.as_deref(), Some("collab-1"), "{sub_id}");
        }
        assert_eq!(message_items(&snap.items).count(), 0, "subagent messages never enter handover");

        // Child turn/completed and thread/status/changed release native_work without completing parent's turn.
        send("turn/completed", json!({"threadId": "kid-1", "turn": {"id": "kid-turn", "status": "completed"}}));
        send("thread/status/changed", json!({"threadId": "kid-1", "status": {"type": "idle"}}));
        assert!(!lock(&p.native_work).contains("kid-1"));
        assert_eq!(f.m.get_snapshot(&id).unwrap().thread.active_turn_id.as_deref(), Some("main-turn"));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn params_and_start_omit_approvals_reviewer_when_unset_and_preserve_workspace_write_sandbox() {
        assert_eq!(params(Some("/w"), &CodexSettings::default()), json!({"cwd": "/w"}));
        let with_pol = CodexSettings { approval_policy: Some("on-request".into()), ..Default::default() };
        assert_eq!(params(Some("/w"), &with_pol), json!({"cwd": "/w", "approvalPolicy": "on-request", "approvalsReviewer": "user"}));

        let f = FakeCodex::new();
        let (p, id) = f.thread(CodexSettings::default()).await;
        f.m.modify_summary(&id, |t| t.native_resume_id = Some("native".into()));

        let full_sb = json!({"type": "workspaceWrite", "writableRoots": ["/extra"], "networkAccess": true});
        std::fs::write(
            f.dir.join("defaults"),
            format!("\"result\":{}\n", json!({
                "thread": {"id": "ephem-1"},
                "model": "m",
                "approvalPolicy": "untrusted",
                "approvalsReviewer": "guardian",
                "sandbox": full_sb,
            })),
        )
        .unwrap();

        let ws_write = CodexSettings { sandbox_mode: Some("workspace-write".into()), ..Default::default() };
        start(&f.m, &p, &id, json!([]), Some("/w"), &ws_write, &CodexSettings::default()).await.unwrap();
        assert_eq!(f.sent("thread/start").pop().unwrap(), json!({"ephemeral": true, "cwd": "/w", "sandbox": "workspace-write"}));
        let sent_turn = f.sent("turn/start").pop().unwrap();
        assert_eq!(sent_turn["sandboxPolicy"], full_sb);
        assert!(sent_turn.get("approvalsReviewer").is_none());

        // Resetting approval_policy copies approvalsReviewer when defaults provides a string.
        start(&f.m, &p, &id, json!([]), Some("/w"), &CodexSettings::default(), &with_pol).await.unwrap();
        let reset_with_rev = f.sent("turn/start").pop().unwrap();
        assert_eq!((&reset_with_rev["approvalPolicy"], &reset_with_rev["approvalsReviewer"]), (&json!("untrusted"), &json!("guardian")));

        // Minimal mock returning readOnly and no approvalsReviewer falls back cleanly.
        std::fs::write(
            f.dir.join("defaults"),
            format!("\"result\":{}\n", json!({
                "thread": {"id": "ephem-2"},
                "model": "m",
                "approvalPolicy": "on-request",
                "sandbox": {"type": "readOnly"},
            })),
        )
        .unwrap();
        start(&f.m, &p, &id, json!([]), Some("/w"), &CodexSettings::default(), &with_pol).await.unwrap();
        let reset_no_rev = f.sent("turn/start").pop().unwrap();
        assert_eq!(reset_no_rev["approvalPolicy"], "on-request");
        assert!(reset_no_rev.get("approvalsReviewer").is_none());

        start(&f.m, &p, &id, json!([]), Some("/w"), &ws_write, &CodexSettings::default()).await.unwrap();
        assert_eq!(f.sent("turn/start").pop().unwrap()["sandboxPolicy"], json!({"type": "workspaceWrite"}));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn command_approvals_support_available_decisions_and_execpolicy_amendments() {
        let f = FakeCodex::new();
        let (p, id) = f.thread(Default::default()).await;

        let wire_amend = json!({"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["cargo", "test"]}});
        approval(
            &f.m,
            &p,
            &json!(901),
            "item/commandExecution/requestApproval",
            &json!({
                "threadId": id,
                "command": "cargo test --all",
                "availableDecisions": ["accept", wire_amend, "decline"],
            }),
        );
        let a1 = f.m.get_snapshot(&id).unwrap().pending_approvals.remove(0);
        assert_eq!(a1.options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), ["accept", "accept_execpolicy", "decline"]);
        assert_eq!(a1.options[1].label, "Always allow `cargo test`");
        f.m.resolve_approval(
            &a1.approval_id,
            ApprovalResolution { decision: "accept_execpolicy".into(), revision: Some(a1.revision), answers: None, updated_input: None },
        )
        .unwrap();
        assert_eq!(answer_to(&f, 901).await, json!({"decision": wire_amend}));

        approval(
            &f.m,
            &p,
            &json!(902),
            "item/commandExecution/requestApproval",
            &json!({
                "threadId": id,
                "command": "git status -sb",
                "proposedExecpolicyAmendment": ["git", "status"],
            }),
        );
        let a2 = f.m.get_snapshot(&id).unwrap().pending_approvals.remove(0);
        assert_eq!(
            a2.options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            ["accept", "accept_session", "accept_execpolicy", "decline", "cancel"]
        );
        assert_eq!(a2.options[2].label, "Always allow `git status`");
        f.m.resolve_approval(
            &a2.approval_id,
            ApprovalResolution { decision: "accept_execpolicy".into(), revision: Some(a2.revision), answers: None, updated_input: None },
        )
        .unwrap();
        assert_eq!(
            answer_to(&f, 902).await,
            json!({"decision": {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["git", "status"]}}})
        );

        approval(
            &f.m,
            &p,
            &json!(903),
            "item/commandExecution/requestApproval",
            &json!({
                "threadId": id,
                "command": "rm -rf tmp",
                "suppressAlwaysAllowRule": true,
                "proposedExecpolicyAmendment": ["rm", "-rf"],
            }),
        );
        let a3 = f.m.get_snapshot(&id).unwrap().pending_approvals.remove(0);
        assert!(!a3.options.iter().any(|o| o.id == "accept_execpolicy"));
        f.m.resolve_approval(
            &a3.approval_id,
            ApprovalResolution { decision: "decline".into(), revision: Some(a3.revision), answers: None, updated_input: None },
        )
        .unwrap();
        assert_eq!(answer_to(&f, 903).await, json!({"decision": "decline"}));
        f.m.shutdown().await;
    }

    #[test]
    fn native_item_formats_image_view_and_image_generation() {
        let iv = native_item(&json!({"type": "imageView", "id": "iv-1", "path": "/tmp/a.png"}), Some("t1")).unwrap();
        assert_eq!(
            (iv.kind, iv.text.as_str(), iv.title.as_deref(), iv.tool_name.as_deref()),
            (ChatItemKind::Artifact, "/tmp/a.png", Some("Viewed image"), Some("image_view"))
        );

        let started = native_item(&json!({"type": "imageGeneration", "id": "ig-1", "status": "inProgress"}), Some("t1")).unwrap();
        assert_eq!(
            (started.kind, started.role, started.title.as_deref(), started.tool_name.as_deref(), started.status.as_deref(), started.text.as_str()),
            (ChatItemKind::ToolCall, ChatRole::Tool, Some("Image generation"), Some("image_generation"), Some("inProgress"), "")
        );

        let big = "A".repeat(5000);
        let done = native_item(
            &json!({
                "type": "imageGeneration",
                "id": "ig-1",
                "status": "completed",
                "revisedPrompt": "A neon skyline",
                "savedPath": "/tmp/skyline.png",
                "result": big,
            }),
            Some("t1"),
        )
        .unwrap();
        assert_eq!(done.text, "A neon skyline\n\nSaved to: /tmp/skyline.png");
        assert_eq!(done.metadata["result"], "<5000 bytes>");

        let failed = native_item(
            &json!({
                "type": "imageGeneration",
                "id": "ig-2",
                "status": "failed",
                "result": "AAAA",
                "error": {"message": "generation failed"},
            }),
            None,
        )
        .unwrap();
        assert_eq!((failed.text.as_str(), failed.metadata["result"].as_str()), ("generation failed", Some("AAAA")));
    }

    #[tokio::test]
    async fn live_skills_cache_records_mentions_refreshes_only_with_cwd_and_clears_on_retire() {
        let f = FakeCodex::new();
        let cwd = f.dir.display().to_string();
        std::fs::write(
            f.dir.join("skills"),
            format!(
                "{}\n",
                json!({
                    "data": [{
                        "cwd": cwd,
                        "skills": [
                            {"name": "deploy", "shortDescription": "Ship release", "path": "/s/deploy/SKILL.md", "enabled": true},
                            {"name": "legacy", "description": "Old flow", "path": "/s/legacy/SKILL.md", "enabled": false},
                        ]
                    }]
                })
            ),
        )
        .unwrap();

        f.m.inner.codex.refresh_live_skills(Some(&cwd)).await;
        assert_eq!(f.spawned(), 0, "refresh never spawns an app-server");
        assert!(f.m.inner.codex.cached_live_commands(Some(&cwd)).0.is_empty());

        probe(&f.m).await;
        assert!(f.sent("skills/list").is_empty(), "probe never sends skills/list without cwd");
        f.m.inner.codex.refresh_live_skills(None).await;
        assert!(f.sent("skills/list").is_empty(), "refresh without cwd sends nothing");

        let p = f.m.inner.codex.connection(&f.m).await.unwrap();
        let used = mentioned_skills(&p, Some(&cwd), "please $deploy now").await;
        assert_eq!(used, [("deploy".into(), "/s/deploy/SKILL.md".into())]);
        let (enabled, disabled) = f.m.inner.codex.cached_live_commands(Some(&cwd));
        assert_eq!(enabled.len(), 1);
        assert_eq!(
            (enabled[0].name.as_str(), enabled[0].description.as_str(), enabled[0].source.as_str(), enabled[0].trigger.as_str(), enabled[0].argument_hint.as_deref()),
            ("deploy", "Ship release", "skill", "$", None)
        );
        assert_eq!(disabled, HashSet::from(["legacy".to_owned()]));

        f.m.reset_codex_runtime().await;
        assert_eq!(f.m.inner.codex.cached_live_commands(Some(&cwd)), (Vec::new(), HashSet::new()));
        f.m.inner.codex.connection(&f.m).await.unwrap();
        f.m.inner.codex.refresh_live_skills(Some(&cwd)).await;
        assert_eq!(f.m.inner.codex.cached_live_commands(Some(&cwd)).0.len(), 1);
        f.m.shutdown().await;
    }
}
