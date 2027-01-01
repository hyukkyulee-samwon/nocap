//! The real gateway router, in-memory device grants and alert stream. Provider mutations
//! terminate at this fixture bridge so these tests never consult a native login.
#[allow(dead_code)]
#[path = "../src/remote/auth.rs"]
mod auth;
#[path = "../src/mobile_alerts.rs"]
mod mobile_alerts;
#[allow(dead_code)]
#[path = "../src/remote/router.rs"]
mod router;

use auth::{AuthenticatedDevice, RemoteAuthStore};
use axum::{
    body::{Body, to_bytes},
    extract::{Request, ws::WebSocket},
    http::StatusCode,
};
use chat_protocol::*;
use mobile_alerts::MobileAlertBus;
use router::{BridgeFuture, RemoteBridge};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};
use tokio::sync::broadcast;

fn thread(id: &str, shared: bool) -> HarnessThreadSummary {
    HarnessThreadSummary {
        thread_id: id.into(),
        native_resume_id: None,
        epoch: "current".into(),
        provider: Provider::Claude,
        title: "private-prompt".into(),
        cwd: None,
        status: ThreadRunStatus::Idle,
        active_turn_id: None,
        settings: ProviderSettings::default_for(Provider::Claude),
        pending_approval_count: 0,
        last_seq: 0,
        last_completed_seq: None, last_completed_turn_id: None,
        updated_at: "now".into(),
        model: None,
        last_error: None,
        remote_shared: shared,
        api_credit_route: None,
        parent_thread_id: None,
        interrupted_reason: None,
        native_synced_at: None,
        native_synced_message_count: None,
        detached_from_native: false,
        cli_sessions: vec![], checkout_root: None,
    }
}

#[test]
fn immediate_completions_and_approvals_are_shared_only_and_content_free() {
    let bus = MobileAlertBus::default();
    let mut live = bus.subscribe();
    let mut done = HashSet::new();
    let complete = |id: &str, status: &str| HarnessEventPayload::TurnCompleted {
        turn_id: id.into(),
        status: status.into(),
        error: None,
    };
    let approval = HarnessEventPayload::ApprovalOpened {
        approval: serde_json::from_value(json!({
            "approval_id":"approval-1", "thread_id":"chat", "provider":"claude", "kind":"tool_use",
            "title":"private-prompt", "diff":"private-diff", "command":"private-command",
            "tool_input":{"token":"private-token"}, "revision":1, "created_at":"now"
        }))
        .unwrap(),
    };
    let mut chat = thread("chat", false);
    for event in [&approval, &complete("a", "completed")] {
        bus.publish_thread_event(&chat, &mut done, event);
    }
    assert_eq!(bus.head_cursor().seq, 0);
    chat.remote_shared = true;
    bus.publish_thread_event(&chat, &mut done, &approval);
    bus.publish_thread_event(&chat, &mut done, &complete("a", "completed"));
    bus.publish_thread_event(&chat, &mut done, &complete("b", "failed"));
    bus.publish_thread_event(&chat, &mut done, &complete("c", "interrupted"));
    bus.publish_thread_event(&chat, &mut done, &complete("d", "completed"));
    bus.publish_thread_event(&chat, &mut done, &complete("a", "completed"));
    let alerts = bus.recent_alerts(32);
    assert_eq!(alerts.len(), 3);
    for alert in &alerts {
        assert_eq!(&live.try_recv().unwrap(), alert);
        assert_eq!(alert.provider, Some(Provider::Claude));
        assert!(!serde_json::to_string(alert).unwrap().contains("private-"));
        let is_approval = alert.seq == 1;
        assert_eq!(
            alert.category,
            if is_approval {
                MobileAlertCategory::ApprovalNeeded
            } else {
                MobileAlertCategory::SessionDone
            }
        );
        assert_eq!(
            alert.target,
            MobileAlertTarget::Thread {
                thread_id: "chat".into(),
                thread_epoch: Some("current".into()),
                approval_id: is_approval.then(|| "approval-1".to_owned()),
            }
        );
    }
}

#[test]
fn concurrent_publishers_share_a_bounded_ordered_stream() {
    let bus = MobileAlertBus::default();
    let mut live = bus.subscribe();
    let stream = bus.head_cursor().stream_id;
    assert_eq!(uuid::Uuid::parse_str(&stream).unwrap().get_version_num(), 4);
    assert_ne!(stream, MobileAlertBus::default().head_cursor().stream_id);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..160 {
                    bus.publish(
                        MobileAlertCategory::QuotaReset,
                        None,
                        "Work (me+test@example.invalid)",
                        "session reset",
                        MobileAlertTarget::Quotas,
                    );
                }
            });
        }
    });
    assert_eq!(bus.head_cursor().seq, 640);
    let retained = bus.recent_alerts(usize::MAX);
    assert_eq!(retained.len(), 512);
    assert!(bus.recent_alerts(0).is_empty());
    assert_eq!(bus.recent_alerts(1), retained[511..]);
    for (i, alert) in retained.iter().enumerate() {
        assert_eq!(alert.seq, 129 + i as u64);
        assert_eq!(alert.stream_id, stream);
        assert_eq!(alert.title, "Work (me•••)");
    }
    assert!(matches!(
        live.try_recv(),
        Err(broadcast::error::TryRecvError::Lagged(384))
    ));
    for expected in &retained[256..] {
        assert_eq!(&live.try_recv().unwrap(), expected);
    }
}

