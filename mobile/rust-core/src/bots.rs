use std::{
    future::Future,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{runtime::{Builder, Runtime}, time::sleep};
use url::Url;
use crate::{
    client::{BodyError, path_failure, read_bounded_body, rejected_at_edge},
    validate_endpoint_url,
};

const BOTS_GET_TIMEOUT: Duration = Duration::from_secs(20);
const BOTS_MUTATE_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_RUNS_LIMIT: i32 = 1;
const MAX_RUNS_LIMIT: i32 = 50;
const MAX_MOBILE_RUN_TEXT_BYTES: usize = 32 * 1024;
const MAX_REMOTE_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;

static BOTS_RT: OnceLock<Result<Runtime, String>> = OnceLock::new();
static BOTS_HTTP: Mutex<Option<Arc<reqwest::Client>>> = Mutex::new(None);

fn bots_runtime() -> Result<&'static Runtime, String> {
    BOTS_RT
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("nocap-mobile-bots")
                .enable_all()
                .build()
                .map_err(|_| "Could not start mobile bots runtime".into())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn bots_http_client() -> Result<Arc<reqwest::Client>, String> {
    let mut slot = BOTS_HTTP.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(client) = &*slot {
        return Ok(client.clone());
    }
    let client = Arc::new(
        reqwest::Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(15))
            .pool_max_idle_per_host(4)
            .build()
            .map_err(|_| "Could not initialize secure HTTP")?,
    );
    *slot = Some(client.clone());
    Ok(client)
}

pub(crate) fn reset_bots_http_client() {
    *BOTS_HTTP.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn run_blocking<T: Send>(future: impl Future<Output = Result<T, String>> + Send) -> Result<T, String> {
    let rt = bots_runtime()?;
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| s.spawn(|| rt.block_on(future)).join())
            .unwrap_or_else(|_| Err("Request failed".into()))
    } else {
        rt.block_on(future)
    }
}

#[optimize(size)]
fn json_envelope(res: Result<Value, String>) -> String {
    res.unwrap_or_else(|error| json!({ "ok": false, "error": error })).to_string()
}

fn bearer_header(bearer_token: &str) -> Result<HeaderValue, String> {
    let trimmed = bearer_token.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Invalid device authorization".into());
    }
    let mut auth = HeaderValue::from_str(&format!("Bearer {trimmed}"))
        .map_err(|_| "Invalid device authorization")?;
    auth.set_sensitive(true);
    Ok(auth)
}

fn candidate_bases(endpoint: &str) -> Result<Vec<String>, String> {
    let mut bases = Vec::new();
    let mut first_err = None;
    for line in endpoint.split('\n').map(str::trim).filter(|s| !s.is_empty()) {
        match validate_endpoint_url(line) {
            Ok(norm) => {
                if !bases.contains(&norm.http_base) {
                    bases.push(norm.http_base);
                }
            }
            Err(err) => {
                first_err.get_or_insert(err);
            }
        }
    }
    if bases.is_empty() {
        return Err(first_err.unwrap_or_else(|| "Invalid endpoint URL".into()));
    }
    Ok(bases)
}

fn validate_segment<'a>(raw: &'a str, err_code: &'static str) -> Result<&'a str, String> {
    let s = raw.trim();
    if s.is_empty()
        || s == "."
        || s == ".."
        || s.len() > 256
        || s.chars().any(|c| c == '/' || c == '\\' || c.is_control())
    {
        return Err(err_code.into());
    }
    Ok(s)
}

fn build_remote_url(base: &str, segments: &[&str], query: &[(&str, &str)]) -> Result<String, String> {
    let mut url = Url::parse(base).map_err(|_| "Invalid endpoint URL")?;
    {
        let mut path = url.path_segments_mut().map_err(|_| "Invalid endpoint URL")?;
        path.pop_if_empty();
        path.extend(["api", "remote"]);
        path.extend(segments.iter().copied());
    }
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in query {
            pairs.append_pair(k, v);
        }
    }
    Ok(url.into())
}

fn http_certificate_rejected(error: &reqwest::Error) -> bool {
    let mut cause = std::error::Error::source(error);
    while let Some(err) = cause {
        let debug = format!("{err:?}");
        if debug.contains("InvalidCertificate") || debug.contains("Certificate") {
            return true;
        }
        cause = err.source();
    }
    false
}

fn classify_transport_err(error: &reqwest::Error) -> &'static str {
    if http_certificate_rejected(error) {
        "tls_verification_failed"
    } else {
        "mac_unreachable"
    }
}

#[derive(Debug, Clone, Copy)]
enum ScopeKind {
    ReadOnly,
    Write,
    Approvals,
}

impl ScopeKind {
    fn forbidden_default(self) -> &'static str {
        match self {
            Self::ReadOnly => "access denied",
            Self::Write => "write access required",
            Self::Approvals => "approval access required",
        }
    }
}

#[derive(Deserialize)]
struct ErrorProbe<'a> {
    op: Option<&'a str>,
    code: Option<&'a str>,
    error: Option<&'a str>,
    message: Option<&'a str>,
}

