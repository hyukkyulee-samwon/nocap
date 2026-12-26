use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{
    BotManager,
    models::{
        BotError, CreateBotRequest, DispatchRunOutcome, GateDecision,
        MAX_RUN_HISTORY_PER_BOT, RespondNeedsYouRequest, RunNowRequest, UpdateBotRequest,
    },
    templates,
};

pub const DEFAULT_RUNS_LIMIT: usize = 20;
pub const MIN_RUNS_LIMIT: usize = 1;
pub const MAX_RUNS_LIMIT: usize = MAX_RUN_HISTORY_PER_BOT;

const MAX_RESOURCE_ID_LEN: usize = 128;
const MAX_PUBLIC_ERROR_CHARS: usize = 240;

type MgrState = State<Arc<BotManager>>;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct NeedsYouQuery {
    pub status: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ListRunsQuery {
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub ok: bool,
    pub code: String,
    pub error: String,
}

#[derive(Debug, Serialize)]
struct RunStartedBody {
    ok: bool,
    started: bool,
    status: &'static str,
    run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    gate: Option<GateDecision>,
}

#[derive(Debug, Serialize)]
struct RunDeniedBody {
    ok: bool,
    started: bool,
    status: &'static str,
    gate: GateDecision,
    /// Set when the run was held for the next quota reset (`defer_until_reset`).
    #[serde(skip_serializing_if = "Option::is_none")]
    deferred_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
struct RunConflictBody {
    ok: bool,
    started: bool,
    status: &'static str,
    code: &'static str,
    error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_run_id: Option<String>,
}

/// Clamps `?limit=` on `GET /{id}/runs` into `1..=MAX_RUN_HISTORY_PER_BOT` (defaulting to `20`).
pub fn clamp_runs_limit(limit: Option<i64>) -> usize {
    match limit {
        None => DEFAULT_RUNS_LIMIT,
        Some(n) if n <= MIN_RUNS_LIMIT as i64 => MIN_RUNS_LIMIT,
        Some(n) if n >= MAX_RUNS_LIMIT as i64 => MAX_RUNS_LIMIT,
        Some(n) => n as usize,
    }
}

/// Resolves `?status=pending|all` into `include_resolved`.
/// Defaults to `false` (`pending`) when omitted or blank; rejects unrecognized values with `400`.
pub fn parse_needs_you_include_resolved(status: Option<&str>) -> Result<bool, BotError> {
    match status.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(false),
        Some(s) if s.eq_ignore_ascii_case("pending") => Ok(false),
        Some(s) if s.eq_ignore_ascii_case("all") => Ok(true),
        Some(_) => Err(BotError::Validation(
            "invalid status filter: expected 'pending' or 'all'".to_owned(),
        )),
    }
}

/// Validates path identifiers (`{id}`, `{item_id}`), rejecting empty strings, control chars,
/// path traversal markers, or excessively long segments.
pub fn validate_resource_id(raw: &str, label: &str) -> Result<String, BotError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_RESOURCE_ID_LEN
        || trimmed == "."
        || trimmed == ".."
        || trimmed
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
    {
        return Err(BotError::Validation(format!("invalid {label}")));
    }
    Ok(trimmed.to_owned())
}