#[derive(Default)]
struct Fixture {
    bus: MobileAlertBus,
    calls: Mutex<Vec<String>>,
}

fn quotas(range: String) -> RemoteQuotas {
    RemoteQuotas {
        generated_at: "2026-12-06T00:00:00Z".into(),
        range,
        notifications_enabled: true,
        auto_start_5h_enabled: false,
        monthly_utilization_pct: Some(50.0),
        monthly_utilized_usd: Some(10.0),
        summary: RemoteDashboardSummary {
            total_accounts: 0,
            total_banked_resets: 0,
            expiring_banked_resets_72h: 0,
            expiring_banked_resets_7d: 0,
            upcoming_renewals_7d: 0,
            ending_subscriptions_7d: 0,
            ending_subscriptions_14d: 0,
            total_remaining_tokens: 0,
            total_banked_tokens: 0,
            total_available_tokens: 0,
            total_remaining_weekly_value_usd: 0.0,
            total_available_value_usd: 0.0,
            monthly_cost_krw: 0.0,
            monthly_cost_usd: 20.0,
        },
        recommendations: vec![],
        accounts: vec![],
        timeline: vec![],
        analytics: None,
        auto_redeem_status: None,
        protected_capacity: vec![],
    }
}

impl Fixture {
    fn action(
        &self,
        name: &str,
        quotas: Option<RemoteQuotas>,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        self.calls.lock().unwrap().push(name.into());
        Box::pin(async {
            Ok(RemoteActionReply {
                ok: true,
                message: None,
                quotas,
            })
        })
    }
}