#[optimize(size)]
fn parse_error_code(bytes: &[u8], status: reqwest::StatusCode, scope: ScopeKind) -> String {
    if let Ok(probe) = serde_json::from_slice::<ErrorProbe<'_>>(bytes) {
        let code = if probe.op == Some("error") { probe.code } else { probe.error };
        if matches!(code, Some("auth_revoked" | "unauthorized")) {
            return "auth_revoked".into();
        }
        if let Some(msg) = probe.error.or(probe.message).or(probe.code) {
            let trimmed = msg.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    match status.as_u16() {
        401 => "auth_revoked".into(),
        403 => scope.forbidden_default().into(),
        404 => "not_found".into(),
        409 => "already_running".into(),
        code => format!("http_{code}"),
    }
}

/// Projects any raw filesystem path or project string down to its final folder basename only,
/// ensuring raw Mac home directories (e.g. `/Users/alice/work/repo`) never cross into mobile UI.
pub fn project_folder_basename(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_prefix("\\\\?\\")
        .trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    // `/` and `\` are single-byte ASCII separators, so `base` always begins on a UTF-8 boundary.
    let base_bytes = trimmed
        .as_bytes()
        .rsplit_once(|&b| b == b'/' || b == b'\\')
        .map_or(trimmed.as_bytes(), |(_, base)| base);
    let last = std::str::from_utf8(base_bytes).ok()?.trim();
    if last.is_empty()
        || last == "."
        || last == ".."
        || last == "~"
        || (last.len() == 2 && last.as_bytes()[1] == b':' && last.as_bytes()[0].is_ascii_alphabetic())
    {
        return None;
    }
    Some(last.to_owned())
}

fn extract_reason_code(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Object(map) => map
            .get("kind")
            .or_else(|| map.get("reason"))
            .or_else(|| map.get("code"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        _ => None,
    }
}

struct ScheduleSummary {
    kind: Option<String>,
    cron_expr: Option<String>,
    interval_mins: Option<i64>,
    timezone: String,
    active_hours_start: Option<i64>,
    active_hours_end: Option<i64>,
    summary: Option<String>,
}

fn format_schedule_summary(schedule_obj: &Map<String, Value>) -> ScheduleSummary {
    let timezone = schedule_obj
        .get("timezone")
        .and_then(Value::as_str)
        .unwrap_or("local")
        .to_owned();
    let (active_hours_start, active_hours_end) = schedule_obj
        .get("active_hours")
        .and_then(Value::as_object)
        .map(|ah| {
            (
                ah.get("start_hour").and_then(Value::as_i64),
                ah.get("end_hour").and_then(Value::as_i64),
            )
        })
        .unwrap_or((None, None));

    let inner = schedule_obj
        .get("schedule")
        .and_then(Value::as_object)
        .unwrap_or(schedule_obj);
    let kind = inner
        .get("kind")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let cron_expr = inner
        .get("expr")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let interval_mins = inner
        .get("every_mins")
        .or_else(|| inner.get("interval_mins"))
        .and_then(Value::as_i64);

    let summary = match kind.as_deref() {
        Some("cron") => cron_expr.clone().map(|e| format!("cron {e}")),
        Some("interval") => interval_mins.map(|m| {
            if m >= 60 && m % 60 == 0 {
                format!("every {}h", m / 60)
            } else {
                format!("every {m}m")
            }
        }),
        Some("manual_only") => Some("manual".into()),
        _ => None,
    };
    ScheduleSummary {
        kind,
        cron_expr,
        interval_mins,
        timezone,
        active_hours_start,
        active_hours_end,
        summary,
    }
}

#[optimize(size)]
fn normalize_bot_summary(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let spec = obj.get("spec").and_then(Value::as_object);
    let field = |key: &str| -> Option<&Value> {
        obj.get(key).or_else(|| spec.and_then(|s| s.get(key)))
    };

    let id = field("id").and_then(Value::as_str)?.trim();
    if id.is_empty() {
        return None;
    }
    let name = field("name")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_owned();

    let raw_project = field("project")
        .and_then(Value::as_str)
        .and_then(project_folder_basename)
        .or_else(|| {
            field("cwd")
                .and_then(Value::as_str)
                .and_then(project_folder_basename)
        })
        .unwrap_or_default();

    let schedule_map = field("schedule").and_then(Value::as_object);
    let sched = if let Some(sm) = schedule_map {
        format_schedule_summary(sm)
    } else {
        ScheduleSummary {
            kind: field("schedule_kind").and_then(Value::as_str).map(ToOwned::to_owned),
            cron_expr: field("cron_expr").and_then(Value::as_str).map(ToOwned::to_owned),
            interval_mins: field("interval_mins").and_then(Value::as_i64),
            timezone: field("timezone").and_then(Value::as_str).unwrap_or("local").to_owned(),
            active_hours_start: field("active_hours_start").and_then(Value::as_i64),
            active_hours_end: field("active_hours_end").and_then(Value::as_i64),
            summary: None,
        }
    };
    let schedule_summary = field("schedule_summary")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or(sched.summary);

    let gate = field("gate").and_then(Value::as_object);
    let min_surplus_pct = obj
        .get("min_surplus_pct")
        .or_else(|| gate.and_then(|g| g.get("min_surplus_pct")))
        .and_then(Value::as_f64)
        .unwrap_or(15.0);
    let safety_margin_pct = obj
        .get("safety_margin_pct")
        .or_else(|| gate.and_then(|g| g.get("safety_margin_pct")))
        .and_then(Value::as_f64)
        .unwrap_or(10.0);
    let max_runs_per_day = obj
        .get("max_runs_per_day")
        .or_else(|| gate.and_then(|g| g.get("max_runs_per_day")))
        .and_then(Value::as_i64)
        .unwrap_or(6);

    let enabled = field("enabled").and_then(Value::as_bool).unwrap_or(true);
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or(if enabled { "idle" } else { "paused" });
    let permission_mode = field("permission_mode")
        .and_then(Value::as_str)
        .unwrap_or("read_only");
    let last_gate_denial = obj.get("last_gate_denial").and_then(extract_reason_code);

    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("name".into(), json!(name));
    if let Some(desc) = field("description").and_then(Value::as_str) {
        out.insert("description".into(), json!(desc));
    }
    if let Some(tpl) = field("template_id").and_then(Value::as_str) {
        out.insert("template_id".into(), json!(tpl));
    }
    out.insert("enabled".into(), json!(enabled));
    out.insert("status".into(), json!(status));
    if let Some(p) = field("provider").and_then(Value::as_str) {
        out.insert("provider".into(), json!(p));
    }
    if let Some(aid) = field("account_id").and_then(Value::as_str) {
        out.insert("account_id".into(), json!(aid));
    }
    if let Some(alabel) = field("account_label").and_then(Value::as_str) {
        out.insert("account_label".into(), json!(alabel));
    }
    if let Some(model) = field("model").and_then(Value::as_str) {
        out.insert("model".into(), json!(model));
    }
    out.insert("project".into(), json!(raw_project));
    out.insert("permission_mode".into(), json!(permission_mode));
    if let Some(ss) = schedule_summary {
        out.insert("schedule_summary".into(), json!(ss));
    }
    if let Some(sk) = sched.kind {
        out.insert("schedule_kind".into(), json!(sk));
    }
    if let Some(ce) = sched.cron_expr {
        out.insert("cron_expr".into(), json!(ce));
    }
    if let Some(im) = sched.interval_mins {
        out.insert("interval_mins".into(), json!(im));
    }
    out.insert("timezone".into(), json!(sched.timezone));
    if let Some(s) = sched.active_hours_start {
        out.insert("active_hours_start".into(), json!(s));
    }
    if let Some(e) = sched.active_hours_end {
        out.insert("active_hours_end".into(), json!(e));
    }
    out.insert("min_surplus_pct".into(), json!(min_surplus_pct));
    out.insert("safety_margin_pct".into(), json!(safety_margin_pct));
    out.insert("max_runs_per_day".into(), json!(max_runs_per_day));
    if let Some(next_run) = obj.get("next_run_at").and_then(Value::as_str) {
        out.insert("next_run_at".into(), json!(next_run));
    }
    if let Some(last_run) = obj.get("last_run_at").and_then(Value::as_str) {
        out.insert("last_run_at".into(), json!(last_run));
    }
    if let Some(outcome) = obj.get("last_outcome").and_then(Value::as_str) {
        out.insert("last_outcome".into(), json!(outcome));
    }
    out.insert(
        "runs_today".into(),
        json!(obj.get("runs_today").and_then(Value::as_i64).unwrap_or(0)),
    );
    out.insert(
        "spend_today_usd".into(),
        json!(obj.get("spend_today_usd").and_then(Value::as_f64).unwrap_or(0.0)),
    );
    out.insert(
        "consecutive_failures".into(),
        json!(obj.get("consecutive_failures").and_then(Value::as_i64).unwrap_or(0)),
    );
    if let Some(backoff) = obj.get("backoff_until").and_then(Value::as_str) {
        out.insert("backoff_until".into(), json!(backoff));
    }
    out.insert(
        "pending_needs_you_count".into(),
        json!(obj.get("pending_needs_you_count").and_then(Value::as_i64).unwrap_or(0)),
    );
    if let Some(denial) = last_gate_denial {
        out.insert("last_gate_denial".into(), json!(denial));
    }
    Some(Value::Object(out))
}

/// Clones `obj`, truncating `text_keys` as they are copied so oversized logs are never duplicated.
fn clone_with_capped_text(obj: &Map<String, Value>, text_keys: &[&str]) -> Map<String, Value> {
    obj.iter()
        .map(|(key, value)| {
            let value = match value {
                Value::String(text) if text_keys.contains(&key.as_str()) => {
                    Value::String(cap_mobile_text(text, MAX_MOBILE_RUN_TEXT_BYTES))
                }
                other => other.clone(),
            };
            (key.clone(), value)
        })
        .collect()
}

fn cap_mobile_text(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    const SUFFIX: &str = "\n… [truncated]";
    let capped = if max_bytes <= SUFFIX.len() {
        let mut end = max_bytes.min(raw.len());
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        raw[..end].to_owned()
    } else {
        let budget = max_bytes - SUFFIX.len();
        let mut end = budget.min(raw.len());
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        let mut s = String::with_capacity(end + SUFFIX.len());
        s.push_str(&raw[..end]);
        s.push_str(SUFFIX);
        s
    };
    debug_assert!(capped.len() <= max_bytes);
    capped
}

#[optimize(size)]
fn normalize_run_summary(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let id = obj.get("id").and_then(Value::as_str)?.trim();
    if id.is_empty() {
        return None;
    }
    let mut out = clone_with_capped_text(obj, &["output_redacted", "diff_redacted"]);
    // Never pass raw Mac filesystem paths across JNI; keep only worktree basename if present.
    if let Some(wt_raw) = out.remove("worktree_path")
        && let Some(wt_str) = wt_raw.as_str()
        && let Some(folder) = project_folder_basename(wt_str)
    {
        out.entry("worktree_folder".to_owned()).or_insert_with(|| json!(folder));
    }
    if let Some(cwd_raw) = out.remove("cwd")
        && let Some(cwd_str) = cwd_raw.as_str()
        && let Some(folder) = project_folder_basename(cwd_str)
    {
        out.entry("project".to_owned()).or_insert_with(|| json!(folder));
    }
    Some(Value::Object(out))
}

#[optimize(size)]
fn normalize_dry_run_report(raw: &Value) -> Option<Value> {
    let target = raw
        .get("dry_run")
        .or_else(|| raw.get("report"))
        .or_else(|| raw.get("gate"))
        .unwrap_or(raw);
    let obj = target.as_object()?;
    let admitted = obj.get("admitted").and_then(Value::as_bool)?;
    let mut out = obj.clone();
    out.insert("admitted".into(), json!(admitted));
    if let Some(reason) = obj.get("deny_reason").and_then(extract_reason_code) {
        out.insert("deny_reason".into(), json!(reason));
    } else {
        out.remove("deny_reason");
    }
    if let Some(candidates) = obj.get("candidates").and_then(Value::as_array) {
        let normalized_candidates: Vec<Value> = candidates
            .iter()
            .filter_map(|c| {
                let mut co = c.as_object()?.clone();
                if let Some(r) = c.get("deny_reason").and_then(extract_reason_code) {
                    co.insert("deny_reason".into(), json!(r));
                } else {
                    co.remove("deny_reason");
                }
                Some(Value::Object(co))
            })
            .collect();
        out.insert("candidates".into(), Value::Array(normalized_candidates));
    }
    Some(Value::Object(out))
}

#[optimize(size)]
fn normalize_needs_you_item(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let id = obj.get("id").and_then(Value::as_str)?.trim();
    if id.is_empty() {
        return None;
    }
    let mut out = clone_with_capped_text(obj, &["diff_preview"]);
    let project = out
        .remove("project")
        .and_then(|v| v.as_str().and_then(project_folder_basename))
        .or_else(|| {
            out.remove("cwd")
                .and_then(|v| v.as_str().and_then(project_folder_basename))
        });
    out.remove("cwd");
    out.remove("worktree_path");
    if let Some(p) = project {
        out.insert("project".into(), json!(p));
    }
    Some(Value::Object(out))
}

async fn send_request_once(
    client: &Arc<reqwest::Client>,
    method: reqwest::Method,
    url: &str,
    auth: &HeaderValue,
    timeout: Duration,
    body: Option<&Value>,
) -> reqwest::Result<reqwest::Response> {
    let build = |client: &reqwest::Client| {
        let builder = client.request(method.clone(), url).header(AUTHORIZATION, auth.clone());
        if let Some(json_body) = body { builder.json(json_body) } else { builder }
    };
    #[cfg(test)]
    if let Ok(built) = build(client).timeout(timeout).build()
        && let Some(resp) = test_fixtures::send(built).await
    {
        return resp;
    }
    crate::client::send_bot_http(client.clone(), url, timeout, method == reqwest::Method::GET, build).await
}

/// Tries the candidates in order, one at a time. A GET moves on after any path failure. A mutation
/// carries no command id, so it moves on only when the Mac provably never received it.
struct BotEndpointReq<'a> {
    method: reqwest::Method,
    segments: &'a [&'a str],
    query: &'a [(&'a str, &'a str)],
    timeout: Duration,
    body: Option<&'a Value>,
    retry_transient_get: bool,
}