fn is_windows_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn token_looks_like_path_or_secret_file(token: &str) -> bool {
    let core = token.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';' | ':'
        )
    });
    if core.is_empty() {
        return false;
    }
    if (core.starts_with('/') && core.len() > 1)
        || core.starts_with("~/")
        || core.starts_with("~\\")
        || core.starts_with("./")
        || core.starts_with("../")
        || is_windows_drive_path(core)
    {
        return true;
    }
    let sep_count = core.chars().filter(|&c| c == '/' || c == '\\').count();
    if sep_count >= 2 {
        return true;
    }
    let lower = core.to_ascii_lowercase();
    [
        "store.json",
        "bots.json",
        "bot_runs.json",
        "application support",
        ".ssh",
        ".aws",
        ".codex",
        ".claude",
        ".gemini",
        ".env",
        ".pem",
        ".key",
        "id_rsa",
        "id_ed25519",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[optimize(speed)]
fn scrub_quoted_paths(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\'' || ch == '"' || ch == '`' {
            let quote = ch;
            let inner_start = idx + quote.len_utf8();
            let mut closed_at = None;
            while let Some((j, next_ch)) = chars.peek().copied() {
                chars.next();
                if next_ch == quote {
                    closed_at = Some(j);
                    break;
                }
            }
            if let Some(end_idx) = closed_at {
                let inner = &input[inner_start..end_idx];
                if token_looks_like_path_or_secret_file(inner) {
                    out.push_str("[path]");
                    continue;
                }
                out.push(quote);
                out.push_str(inner);
                out.push(quote);
            } else {
                let rest = &input[inner_start..];
                if token_looks_like_path_or_secret_file(rest) {
                    out.push_str("[path]");
                } else {
                    out.push(quote);
                    out.push_str(rest);
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Redacts secrets via `crate::vault::redact_secrets_in_text`, scrubs raw filesystem paths and
/// sensitive file names, strips control characters, and bounds message length.
#[optimize(speed)]
pub fn sanitize_error_message(raw: &str, fallback: &str) -> String {
    let (secret_redacted, _) = crate::vault::redact_secrets_in_text(raw);
    let quote_scrubbed = scrub_quoted_paths(&secret_redacted);
    let mut parts: Vec<&str> = Vec::new();
    for word in quote_scrubbed.split_whitespace() {
        if word == "[path]" || token_looks_like_path_or_secret_file(word) {
            if parts.last().copied() != Some("[path]") {
                parts.push("[path]");
            }
        } else {
            parts.push(word);
        }
    }
    let joined = parts.join(" ");
    let cleaned: String = joined.into_chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return fallback.to_owned();
    }
    let mut chars = trimmed.chars();
    let clipped: String = chars.by_ref().take(MAX_PUBLIC_ERROR_CHARS).collect();
    if chars.next().is_some() {
        format!("{clipped}…")
    } else {
        clipped
    }
}

/// Maps `BotError` into a safe HTTP status code and secret/path-free JSON payload.
pub fn map_bot_error(err: &BotError) -> (StatusCode, ApiErrorBody) {
    match err {
        BotError::Validation(msg) => (
            StatusCode::BAD_REQUEST,
            ApiErrorBody {
                ok: false,
                code: "validation_error".to_owned(),
                error: sanitize_error_message(msg, "invalid bot request"),
            },
        ),
        BotError::NotFound => (
            StatusCode::NOT_FOUND,
            ApiErrorBody {
                ok: false,
                code: "not_found".to_owned(),
                error: "bot resource not found".to_owned(),
            },
        ),
        BotError::Conflict(msg) => (
            StatusCode::CONFLICT,
            ApiErrorBody {
                ok: false,
                code: "conflict".to_owned(),
                error: sanitize_error_message(msg, "bot state conflict"),
            },
        ),
        BotError::Internal(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorBody {
                ok: false,
                code: "internal_error".to_owned(),
                error: "internal bot engine error".to_owned(),
            },
        ),
    }
}

fn bot_error_response(err: BotError) -> Response {
    if let BotError::Internal(ref raw) = err {
        tracing::warn!(
            "bots api internal error: {}",
            sanitize_error_message(raw, "internal error")
        );
    }
    let (status, body) = map_bot_error(&err);
    (status, Json(body)).into_response()
}

fn map_json_rejection(rej: &JsonRejection) -> (StatusCode, ApiErrorBody) {
    match rej {
        JsonRejection::JsonDataError(_) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            ApiErrorBody {
                ok: false,
                code: "unprocessable_entity".to_owned(),
                error: "request body failed schema validation".to_owned(),
            },
        ),
        JsonRejection::JsonSyntaxError(_) => (
            StatusCode::BAD_REQUEST,
            ApiErrorBody {
                ok: false,
                code: "invalid_json".to_owned(),
                error: "malformed JSON request body".to_owned(),
            },
        ),
        JsonRejection::MissingJsonContentType(_) => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ApiErrorBody {
                ok: false,
                code: "unsupported_media_type".to_owned(),
                error: "expected application/json content-type".to_owned(),
            },
        ),
        _ => (
            rej.status(),
            ApiErrorBody {
                ok: false,
                code: "invalid_request_body".to_owned(),
                error: "unable to read request body".to_owned(),
            },
        ),
    }
}

#[allow(clippy::result_large_err)]
fn extract_json<T>(res: Result<Json<T>, JsonRejection>) -> Result<T, Response> {
    match res {
        Ok(Json(val)) => Ok(val),
        Err(rej) => {
            let (status, body) = map_json_rejection(&rej);
            Err((status, Json(body)).into_response())
        }
    }
}

#[allow(clippy::result_large_err)]
fn extract_query<T>(res: Result<Query<T>, QueryRejection>) -> Result<T, Response> {
    match res {
        Ok(Query(val)) => Ok(val),
        Err(_) => Err((
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody {
                ok: false,
                code: "invalid_query".to_owned(),
                error: "invalid query parameters".to_owned(),
            }),
        )
            .into_response()),
    }
}

/// Parses an optional JSON body (`POST /{id}/run` permits empty/omitted body or a JSON object).
pub fn parse_optional_json<T: DeserializeOwned + Default>(body: &[u8]) -> Result<T, BotError> {
    if body.is_empty() || body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice::<T>(body)
        .map_err(|_| BotError::Validation("invalid JSON request body".to_owned()))
}

/// Maps `DispatchRunOutcome` to HTTP status codes (`202` started, `200` gate-denied, `409` running)
/// while preserving wire compatibility for both `{ ok, started, gate, run_id }` clients and
/// `DispatchRunOutcome` tagged-enum deserializers.
#[cfg_attr(not(test), allow(dead_code))]
pub fn map_dispatch_outcome(outcome: DispatchRunOutcome) -> (StatusCode, serde_json::Value) {
    map_run_outcome(outcome, None)
}

/// [`map_dispatch_outcome`] plus the wake time of a denied run that was held for a quota reset.
fn map_run_outcome(
    outcome: DispatchRunOutcome,
    deferred_until: Option<DateTime<Utc>>,
) -> (StatusCode, serde_json::Value) {
    match outcome {
        DispatchRunOutcome::Started { run_id, gate } => (
            StatusCode::ACCEPTED,
            serde_json::to_value(RunStartedBody {
                ok: true,
                started: true,
                status: "started",
                run_id,
                gate,
            })
            .unwrap_or_else(
                |_| serde_json::json!({ "ok": true, "started": true, "status": "started" }),
            ),
        ),
        DispatchRunOutcome::Denied { gate } => (
            StatusCode::OK,
            serde_json::to_value(RunDeniedBody {
                ok: false,
                started: false,
                status: "denied",
                gate,
                deferred_until,
            })
            .unwrap_or_else(
                |_| serde_json::json!({ "ok": false, "started": false, "status": "denied" }),
            ),
        ),
        DispatchRunOutcome::AlreadyRunning { active_run_id } => (
            StatusCode::CONFLICT,
            serde_json::to_value(RunConflictBody {
                ok: false,
                started: false,
                status: "already_running",
                code: "already_running",
                error: "bot run is already in progress",
                active_run_id,
            })
            .unwrap_or_else(|_| {
                serde_json::json!({
                    "ok": false,
                    "started": false,
                    "status": "already_running",
                    "code": "already_running",
                    "error": "bot run is already in progress"
                })
            }),
        ),
        DispatchRunOutcome::ConcurrencyLimited => (
            StatusCode::CONFLICT,
            serde_json::to_value(RunConflictBody {
                ok: false,
                started: false,
                status: "concurrency_limited",
                code: "concurrency_limited",
                error: "maximum concurrent bot runs reached",
                active_run_id: None,
            })
            .unwrap_or_else(|_| {
                serde_json::json!({
                    "ok": false,
                    "started": false,
                    "status": "concurrency_limited",
                    "code": "concurrency_limited",
                    "error": "maximum concurrent bot runs reached"
                })
            }),
        ),
    }
}

/// Stateless Axum 0.8 router for `/api/bots` (decoupled from `AppState`).
pub fn router(mgr: Arc<BotManager>) -> Router {
    Router::new()
        .route("/", get(list_bots).post(create_bot))
        .route("/templates", get(list_templates))
        .route("/dry-run", post(dry_run_draft))
        .route("/needs-you", get(list_needs_you))
        .route("/needs-you/{item_id}/respond", post(respond_needs_you))
        .route("/{id}", get(get_bot).patch(update_bot).delete(delete_bot))
        .route("/{id}/dry-run", post(dry_run_bot).get(dry_run_bot))
        .route("/{id}/run", post(run_bot))
        .route("/{id}/runs", get(list_bot_runs))
        .with_state(mgr)
}

async fn list_bots(State(mgr): MgrState) -> Response {
    Json(mgr.list_bots().await).into_response()
}

async fn create_bot(
    State(mgr): MgrState,
    payload: Result<Json<CreateBotRequest>, JsonRejection>,
) -> Response {
    let req = match extract_json(payload) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match mgr.create_bot(req).await {
        Ok(bot) => (StatusCode::CREATED, Json(bot)).into_response(),
        Err(err) => bot_error_response(err),
    }
}

async fn list_templates() -> Response {
    Json(templates::builtin_templates()).into_response()
}

#[derive(Deserialize)]
struct DryRunDraftRequest {
    bot_id: Option<String>,
    #[serde(flatten)]
    draft: CreateBotRequest,
}

async fn dry_run_draft(
    State(mgr): MgrState,
    payload: Result<Json<DryRunDraftRequest>, JsonRejection>,
) -> Response {
    let req = match extract_json(payload) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let id = match req.bot_id.as_deref().map(|id| validate_resource_id(id, "bot id")).transpose() {
        Ok(id) => id,
        Err(err) => return bot_error_response(err),
    };
    match mgr.dry_run_draft(req.draft, id.as_deref()).await {
        Ok(report) => Json(report).into_response(),
        Err(err) => bot_error_response(err),
    }
}

async fn list_needs_you(
    State(mgr): MgrState,
    query: Result<Query<NeedsYouQuery>, QueryRejection>,
) -> Response {
    let q = match extract_query(query) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    let include_resolved = match parse_needs_you_include_resolved(q.status.as_deref()) {
        Ok(v) => v,
        Err(err) => return bot_error_response(err),
    };
    Json(mgr.list_needs_you(include_resolved).await).into_response()
}

async fn respond_needs_you(
    State(mgr): MgrState,
    Path(raw_item_id): Path<String>,
    payload: Result<Json<RespondNeedsYouRequest>, JsonRejection>,
) -> Response {
    let item_id = match validate_resource_id(&raw_item_id, "item_id") {
        Ok(id) => id,
        Err(err) => return bot_error_response(err),
    };
    let req = match extract_json(payload) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match mgr.respond_needs_you(&item_id, req).await {
        Ok(reply) => Json(reply).into_response(),
        Err(err) => bot_error_response(err),
    }
}

async fn get_bot(State(mgr): MgrState, Path(raw_id): Path<String>) -> Response {
    let id = match validate_resource_id(&raw_id, "bot id") {
        Ok(id) => id,
        Err(err) => return bot_error_response(err),
    };
    match mgr.get_bot(&id).await {
        Ok(bot) => Json(bot).into_response(),
        Err(err) => bot_error_response(err),
    }
}

async fn update_bot(
    State(mgr): MgrState,
    Path(raw_id): Path<String>,
    payload: Result<Json<UpdateBotRequest>, JsonRejection>,
) -> Response {
    let id = match validate_resource_id(&raw_id, "bot id") {
        Ok(id) => id,
        Err(err) => return bot_error_response(err),
    };
    let req = match extract_json(payload) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match mgr.update_bot(&id, req).await {
        Ok(bot) => Json(bot).into_response(),
        Err(err) => bot_error_response(err),
    }
}

async fn delete_bot(State(mgr): MgrState, Path(raw_id): Path<String>) -> Response {
    let id = match validate_resource_id(&raw_id, "bot id") {
        Ok(id) => id,
        Err(err) => return bot_error_response(err),
    };
    match mgr.delete_bot(&id).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(err) => bot_error_response(err),
    }
}