impl RemoteBridge for Fixture {
    fn quotas(&self, q: RemoteQuotasQuery) -> BridgeFuture<'_, Result<RemoteQuotas, String>> {
        assert_eq!(q.lang.as_deref(), Some("ko"));
        Box::pin(async move { Ok(quotas(q.range.unwrap())) })
    }
    fn refresh_quotas(
        &self,
        req: RemoteRefreshQuotasReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        assert_eq!(req.account_id.as_deref(), Some("work"));
        self.action("refresh", Some(quotas(req.range.unwrap())))
    }
    fn start_5h(
        &self,
        req: RemoteStart5hReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        assert_eq!(
            (req.account_id.as_str(), req.window_id.as_deref()),
            ("work", Some("session"))
        );
        self.action("start", Some(quotas(req.range.unwrap())))
    }
    fn activate_account(
        &self,
        dev: AuthenticatedDevice,
        req: RemoteActivateAccountReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        assert!(dev.allow_write && !dev.device_id.is_empty());
        assert_eq!(req.provider, Provider::Antigravity);
        assert_eq!(req.account_id, "work");
        self.action("activate", None)
    }
    fn toggle_notifications(
        &self,
        req: RemoteToggleNotificationsReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        assert!(!req.enabled);
        self.action("toggle", None)
    }
    fn alert_head(&self) -> BridgeFuture<'_, AlertCursor> {
        Box::pin(async { self.bus.head_cursor() })
    }
    fn recent_alerts(&self) -> BridgeFuture<'_, Vec<MobileAlert>> {
        Box::pin(async { self.bus.recent_alerts(32) })
    }
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> {
        Box::pin(async { vec![] })
    }
    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> {
        Box::pin(async { vec![] })
    }
    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> {
        Box::pin(async { vec![thread("shared", true), thread("hidden", false)] })
    }
    fn get_snapshot(&self, _: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> {
        Box::pin(async { None })
    }
    fn create_thread(
        &self,
        _: AuthenticatedDevice,
        _: Provider,
        _: Option<String>,
        _: Option<String>,
        _: Option<ProviderSettings>,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn send_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: String,
        _: Option<ProviderSettings>,
        _: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn steer_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: String,
        _: String,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn interrupt_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn resolve_approval(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn activate_codex_account(&self, _: String) -> BridgeFuture<'_, Result<String, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn handle_ws(
        &self,
        _: WebSocket,
        _: AuthenticatedDevice,
        _: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()> {
        Box::pin(async {})
    }
}

async fn request(
    router: axum::Router,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    async fn dispatch<S: axum::ServiceExt<Request>>(mut service: S, req: Request) -> S::Response
    where
        S::Error: std::fmt::Debug,
    {
        service.call(req).await.unwrap()
    }
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let result = dispatch(router, req.body(Body::from(body.to_string())).unwrap()).await;
    let status = result.status();
    let bytes = to_bytes(result.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn read_and_write_scopes_gate_all_quota_routes_and_filter_bootstrap() {
    let auth = RemoteAuthStore::new();
    let pair = |write| {
        let invite = auth.create_invite("https://fixture.invalid", 60, write, false);
        auth.redeem_invite(&invite.code, "fixture device")
            .unwrap()
            .bearer_token
    };
    let (read, write) = (pair(false), pair(true));
    let fixture = Arc::new(Fixture::default());
    let app = router::build_remote_router(auth, fixture.clone());
    let path = "/api/remote/quotas?lang=ko&range=90d";
    assert_eq!(
        request(app.clone(), "GET", path, None, Value::Null).await.0,
        401
    );
    let (status, body) = request(app.clone(), "GET", path, Some(&read), Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_value::<RemoteQuotas>(body).unwrap(),
        quotas("90d".into())
    );
    for (route, body, fresh) in [
        (
            "quotas/refresh",
            json!({"account_id":"work","range":"90d"}),
            true,
        ),
        (
            "quotas/start-5h",
            json!({"account_id":"work","window_id":"session","range":"90d"}),
            true,
        ),
        (
            "accounts/activate",
            json!({"provider":"antigravity","account_id":"work"}),
            false,
        ),
        ("notifications", json!({"enabled":false}), false),
    ] {
        let path = format!("/api/remote/{route}");
        let (status, _) = request(app.clone(), "POST", &path, Some(&read), body.clone()).await;
        assert_eq!(status, 403, "{route}");
        let (status, reply) = request(app.clone(), "POST", &path, Some(&write), body).await;
        assert_eq!(status, 200, "{route}");
        let reply: RemoteActionReply = serde_json::from_value(reply).unwrap();
        assert!(reply.ok && reply.message.is_none());
        assert_eq!(reply.quotas, fresh.then(|| quotas("90d".into())));
    }
    assert_eq!(
        *fixture.calls.lock().unwrap(),
        ["refresh", "start", "activate", "toggle"]
    );
    for (id, epoch) in [
        ("shared", "current"),
        ("hidden", "current"),
        ("shared", "old"),
    ] {
        fixture.bus.publish(
            MobileAlertCategory::SessionDone,
            Some(Provider::Claude),
            id,
            "",
            MobileAlertTarget::Thread {
                thread_id: id.into(),
                thread_epoch: Some(epoch.into()),
                approval_id: None,
            },
        );
    }
    fixture.bus.publish(
        MobileAlertCategory::QuotaReset,
        None,
        "reset",
        "",
        MobileAlertTarget::Quotas,
    );
    let (status, data) = request(
        app,
        "GET",
        "/api/remote/bootstrap",
        Some(&read),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(data["alert_head"], json!(fixture.bus.head_cursor()));
    let alerts: Vec<MobileAlert> = serde_json::from_value(data["recent_alerts"].clone()).unwrap();
    assert_eq!(alerts.iter().map(|a| a.seq).collect::<Vec<_>>(), [1, 4]);
}

#[test]
fn private_input_fields_are_absent_from_remote_quota_json() {
    // Even a future desktop producer supplying additional fields must not widen this wire schema.
    let mut input = json!(quotas("30d".into()));
    input["feed_items"] = json!([{"title":"fixture-news-canary"}]);
    input["news"] = json!({"feed_items": input["feed_items"]});
    input["accounts"] = json!([{
        "id":"work","provider":"claude","provider_name":"Claude","label":"Work","tier_label":"Pro",
        "email":"fixture@example.invalid","preferred_browser":"private-browser","last_error":"private-error",
        "credentials":{"access_token":"private-token","refresh_token":"private-refresh"},
        "has_credentials":true,"is_active_local":true,"enabled":true,"sync_failed":true,"burn_score":1,
        "auto_renew":true,"token_estimate":{"tier_label":"Pro","effective_monthly_usd":20,
            "weekly_capacity_tokens":1000,"banked_reset_tokens":1000,"banked_reset_value_usd":5},
        "banked_resets":[{"id":"display-id","label":"Reset","grant_id":"private-grant"}]
    }]);
    let encoded =
        serde_json::to_string(&serde_json::from_value::<RemoteQuotas>(input).unwrap()).unwrap();
    for key in [
        "private-",
        "fixture-news-canary",
        "@example.invalid",
        "\"news\"",
        "feed_items",
        "\"email\"",
        "\"credentials\"",
        "access_token",
        "refresh_token",
        "grant_id",
        "preferred_browser",
        "last_error",
    ] {
        assert!(
            !encoded.contains(key),
            "unexpected wire field or value {key}"
        );
    }
    assert!(encoded.contains("display-id") && encoded.contains("\"sync_failed\":true"));
}