async fn request_across_candidates(
    bases: &[String],
    auth: &HeaderValue,
    req: BotEndpointReq<'_>,
) -> Result<(String, reqwest::StatusCode, Vec<u8>), String> {
    let client = bots_http_client()?;
    let is_read = req.method == reqwest::Method::GET;
    let mut path_answer = None;
    for base in bases {
        let url = build_remote_url(base, req.segments, req.query)?;
        let mut resp_res =
            send_request_once(&client, req.method.clone(), &url, auth, req.timeout, req.body).await;
        if req.retry_transient_get
            && is_read
            && matches!(&resp_res, Ok(r) if path_failure(r.status()))
        {
            sleep(Duration::from_millis(250)).await;
            resp_res =
                send_request_once(&client, req.method.clone(), &url, auth, req.timeout, req.body).await;
        }
        let resp = match resp_res {
            Ok(resp) => resp,
            Err(err) if (is_read || err.is_connect()) && !http_certificate_rejected(&err) => continue,
            Err(err) => return Err(classify_transport_err(&err).into()),
        };
        let status = resp.status();
        let bytes = match read_bounded_body(resp, MAX_REMOTE_HTTP_BODY_BYTES).await {
            Ok(bytes) => bytes,
            Err(BodyError::TooLarge) => return Err("response_too_large".into()),
            Err(BodyError::Transport(err)) if is_read && !http_certificate_rejected(&err) => continue,
            Err(BodyError::Transport(err)) => return Err(classify_transport_err(&err).into()),
        };
        let try_next = if is_read { path_failure(status) } else { rejected_at_edge(status, &bytes) };
        let answer = (base.clone(), status, bytes);
        if !try_next {
            return Ok(answer);
        }
        path_answer.get_or_insert(answer);
    }
    path_answer.ok_or_else(|| "mac_unreachable".into())
}