async fn dry_run_bot(State(mgr): MgrState, Path(raw_id): Path<String>) -> Response {
    let id = match validate_resource_id(&raw_id, "bot id") {
        Ok(id) => id,
        Err(err) => return bot_error_response(err),
    };
    match mgr.dry_run(&id).await {
        Ok(report) => Json(report).into_response(),
        Err(err) => bot_error_response(err),
    }
}

async fn run_bot(State(mgr): MgrState, Path(raw_id): Path<String>, body: Bytes) -> Response {
    let id = match validate_resource_id(&raw_id, "bot id") {
        Ok(id) => id,
        Err(err) => return bot_error_response(err),
    };
    let req: RunNowRequest = match parse_optional_json(&body) {
        Ok(r) => r,
        Err(err) => return bot_error_response(err),
    };
    match mgr.run_now(&id, &req).await {
        Ok((outcome, deferred_until)) => {
            let (status, payload) = map_run_outcome(outcome, deferred_until);
            (status, Json(payload)).into_response()
        }
        Err(err) => bot_error_response(err),
    }
}

async fn list_bot_runs(
    State(mgr): MgrState,
    Path(raw_id): Path<String>,
    query: Result<Query<ListRunsQuery>, QueryRejection>,
) -> Response {
    let id = match validate_resource_id(&raw_id, "bot id") {
        Ok(id) => id,
        Err(err) => return bot_error_response(err),
    };
    let q = match extract_query(query) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    let limit = clamp_runs_limit(q.limit);
    match mgr.list_runs(&id, limit).await {
        Ok(runs) => Json(runs).into_response(),
        Err(err) => bot_error_response(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::models::{BotHost, BoxFuture, GateDenyReason, NeedsYouItem};
    use crate::models::{ApiCreditAccountSummary, NewsSnapshot, PersistedStore, ProviderKind};
    use chrono::{DateTime, Utc};

    struct EmptyHost;

    impl BotHost for EmptyHost {
        fn store_snapshot(&self) -> BoxFuture<'_, Arc<PersistedStore>> {
            Box::pin(async { Arc::new(PersistedStore::default()) })
        }

        fn news_snapshot(&self) -> BoxFuture<'_, NewsSnapshot> {
            Box::pin(async { NewsSnapshot::default() })
        }

        fn api_credit_summaries(
            &self,
            _now: DateTime<Utc>,
        ) -> BoxFuture<'_, Vec<ApiCreditAccountSummary>> {
            Box::pin(async { Vec::new() })
        }

        fn notify_bot_event(
            &self,
            _provider: Option<ProviderKind>,
            _title: &str,
            _body: &str,
            _action: &str,
        ) {
        }

        fn notify_needs_you(&self, _item: &NeedsYouItem) {}
    }

    #[test]
    fn bot_error_maps_to_expected_http_status_and_redacts_secrets_and_paths() {
        let (status, body) = map_bot_error(&BotError::NotFound);
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body.code, "not_found");
        assert!(!body.ok);

        let secret_key = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
        let secret_path = "/Users/alice/Library/Application Support/nocap/store.json";
        let (status, body) = map_bot_error(&BotError::Validation(format!(
            "invalid cwd '{secret_path}' with key {secret_key}"
        )));
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body.code, "validation_error");
        assert!(!body.error.contains("sk-proj-"));
        assert!(!body.error.contains("/Users/alice"));
        assert!(!body.error.contains("Application Support"));
        assert!(!body.error.contains("store.json"));
        assert!(body.error.contains("[path]"));
        assert!(body.error.contains("[REDACTED_SECRET]"));

        let (status, body) = map_bot_error(&BotError::Conflict(
            "worktree /private/var/folders/xx/nocap-wt-123 is locked by Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.payload"
                .to_owned(),
        ));
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body.code, "conflict");
        assert!(!body.error.contains("/private/var"));
        assert!(!body.error.contains("eyJhbGci"));
        assert!(body.error.contains("[path]"));
        assert!(body.error.contains("[REDACTED_TOKEN]"));

        let (status, body) = map_bot_error(&BotError::Internal(format!(
            "failed to write {secret_path} using {secret_key}"
        )));
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body.code, "internal_error");
        assert_eq!(body.error, "internal bot engine error");

        // Benign slash phrases like "cron/interval" or "pending/all" remain readable.
        let (status, body) = map_bot_error(&BotError::Validation(
            "invalid cron/interval schedule expression".to_owned(),
        ));
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body.error, "invalid cron/interval schedule expression");
    }

    #[test]
    fn query_parameters_clamp_and_validate_cleanly() {
        assert_eq!(clamp_runs_limit(None), DEFAULT_RUNS_LIMIT);
        assert_eq!(clamp_runs_limit(Some(0)), MIN_RUNS_LIMIT);
        assert_eq!(clamp_runs_limit(Some(-42)), MIN_RUNS_LIMIT);
        assert_eq!(clamp_runs_limit(Some(1)), 1);
        assert_eq!(clamp_runs_limit(Some(20)), 20);
        assert_eq!(clamp_runs_limit(Some(50)), MAX_RUNS_LIMIT);
        assert_eq!(clamp_runs_limit(Some(999)), MAX_RUNS_LIMIT);

        assert_eq!(parse_needs_you_include_resolved(None), Ok(false));
        assert_eq!(parse_needs_you_include_resolved(Some("")), Ok(false));
        assert_eq!(parse_needs_you_include_resolved(Some("   ")), Ok(false));
        assert_eq!(parse_needs_you_include_resolved(Some("pending")), Ok(false));
        assert_eq!(
            parse_needs_you_include_resolved(Some(" PENDING ")),
            Ok(false)
        );
        assert_eq!(parse_needs_you_include_resolved(Some("all")), Ok(true));
        assert_eq!(parse_needs_you_include_resolved(Some("ALL")), Ok(true));

        let err = parse_needs_you_include_resolved(Some("archived")).unwrap_err();
        let (status, body) = map_bot_error(&err);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.error.contains("pending"));
    }

    #[test]
    fn draft_body_accepts_an_optional_bot_id_without_changing_the_form() {
        for id in [None, Some("bot-1")] {
            let mut body = serde_json::json!({"name":"Edited","gate":{"max_runs_per_day":2}});
            if let Some(id) = id { body["bot_id"] = id.into(); }
            let req: DryRunDraftRequest = serde_json::from_value(body).unwrap();
            assert_eq!(req.bot_id.as_deref(), id);
            assert_eq!((req.draft.name.as_str(), req.draft.gate.max_runs_per_day), ("Edited", 2));
        }
    }

    #[test]
    fn resource_id_and_optional_json_validation() {
        assert_eq!(
            validate_resource_id("  bot-123_abc  ", "bot id").unwrap(),
            "bot-123_abc"
        );
        for bad in [
            "", "   ", ".", "..", "../bots", "a/b", "a\\b", "bot\0id", "bot\nid",
        ] {
            assert!(
                matches!(
                    validate_resource_id(bad, "bot id"),
                    Err(BotError::Validation(_))
                ),
                "expected rejection for {bad:?}"
            );
        }
        assert!(matches!(
            validate_resource_id(&"x".repeat(MAX_RESOURCE_ID_LEN + 1), "bot id"),
            Err(BotError::Validation(_))
        ));

        let d1: RunNowRequest = parse_optional_json(b"").unwrap();
        assert!(!d1.bypass_schedule && !d1.bypass_gate);
        let d2: RunNowRequest = parse_optional_json(b"  \n\t ").unwrap();
        assert!(!d2.bypass_schedule && !d2.bypass_gate);
        let d3: RunNowRequest =
            parse_optional_json(br#"{"bypass_schedule":true,"bypass_gate":false}"#).unwrap();
        assert!(d3.bypass_schedule && !d3.bypass_gate);
        assert!(matches!(
            parse_optional_json::<RunNowRequest>(b"{broken"),
            Err(BotError::Validation(_))
        ));
    }

    #[test]
    fn dispatch_run_outcome_status_codes_and_wire_compatibility() {
        let now = Utc::now();
        let allow_gate = GateDecision::allow(
            ProviderKind::Codex,
            "acc-1".to_owned(),
            "Primary".to_owned(),
            Vec::new(),
            now,
        );
        let (status, json) = map_dispatch_outcome(DispatchRunOutcome::Started {
            run_id: "run-42".to_owned(),
            gate: Some(allow_gate),
        });
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(json["ok"], true);
        assert_eq!(json["started"], true);
        assert_eq!(json["run_id"], "run-42");
        let parsed: DispatchRunOutcome = serde_json::from_value(json).unwrap();
        assert!(matches!(parsed, DispatchRunOutcome::Started { run_id, .. } if run_id == "run-42"));

        let deny_gate =
            GateDecision::deny(GateDenyReason::QuotaDepletedOrBankedTrap, Vec::new(), now);
        let (status, json) = map_dispatch_outcome(DispatchRunOutcome::Denied {
            gate: deny_gate.clone(),
        });
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["ok"], false);
        assert_eq!(json["started"], false);
        assert_eq!(json["gate"]["deny_reason"], "quota_depleted_or_banked_trap");
        assert!(json.get("deferred_until").is_none(), "absent unless the run is held");
        let parsed: DispatchRunOutcome = serde_json::from_value(json).unwrap();
        assert!(matches!(parsed, DispatchRunOutcome::Denied { gate } if gate == deny_gate));

        let (status, json) = map_run_outcome(
            DispatchRunOutcome::Denied {
                gate: deny_gate.clone(),
            },
            Some(now),
        );
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["deferred_until"], serde_json::json!(now));
        let parsed: DispatchRunOutcome = serde_json::from_value(json).unwrap();
        assert!(matches!(parsed, DispatchRunOutcome::Denied { gate } if gate == deny_gate));

        let (status, json) = map_dispatch_outcome(DispatchRunOutcome::AlreadyRunning {
            active_run_id: Some("run-99".to_owned()),
        });
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json["ok"], false);
        assert_eq!(json["active_run_id"], "run-99");
        assert!(json["error"].as_str().is_some_and(|s| !s.is_empty()));
        let parsed: DispatchRunOutcome = serde_json::from_value(json).unwrap();
        assert!(matches!(
            parsed,
            DispatchRunOutcome::AlreadyRunning { active_run_id: Some(id) } if id == "run-99"
        ));

        let (status, json) = map_dispatch_outcome(DispatchRunOutcome::ConcurrencyLimited);
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json["ok"], false);
        let parsed: DispatchRunOutcome = serde_json::from_value(json).unwrap();
        assert!(matches!(parsed, DispatchRunOutcome::ConcurrencyLimited));
    }

    #[tokio::test]
    async fn router_serves_crud_templates_dry_run_and_needs_you_endpoints() {
        let dir =
            std::env::temp_dir().join(format!("nocap-bots-api-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mgr = Arc::new(BotManager::load(dir.clone(), Arc::new(EmptyHost)));
        let app = Router::new().nest("/api/bots", router(Arc::clone(&mgr)));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}/api/bots");

        // GET /templates
        let resp = client
            .get(format!("{base}/templates"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let tpls: serde_json::Value = resp.json().await.unwrap();
        assert!(tpls.as_array().is_some_and(|a| !a.is_empty()));

        // GET / (initially empty)
        let resp = client.get(&base).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let listed: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(listed["bots"].as_array().map(Vec::len), Some(0));

        // POST / -> 201 Created
        let create_body = serde_json::json!({
            "name": "Nightly Health Watch",
            "cwd": dir.to_string_lossy(),
            "prompt": "Run cargo check and report errors.",
            "permission_mode": "read_only"
        });
        let resp = client.post(&base).json(&create_body).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let created: serde_json::Value = resp.json().await.unwrap();
        let bot_id = created["spec"]["id"].as_str().unwrap().to_owned();

        // POST /dry-run (stateless draft simulator)
        let resp = client
            .post(format!("{base}/dry-run"))
            .json(&create_body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let draft_dry: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(draft_dry["admitted"], false);

        // POST /{id}/dry-run (empty body, no Content-Type)
        let resp = client
            .post(format!("{base}/{bot_id}/dry-run"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // POST /{id}/run (empty body -> 200 {ok: false, gate} when EmptyHost has no accounts)
        let resp = client
            .post(format!("{base}/{bot_id}/run"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let run_denied: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(run_denied["ok"], false);
        assert_eq!(run_denied["gate"]["admitted"], false);

        // GET /{id}/runs?limit=999
        let resp = client
            .get(format!("{base}/{bot_id}/runs?limit=999"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // GET /needs-you?status=invalid -> 400
        let resp = client
            .get(format!("{base}/needs-you?status=invalid"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // GET /needs-you?status=pending -> 200
        let resp = client
            .get(format!("{base}/needs-you?status=pending"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // DELETE /{id} -> 200, subsequent GET /{id} -> 404
        let resp = client
            .delete(format!("{base}/{bot_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let resp = client.get(format!("{base}/{bot_id}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_error_message_strips_control_chars_via_into_chars() {
        let (_, body) = map_bot_error(&BotError::Validation(
            "bad\x07schedule\x1b[31m\nnext\tline".to_owned(),
        ));
        assert_eq!(body.error, "badschedule[31m next line");
        assert!(!body.error.chars().any(char::is_control));
    }
}