#[optimize(size)]
pub fn fetch_remote_bots(endpoint: &str, bearer: &str) -> String {
    json_envelope(run_blocking(async {
        let (bases, auth) = (candidate_bases(endpoint)?, bearer_header(bearer)?);
        let (active_base, status, bytes) = request_across_candidates(
            &bases,
            &auth,
            BotEndpointReq {
                method: reqwest::Method::GET,
                segments: &["bots"],
                query: &[],
                timeout: BOTS_GET_TIMEOUT,
                body: None,
                retry_transient_get: true,
            },
        )
        .await?;
        if !status.is_success() {
            return Err(parse_error_code(&bytes, status, ScopeKind::ReadOnly));
        }
        let body: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid_response".to_owned())?;
        let root = body.get("snapshot").unwrap_or(&body);
        let bots_arr = root
            .get("bots")
            .and_then(Value::as_array)
            .ok_or_else(|| "invalid_response".to_owned())?;
        let bots: Vec<Value> = bots_arr.iter().filter_map(normalize_bot_summary).collect();

        let inline_needs_you = root
            .get("needs_you")
            .or_else(|| root.get("pending_items"))
            .or_else(|| root.get("items"))
            .and_then(Value::as_array);
        let pending_count = root
            .get("pending_needs_you_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active_run_count = root
            .get("active_run_count")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                bots.iter()
                    .filter(|b| b.get("status").and_then(Value::as_str) == Some("running"))
                    .count() as u64
            });

        let needs_you: Vec<Value> = if let Some(arr) = inline_needs_you {
            arr.iter().filter_map(normalize_needs_you_item).collect()
        } else if pending_count > 0 {
            // Best-effort secondary fetch if the remote host exposes `/api/remote/bots/needs-you` separately.
            match request_across_candidates(
                std::slice::from_ref(&active_base),
                &auth,
                BotEndpointReq {
                    method: reqwest::Method::GET,
                    segments: &["bots", "needs-you"],
                    query: &[("status", "pending")],
                    timeout: BOTS_GET_TIMEOUT,
                    body: None,
                    retry_transient_get: false,
                },
            )
            .await
            {
                Ok((_, ny_status, ny_bytes)) if ny_status.is_success() => serde_json::from_slice::<Value>(&ny_bytes)
                    .ok()
                    .and_then(|v| {
                        v.get("items")
                            .or_else(|| v.get("needs_you"))
                            .and_then(Value::as_array)
                            .map(|arr| arr.iter().filter_map(normalize_needs_you_item).collect())
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };

        let effective_pending = pending_count.max(
            needs_you
                .iter()
                .filter(|item| item.get("status").and_then(Value::as_str).unwrap_or("pending") == "pending")
                .count() as u64,
        );
        let mut snapshot = Map::new();
        snapshot.insert("bots".into(), Value::Array(bots));
        snapshot.insert("needs_you".into(), Value::Array(needs_you));
        snapshot.insert("active_run_count".into(), json!(active_run_count));
        snapshot.insert("pending_needs_you_count".into(), json!(effective_pending));
        if let Some(gen_at) = root.get("generated_at").and_then(Value::as_str) {
            snapshot.insert("generated_at".into(), json!(gen_at));
        }
        Ok(json!({
            "ok": true,
            "snapshot": Value::Object(snapshot),
        }))
    }))
}

#[optimize(size)]
pub fn fetch_remote_bot_runs(endpoint: &str, bearer: &str, bot_id: &str, limit: i32) -> String {
    json_envelope(run_blocking(async {
        let (bases, auth) = (candidate_bases(endpoint)?, bearer_header(bearer)?);
        let bot_id = validate_segment(bot_id, "invalid_bot_id")?;
        let clamped = limit.clamp(MIN_RUNS_LIMIT, MAX_RUNS_LIMIT).to_string();
        let (_, status, bytes) = request_across_candidates(
            &bases,
            &auth,
            BotEndpointReq {
                method: reqwest::Method::GET,
                segments: &["bots", bot_id, "runs"],
                query: &[("limit", &clamped)],
                timeout: BOTS_GET_TIMEOUT,
                body: None,
                retry_transient_get: true,
            },
        )
        .await?;
        if !status.is_success() {
            return Err(parse_error_code(&bytes, status, ScopeKind::ReadOnly));
        }
        let body: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid_response".to_owned())?;
        let runs_arr = body
            .as_array()
            .or_else(|| body.get("runs").and_then(Value::as_array))
            .ok_or_else(|| "invalid_response".to_owned())?;
        let runs: Vec<Value> = runs_arr.iter().filter_map(normalize_run_summary).collect();
        Ok(json!({
            "ok": true,
            "bot_id": bot_id,
            "runs": runs,
        }))
    }))
}

#[optimize(size)]
pub fn dry_run_remote_bot(endpoint: &str, bearer: &str, bot_id: &str) -> String {
    json_envelope(run_blocking(async {
        let (bases, auth) = (candidate_bases(endpoint)?, bearer_header(bearer)?);
        let bot_id = validate_segment(bot_id, "invalid_bot_id")?;
        let (active_base, mut status, mut bytes) = request_across_candidates(
            &bases,
            &auth,
            BotEndpointReq {
                method: reqwest::Method::GET,
                segments: &["bots", bot_id, "dry-run"],
                query: &[],
                timeout: BOTS_GET_TIMEOUT,
                body: None,
                retry_transient_get: true,
            },
        )
        .await?;
        if status == reqwest::StatusCode::METHOD_NOT_ALLOWED {
            let empty = json!({});
            let (_, post_status, post_bytes) = request_across_candidates(
                std::slice::from_ref(&active_base),
                &auth,
                BotEndpointReq {
                    method: reqwest::Method::POST,
                    segments: &["bots", bot_id, "dry-run"],
                    query: &[],
                    timeout: BOTS_GET_TIMEOUT,
                    body: Some(&empty),
                    retry_transient_get: false,
                },
            )
            .await?;
            status = post_status;
            bytes = post_bytes;
        }
        if !status.is_success() {
            return Err(parse_error_code(&bytes, status, ScopeKind::ReadOnly));
        }
        let body: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid_response".to_owned())?;
        let dry_run = normalize_dry_run_report(&body).ok_or_else(|| "invalid_response".to_owned())?;
        Ok(json!({
            "ok": true,
            "dry_run": dry_run,
        }))
    }))
}

#[optimize(size)]
pub fn trigger_remote_bot_run(endpoint: &str, bearer: &str, bot_id: &str) -> String {
    json_envelope(run_blocking(async {
        let (bases, auth) = (candidate_bases(endpoint)?, bearer_header(bearer)?);
        let bot_id = validate_segment(bot_id, "invalid_bot_id")?;
        let payload = json!({});
        let (_, status, bytes) = request_across_candidates(
            &bases,
            &auth,
            BotEndpointReq {
                method: reqwest::Method::POST,
                segments: &["bots", bot_id, "run"],
                query: &[],
                timeout: BOTS_MUTATE_TIMEOUT,
                body: Some(&payload),
                retry_transient_get: false,
            },
        )
        .await?;
        if status == reqwest::StatusCode::CONFLICT
            && let Ok(body) = serde_json::from_slice::<Value>(&bytes)
            && let Some(code @ ("already_running" | "concurrency_limited")) = body.get("code").and_then(Value::as_str)
        {
            let bot = body.get("bot").and_then(normalize_bot_summary);
            return Ok(json!({ "ok": false, "started": false, "error": code, "bot": bot }));
        }
        if !status.is_success() {
            return Err(parse_error_code(&bytes, status, ScopeKind::Write));
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        let dry_run = normalize_dry_run_report(&body);
        let gate_denied = body.get("ok") == Some(&Value::Bool(false))
            || body.get("started") == Some(&Value::Bool(false))
            || dry_run
                .as_ref()
                .and_then(|d| d.get("admitted"))
                .and_then(Value::as_bool)
                == Some(false);
        let started = !gate_denied;
        let deny_reason = body
            .get("deny_reason")
            .and_then(extract_reason_code)
            .or_else(|| {
                dry_run
                    .as_ref()
                    .and_then(|d| d.get("deny_reason"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            });
        let mut out = Map::new();
        out.insert("ok".into(), json!(started));
        out.insert("started".into(), json!(started));
        if let Some(run_id) = body
            .get("run_id")
            .or_else(|| body.get("run").and_then(|r| r.get("id")))
            .and_then(Value::as_str)
        {
            out.insert("run_id".into(), json!(run_id));
        }
        if let Some(reason) = &deny_reason {
            out.insert("deny_reason".into(), json!(reason));
        }
        if !started {
            let err = body
                .get("error")
                .or_else(|| body.get("message"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or(deny_reason)
                .unwrap_or_else(|| "blocked_by_gate".into());
            out.insert("error".into(), json!(err));
        }
        if let Some(dr) = dry_run {
            out.insert("dry_run".into(), dr);
        }
        if let Some(bot) = body.get("bot").and_then(normalize_bot_summary) {
            out.insert("bot".into(), bot);
        }
        Ok(Value::Object(out))
    }))
}

#[optimize(size)]
pub fn create_chat_bot(endpoint: &str, bearer: &str, thread: &str, draft: &str) -> String {
    json_envelope(run_blocking(async {
        let (bases, auth) = (candidate_bases(endpoint)?, bearer_header(bearer)?);
        let id = validate_segment(thread, "invalid_thread_id")?;
        let body: Value = serde_json::from_str(draft).map_err(|_| "invalid_bot_draft".to_owned())?;
        let (_, status, bytes) = request_across_candidates(&bases, &auth, BotEndpointReq {
            method: reqwest::Method::POST,
            segments: &["threads", id, "bot"],
            query: &[],
            timeout: BOTS_MUTATE_TIMEOUT,
            body: Some(&body),
            retry_transient_get: false,
        }).await?;
        if !status.is_success() {
            return Err(parse_error_code(&bytes, status, ScopeKind::Write));
        }
        let response: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid_response".to_owned())?;
        if response.get("ok") != Some(&Value::Bool(true)) {
            return Err("invalid_response".into());
        }
        let bot_id = validate_segment(response["bot_id"].as_str().unwrap_or_default(), "invalid_response")?;
        Ok(json!({ "ok": true, "bot_id": bot_id }))
    }))
}

#[optimize(size)]
pub fn toggle_remote_bot(endpoint: &str, bearer: &str, bot_id: &str, enabled: bool) -> String {
    json_envelope(run_blocking(async {
        let (bases, auth) = (candidate_bases(endpoint)?, bearer_header(bearer)?);
        let bot_id = validate_segment(bot_id, "invalid_bot_id")?;
        let payload = json!({ "enabled": enabled });
        let (_, status, bytes) = request_across_candidates(
            &bases,
            &auth,
            BotEndpointReq {
                method: reqwest::Method::POST,
                segments: &["bots", bot_id, "toggle"],
                query: &[],
                timeout: BOTS_MUTATE_TIMEOUT,
                body: Some(&payload),
                retry_transient_get: false,
            },
        )
        .await?;
        if !status.is_success() {
            return Err(parse_error_code(&bytes, status, ScopeKind::Write));
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "ok": true }));
        if body.get("ok") == Some(&Value::Bool(false)) {
            return Err(parse_error_code(&bytes, status, ScopeKind::Write));
        }
        let bot = body
            .get("bot")
            .and_then(normalize_bot_summary)
            .or_else(|| normalize_bot_summary(&body));
        let confirmed_enabled = bot
            .as_ref()
            .and_then(|b| b.get("enabled"))
            .and_then(Value::as_bool)
            .or_else(|| body.get("enabled").and_then(Value::as_bool))
            .unwrap_or(enabled);
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("enabled".into(), json!(confirmed_enabled));
        if let Some(b) = bot {
            out.insert("bot".into(), b);
        }
        Ok(Value::Object(out))
    }))
}

#[optimize(size)]
pub fn respond_remote_needs_you(
    endpoint: &str,
    bearer: &str,
    item_id: &str,
    action_id: &str,
    note: &str,
) -> String {
    json_envelope(run_blocking(async {
        let (bases, auth) = (candidate_bases(endpoint)?, bearer_header(bearer)?);
        let item_id = validate_segment(item_id, "invalid_item_id")?;
        let action_id = validate_segment(action_id, "invalid_action_id")?;
        let mut payload = Map::new();
        payload.insert("action_id".into(), json!(action_id));
        let trimmed_note = note.trim();
        if !trimmed_note.is_empty() {
            payload.insert("note".into(), json!(trimmed_note));
        }
        let payload_val = Value::Object(payload);
        let (_, status, bytes) = request_across_candidates(
            &bases,
            &auth,
            BotEndpointReq {
                method: reqwest::Method::POST,
                segments: &["bots", "needs-you", item_id, "respond"],
                query: &[],
                timeout: BOTS_MUTATE_TIMEOUT,
                body: Some(&payload_val),
                retry_transient_get: false,
            },
        )
        .await?;
        if !status.is_success() {
            return Err(parse_error_code(&bytes, status, ScopeKind::Approvals));
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "ok": true }));
        if body.get("ok") == Some(&Value::Bool(false)) {
            return Err(parse_error_code(&bytes, status, ScopeKind::Approvals));
        }
        let item = body
            .get("item")
            .and_then(normalize_needs_you_item)
            .or_else(|| normalize_needs_you_item(&body));
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        if let Some(it) = item {
            out.insert("item".into(), it);
        }
        if let Some(msg) = body.get("message").and_then(Value::as_str) {
            out.insert("message".into(), json!(msg));
        }
        Ok(Value::Object(out))
    }))
}

#[cfg(test)]
mod test_fixtures {
    use std::{
        collections::HashMap,
        io,
        net::{Ipv4Addr, SocketAddr},
        sync::{
            LazyLock, Mutex,
            atomic::{AtomicU16, Ordering},
        },
    };
    use tokio::{
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, duplex},
        sync::mpsc,
    };
    use tokio_tungstenite::tungstenite::http::Response;

    static PORTS: LazyLock<Mutex<HashMap<u16, mpsc::UnboundedSender<DuplexStream>>>> =
        LazyLock::new(Mutex::default);
    static NEXT_PORT: AtomicU16 = AtomicU16::new(41_000);

    pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
    impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

    pub enum Listener {
        Tcp(tokio::net::TcpListener),
        Memory(SocketAddr, mpsc::UnboundedReceiver<DuplexStream>),
    }

    impl Listener {
        pub async fn bind() -> Self {
            match tokio::net::TcpListener::bind("127.0.0.1:0").await {
                Ok(l) => Self::Tcp(l),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    let port = NEXT_PORT.fetch_add(1, Ordering::Relaxed);
                    let (tx, rx) = mpsc::unbounded_channel();
                    PORTS.lock().unwrap().insert(port, tx);
                    Self::Memory((Ipv4Addr::LOCALHOST, port).into(), rx)
                }
                Err(e) => panic!("loopback fixture: {e}"),
            }
        }
        pub fn addr(&self) -> SocketAddr {
            match self {
                Self::Tcp(l) => l.local_addr().unwrap(),
                Self::Memory(addr, _) => *addr,
            }
        }
        pub async fn accept(&mut self) -> io::Result<BufReader<Box<dyn Stream>>> {
            let stream: Box<dyn Stream> = match self {
                Self::Tcp(l) => Box::new(l.accept().await?.0),
                Self::Memory(_, rx) => Box::new(rx.recv().await.ok_or(io::ErrorKind::BrokenPipe)?),
            };
            Ok(BufReader::new(stream))
        }
    }

    pub async fn send(req: reqwest::Request) -> Option<reqwest::Result<reqwest::Response>> {
        let url = req.url();
        let port = url.port()?;
        let tx = PORTS.lock().unwrap().get(&port)?.clone();
        let (mut client, server) = duplex(65_536);
        if tx.send(server).is_err() {
            PORTS.lock().unwrap().remove(&port);
            return None;
        }
        let req_timeout = req.timeout().copied().unwrap_or(std::time::Duration::from_secs(30));
        let exchange = async {
            let body = req.body().and_then(reqwest::Body::as_bytes).unwrap_or_default();
            let mut head = format!("{} {} HTTP/1.1\r\n", req.method(), &url[url::Position::BeforePath..]);
            for (name, value) in req.headers() {
                head.push_str(&format!("{name}: {}\r\n", value.to_str().ok()?));
            }
            head.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
            client.write_all(head.as_bytes()).await.ok()?;
            client.write_all(body).await.ok()?;
            let mut reply = String::new();
            client.read_to_string(&mut reply).await.ok()?;
            crate::client::fixture_response(&reply)
        };
        Some(match tokio::time::timeout(req_timeout, exchange).await {
            Ok(Some(response)) => Ok(response),
            _ => reqwest::Response::from(Response::builder().status(502).body("").unwrap())
                .error_for_status(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_fixtures::Listener;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::mpsc,
    };

    #[derive(Debug, Clone)]
    struct RecordedReq {
        request_line: String,
        headers_lower: String,
        body: String,
    }

    fn http_json(status: &str, body: &Value) -> String {
        let s = body.to_string();
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{s}",
            s.len()
        )
    }

    async fn spawn_mock_server(
        handler: impl Fn(&RecordedReq) -> String + Send + Sync + 'static,
    ) -> (String, mpsc::UnboundedReceiver<RecordedReq>) {
        let mut listener = Listener::bind().await;
        let base = format!("http://{}", listener.addr());
        let (tx, rx) = mpsc::unbounded_channel();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            while let Ok(mut stream) = listener.accept().await {
                let (tx, handler) = (tx.clone(), handler.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 2048];
                    let header_end = loop {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                        match stream.read(&mut chunk).await {
                            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                            _ => return,
                        }
                    };
                    let head_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let head_lower = head_str.to_ascii_lowercase();
                    let content_len = head_lower
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        match stream.read(&mut chunk).await {
                            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                            _ => break,
                        }
                    }
                    let req = RecordedReq {
                        request_line: head_str.lines().next().unwrap_or_default().to_owned(),
                        headers_lower: head_lower,
                        body: String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_len)]).into_owned(),
                    };
                    let reply = handler(&req);
                    drop(tx.send(req));
                    drop(stream.write_all(reply.as_bytes()).await);
                    drop(stream.shutdown().await);
                });
            }
        });
        (base, rx)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn chat_bot_only_returns_id_and_posts_reviewed_fields_once() {
        let (ep, mut rx) = spawn_mock_server(|_| http_json("200 OK",
            &json!({"ok": true, "bot_id": "job-1", "prompt": "do not return"}))).await;
        let draft = json!({"provider":"codex", "epoch":"e", "name":"job", "prompt":"reviewed"});
        let result = create_chat_bot(&ep, "ncp_dev.secret", "source-1", &draft.to_string());
        assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), json!({"ok":true,"bot_id":"job-1"}));
        let req = rx.recv().await.unwrap();
        assert_eq!(req.request_line, "POST /api/remote/threads/source-1/bot HTTP/1.1");
        assert_eq!(serde_json::from_str::<Value>(&req.body).unwrap(), draft);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn project_basename_strips_raw_mac_and_windows_paths() {
        assert_eq!(project_folder_basename("/Users/alice/secret/nocap"), Some("nocap".into()));
        assert_eq!(project_folder_basename("/Users/alice/secret/nocap/"), Some("nocap".into()));
        assert_eq!(project_folder_basename("C:\\Users\\alice\\work\\nocap\\"), Some("nocap".into()));
        assert_eq!(project_folder_basename("\\\\?\\C:\\Users\\alice\\work\\nocap\\"), Some("nocap".into()));
        assert_eq!(project_folder_basename("nocap-mobile"), Some("nocap-mobile".into()));
        assert_eq!(project_folder_basename("/Users/홍길동/프로젝트/노캡"), Some("노캡".into()));
        for invalid in ["", "   ", "/", "///", ".", "..", "~", "C:", "C:\\", "\\\\?\\C:\\"] {
            assert_eq!(project_folder_basename(invalid), None, "expected None for {invalid:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_bots_normalizes_bot_view_and_redacts_raw_mac_cwd() {
        let (ep, mut rx) = spawn_mock_server(|req| {
            if req.request_line.starts_with("GET /api/remote/bots ") {
                http_json(
                    "200 OK",
                    &json!({
                        "bots": [{
                            "spec": {
                                "id": "bot-health",
                                "name": "Build Health",
                                "template_id": "test_build_health",
                                "enabled": true,
                                "provider": "codex",
                                "cwd": "/Users/alice/private-home/nocap-repo/",
                                "permission_mode": "worktree_write",
                                "schedule": {
                                    "schedule": { "kind": "cron", "expr": "0 */4 * * *" },
                                    "timezone": "Asia/Seoul",
                                    "active_hours": { "start_hour": 9, "end_hour": 22 }
                                },
                                "gate": {
                                    "min_surplus_pct": 20.0,
                                    "safety_margin_pct": 10.0,
                                    "max_runs_per_day": 8
                                }
                            },
                            "status": "blocked_by_gate",
                            "runs_today": 2,
                            "spend_today_usd": 0.45,
                            "pending_needs_you_count": 1,
                            "last_gate_denial": "quota_depleted_or_banked_trap"
                        }],
                        "needs_you": [{
                            "id": "ny-1",
                            "bot_id": "bot-health",
                            "bot_name": "Build Health",
                            "run_id": "run-9",
                            "provider": "codex",
                            "status": "pending",
                            "title": "Worktree diff ready",
                            "summary": "Fixed 2 tests",
                            "cwd": "/Users/alice/private-home/nocap-repo",
                            "worktree_path": "/Users/alice/.nocap/worktrees/wt-9",
                            "worktree_branch": "nocap/bot-health-9",
                            "suggested_actions": [
                                { "id": "merge_worktree", "label_en": "Merge", "label_ko": "병합", "style": "primary" }
                            ],
                            "created_at": "2026-12-20T00:00:00Z"
                        }],
                        "active_run_count": 0,
                        "pending_needs_you_count": 1
                    }),
                )
            } else {
                http_json("404 Not Found", &json!({"error": "not_found"}))
            }
        })
        .await;

        let raw_json = fetch_remote_bots(&ep, "ncp_dev.secret");
        assert!(!raw_json.contains("/Users/alice"), "leaked Mac home path: {raw_json}");
        let parsed: Value = serde_json::from_str(&raw_json).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["snapshot"]["pending_needs_you_count"], 1);
        let bot = &parsed["snapshot"]["bots"][0];
        assert_eq!(bot["id"], "bot-health");
        assert_eq!(bot["project"], "nocap-repo");
        assert!(bot.get("cwd").is_none());
        assert_eq!(bot["permission_mode"], "worktree_write");
        assert_eq!(bot["schedule_summary"], "cron 0 */4 * * *");
        assert_eq!(bot["last_gate_denial"], "quota_depleted_or_banked_trap");
        let ny = &parsed["snapshot"]["needs_you"][0];
        assert_eq!(ny["project"], "nocap-repo");
        assert!(ny.get("cwd").is_none());
        assert!(ny.get("worktree_path").is_none());
        let seen = rx.recv().await.unwrap();
        assert!(seen.headers_lower.contains("authorization: bearer ncp_dev.secret"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn runs_and_dry_run_clamp_limits_and_preserve_cook_order_trap_reason() {
        let (ep, mut rx) = spawn_mock_server(|req| {
            if req.request_line.starts_with("GET /api/remote/bots/bot-1/runs?limit=50 ") {
                http_json(
                    "200 OK",
                    &json!({
                        "runs": [{
                            "id": "run-1",
                            "bot_id": "bot-1",
                            "bot_name": "Audit",
                            "trigger": "scheduled",
                            "outcome": "success",
                            "provider": "claude",
                            "started_at": "2026-12-20T00:00:00Z",
                            "summary": "All clean",
                            "output_redacted": "0 vulnerabilities",
                            "worktree_path": "/Users/alice/secret/wt-1",
                            "redactions_applied": 2
                        }]
                    }),
                )
            } else if req.request_line.starts_with("GET /api/remote/bots/bot-1/dry-run ") {
                http_json(
                    "200 OK",
                    &json!({
                        "admitted": false,
                        "deny_reason": "quota_depleted_or_banked_trap",
                        "next_scheduled_runs": ["2026-12-20T04:00:00Z"],
                        "candidates": [{
                            "account_id": "acc-1",
                            "label": "Codex Pro",
                            "provider": "codex",
                            "remaining_pct": 0.0,
                            "protected_pct": 20.0,
                            "safety_margin_pct": 10.0,
                            "surplus_pct": -30.0,
                            "admitted": false,
                            "deny_reason": "quota_depleted_or_banked_trap",
                            "detail": "0% weekly quota despite expiring banked reset"
                        }],
                        "evaluated_at": "2026-12-20T00:01:00Z"
                    }),
                )
            } else {
                http_json("404 Not Found", &json!({"error": "not_found"}))
            }
        })
        .await;

        let runs_raw = fetch_remote_bot_runs(&ep, "ncp_dev.secret", "bot-1", 999);
        assert!(!runs_raw.contains("/Users/alice"));
        let runs: Value = serde_json::from_str(&runs_raw).unwrap();
        assert_eq!(runs["ok"], true);
        assert_eq!(runs["runs"][0]["worktree_folder"], "wt-1");
        assert!(runs["runs"][0].get("worktree_path").is_none());

        let dry: Value = serde_json::from_str(&dry_run_remote_bot(&ep, "ncp_dev.secret", "bot-1")).unwrap();
        assert_eq!(dry["ok"], true);
        assert_eq!(dry["dry_run"]["admitted"], false);
        assert_eq!(dry["dry_run"]["deny_reason"], "quota_depleted_or_banked_trap");
        assert_eq!(dry["dry_run"]["candidates"][0]["deny_reason"], "quota_depleted_or_banked_trap");
        assert!(rx.recv().await.is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mutations_enforce_write_and_approval_scope_errors_and_gate_denials() {
        let (ep, mut rx) = spawn_mock_server(|req| match req.request_line.as_str() {
            "POST /api/remote/bots/bot-gated/run HTTP/1.1" => http_json(
                "200 OK",
                &json!({
                    "ok": false,
                    "gate": {
                        "admitted": false,
                        "deny_reason": "below_protected_capacity",
                        "next_scheduled_runs": [],
                        "candidates": [],
                        "evaluated_at": "2026-12-20T00:02:00Z"
                    }
                }),
            ),
            "POST /api/remote/bots/bot-busy/run HTTP/1.1" => http_json(
                "409 Conflict",
                &json!({
                    "ok": false, "started": false, "code": "already_running",
                    "error": "bot run is already in progress",
                    "bot": {
                        "spec": {"id": "bot-busy", "cwd": "/Users/private/docs", "permission_mode": "worktree_write"},
                        "status": "running", "pending_needs_you_count": 1
                    }
                }),
            ),
            "POST /api/remote/bots/bot-forbidden/toggle HTTP/1.1" => http_json("403 Forbidden", &json!({})),
            "POST /api/remote/bots/needs-you/ny-forbidden/respond HTTP/1.1" => http_json("403 Forbidden", &json!({})),
            "POST /api/remote/bots/needs-you/ny-ok/respond HTTP/1.1" => http_json(
                "200 OK",
                &json!({
                    "ok": true,
                    "message": "Merged cleanly",
                    "item": {
                        "id": "ny-ok",
                        "bot_id": "bot-1",
                        "bot_name": "Build",
                        "run_id": "r-1",
                        "provider": "codex",
                        "status": "resolved",
                        "title": "Ready",
                        "summary": "Done",
                        "suggested_actions": [],
                        "created_at": "2026-12-20T00:00:00Z",
                        "resolved_action": "merge_worktree"
                    }
                }),
            ),
            _ => http_json("200 OK", &json!({ "ok": true, "enabled": false })),
        })
        .await;

        let gated: Value = serde_json::from_str(&trigger_remote_bot_run(&ep, "ncp_dev.secret", "bot-gated")).unwrap();
        assert_eq!(gated["ok"], false);
        assert_eq!(gated["started"], false);
        assert_eq!(gated["deny_reason"], "below_protected_capacity");
        assert_eq!(gated["dry_run"]["admitted"], false);

        let busy: Value = serde_json::from_str(&trigger_remote_bot_run(&ep, "ncp_dev.secret", "bot-busy")).unwrap();
        assert_eq!(busy["ok"], false);
        assert_eq!(busy["started"], false);
        assert_eq!(busy["error"], "already_running");
        assert_eq!(busy["bot"]["status"], "running");
        assert_eq!(busy["bot"]["permission_mode"], "worktree_write");
        assert_eq!(busy["bot"]["pending_needs_you_count"], 1);
        assert_eq!(busy["bot"]["project"], "docs");
        assert!(!busy.to_string().contains("/Users/private"));

        let write_denied: Value =
            serde_json::from_str(&toggle_remote_bot(&ep, "ncp_dev.secret", "bot-forbidden", false)).unwrap();
        assert_eq!(write_denied["ok"], false);
        assert_eq!(write_denied["error"], "write access required");

        let approval_denied: Value = serde_json::from_str(&respond_remote_needs_you(
            &ep,
            "ncp_dev.secret",
            "ny-forbidden",
            "merge_worktree",
            "",
        ))
        .unwrap();
        assert_eq!(approval_denied["ok"], false);
        assert_eq!(approval_denied["error"], "approval access required");

        let responded: Value = serde_json::from_str(&respond_remote_needs_you(
            &ep,
            "ncp_dev.secret",
            "ny-ok",
            "merge_worktree",
            "  ship it  ",
        ))
        .unwrap();
        assert_eq!(responded["ok"], true);
        assert_eq!(responded["item"]["resolved_action"], "merge_worktree");

        let mut bodies = Vec::new();
        while let Ok(r) = rx.try_recv() {
            bodies.push((r.request_line, r.body));
        }
        let ok_req = bodies.iter().find(|(l, _)| l.contains("ny-ok")).unwrap();
        let sent_json: Value = serde_json::from_str(&ok_req.1).unwrap();
        assert_eq!(sent_json, json!({ "action_id": "merge_worktree", "note": "ship it" }));

        let empty_note_req = bodies.iter().find(|(l, _)| l.contains("ny-forbidden")).unwrap();
        let sent_empty: Value = serde_json::from_str(&empty_note_req.1).unwrap();
        assert_eq!(sent_empty, json!({ "action_id": "merge_worktree" }));
    }

    #[test]
    fn rejects_invalid_segments_and_cleartext_non_local_endpoints() {
        let bad_id: Value =
            serde_json::from_str(&trigger_remote_bot_run("http://127.0.0.1:4747", "ncp_a.b", "../etc")).unwrap();
        assert_eq!(bad_id, json!({ "ok": false, "error": "invalid_bot_id" }));

        let bad_item: Value = serde_json::from_str(&respond_remote_needs_you(
            "http://127.0.0.1:4747",
            "ncp_a.b",
            "ny/1",
            "acknowledge",
            "",
        ))
        .unwrap();
        assert_eq!(bad_item, json!({ "ok": false, "error": "invalid_item_id" }));

        let bad_ep: Value =
            serde_json::from_str(&fetch_remote_bots("http://192.168.1.50:4747", "ncp_a.b")).unwrap();
        assert_eq!(bad_ep["ok"], false);
    }

    #[test]
    fn normalize_run_summary_caps_output_and_diff_at_32_kib_utf8_safely() {
        let huge_output = "한글출력🚀".repeat(10_000); // > 130 KiB multi-byte UTF-8
        let huge_diff = "+added line with 한글\n".repeat(4_000); // > 80 KiB
        assert!(huge_output.len() > MAX_MOBILE_RUN_TEXT_BYTES * 2);
        assert!(huge_diff.len() > MAX_MOBILE_RUN_TEXT_BYTES * 2);

        let raw = json!({
            "id": "run-big",
            "bot_id": "bot-1",
            "started_at": "2026-12-20T00:00:00Z",
            "output_redacted": huge_output,
            "diff_redacted": huge_diff,
        });
        let normalized = normalize_run_summary(&raw).expect("valid run");
        let out_str = normalized["output_redacted"].as_str().unwrap();
        let diff_str = normalized["diff_redacted"].as_str().unwrap();
        assert!(out_str.len() <= MAX_MOBILE_RUN_TEXT_BYTES, "output_redacted len {}", out_str.len());
        assert!(diff_str.len() <= MAX_MOBILE_RUN_TEXT_BYTES, "diff_redacted len {}", diff_str.len());
        assert!(out_str.ends_with("\n… [truncated]"));
        assert!(diff_str.ends_with("\n… [truncated]"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn post_mutations_fail_over_only_on_connect_error_never_after_request_sent() {
        // 1. Pre-send connect failure (candidate 1 unbound/refused) -> safe to fail over POST to candidate 2.
        let refused_addr = {
            let l = Listener::bind().await;
            format!("http://{}", l.addr())
        };
        let (fallback_ep, mut fallback_rx) = spawn_mock_server(|req| {
            assert_eq!(req.request_line, "POST /api/remote/bots/bot-1/run HTTP/1.1");
            http_json("200 OK", &json!({ "ok": true, "started": true, "run_id": "run-connect-failover" }))
        })
        .await;

        let candidates_connect = format!("{refused_addr}\n{fallback_ep}");
        let connect_failover: Value =
            serde_json::from_str(&trigger_remote_bot_run(&candidates_connect, "ncp_dev.secret", "bot-1")).unwrap();
        assert_eq!(connect_failover["ok"], true);
        assert_eq!(connect_failover["run_id"], "run-connect-failover");
        assert!(fallback_rx.recv().await.is_some());

        // 2. Post-send drop / timeout after candidate 1 accepts and reads the request:
        //    non-idempotent POST MUST NOT replay onto candidate 2, whereas idempotent GET DOES fail over.
        let mut dropping_listener = Listener::bind().await;
        let dropping_ep = format!("http://{}", dropping_listener.addr());
        let (dropped_seen_tx, mut dropped_seen_rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok(mut stream) = dropping_listener.accept().await {
                let tx = dropped_seen_tx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let first_line = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    drop(tx.send(first_line));
                    // Close socket immediately after receiving the request without sending HTTP headers.
                    drop(stream);
                });
            }
        });

        let (second_ep, mut second_rx) = spawn_mock_server(|req| {
            if req.request_line.starts_with("GET /api/remote/bots ") {
                http_json("200 OK", &json!({ "bots": [], "needs_you": [], "active_run_count": 0 }))
            } else {
                http_json("200 OK", &json!({ "ok": true, "started": true, "run_id": "duplicate-danger" }))
            }
        })
        .await;

        let candidates_post_drop = format!("{dropping_ep}\n{second_ep}");
        let post_after_send: Value =
            serde_json::from_str(&trigger_remote_bot_run(&candidates_post_drop, "ncp_dev.secret", "bot-1")).unwrap();
        assert_eq!(post_after_send["ok"], false);
        assert_eq!(post_after_send["error"], "mac_unreachable");
        assert_eq!(
            dropped_seen_rx.recv().await.as_deref(),
            Some("POST /api/remote/bots/bot-1/run HTTP/1.1"),
        );
        assert!(
            second_rx.try_recv().is_err(),
            "non-idempotent POST must NEVER fail over to candidate 2 after candidate 1 received bytes"
        );

        // Also verify post-send read timeout on POST never fails over to candidate 2.
        let mut stalling_listener = Listener::bind().await;
        let stalling_ep = format!("http://{}", stalling_listener.addr());
        tokio::spawn(async move {
            while let Ok(mut stream) = stalling_listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    drop(stream.read(&mut buf).await);
                    sleep(Duration::from_millis(400)).await;
                });
            }
        });
        let auth = bearer_header("ncp_dev.secret").unwrap();
        let bases = vec![stalling_ep, second_ep.clone()];
        let payload = json!({ "enabled": true });
        let timed_out_post = request_across_candidates(
            &bases,
            &auth,
            BotEndpointReq {
                method: reqwest::Method::POST,
                segments: &["bots", "bot-1", "toggle"],
                query: &[],
                timeout: Duration::from_millis(120),
                body: Some(&payload),
                retry_transient_get: false,
            },
        )
        .await;
        assert_eq!(timed_out_post.unwrap_err(), "mac_unreachable");
        assert!(
            second_rx.try_recv().is_err(),
            "post-send timeout on POST must NEVER fail over to candidate 2"
        );

        // Contrast: idempotent GET DOES fail over when candidate 1 drops post-send.
        let get_failover: Value =
            serde_json::from_str(&fetch_remote_bots(&candidates_post_drop, "ncp_dev.secret")).unwrap();
        assert_eq!(get_failover["ok"], true);
        assert!(second_rx.recv().await.is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dead_tunnels_fail_over_without_repeating_a_mutation_that_may_have_arrived() {
        let (good, mut good_rx) = spawn_mock_server(|req| {
            if req.request_line.starts_with("GET ") {
                http_json("200 OK", &json!({ "bots": [], "needs_you": [], "active_run_count": 0 }))
            } else {
                http_json("200 OK", &json!({ "ok": true, "started": true, "run_id": "only-run" }))
            }
        })
        .await;
        let list = |first: &str| -> Value {
            serde_json::from_str(&fetch_remote_bots(&format!("{first}\n{good}"), "ncp_dev.secret")).unwrap()
        };
        let run = |first: &str| -> Value {
            serde_json::from_str(&trigger_remote_bot_run(&format!("{first}\n{good}"), "ncp_dev.secret", "bot-1")).unwrap()
        };

        for status in ["530 Origin DNS Error", "502 Bad Gateway", "503 Unavailable", "504 Timeout"] {
            let (bad, _) = spawn_mock_server(move |_| http_json(status, &json!({ "code": 1033 }))).await;
            assert_eq!(list(&bad)["ok"], true, "{status}");
            assert!(good_rx.try_recv().is_ok());
            // Only a 530 that names the missing tunnel proves that the Mac never saw the POST.
            let started = run(&bad);
            if status.starts_with("530") {
                assert_eq!(started["run_id"], "only-run");
                assert!(good_rx.try_recv().is_ok());
            } else {
                assert_eq!(started["error"], format!("http_{}", &status[..3]));
            }
            assert!(good_rx.try_recv().is_err());
        }
        let (unexplained, _) = spawn_mock_server(|_| http_json("530 Origin DNS Error", &json!({}))).await;
        assert_eq!(run(&unexplained)["error"], "http_530");
        assert!(good_rx.try_recv().is_err());

        // With no path left, the first answer explains the failure.
        let refused = format!("http://{}", Listener::bind().await.addr());
        let lone: Value =
            serde_json::from_str(&fetch_remote_bots(&format!("{unexplained}\n{refused}"), "ncp_dev.secret")).unwrap();
        assert_eq!(lone["error"], "http_530");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupted_success_body_retries_only_bot_reads() {
        let (cut, _) = spawn_mock_server(|_| "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{".into()).await;
        let (good, mut seen) = spawn_mock_server(|_| http_json("200 OK", &json!({"bots": []}))).await;
        let bases = format!("{cut}\n{good}");
        let list: Value = serde_json::from_str(&fetch_remote_bots(&bases, "read-token")).unwrap();
        assert_eq!(list["ok"], true);
        assert!(seen.try_recv().unwrap().request_line.starts_with("GET "));
        let run: Value = serde_json::from_str(&trigger_remote_bot_run(&bases, "write-token", "bot-1")).unwrap();
        assert_eq!(run["error"], "mac_unreachable");
        assert!(seen.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oversized_replies_are_refused() {
        let (big, _) = spawn_mock_server(|_| http_json("200 OK", &json!({ "bots": ["x".repeat(MAX_REMOTE_HTTP_BODY_BYTES)] }))).await;
        let (good, mut seen) = spawn_mock_server(|_| http_json("200 OK", &json!({"bots": []}))).await;
        let reply: Value = serde_json::from_str(&fetch_remote_bots(&format!("{big}\n{good}"), "ncp_dev.secret")).unwrap();
        assert_eq!(reply, json!({ "ok": false, "error": "response_too_large" }));
        assert!(seen.try_recv().is_err());
    }
}
